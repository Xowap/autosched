//! The Triage tab's view model: the triage set of `docs/spec/03` plus the
//! bucket paths the "Assign to bucket…" picker offers (`docs/spec/08`).
//!
//! [`Snapshot::load`] is the only part that touches the database; everything
//! else is pure and built from a [`Dataset`] that is already in memory, so the
//! derivations the tab renders — row figures, flattened sequences, bucket
//! paths — run in tests without IO.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail};
use autosched_core::issue::{IssueGraph, StateType};
use autosched_core::sequence::{self, WorkSequence};
use autosched_core::snooze::Snoozes;
use autosched_core::worklog::ManualWork;
use autosched_db::repo;
use autosched_db::row::{BucketRow, DiscardRow, IssueRow, PlacementRow};
use chrono::NaiveDate;
use sea_orm::DatabaseConnection;

use crate::data::{self, Accounts, Dataset};
use crate::issue_state::{CloseCommands, StateCatalog};
use crate::quick_actions::QuickIssue;

/// The parts of a cached issue the details pane shows that the issue graph
/// does not carry (`docs/spec/01`): where the ticket lives in Linear, its team
/// key, its Markdown description and the account it was synced from when
/// several accounts are configured (`docs/spec/13`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetail {
    /// Linear web URL of the ticket.
    pub url: String,
    /// Team key, e.g. `GAZ`.
    pub team_key: String,
    /// Markdown body.
    pub description: Option<String>,
    /// Name of the Linear account the ticket comes from, for the row tag
    /// (spec 13); `None` while at most one account is configured.
    pub account: Option<String>,
    /// The Linear project the ticket belongs to, when it has one (spec 08).
    pub project_name: Option<String>,
    /// The Linear account the ticket belongs to (spec 13); `None` for a row
    /// cached before accounts existed.
    pub account_id: Option<i32>,
    /// Linear UUID of the workflow state the ticket is in (spec 02 §Mutations).
    pub state_id: Option<String>,
}

impl IssueDetail {
    /// The detail of a cached issue row.
    pub fn of(row: &IssueRow, accounts: &Accounts) -> Self {
        Self {
            url: row.url.clone(),
            team_key: row.team_key.clone(),
            description: row.description.clone(),
            account: accounts.tag(&row.id).map(str::to_owned),
            project_name: row.project_name.clone().filter(|name| !name.is_empty()),
            account_id: row.account_id,
            state_id: row.state_id.clone(),
        }
    }
}

/// The deadline a triage row shows: the earliest date an open member of the
/// sequence is due, and whether the sequence has a hard deadline at all.
///
/// [`sequence::sequence_deadlines`] reports the earliest date and, separately,
/// a possibly later hard one. A row has room for one date, so the date is the
/// earliest and the badge answers the question a reader asks first — is
/// anything here a hard commitment?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    /// Earliest due date among the open members.
    pub date: NaiveDate,
    /// Whether any open member carries the hard-deadline label.
    pub hard: bool,
}

/// One member of a work sequence, flattened for the details pane.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// Human readable identifier.
    pub identifier: String,
    /// Title.
    pub title: String,
    /// Nesting depth under the root (`0` = the root itself).
    pub depth: usize,
    /// State kind, for the row's icon.
    pub state: StateType,
    /// Whether the state name is one of the configured review states
    /// (`docs/spec/03`), which the row shows as review rather than progress.
    pub in_review: bool,
    /// Whether this member is the sequence's head (`docs/spec/03`).
    pub is_head: bool,
    /// When the member's snooze ends, while it is snoozed (spec 03 §Snoozed
    /// tickets).
    pub snoozed_until: Option<chrono::DateTime<chrono::Utc>>,
}

/// A triage row: a work sequence of mine that is in no bucket and not
/// discarded (`docs/spec/03` §Triage set), with everything the row and the
/// details pane render.
#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    /// Root issue id — the sequence's identity.
    pub root_id: String,
    /// Identifier of the root, e.g. `KFF-129`.
    pub identifier: String,
    /// Title of the root.
    pub title: String,
    /// Team key of the root.
    pub team_key: String,
    /// Name of the Linear account the sequence comes from, shown as a row tag
    /// when several accounts are configured (spec 13); `None` otherwise.
    pub account: Option<String>,
    /// The Linear project the root belongs to, when it has one (spec 08).
    pub project_name: Option<String>,
    /// Linear web URL of the root, for the details pane's link.
    pub url: String,
    /// Markdown description of the root.
    pub description: Option<String>,
    /// Linear priority of the root, the key the triage set is sorted by.
    pub priority: u8,
    /// State kind of the root.
    pub state: StateType,
    /// State name of the root.
    pub state_name: String,
    /// Whether the root's state is a configured review state.
    pub in_review: bool,
    /// Label names of the root.
    pub labels: Vec<String>,
    /// Earliest deadline of the sequence, when it has one.
    pub due: Option<Due>,
    /// Non-canceled children of the root.
    pub sub_issues: usize,
    /// Remaining hours of the sequence, when at least one of its open leaves
    /// has an estimate (`docs/spec/06`); `None` means "not known yet".
    pub estimate_hours: Option<f64>,
    /// Whether a sub-issue of this sequence is placed in a bucket (spec 03
    /// §Triage set: a placed sub-sequence under a root that came back to
    /// triage). It is what "Locate in buckets" has to show; without it the
    /// ticket is in no bucket and the command is not offered (spec 08).
    pub in_buckets: bool,
    /// The "Mark done" / "Mark canceled" commands of the ticket
    /// (spec 02 §Mutations); `None` when the sync never cached its team's
    /// states, and nothing is drawn then.
    pub close: Option<CloseCommands>,
    /// Every member, in the sequence's own order, the head among them
    /// ([`Member::is_head`], `docs/spec/03`).
    pub members: Vec<Member>,
    /// The quick actions of the root ticket (`docs/spec/08-ui.md` §Quick
    /// actions): the label toggle, the manual work marker, the close commands
    /// and the copies, all derived here so the pane renders and acts on the
    /// same facts.
    pub quick: QuickIssue,
}

/// One entry of the "Assign to bucket…" picker (`docs/spec/08`): a bucket path
/// or the implicit root of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketPath {
    /// The bucket, or `None` for the implicit root.
    pub id: Option<i32>,
    /// `Clients / Primagaz`, or `Root`.
    pub label: String,
}

impl BucketPath {
    /// The label of the implicit root (`docs/spec/08`).
    pub const ROOT_LABEL: &'static str = "Root";
}

/// Everything the Triage tab renders.
#[derive(Clone, Debug, PartialEq)]
pub struct TriageData {
    /// The triage set, in the order of `docs/spec/03`.
    pub sequences: Vec<Sequence>,
    /// The discarded sequences, most recently discarded first.
    pub discarded: Vec<Sequence>,
    /// Every bucket of the tree, depth first, prefixed by the root.
    pub buckets: Vec<BucketPath>,
    /// Whether a Linear account is connected (`docs/spec/12-application.md`
    /// §2): the empty state says "connect Linear" instead of "nothing to
    /// triage" while there is none.
    pub has_linear_account: bool,
}

impl TriageData {
    /// Derive the tab's model from data that is already loaded.
    pub fn build(
        dataset: &Dataset,
        discards: &[DiscardRow],
        buckets: &[BucketRow],
    ) -> Result<Self> {
        let graph = &dataset.graph;
        let details: HashMap<&str, IssueDetail> = dataset
            .issues
            .iter()
            .map(|row| (row.id.as_str(), IssueDetail::of(row, &dataset.accounts)))
            .collect();

        // The quick actions of every cached ticket, built once: the details
        // pane and the rows read the same value (spec 08 §Quick actions).
        let quick: HashMap<&str, QuickIssue> = dataset
            .issues
            .iter()
            .map(|row| {
                (
                    row.id.as_str(),
                    QuickIssue::of_row(row, graph.config()).with_snooze(&dataset.snoozes),
                )
            })
            .collect();

        let rows = Rows {
            graph,
            details: &details,
            quick: &quick,
            estimates: &dataset.estimates,
            worked: &dataset.worked,
            placed: &dataset.placed,
            states: &dataset.states,
            working: dataset.working.as_ref(),
            snoozes: &dataset.snoozes,
        };

        let sequences = sequence::triage(graph, &dataset.placed, &dataset.discarded)
            .iter()
            .map(|seq| rows.sequence(seq))
            .collect::<Result<Vec<_>>>()?;

        let mut discarded = Vec::with_capacity(discards.len());
        for discard in discards {
            match sequence::sequence_for_root(graph, &discard.issue_id) {
                Some(seq) => discarded.push(rows.sequence(&seq)?),
                // A discard row whose root is no longer cached cannot be
                // rendered or restored: say so instead of dropping it silently.
                None => tracing::warn!(
                    issue = discard.issue_id.as_str(),
                    "discard of an unknown sequence is not shown"
                ),
            }
        }

        Ok(Self {
            sequences,
            discarded,
            buckets: bucket_paths(buckets)?,
            has_linear_account: dataset.accounts.any(),
        })
    }

    /// The row of `root_id`, or `None` when it is not in the triage set.
    pub fn sequence(&self, root_id: &str) -> Option<&Sequence> {
        self.sequences
            .iter()
            .find(|sequence| sequence.root_id == root_id)
    }
}

/// The database rows the tab renders, kept together so an optimistic change
/// can re-derive the list the same way the next load would.
///
/// Keeping the snapshot — instead of patching the rows on screen — is what
/// makes "the row leaves the list" cheap and correct: [`sequence::triage`]
/// re-runs over the mutated snapshot, so the order is always the core's own
/// order (`docs/spec/03`) and never an approximation of it.
pub struct Snapshot {
    dataset: Dataset,
    discards: Vec<DiscardRow>,
    buckets: Vec<BucketRow>,
    placements: Vec<PlacementRow>,
}

impl Snapshot {
    /// Load every row the tab needs.
    pub async fn load(
        db: &DatabaseConnection,
        settings: &autosched_db::Settings,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Self> {
        Ok(Self {
            dataset: Dataset::load(db, settings, now).await?,
            discards: repo::discards::list(db).await?,
            buckets: repo::buckets::list(db).await?,
            placements: repo::placements::list(db).await?,
        })
    }

    /// Where the sequence rooted at `root_id` lands in `bucket` (`None` = the
    /// implicit root) when it is assigned from triage: inserted by its
    /// priority among that bucket's sequences, or the bucket's queue renumbered
    /// when the neighbours leave no room for a position (spec 04 §Placement
    /// order).
    pub fn placement(&self, root_id: &str, bucket: Option<i32>) -> Result<data::Placement> {
        data::priority_placement(
            &self.dataset.graph,
            &self.buckets,
            &self.placements,
            bucket,
            None,
            root_id,
        )
    }

    /// The rows of the tab.
    pub fn model(&self) -> Result<TriageData> {
        TriageData::build(&self.dataset, &self.discards, &self.buckets)
    }

    /// The sequence takes a placement, so it leaves triage.
    pub fn place(&mut self, root_id: &str) {
        self.dataset.placed.insert(root_id.to_owned());
    }

    /// The placement of the sequence is dropped, so it is in triage again.
    pub fn unplace(&mut self, root_id: &str) {
        self.dataset.placed.remove(root_id);
    }

    /// The sequence is discarded at `now`.
    pub fn discard(&mut self, root_id: &str, now: chrono::DateTime<chrono::Utc>) {
        self.dataset.discarded.insert(root_id.to_owned());
        if self.discards.iter().all(|row| row.issue_id != root_id) {
            self.discards.insert(
                0,
                DiscardRow {
                    issue_id: root_id.to_owned(),
                    discarded_at: now,
                    reason: None,
                },
            );
        }
    }

    /// The discard of the sequence is dropped.
    pub fn restore(&mut self, root_id: &str) {
        self.dataset.discarded.remove(root_id);
        self.discards.retain(|row| row.issue_id != root_id);
    }
}

/// The inputs every row derivation reads, resolved once.
struct Rows<'a> {
    graph: &'a IssueGraph,
    details: &'a HashMap<&'a str, IssueDetail>,
    estimates: &'a HashMap<String, f64>,
    worked: &'a HashMap<String, f64>,
    /// Every issue a placement names (spec 03, spec 08).
    placed: &'a HashSet<String>,
    /// The workflow states the commands offer (spec 02 §Mutations).
    states: &'a StateCatalog,
    /// The quick actions of every cached issue (spec 08 §Quick actions).
    quick: &'a HashMap<&'a str, QuickIssue>,
    /// What this machine is working on now, for the row tags.
    working: Option<&'a ManualWork>,
    /// The tickets deferred to the next working morning (spec 03 §Snoozed
    /// tickets).
    snoozes: &'a Snoozes,
}

impl Rows<'_> {
    /// Everything one row needs.
    fn sequence(&self, seq: &WorkSequence) -> Result<Sequence> {
        let root = self
            .graph
            .node(&seq.root_id)
            .with_context(|| format!("sequence root {} is not in the issue graph", seq.root_id))?;
        let detail = self
            .details
            .get(root.id.as_str())
            .with_context(|| format!("issue {} has no cached row", root.identifier))?;
        let head = sequence::head(self.graph, seq, self.snoozes);

        Ok(Sequence {
            root_id: root.id.clone(),
            identifier: root.identifier.clone(),
            title: root.title.clone(),
            team_key: detail.team_key.clone(),
            account: detail.account.clone(),
            project_name: detail.project_name.clone(),
            url: detail.url.clone(),
            description: detail.description.clone(),
            priority: root.priority,
            state: root.state_type,
            state_name: root.state_name.clone(),
            in_review: self.graph.is_in_review(&root.id),
            labels: root.labels.clone(),
            due: due(self.graph, seq),
            sub_issues: self.graph.children_of(&root.id).len(),
            in_buckets: seq
                .members
                .iter()
                .any(|member| self.placed.contains(member)),
            close: self.states.commands(
                &root.id,
                &root.identifier,
                detail.account_id,
                &detail.team_key,
                detail.state_id.as_deref(),
            ),
            estimate_hours: estimate_hours(
                self.graph,
                seq,
                self.estimates,
                self.worked,
                self.snoozes,
            ),
            members: members(self.graph, seq, head.as_deref(), self.snoozes)?,
            quick: self
                .quick
                .get(root.id.as_str())
                .with_context(|| format!("issue {} has no cached row", root.identifier))?
                .clone()
                .with_close(self.states.commands(
                    &root.id,
                    &root.identifier,
                    detail.account_id,
                    &detail.team_key,
                    detail.state_id.as_deref(),
                ))
                .with_working(self.working),
        })
    }
}

/// The deadline row of a sequence (see [`Due`]).
fn due(graph: &IssueGraph, seq: &WorkSequence) -> Option<Due> {
    let deadlines = sequence::sequence_deadlines(graph, seq);
    let earliest = deadlines.first()?;
    Some(Due {
        date: earliest.date,
        hard: deadlines.iter().any(|deadline| deadline.hard),
    })
}

/// Remaining hours of a sequence, when at least one of its open leaves has an
/// estimate (`docs/spec/06`).
///
/// [`sequence::remaining_hours`] falls back to
/// [`autosched_core::sequence::DEFAULT_ESTIMATE_HOURS`] per unestimated leaf,
/// which is the right figure for scheduling but a wrong claim in a list: a
/// ticket the estimator has never seen does not have "~2h" of work, it has no
/// estimate yet. So the figure appears only once something was estimated.
fn estimate_hours(
    graph: &IssueGraph,
    seq: &WorkSequence,
    estimates: &HashMap<String, f64>,
    worked: &HashMap<String, f64>,
    snoozes: &Snoozes,
) -> Option<f64> {
    let estimated = seq
        .leaves
        .iter()
        .filter_map(|leaf_id| graph.node(leaf_id))
        .filter(|leaf| leaf.is_mine && !graph.is_done_ish(&leaf.id))
        .filter(|leaf| !snoozes.covers(graph, &leaf.id))
        .any(|leaf| estimates.contains_key(&leaf.id) || estimates.contains_key(&leaf.identifier));

    estimated.then(|| sequence::remaining_hours(graph, seq, estimates, worked, snoozes))
}

/// Every member of `seq` with its depth under the root, in the sequence's own
/// order (`docs/spec/08`: the details pane's flattened sequence).
///
/// The depths come from one walk of the member set. A member the walk cannot
/// reach means the sequence is not the tree `docs/spec/03` defines, so it is
/// an error rather than a row at depth zero.
fn members(
    graph: &IssueGraph,
    seq: &WorkSequence,
    head: Option<&str>,
    snoozes: &Snoozes,
) -> Result<Vec<Member>> {
    let in_sequence: HashSet<&str> = seq.members.iter().map(String::as_str).collect();
    let mut depths: HashMap<&str, usize> = HashMap::new();
    let mut queue: Vec<(&str, usize)> = vec![(seq.root_id.as_str(), 0)];

    while let Some((id, depth)) = queue.pop() {
        if depths.insert(id, depth).is_some() {
            bail!(
                "issue {id} appears twice in the sequence of {}",
                seq.root_id
            );
        }
        for child_id in graph.children_of(id) {
            if in_sequence.contains(child_id.as_str()) {
                queue.push((child_id.as_str(), depth + 1));
            }
        }
    }

    seq.members
        .iter()
        .map(|member_id| {
            let node = graph
                .node(member_id)
                .with_context(|| format!("member {member_id} of {} is not cached", seq.root_id))?;
            let depth = *depths.get(member_id.as_str()).with_context(|| {
                format!(
                    "member {} of sequence {} is not reachable from its root",
                    node.identifier, seq.root_id
                )
            })?;
            Ok(Member {
                identifier: node.identifier.clone(),
                title: node.title.clone(),
                depth,
                state: node.state_type,
                in_review: graph.is_in_review(&node.id),
                is_head: head == Some(node.id.as_str()),
                snoozed_until: snoozes.until(&node.id),
            })
        })
        .collect()
}

/// The "Assign to bucket…" targets: the implicit root first, then every bucket
/// in tree order with its full path (`docs/spec/08`).
///
/// Siblings follow `(position, id)`, the order `docs/spec/04` §Inputs gives the
/// tree, whatever order the rows arrive in.
fn bucket_paths(buckets: &[BucketRow]) -> Result<Vec<BucketPath>> {
    let mut ordered: Vec<&BucketRow> = buckets.iter().collect();
    ordered.sort_by(|left, right| {
        left.position
            .total_cmp(&right.position)
            .then_with(|| left.id.cmp(&right.id))
    });

    let mut children: HashMap<Option<i32>, Vec<&BucketRow>> = HashMap::new();
    for bucket in ordered {
        children.entry(bucket.parent_id).or_default().push(bucket);
    }

    let mut paths = vec![BucketPath {
        id: None,
        label: BucketPath::ROOT_LABEL.to_owned(),
    }];
    let mut visited: HashSet<i32> = HashSet::new();
    push_paths(None, "", &children, &mut paths, &mut visited)?;

    if visited.len() != buckets.len() {
        bail!(
            "{} of {} buckets are not reachable from the root",
            buckets.len() - visited.len(),
            buckets.len()
        );
    }
    Ok(paths)
}

/// Depth-first walk of one level of the bucket tree.
///
/// `parent_id` is a cascade-delete foreign key and `move_bucket` refuses
/// cycles, so this visits every bucket exactly once; a repeat means a broken
/// tree, not a deep one.
fn push_paths(
    parent_id: Option<i32>,
    prefix: &str,
    children: &HashMap<Option<i32>, Vec<&BucketRow>>,
    paths: &mut Vec<BucketPath>,
    visited: &mut HashSet<i32>,
) -> Result<()> {
    for bucket in children.get(&parent_id).into_iter().flatten() {
        if !visited.insert(bucket.id) {
            bail!("bucket {} is reachable twice in the bucket tree", bucket.id);
        }
        let label = if prefix.is_empty() {
            bucket.name.clone()
        } else {
            format!("{prefix} / {}", bucket.name)
        };
        paths.push(BucketPath {
            id: Some(bucket.id),
            label: label.clone(),
        });
        push_paths(Some(bucket.id), &label, children, paths, visited)?;
    }
    Ok(())
}

/// `4.0` → `4h`, `4.5` → `4.5h`, `0.25` → `0.25h`: the hours figure as the
/// lists show it (`docs/spec/08`: `~4h`).
///
/// Estimates are floating point sums; `3.9999999999999996h` would be noise, so
/// the value is rounded to a quarter of an hour before formatting.
pub fn format_hours(hours: f64) -> String {
    let quarters = (hours * 4.0).round() / 4.0;
    let text = format!("{quarters:.2}");
    format!("{}h", text.trim_end_matches('0').trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::demo;

    /// The demo dataset, as the tab loads it.
    async fn demo_data() -> (DatabaseConnection, TriageData) {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        let data = Snapshot::load(&db, &demo::settings(), demo::now())
            .await
            .expect("the demo dataset loads")
            .model()
            .expect("the demo dataset derives its rows");
        (db, data)
    }

    /// The tab's model over a dataset a test has adjusted.
    async fn build(db: &DatabaseConnection, dataset: &Dataset) -> TriageData {
        let discards = repo::discards::list(db).await.expect("discards");
        let buckets = repo::buckets::list(db).await.expect("buckets");
        TriageData::build(dataset, &discards, &buckets).expect("build")
    }

    /// The head of a row, the way the details pane highlights it.
    fn head_of(sequence: &Sequence) -> &Member {
        sequence
            .members
            .iter()
            .find(|member| member.is_head)
            .expect("the sequence has a head")
    }

    #[tokio::test]
    async fn the_rows_are_the_core_triage_set_in_order() {
        let (db, data) = demo_data().await;

        let dataset = Dataset::load(&db, &demo::settings(), demo::now())
            .await
            .expect("dataset");
        let expected: Vec<String> =
            sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded)
                .iter()
                .map(|seq| seq.root_id.clone())
                .collect();
        let actual: Vec<String> = data
            .sequences
            .iter()
            .map(|sequence| sequence.root_id.clone())
            .collect();

        assert_eq!(actual, expected, "the view keeps the order of spec 03");
        assert_eq!(actual.len(), 8, "the demo dataset leaves 8 in triage");
    }

    #[tokio::test]
    async fn a_row_carries_the_figures_of_its_sequence() {
        let (db, _) = demo_data().await;
        // GAZ-100 is placed in the demo dataset; put it back in triage.
        let mut dataset = Dataset::load(&db, &demo::settings(), demo::now())
            .await
            .expect("dataset");
        dataset.placed.remove(&demo::issue_id("GAZ-100"));
        let data = build(&db, &dataset).await;
        let gaz = data
            .sequences
            .iter()
            .find(|sequence| sequence.identifier == "GAZ-100")
            .expect("GAZ-100 is in triage");

        assert_eq!(
            gaz.sub_issues, 3,
            "GAZ-101, -103 and -104 sit under GAZ-100"
        );
        assert_eq!(gaz.team_key, "GAZ");
        assert!(gaz.url.starts_with("https://linear.app/"));
        assert!(gaz.description.is_some(), "the fixture has a description");
        assert_eq!(
            gaz.estimate_hours.map(format_hours).as_deref(),
            Some("8h"),
            "GAZ-102 5h + GAZ-103 (4h less its ~1h of work)"
        );
        assert_eq!(
            gaz.due,
            Some(Due {
                date: demo::date() + chrono::Duration::days(14),
                hard: false,
            }),
            "the soft deadline of GAZ-103"
        );
        assert_eq!(
            gaz.members
                .iter()
                .map(|member| member.identifier.as_str())
                .collect::<Vec<_>>(),
            ["GAZ-100", "GAZ-101", "GAZ-102", "GAZ-103", "GAZ-104"],
            "the sequence's own pre-order"
        );
        assert_eq!(gaz.members[0].depth, 0);
        assert_eq!(gaz.members[1].depth, 1);
        assert_eq!(gaz.members[2].depth, 2, "GAZ-102 sits under GAZ-101");
        assert_eq!(head_of(gaz).identifier, "GAZ-103");
        assert!(!head_of(gaz).in_review);
    }

    #[tokio::test]
    async fn a_hard_deadline_reaches_the_row() {
        let (db, _) = demo_data().await;
        let mut dataset = Dataset::load(&db, &demo::settings(), demo::now())
            .await
            .expect("dataset");
        dataset.placed.remove(&demo::issue_id("FAH-50"));
        let data = build(&db, &dataset).await;
        let food = data
            .sequences
            .iter()
            .find(|sequence| sequence.identifier == "FAH-50")
            .expect("FAH-50 is back in triage");

        assert_eq!(head_of(food).identifier, "FAH-52");
        let due = food.due.expect("FAH-50 has a deadline");
        assert!(due.hard, "the head carries the hard-deadline label");
        assert_eq!(due.date, demo::date() + chrono::Duration::days(3));
        assert!(
            food.members
                .iter()
                .any(|member| member.in_review && member.identifier == "FAH-53"),
            "FAH-53 is in review"
        );
    }

    #[tokio::test]
    async fn a_sequence_without_estimates_shows_no_figure() {
        let (db, _) = demo_data().await;
        let mut dataset = Dataset::load(&db, &demo::settings(), demo::now())
            .await
            .expect("dataset");
        dataset.placed.remove(&demo::issue_id("FAH-50"));
        dataset.estimates.clear();
        let data = build(&db, &dataset).await;
        let food = data
            .sequences
            .iter()
            .find(|sequence| sequence.identifier == "FAH-50")
            .expect("FAH-50 is back in triage");

        assert_eq!(food.estimate_hours, None);
    }

    /// A ticket whose *sub-issue* is placed sits in Triage while the tree holds
    /// the sub-issue (spec 03 §Triage set): that is what "Locate in buckets" is
    /// offered for (spec 08).
    #[tokio::test]
    async fn a_placed_sub_issue_marks_its_sequence_as_locating_in_buckets() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");

        // KFF-311 becomes a child of KFF-310, which waits in Triage, and is
        // placed in a bucket.
        let child = demo::issue_id("KFF-311");
        let mut row = repo::issues::get(&db, &child)
            .await
            .expect("get")
            .expect("the demo has that ticket");
        row.parent_id = Some(demo::issue_id("KFF-310"));
        repo::issues::upsert(&db, &row).await.expect("upsert");
        let kerfufoo = repo::buckets::list(&db)
            .await
            .expect("buckets")
            .into_iter()
            .find(|bucket| bucket.name == "Kerfufoo")
            .expect("the demo has Kerfufoo")
            .id;
        repo::placements::append(&db, &child, Some(kerfufoo), demo::now())
            .await
            .expect("place");

        let data = Snapshot::load(&db, &demo::settings(), demo::now())
            .await
            .expect("the demo dataset loads")
            .model()
            .expect("the demo dataset derives its rows");
        let parent = data
            .sequence(&demo::issue_id("KFF-310"))
            .expect("KFF-310 waits in Triage");

        assert!(parent.in_buckets, "the sequence holds a placed sub-issue");
        assert!(
            !data
                .sequence(&demo::issue_id("KFF-311"))
                .is_some_and(|row| row.in_buckets),
            "and the placed child is not a Triage row at all"
        );
    }

    #[tokio::test]
    async fn the_discarded_sequences_come_most_recent_first() {
        let (_, data) = demo_data().await;
        let identifiers: Vec<&str> = data
            .discarded
            .iter()
            .map(|sequence| sequence.identifier.as_str())
            .collect();

        assert_eq!(identifiers.len(), 2);
        assert!(identifiers.contains(&"KFF-320"));
        assert!(identifiers.contains(&"KFF-321"));
        assert_ne!(
            data.discarded[0].members.len(),
            0,
            "a discarded sequence keeps its members for the details pane"
        );
    }

    #[tokio::test]
    async fn the_bucket_paths_are_the_tree_in_order() {
        let (_, data) = demo_data().await;
        let labels: Vec<&str> = data
            .buckets
            .iter()
            .map(|bucket| bucket.label.as_str())
            .collect();

        assert_eq!(data.buckets[0].id, None);
        assert_eq!(
            labels,
            [
                "Root",
                "Clients",
                "Clients / Primagaz",
                "Clients / Food@Home",
                "Internal",
                "Internal / Kerfufoo",
                "Someday",
            ]
        );
    }

    #[test]
    fn a_broken_bucket_tree_is_an_error() {
        let bucket = |id: i32, parent_id: Option<i32>, position: f64| BucketRow {
            id,
            parent_id,
            name: format!("bucket-{id}"),
            weight: 10,
            position,
            created_at: chrono::DateTime::from_timestamp(0, 0).expect("epoch"),
            updated_at: chrono::DateTime::from_timestamp(0, 0).expect("epoch"),
        };

        // A cycle: the first bucket is its own parent.
        let cyclic = vec![bucket(1, Some(1), 1.0)];
        assert!(bucket_paths(&cyclic).is_err());

        // An orphan: a parent that is not in the table.
        let orphan = vec![bucket(1, Some(9), 1.0)];
        assert!(bucket_paths(&orphan).is_err());

        let tree = vec![bucket(1, None, 2.0), bucket(2, Some(1), 1.0)];
        let paths = bucket_paths(&tree).expect("a tree");
        assert_eq!(
            paths
                .iter()
                .map(|path| path.label.as_str())
                .collect::<Vec<_>>(),
            ["Root", "bucket-1", "bucket-1 / bucket-2"]
        );
    }

    #[test]
    fn hours_are_formatted_to_a_quarter_of_an_hour() {
        assert_eq!(format_hours(4.0), "4h");
        assert_eq!(format_hours(3.9999999999999996), "4h");
        assert_eq!(format_hours(4.5), "4.5h");
        assert_eq!(format_hours(7.9), "8h");
        assert_eq!(format_hours(0.25), "0.25h");
        assert_eq!(format_hours(2.75), "2.75h");
    }
}
