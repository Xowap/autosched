//! The Work buckets tab's model (`docs/spec/08-ui.md` §Work buckets).
//!
//! The model *derives* everything the tree and the inspector show from the
//! loaded rows ([`BucketData`]) and the pure algorithms of `autosched-core`:
//! which rows exist, in which order, with which head, deadline, estimate and
//! worked hours. Only the two row tables are mutable, so an optimistic change
//! (a weight, a name, a move) is one write to them followed by [`BucketModel::rebuild`],
//! and nothing downstream can drift.

use std::collections::{HashMap, HashSet};

use autosched_core::issue::{IssueGraph, StateType};
use autosched_core::schedule::{
    FocusHours as _, HeadInfo, ScheduleFocusHours, StrategyParams, sequence_urgency,
};
use autosched_core::sequence::{self, Deadline, WorkSequence};
use autosched_core::snooze::Snoozes;
use autosched_core::workhours::WorkSchedule;
use autosched_core::worklog::ManualWork;
use autosched_db::position;
use autosched_db::row::{BucketRow, PlacementRow};
use chrono::{DateTime, NaiveDate, Utc};

use crate::data::{self, Accounts, BucketChild, BucketData, Placement, RowId, TicketFacts};
use crate::issue_state::{CloseCommands, StateCatalog};
use crate::quick_actions::QuickIssue;

/// The aggregates of a bucket's subtree (spec 08 §Work buckets inspector).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BucketStats {
    /// Placed sequences anywhere below the bucket.
    pub sequences: usize,
    /// Sequences below the bucket with an actionable head (spec 03) that no
    /// killed bucket on the way down swallows.
    pub schedulable_heads: usize,
    /// Remaining work of those sequences, in hours (spec 03).
    pub remaining_hours: f64,
    /// Worked hours of the last [`crate::data::WORKED_WINDOW_DAYS`] days.
    pub worked_hours: f64,
}

/// A placed work sequence, as the tree and the sequence inspector render it.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedSequence {
    /// Root issue id of the sequence — the key a placement uses (spec 03).
    pub root_id: String,
    /// Identifier of the root, e.g. `GAZ-100`.
    pub identifier: String,
    /// Title of the root.
    pub title: String,
    /// Name of the Linear account the sequence comes from, shown as a row tag
    /// when several accounts are configured (spec 13); `None` otherwise.
    pub account: Option<String>,
    /// The Linear project the root belongs to, when it has one (spec 08).
    pub project_name: Option<String>,
    /// Linear URL of the root, for the link back to the issue.
    pub url: String,
    /// State of the root as configured in Linear, e.g. `In Progress`.
    pub state_name: String,
    /// State kind of the root.
    pub state_type: StateType,
    /// Labels of the root.
    pub labels: Vec<String>,
    /// The actionable head, or `None` when the sequence is idle (spec 03).
    pub head: Option<HeadInfo>,
    /// Deadlines of the sequence (spec 03), earliest first.
    pub deadlines: Vec<Deadline>,
    /// Linear priority of the sequence (`0` = none, `1` = urgent).
    pub priority: u8,
    /// Remaining work of the sequence, in hours (spec 03).
    pub remaining_hours: f64,
    /// The same remaining work at the `p90` of the estimates (spec 03): what a
    /// hard deadline is weighed against (spec 04 §Hard deadlines are
    /// guarantees).
    pub remaining_hours_p90: f64,
    /// Worked hours of the whole sequence, all time (spec 05).
    pub worked_hours: f64,
    /// Every member, depth first from the root (spec 03).
    pub members: Vec<SequenceMember>,
    /// When the root's snooze ends, while it is snoozed (spec 03 §Snoozed
    /// tickets): the tree row's tag.
    pub snoozed_until: Option<DateTime<Utc>>,
}

impl PlacedSequence {
    /// A sequence without an actionable head is idle: greyed in the tree and
    /// excluded from scheduling (spec 03).
    pub fn is_idle(&self) -> bool {
        self.head.is_none()
    }

    /// The earliest deadline (spec 03), if the sequence has one.
    pub fn deadline(&self) -> Option<Deadline> {
        self.deadlines.first().copied()
    }

    /// The earliest *hard* deadline (spec 03), if any member carries one.
    pub fn hard_deadline(&self) -> Option<Deadline> {
        self.deadlines
            .iter()
            .copied()
            .find(|deadline| deadline.hard)
    }
}

/// One member of a placed sequence (spec 03).
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceMember {
    /// Linear UUID.
    pub issue_id: String,
    /// e.g. `GAZ-103`.
    pub identifier: String,
    /// Title.
    pub title: String,
    /// Name of the Linear account the member comes from, shown as a row tag
    /// when several accounts are configured (spec 13); `None` otherwise.
    pub account: Option<String>,
    /// The Linear project the member belongs to, when it has one (spec 08).
    pub project_name: Option<String>,
    /// State kind (`Started`, `In Review`, …).
    pub state_type: StateType,
    /// State name as configured in Linear.
    pub state_name: String,
    /// Depth below the sequence root (the root is `0`).
    pub depth: usize,
    /// Estimated hours (spec 06), if the issue has an estimate.
    pub estimate_hours: Option<f64>,
    /// Worked hours of the member, all time (spec 05).
    pub worked_hours: f64,
    /// Remaining work of the member, in hours (spec 03).
    pub remaining_hours: f64,
    /// `true` for the current head.
    pub is_head: bool,
    /// Done-ish: closed or in review (spec 03).
    pub is_done_ish: bool,
    /// When the member's snooze ends, while it is snoozed (spec 03 §Snoozed
    /// tickets).
    pub snoozed_until: Option<DateTime<Utc>>,
}

/// One row of the tree, flattened for rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    /// The row itself.
    pub id: RowId,
    /// Depth below the implicit root (the root row is `0`).
    pub depth: usize,
    /// `true` for a bucket with children: it renders a disclosure control.
    pub expandable: bool,
    /// `true` when the row's children are shown.
    pub expanded: bool,
}

/// A snapshot of the mutable rows, taken before an optimistic change so the
/// failure path can put them back (spec 08 §Async & state rules).
#[derive(Clone, Debug)]
pub struct RowsSnapshot {
    buckets: Vec<BucketRow>,
    placements: Vec<PlacementRow>,
}

/// Where a drag would land (spec 08 §Work buckets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// Inside a bucket (`None` = the implicit root): appended last.
    Into(Option<i32>),
    /// Among the siblings of a row, directly before or after it.
    Order {
        /// The row whose upper or lower quarter was hit.
        row: RowId,
        /// `true` for the lower quarter: insert after `row`.
        after: bool,
    },
}

/// The Work buckets tab's view model.
pub struct BucketModel {
    graph: IssueGraph,
    estimates: HashMap<String, f64>,
    estimates_p90: HashMap<String, f64>,
    worked: HashMap<String, f64>,
    worked_recent: HashMap<String, f64>,
    schedule: WorkSchedule,
    /// The connected Linear accounts, for the rows' account tag (spec 13).
    accounts: Accounts,
    /// The Linear project of every ticket that has one, by issue id (spec 08).
    projects: HashMap<String, String>,
    /// The Linear account, team and state of every cached ticket
    /// (spec 02 §Mutations).
    facts: HashMap<String, TicketFacts>,
    /// The workflow states the commands offer (spec 02 §Mutations).
    states: StateCatalog,
    /// What this machine declared it is working on now, for the row tags and
    /// the quick actions (spec 08 §Quick actions).
    working: Option<ManualWork>,
    /// The tickets deferred to the next working morning (spec 03 §Snoozed
    /// tickets).
    snoozes: Snoozes,
    now: DateTime<Utc>,
    buckets: Vec<BucketRow>,
    placements: Vec<PlacementRow>,
    sequences: HashMap<String, PlacedSequence>,
    children: HashMap<Option<i32>, Vec<BucketChild>>,
}

impl BucketModel {
    /// Derive the model from loaded data.
    pub fn new(data: BucketData) -> Self {
        let mut model = Self {
            graph: data.graph,
            estimates: data.estimates,
            estimates_p90: data.estimates_p90,
            worked: data.worked,
            worked_recent: data.worked_recent,
            schedule: data.schedule,
            accounts: data.accounts,
            projects: data.projects,
            facts: data.facts,
            states: data.states,
            working: data.working,
            snoozes: data.snoozes,
            now: data.now,
            buckets: data.buckets,
            placements: data.placements,
            sequences: HashMap::new(),
            children: HashMap::new(),
        };
        model.rebuild();
        model
    }

    /// Recompute everything derived from the rows. Called after every change
    /// to them.
    fn rebuild(&mut self) {
        self.sequences = self.placed_sequences();
        self.children = data::children_by_parent(&self.buckets, &self.placements);
    }

    /// Snapshot the rows, to revert an optimistic change when its write fails.
    pub fn snapshot(&self) -> RowsSnapshot {
        RowsSnapshot {
            buckets: self.buckets.clone(),
            placements: self.placements.clone(),
        }
    }

    /// Put the rows back as `snapshot` recorded them.
    pub fn restore(&mut self, snapshot: &RowsSnapshot) {
        self.buckets.clone_from(&snapshot.buckets);
        self.placements.clone_from(&snapshot.placements);
        self.rebuild();
    }

    /// Every bucket, ordered by position then id.
    pub fn buckets(&self) -> &[BucketRow] {
        &self.buckets
    }

    /// The bucket with this id, if it exists.
    pub fn bucket(&self, id: i32) -> Option<&BucketRow> {
        self.buckets.iter().find(|bucket| bucket.id == id)
    }

    /// The placed sequence rooted at `root_id`, if it is placed.
    pub fn sequence(&self, root_id: &str) -> Option<&PlacedSequence> {
        self.sequences.get(root_id)
    }

    /// The row of the ticket `identifier`, when the tree holds it: the
    /// placement of the ticket, of the sequence root it was placed as, or of a
    /// placed sub-issue below it (spec 08: "Locate in buckets").
    ///
    /// A placement names the issue that was placed, and the tree renders a row
    /// for exactly that issue (`BucketModel::placed`). Spec 03 §Triage set is
    /// why this is not one lookup: a placement survives a re-parenting in
    /// Linear, so the ticket may be the new root of a placed sequence, or a
    /// sub-issue of a root that came back to Triage.
    pub fn row_of(&self, identifier: &str) -> Option<RowId> {
        let issue_id = &self
            .graph
            .nodes()
            .find(|node| node.identifier == identifier)?
            .id;

        // The ticket itself, then the root it was placed as, then any older
        // root the placement is still names.
        for id in self.lineage(issue_id) {
            if let Some(row) = self.placed_row(&id) {
                return Some(row);
            }
        }

        // Or a placement below it: a placed sub-sequence whose root waits in
        // Triage is shown by the row of the issue that was placed.
        self.placements.iter().find_map(|placement| {
            let row = self.placed_row(&placement.issue_id)?;
            self.lineage(&placement.issue_id)
                .iter()
                .any(|id| id == issue_id)
                .then_some(row)
        })
    }

    /// The ticket and its ancestors inside its own work sequence, the ticket
    /// first (spec 03 §Root of an issue: the walk stops at a parent that is not
    /// mine).
    fn lineage(&self, issue_id: &str) -> Vec<String> {
        let mut chain = Vec::new();
        let mut current = Some(issue_id.to_owned());
        while let Some(id) = current {
            let Some(node) = self.graph.node(&id) else {
                break;
            };
            let parent = node
                .parent_id
                .as_deref()
                .filter(|parent_id| {
                    self.graph
                        .node(parent_id)
                        .is_some_and(|parent| parent.is_mine)
                })
                .map(str::to_owned);
            chain.push(id);
            current = parent;
        }
        chain
    }

    /// The row of the placement that names `issue_id`, when the tree renders
    /// one: a placement whose sequence is not cached anymore has no row.
    fn placed_row(&self, issue_id: &str) -> Option<RowId> {
        self.sequences
            .contains_key(issue_id)
            .then(|| RowId::Sequence(issue_id.to_owned()))
    }

    /// Every placed sequence, in no particular order.
    pub fn sequences(&self) -> impl Iterator<Item = &PlacedSequence> {
        self.sequences.values()
    }

    /// The children of a bucket (`None` = implicit root), in tree order.
    pub fn children_of(&self, parent: Option<i32>) -> &[BucketChild] {
        self.children.get(&parent).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether the tab has nothing to show: no bucket and no placement.
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty() && self.placements.is_empty()
    }

    /// Remove a placement row: the sequence it held goes back to triage
    /// (spec 08 §Work buckets context menu).
    pub fn remove_sequence(&mut self, root_id: &str) -> bool {
        let before = self.placements.len();
        self.placements
            .retain(|placement| placement.issue_id != root_id);
        let removed = self.placements.len() != before;
        if removed {
            self.rebuild();
        }
        removed
    }

    /// Where a row sits: `Some(parent)` inside the tree (`None` = implicit
    /// root), or `None` when the tree does not hold the row at all.
    pub fn parent_of(&self, row: &RowId) -> Option<Option<i32>> {
        self.children
            .iter()
            .find(|(_, children)| children.iter().any(|child| &child.row == row))
            .map(|(parent, _)| *parent)
    }

    /// The rows to render, depth first, honouring `expanded` (spec 08: the tree
    /// expands and collapses buckets).
    ///
    /// A placement whose root has no sequence — not cached, or canceled in
    /// Linear (spec 03) — has no row: there is nothing truthful to draw for it.
    pub fn rows(&self, expanded: &HashSet<i32>) -> Vec<TreeRow> {
        let mut rows = Vec::with_capacity(self.buckets.len() + self.placements.len() + 1);
        rows.push(TreeRow {
            id: RowId::Root,
            depth: 0,
            expandable: !self.children_of(None).is_empty(),
            expanded: true,
        });
        self.push_children(None, 1, expanded, &mut rows);
        rows
    }

    fn push_children(
        &self,
        parent: Option<i32>,
        depth: usize,
        expanded: &HashSet<i32>,
        rows: &mut Vec<TreeRow>,
    ) {
        for child in self.children_of(parent) {
            let (expandable, is_expanded) = match &child.row {
                RowId::Bucket(id) => (
                    !self.children_of(Some(*id)).is_empty(),
                    expanded.contains(id),
                ),
                _ => (false, false),
            };
            if let RowId::Sequence(root_id) = &child.row
                && self.sequence(root_id).is_none()
            {
                continue;
            }
            rows.push(TreeRow {
                id: child.row.clone(),
                depth,
                expandable,
                expanded: is_expanded,
            });
            if is_expanded && let RowId::Bucket(id) = &child.row {
                self.push_children(Some(*id), depth + 1, expanded, rows);
            }
        }
    }

    /// The aggregates of a bucket's subtree (`None` = the whole tree).
    ///
    /// A killed bucket (weight `0`, spec 04) swallows its descendants: they
    /// stay visible but count as unschedulable.
    pub fn stats(&self, id: Option<i32>) -> BucketStats {
        let mut stats = BucketStats::default();
        let killed = id.is_some_and(|id| self.bucket(id).is_some_and(|bucket| bucket.weight == 0));
        self.collect_stats(id, killed, &mut stats);
        stats
    }

    fn collect_stats(&self, parent: Option<i32>, killed: bool, stats: &mut BucketStats) {
        for child in self.children_of(parent) {
            match &child.row {
                RowId::Bucket(id) => {
                    let killed =
                        killed || self.bucket(*id).is_some_and(|bucket| bucket.weight == 0);
                    self.collect_stats(Some(*id), killed, stats);
                }
                RowId::Sequence(root_id) => {
                    let Some(sequence) = self.sequence(root_id) else {
                        continue;
                    };
                    stats.sequences += 1;
                    if !sequence.is_idle() && !killed {
                        stats.schedulable_heads += 1;
                    }
                    stats.remaining_hours += sequence.remaining_hours;
                    stats.worked_hours += sequence
                        .members
                        .iter()
                        .map(|member| self.recent_worked(&member.identifier))
                        .sum::<f64>();
                }
                RowId::Root => {}
            }
        }
    }

    /// Urgency `U` of a sequence under the default strategy parameters
    /// (spec 04 §Node weights).
    ///
    /// The tab shows *why* a sequence matters, not how the current scheduling
    /// strategy happens to weigh it: the parameters are the Balanced preset,
    /// and the focus hours come from the configured working week.
    pub fn urgency_of(&self, sequence: &PlacedSequence) -> f64 {
        sequence_urgency(
            &sequence.deadlines,
            sequence.remaining_hours,
            sequence.remaining_hours_p90,
            &ScheduleFocusHours::new(self.now, &self.schedule),
            &StrategyParams::default(),
        )
    }

    /// Focus hours available between now and `date` (spec 04 §Work hours).
    pub fn focus_hours(&self, date: NaiveDate) -> f64 {
        ScheduleFocusHours::new(self.now, &self.schedule).available_focus_hours(date)
    }

    /// How many days `date` is away in the configured time zone (negative when
    /// it is past).
    pub fn days_until(&self, date: NaiveDate) -> i64 {
        (date - self.now.with_timezone(&self.schedule.tz).date_naive()).num_days()
    }

    /// Worked hours of a ticket, all time (spec 05).
    pub fn worked(&self, identifier: &str) -> f64 {
        self.worked.get(identifier).copied().unwrap_or(0.0)
    }

    /// Worked hours of a ticket inside the inspector's window (spec 08).
    fn recent_worked(&self, identifier: &str) -> f64 {
        self.worked_recent.get(identifier).copied().unwrap_or(0.0)
    }

    /// Set a bucket's weight. The caller clamps it to the `0..=1000` of
    /// spec 01; unknown ids are ignored.
    pub fn set_weight(&mut self, id: i32, weight: i32) {
        if let Some(bucket) = self.buckets.iter_mut().find(|bucket| bucket.id == id) {
            bucket.weight = weight;
        }
    }

    /// Rename a bucket. Unknown ids are ignored.
    pub fn set_name(&mut self, id: i32, name: String) {
        if let Some(bucket) = self.buckets.iter_mut().find(|bucket| bucket.id == id) {
            bucket.name = name;
        }
    }

    /// Add a bucket the database just created, so its row is on screen without
    /// reading the whole tree again (spec 08 §Work buckets: `New bucket`).
    ///
    /// The row arrives exactly as the write returned it — id, parent and
    /// position included — so the tree the user sees is the tree the next load
    /// would read.
    pub fn insert_bucket(&mut self, bucket: BucketRow) {
        self.buckets.push(bucket);
        self.rebuild();
    }

    /// Move a row inside `parent` (`None` = the implicit root) at `position`:
    /// what a drop of `docs/spec/08-ui.md` does, applied optimistically.
    pub fn move_row(&mut self, row: &RowId, parent: Option<i32>, position: f64) {
        self.set_position(row, parent, position);
        self.rebuild();
    }

    /// Whether a drag of `row` may land inside `parent` (`None` = the implicit
    /// root). A bucket cannot go into itself or into one of its descendants
    /// (spec 08 §Work buckets).
    pub fn can_hold(&self, row: &RowId, parent: Option<i32>) -> bool {
        match (row, parent) {
            // Only a bucket can be dropped into something it contains; the
            // implicit root is never dragged anywhere.
            (RowId::Bucket(id), Some(parent)) => !self.descendants(*id).contains(&parent),
            _ => true,
        }
    }

    /// Every bucket below `id`, `id` included.
    fn descendants(&self, id: i32) -> Vec<i32> {
        let mut ids = vec![id];
        let mut queue = vec![id];
        while let Some(bucket) = queue.pop() {
            for child in self.children_of(Some(bucket)) {
                if let RowId::Bucket(child) = &child.row
                    && !ids.contains(child)
                {
                    ids.push(*child);
                    queue.push(*child);
                }
            }
        }
        ids
    }

    /// Where dropping `source` on `target` lands, or `None` when the drop
    /// changes nothing — dropped on its own edge, on a row that is no longer
    /// there, or into a bucket [`BucketModel::can_hold`] refuses.
    ///
    /// A sequence dropped *on* a bucket row is inserted by priority in that
    /// bucket's queue (spec 04 §Placement order); a bucket is appended last
    /// (spec 08). An `Order` drop aims between the two rows it landed between:
    /// one position, or — when they leave no room for one ([`Placement`]) — a
    /// renumbering of the siblings.
    pub fn drop_placement(&self, source: &RowId, target: &DropTarget) -> Option<Placement> {
        // A sequence dropped on a bucket row does not land last like a bucket:
        // it takes its priority slot in that bucket's queue, the position the
        // Triage tab writes when it assigns the same sequence there (spec 04
        // §Placement order).
        if let (DropTarget::Into(bucket), RowId::Sequence(root_id)) = (target, source) {
            return data::priority_placement(
                &self.graph,
                &self.buckets,
                &self.placements,
                *bucket,
                Some(source),
                root_id,
            )
            .inspect_err(|error| tracing::error!(?error, "cannot tell where the row goes"))
            .ok();
        }

        let parent = match target {
            DropTarget::Into(bucket) => *bucket,
            DropTarget::Order { row, .. } if row == source => return None,
            DropTarget::Order { row, .. } => self.parent_of(row)?,
        };
        if !self.can_hold(source, parent) {
            return None;
        }

        // The siblings without the dragged row: a move inside its own bucket
        // must not count itself as a neighbour.
        let siblings: Vec<&BucketChild> = self
            .children_of(parent)
            .iter()
            .filter(|child| &child.row != source)
            .collect();
        let index = match target {
            DropTarget::Into(_) => siblings.len(),
            DropTarget::Order { row, after } => {
                let index = siblings.iter().position(|child| &child.row == row)?;
                if *after { index + 1 } else { index }
            }
        };

        Some(Placement::at(parent, &siblings, index, source))
    }

    /// The drop that moves `row` one place up (`delta < 0`) or down
    /// (`delta > 0`) among its siblings (spec 08 §Work buckets: `Alt+↑` /
    /// `Alt+↓`), or `None` at the ends of the queue.
    ///
    /// The move is the same drop as a drag between two rows, so the position
    /// it writes and the renumbering it may need are the tree's.
    pub fn move_target(&self, row: &RowId, delta: isize) -> Option<DropTarget> {
        let parent = self.parent_of(row)?;
        let siblings = self.children_of(parent);
        let index = siblings.iter().position(|child| &child.row == row)?;
        let to = usize::try_from(index as isize + delta).ok()?;
        let neighbour = siblings.get(to)?;
        Some(DropTarget::Order {
            row: neighbour.row.clone(),
            after: delta > 0,
        })
    }

    /// Number the children of `parent` as `order`, a position per slot
    /// (spec 01 §positions). The same `position::spaced` the database uses, so
    /// the optimistic tree shows exactly what the next load will read.
    pub fn set_positions(&mut self, parent: Option<i32>, order: &[RowId]) {
        for (row, position) in order.iter().zip(position::spaced(order.len())) {
            self.set_position(row, parent, position);
        }
        self.rebuild();
    }

    /// Write the `parent` and `position` of one row without rebuilding.
    fn set_position(&mut self, row: &RowId, parent: Option<i32>, position: f64) {
        match row {
            RowId::Root => {}
            RowId::Bucket(id) => {
                if let Some(bucket) = self.buckets.iter_mut().find(|bucket| bucket.id == *id) {
                    bucket.parent_id = parent;
                    bucket.position = position;
                }
            }
            RowId::Sequence(root_id) => {
                if let Some(placement) = self
                    .placements
                    .iter_mut()
                    .find(|placement| &placement.issue_id == root_id)
                {
                    placement.bucket_id = parent;
                    placement.position = position;
                }
            }
        }
    }

    /// Every bucket id, for the "everything expanded" default of a database
    /// that has no `ui.expanded_buckets` setting yet (spec 08 §Work buckets).
    pub fn bucket_ids(&self) -> Vec<i32> {
        self.buckets.iter().map(|bucket| bucket.id).collect()
    }

    /// Every placed sequence, by root issue id.
    fn placed_sequences(&self) -> HashMap<String, PlacedSequence> {
        self.placements
            .iter()
            .filter_map(|placement| self.placed(&placement.issue_id))
            .collect()
    }

    /// One placement as the tab renders it, or `None` when its root has no
    /// sequence (spec 03: the root is not cached, or was canceled in Linear).
    fn placed(&self, root_id: &str) -> Option<(String, PlacedSequence)> {
        let Some(sequence) = sequence::sequence_for_root(&self.graph, root_id) else {
            tracing::warn!(
                issue = root_id,
                "placement of an unknown or canceled sequence is not shown"
            );
            return None;
        };
        // `sequence_for_root` only builds a sequence whose root is cached, so
        // the node below is the one it started from.
        let root = self.graph.node(&sequence.root_id)?;
        // A sequence closed for more than a week leaves the tree (spec 08
        // §Work buckets); its placement row stays in the database, so it never
        // comes back to Triage.
        if root.hidden_from_buckets(self.now) {
            return None;
        }
        let head = sequence::head(&self.graph, &sequence, &self.snoozes);
        let head = head
            .and_then(|issue_id| self.graph.node(&issue_id))
            .map(|node| HeadInfo {
                issue_id: node.id.clone(),
                identifier: node.identifier.clone(),
                title: node.title.clone(),
                remaining_hours: sequence::leaf_remaining_hours(
                    node,
                    &self.estimates,
                    &self.worked,
                ),
            });

        let members = self.visible_members(&sequence, head.as_ref());

        Some((
            root_id.to_owned(),
            PlacedSequence {
                root_id: sequence.root_id.clone(),
                identifier: root.identifier.clone(),
                title: root.title.clone(),
                account: self.accounts.tag(root_id).map(str::to_owned),
                project_name: self.project(&root.id),
                url: root.url.clone(),
                state_name: root.state_name.clone(),
                state_type: root.state_type,
                labels: root.labels.clone(),
                head,
                deadlines: sequence::sequence_deadlines(&self.graph, &sequence),
                priority: sequence::sequence_priority(&self.graph, &sequence),
                remaining_hours: sequence::remaining_hours(
                    &self.graph,
                    &sequence,
                    &self.estimates,
                    &self.worked,
                    &self.snoozes,
                ),
                remaining_hours_p90: sequence::remaining_hours(
                    &self.graph,
                    &sequence,
                    &self.estimates_p90,
                    &self.worked,
                    &self.snoozes,
                ),
                worked_hours: sequence
                    .members
                    .iter()
                    .filter_map(|issue_id| self.graph.node(issue_id))
                    .map(|node| self.worked(&node.identifier))
                    .sum(),
                members,
                snoozed_until: self.snoozes.until(&root.id),
            },
        ))
    }

    /// The members an inspector shows: a member closed for more than a week
    /// leaves the list with its subtree (spec 08 §Work buckets), the sequence
    /// itself staying (its root is not hidden, or there would be no row).
    fn visible_members(
        &self,
        sequence: &WorkSequence,
        head: Option<&HeadInfo>,
    ) -> Vec<SequenceMember> {
        let mut members = Vec::with_capacity(sequence.members.len());
        // Depth of the hidden member whose subtree is being skipped; members
        // come depth first, so the next one at that depth or above is a
        // different subtree.
        let mut hidden_below: Option<usize> = None;
        for issue_id in &sequence.members {
            let Some(member) = self.member(sequence, issue_id, head) else {
                continue;
            };
            if let Some(depth) = hidden_below {
                if member.depth > depth {
                    continue;
                }
                hidden_below = None;
            }
            if self
                .graph
                .node(issue_id)
                .is_some_and(|node| node.hidden_from_buckets(self.now))
            {
                hidden_below = Some(member.depth);
                continue;
            }
            members.push(member);
        }
        members
    }

    /// One member of `sequence`, or `None` when it is not cached.
    fn member(
        &self,
        sequence: &WorkSequence,
        issue_id: &str,
        head: Option<&HeadInfo>,
    ) -> Option<SequenceMember> {
        let node = self.graph.node(issue_id)?;
        Some(SequenceMember {
            issue_id: node.id.clone(),
            identifier: node.identifier.clone(),
            title: node.title.clone(),
            account: self.accounts.tag(&node.id).map(str::to_owned),
            project_name: self.project(&node.id),
            state_type: node.state_type,
            state_name: node.state_name.clone(),
            depth: self.depth(sequence, issue_id),
            estimate_hours: self.estimates.get(&node.id).copied(),
            worked_hours: self.worked(&node.identifier),
            remaining_hours: sequence::leaf_remaining_hours(node, &self.estimates, &self.worked),
            is_head: head.is_some_and(|head| head.issue_id == node.id),
            is_done_ish: self.graph.is_done_ish(&node.id),
            snoozed_until: self.snoozes.until(&node.id),
        })
    }

    /// The Linear project of a ticket, when it has one (spec 08).
    pub fn project(&self, issue_id: &str) -> Option<String> {
        self.projects.get(issue_id).cloned()
    }

    /// The **Mark done** / **Mark canceled** commands of the ticket a sequence
    /// row names (spec 02 §Mutations).
    ///
    /// The row is keyed by the issue the placement names, which is not always
    /// the root of the sequence it shows: the commands belong to the ticket the
    /// user selected, so they are resolved from that issue's own facts.
    /// The quick actions of one cached ticket (spec 08 §Quick actions): the
    /// inspector acts on exactly what its own model holds.
    pub fn quick_issue(&self, issue_id: &str) -> Option<QuickIssue> {
        let node = self.graph.node(issue_id)?;
        let facts = self.facts.get(issue_id)?;
        Some(
            QuickIssue::new(node, facts, self.graph.config())
                .with_close(self.close_commands(issue_id))
                .with_working(self.working.as_ref())
                .with_snooze(&self.snoozes),
        )
    }

    /// What this machine is working on now, for the row tag.
    pub fn working(&self) -> Option<&ManualWork> {
        self.working.as_ref()
    }

    /// The instant this model was computed at (the clock the pages are given).
    pub fn now(&self) -> DateTime<Utc> {
        self.now
    }

    /// The time zone the working week is expressed in: the rows format a
    /// snooze's end with it (spec 03 §Snoozed tickets).
    pub fn tz(&self) -> chrono_tz::Tz {
        self.schedule.tz
    }

    pub fn close_commands(&self, issue_id: &str) -> Option<CloseCommands> {
        let facts = self.facts.get(issue_id)?;
        let identifier = &self.graph.node(issue_id)?.identifier;
        self.states.commands(
            issue_id,
            identifier,
            Some(facts.account_id),
            &facts.team_key,
            facts.state_id.as_deref(),
        )
    }

    /// Depth of a member below the sequence root (the root is `0`).
    fn depth(&self, sequence: &WorkSequence, issue_id: &str) -> usize {
        let mut depth = 0;
        let mut current = issue_id;
        while current != sequence.root_id {
            let Some(parent) = self
                .graph
                .node(current)
                .and_then(|node| node.parent_id.as_deref())
            else {
                break;
            };
            depth += 1;
            current = parent;
        }
        depth
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::demo;

    /// The model of the seeded demo dataset (spec 09 §Demo dataset).
    async fn demo_model() -> BucketModel {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        let data = crate::data::BucketData::load(&db, &demo::settings(), demo::now())
            .await
            .expect("bucket data");
        BucketModel::new(data)
    }

    /// The id of a demo bucket, by name.
    fn bucket_id(model: &BucketModel, name: &str) -> i32 {
        model
            .buckets()
            .iter()
            .find(|bucket| bucket.name == name)
            .unwrap_or_else(|| panic!("the demo has no bucket called {name}"))
            .id
    }

    fn everything(model: &BucketModel) -> HashSet<i32> {
        model.bucket_ids().into_iter().collect()
    }

    /// The rows as `Root`, `Clients`, `KFF-300`, … for readable assertions.
    fn row_names(model: &BucketModel, expanded: &HashSet<i32>) -> Vec<String> {
        model
            .rows(expanded)
            .iter()
            .map(|row| match &row.id {
                RowId::Root => "Root".to_owned(),
                RowId::Bucket(id) => model.bucket(*id).expect("a bucket").name.clone(),
                RowId::Sequence(root_id) => model
                    .sequence(root_id)
                    .expect("a sequence")
                    .identifier
                    .clone(),
            })
            .collect()
    }

    #[tokio::test]
    async fn rows_mirror_the_buckets_and_the_placements_in_tree_order() {
        let model = demo_model().await;
        let expanded = everything(&model);

        assert_eq!(
            row_names(&model, &expanded),
            [
                "Root",
                "Clients",
                "Primagaz",
                "GAZ-100",
                "Food@Home",
                "FAH-50",
                "Internal",
                "Kerfufoo",
                "KFF-300",
                "Someday",
                "FAH-61",
                "LOG-20",
                "LOG-32",
                "REMY-5",
                "REMY-20",
            ]
        );

        // Idle sequences are rows too (spec 08: "idle sequences dimmed with an
        // idle tag"), which is where the tab differs from the scheduling tree.
        let rows = model.rows(&expanded);
        let depths: Vec<usize> = rows.iter().map(|row| row.depth).collect();
        assert_eq!(
            depths,
            [0, 1, 2, 3, 2, 3, 1, 2, 3, 1, 2, 1, 1, 1, 1],
            "a child is one level below its bucket"
        );

        let primagaz_sequence = rows[3].clone();
        assert_eq!(
            primagaz_sequence.id,
            RowId::Sequence(demo::issue_id("GAZ-100"))
        );
        assert!(
            !primagaz_sequence.expandable,
            "a sequence has nothing to expand"
        );
    }

    #[tokio::test]
    async fn a_collapsed_bucket_hides_its_children() {
        let model = demo_model().await;
        let mut expanded = everything(&model);
        let clients = model
            .buckets()
            .iter()
            .find(|bucket| bucket.name == "Clients")
            .expect("the demo has Clients")
            .id;
        expanded.remove(&clients);

        assert_eq!(
            row_names(&model, &expanded),
            [
                "Root", "Clients", "Internal", "Kerfufoo", "KFF-300", "Someday", "FAH-61",
                "LOG-20", "LOG-32", "REMY-5", "REMY-20"
            ]
        );

        // A bucket with children is expandable; an empty one is not.
        let rows = model.rows(&expanded);
        assert!(rows[1].expandable, "Clients has children");
        assert!(!rows[1].expanded, "and the user collapsed it");
        let someday = rows
            .iter()
            .position(|row| row.id == RowId::Bucket(bucket_id(&model, "Someday")))
            .expect("Someday is there");
        assert!(rows[someday].expandable, "Someday holds a sequence");
        assert!(rows[someday].expanded);
    }

    #[tokio::test]
    async fn a_placement_without_a_sequence_has_no_row() {
        let db = autosched_db::testing::memory_db().await;
        demo::seed(&db, demo::DEFAULT_SEED).await.expect("seed");
        autosched_db::repo::placements::append(
            &db,
            "00000000-0000-4000-8000-000000000000",
            None,
            demo::now(),
        )
        .await
        .expect("place");
        let data = crate::data::BucketData::load(&db, &demo::settings(), demo::now())
            .await
            .expect("bucket data");
        let model = BucketModel::new(data);

        let rows = row_names(&model, &everything(&model));
        assert!(
            !rows.iter().any(|row| row.contains("0000")),
            "the stray placement adds no row: {rows:?}"
        );
        assert_eq!(rows.len(), 15, "the demo tree is unchanged");
    }

    #[tokio::test]
    async fn a_sequence_carries_its_head_members_and_deadlines() {
        let model = demo_model().await;
        let kerfufoo = model
            .sequence(&demo::issue_id("KFF-300"))
            .expect("Kerfufoo is placed");

        assert_eq!(kerfufoo.identifier, "KFF-300");
        assert!(!kerfufoo.is_idle());
        assert_eq!(
            kerfufoo.head.as_ref().expect("a head").identifier,
            "KFF-301"
        );
        assert_eq!(
            kerfufoo
                .members
                .iter()
                .map(|member| (member.identifier.as_str(), member.depth, member.is_head))
                .collect::<Vec<_>>(),
            [
                ("KFF-300", 0, false),
                ("KFF-301", 1, true),
                ("KFF-302", 1, false),
                ("KFF-303", 1, false),
            ],
            "members are depth first, and only the head is marked"
        );
        assert!(kerfufoo.members[1].estimate_hours.is_some());
        assert!(kerfufoo.remaining_hours > 0.0);
        assert!(kerfufoo.worked_hours > 0.0, "KFF-300 was worked on");

        // Logistics is a single-ticket sequence with an overdue soft deadline.
        let logistics = model
            .sequence(&demo::issue_id("LOG-20"))
            .expect("Logistics is placed");
        assert_eq!(logistics.members.len(), 5, "LOG-20 and its four sub-issues");
        assert_eq!(
            logistics.deadline().map(|deadline| deadline.date),
            Some(demo::date() - chrono::Duration::days(3))
        );
        assert!(logistics.hard_deadline().is_none());
    }

    #[tokio::test]
    async fn an_idle_sequence_has_no_head() {
        let model = demo_model().await;
        let idle = model
            .sequence(&demo::issue_id("REMY-20"))
            .expect("REMY-20 is placed");
        assert!(idle.is_idle());
        assert!(idle.head.is_none());
    }

    #[tokio::test]
    async fn a_hard_deadline_carries_the_highest_urgency() {
        let model = demo_model().await;
        let food = model
            .sequence(&demo::issue_id("FAH-50"))
            .expect("Food@Home is placed");
        assert_eq!(
            food.hard_deadline().map(|deadline| deadline.date),
            Some(demo::date() + chrono::Duration::days(3))
        );
        assert!(
            model.urgency_of(food) > 1.0,
            "a hard deadline in three days is urgent"
        );
        assert!(model.focus_hours(demo::date() + chrono::Duration::days(3)) > 0.0);
        assert_eq!(model.days_until(demo::date()), 0);
        assert_eq!(
            model.days_until(demo::date() - chrono::Duration::days(3)),
            -3
        );

        // A sequence without a deadline has the neutral urgency of 1.
        let paperwork = model
            .sequence(&demo::issue_id("REMY-5"))
            .expect("REMY-5 is placed");
        assert!(paperwork.deadlines.is_empty());
        assert_eq!(model.urgency_of(paperwork), 1.0);
    }

    #[tokio::test]
    async fn stats_count_a_subtree_and_stop_at_a_killed_bucket() {
        let model = demo_model().await;

        let whole = model.stats(None);
        assert_eq!(whole.sequences, 8, "every placement of the demo");
        assert_eq!(
            whole.schedulable_heads, 6,
            "REMY-20 is idle and FAH-61 sits in the killed Someday bucket"
        );
        assert!(whole.remaining_hours > 0.0);

        // Someday is killed (weight 0): its sequence stops counting as
        // schedulable, and so does anything below it.
        let someday = model.stats(Some(bucket_id(&model, "Someday")));
        assert_eq!(someday.sequences, 1);
        assert_eq!(someday.schedulable_heads, 0);

        let clients = bucket_id(&model, "Clients");
        let clients_stats = model.stats(Some(clients));
        assert_eq!(clients_stats.sequences, 2);
        assert_eq!(clients_stats.schedulable_heads, 2);
        assert!(
            clients_stats.remaining_hours > 0.0
                && clients_stats.remaining_hours < whole.remaining_hours,
            "Clients is a part of the whole tree"
        );
        assert!(
            clients_stats.remaining_hours > someday.remaining_hours,
            "and the biggest part of it"
        );

        // A bucket's worked hours are the last 14 days of its members'.
        assert!(clients_stats.worked_hours > 0.0);
        assert!(clients_stats.worked_hours <= clients_stats.remaining_hours + 100.0);
    }

    #[tokio::test]
    async fn parent_of_finds_the_bucket_a_row_lives_in() {
        let model = demo_model().await;
        let clients = bucket_id(&model, "Clients");
        let primagaz = bucket_id(&model, "Primagaz");

        assert_eq!(model.parent_of(&RowId::Bucket(clients)), Some(None));
        assert_eq!(
            model.parent_of(&RowId::Bucket(primagaz)),
            Some(Some(clients))
        );
        assert_eq!(
            model.parent_of(&RowId::Sequence(demo::issue_id("GAZ-100"))),
            Some(Some(primagaz))
        );
        assert_eq!(
            model.parent_of(&RowId::Sequence(demo::issue_id("REMY-5"))),
            Some(None)
        );
        assert_eq!(model.parent_of(&RowId::Root), None);
    }

    #[tokio::test]
    async fn a_bucket_holds_no_bucket_that_is_inside_it() {
        let model = demo_model().await;
        let clients = RowId::Bucket(bucket_id(&model, "Clients"));
        let primagaz = RowId::Bucket(bucket_id(&model, "Primagaz"));
        let food = RowId::Bucket(bucket_id(&model, "Food@Home"));

        // Itself and both of its descendants are refused, wherever they are
        // (spec 08: "no highlight, no-op").
        for target in [&clients, &primagaz, &food] {
            assert!(!model.can_hold(&clients, Some(id_of(target))), "{target:?}");
        }
        // A sibling bucket, a sequence and the root are fine.
        assert!(model.can_hold(&clients, Some(bucket_id(&model, "Internal"))));
        assert!(model.can_hold(&clients, None));

        // A leaf bucket only refuses itself.
        let someday = RowId::Bucket(bucket_id(&model, "Someday"));
        assert!(!model.can_hold(&someday, Some(bucket_id(&model, "Someday"))));
        assert!(model.can_hold(&someday, Some(bucket_id(&model, "Internal"))));

        // A sequence can go anywhere.
        let sequence = RowId::Sequence(demo::issue_id("REMY-5"));
        assert!(model.can_hold(&sequence, Some(bucket_id(&model, "Someday"))));
        assert!(model.can_hold(&sequence, None));
    }

    /// The bucket id a `RowId` names, for the cycle assertions.
    fn id_of(row: &RowId) -> i32 {
        match row {
            RowId::Bucket(id) => *id,
            other => panic!("{other:?} is not a bucket"),
        }
    }

    #[tokio::test]
    async fn a_drop_into_a_bucket_of_its_own_subtree_is_refused() {
        let model = demo_model().await;
        let clients = RowId::Bucket(bucket_id(&model, "Clients"));
        let primagaz = RowId::Bucket(bucket_id(&model, "Primagaz"));

        assert!(
            model
                .drop_placement(&clients, &DropTarget::Into(Some(id_of(&primagaz))))
                .is_none(),
            "Clients cannot become a child of its own child"
        );
        assert!(
            model
                .drop_placement(
                    &clients,
                    &DropTarget::Order {
                        row: primagaz.clone(),
                        after: true
                    }
                )
                .is_none(),
            "and not a sibling of it either: that is still inside Clients"
        );
    }

    #[tokio::test]
    async fn dropping_into_a_bucket_appends_last() {
        let model = demo_model().await;
        let internal = bucket_id(&model, "Internal");
        let sequence = RowId::Sequence(demo::issue_id("REMY-5"));

        // Internal holds the Kerfufoo bucket and no sequence: the placement goes
        // after every child (spec 04 §Placement order).
        let drop = model
            .drop_placement(&sequence, &DropTarget::Into(Some(internal)))
            .expect("a sequence can be dropped into a bucket");
        let highest = model
            .children_of(Some(internal))
            .iter()
            .map(|child| child.position)
            .reduce(f64::max)
            .expect("Internal has children");

        match drop {
            Placement::At { parent, position } => {
                assert_eq!(parent, Some(internal));
                assert!(position > highest, "{position} must be last");
            }
            Placement::Renumber { .. } => panic!("there is room after the last child"),
        }
    }

    /// A sequence dropped on a bucket row takes its priority slot in that
    /// bucket's queue, not the end of it (spec 04 §Placement order).
    #[tokio::test]
    async fn dropping_into_a_bucket_inserts_a_sequence_by_priority() {
        let model = demo_model().await;
        let someday = bucket_id(&model, "Someday");
        let food = RowId::Sequence(demo::issue_id("FAH-61"));
        // Kerfufoo is High (2), Someday's only sequence is Medium (3).
        let kerfufoo = RowId::Sequence(demo::issue_id("KFF-300"));
        assert_eq!(
            model
                .sequence(&demo::issue_id("FAH-61"))
                .expect("placed")
                .priority,
            3
        );

        let drop = model
            .drop_placement(&kerfufoo, &DropTarget::Into(Some(someday)))
            .expect("a sequence can be dropped into a bucket");
        match drop {
            Placement::At { parent, position } => {
                assert_eq!(parent, Some(someday));
                let food_position = model
                    .children_of(Some(someday))
                    .iter()
                    .find(|child| child.row == food)
                    .expect("Someday holds Food@Home")
                    .position;
                assert!(
                    position < food_position,
                    "High {position} must land above Medium {food_position}"
                );
            }
            Placement::Renumber { .. } => panic!("the demo positions leave room"),
        }
    }

    /// `Alt+↑`/`Alt+↓` move a row one place among its siblings, and stop at the
    /// ends of the queue (spec 08 §Work buckets).
    #[tokio::test]
    async fn the_keyboard_move_steps_to_the_neighbour() {
        let model = demo_model().await;
        let clients = bucket_id(&model, "Clients");
        // Clients holds Primagaz and Food@Home, in that order.
        let order: Vec<RowId> = model
            .children_of(Some(clients))
            .iter()
            .map(|child| child.row.clone())
            .collect();
        let primagaz = order[0].clone();
        let food = order[1].clone();

        assert_eq!(
            model.move_target(&primagaz, 1),
            Some(DropTarget::Order {
                row: food.clone(),
                after: true,
            }),
            "↓ moves past the next sibling"
        );
        assert_eq!(
            model.move_target(&food, -1),
            Some(DropTarget::Order {
                row: primagaz.clone(),
                after: false,
            }),
            "↑ moves before the previous one"
        );
        assert_eq!(
            model.move_target(&primagaz, -1),
            None,
            "the first row does not move up"
        );
        assert_eq!(
            model.move_target(&food, 1),
            None,
            "the last row does not move down"
        );
    }

    #[tokio::test]
    async fn dropping_on_a_quarter_inserts_between_the_neighbours() {
        let model = demo_model().await;
        let clients = bucket_id(&model, "Clients");
        let food = match model.children_of(Some(clients))[1].row.clone() {
            RowId::Bucket(id) => RowId::Bucket(id),
            _ => panic!("the second child of Clients is Food@Home"),
        };
        let sequence = RowId::Sequence(demo::issue_id("REMY-5"));

        // Drop between Primagaz and Food@Home.
        let drop = model
            .drop_placement(
                &sequence,
                &DropTarget::Order {
                    row: food.clone(),
                    after: false,
                },
            )
            .expect("a drop between two siblings");
        let primagaz_position = model.children_of(Some(clients))[0].position;
        let food_position = model.children_of(Some(clients))[1].position;
        match drop {
            Placement::At { parent, position } => {
                assert_eq!(parent, Some(clients));
                assert!(primagaz_position < position && position < food_position);
            }
            Placement::Renumber { .. } => panic!("the demo positions leave room"),
        }

        // Dropping after Food@Home lands past it.
        let drop = model
            .drop_placement(
                &sequence,
                &DropTarget::Order {
                    row: food.clone(),
                    after: true,
                },
            )
            .expect("a drop after a sibling");
        match drop {
            Placement::At { position, .. } => assert!(position > food_position),
            Placement::Renumber { .. } => panic!("the demo positions leave room"),
        }
    }

    #[tokio::test]
    async fn dropping_a_row_on_its_own_edge_changes_nothing() {
        let model = demo_model().await;
        let sequence = RowId::Sequence(demo::issue_id("REMY-5"));
        assert!(
            model
                .drop_placement(
                    &sequence,
                    &DropTarget::Order {
                        row: sequence.clone(),
                        after: false
                    }
                )
                .is_none()
        );
        assert!(
            model
                .drop_placement(&sequence, &DropTarget::Into(None))
                .is_some(),
            "a root sequence dropped on the root is already there, and stays"
        );
    }

    #[tokio::test]
    async fn a_move_and_a_renumbering_rebuild_the_tree() {
        let mut model = demo_model().await;
        let sequence = RowId::Sequence(demo::issue_id("REMY-5"));
        let internal = bucket_id(&model, "Internal");

        model.move_row(&sequence, Some(internal), 99.0);
        assert_eq!(model.parent_of(&sequence), Some(Some(internal)));
        assert_eq!(
            model
                .children_of(Some(internal))
                .last()
                .expect("a child")
                .row,
            sequence
        );

        // Renumbering orders both kinds of child by one index space.
        let order: Vec<RowId> = model
            .children_of(Some(internal))
            .iter()
            .rev()
            .map(|child| child.row.clone())
            .collect();
        model.set_positions(Some(internal), &order);
        let positions: Vec<f64> = model
            .children_of(Some(internal))
            .iter()
            .map(|child| child.position)
            .collect();
        assert_eq!(positions, vec![1.0, 2.0]);
        assert_eq!(
            model.children_of(Some(internal))[0].row,
            RowId::Sequence(demo::issue_id("REMY-5")),
            "the renumbered first child is the sequence that was moved"
        );
    }

    #[tokio::test]
    async fn moving_a_sequence_back_to_triage_removes_its_row() {
        let mut model = demo_model().await;
        let root_id = demo::issue_id("REMY-5");
        assert!(model.remove_sequence(&root_id));
        assert!(model.sequence(&root_id).is_none());
        assert_eq!(model.stats(None).sequences, 7);
        assert!(!model.remove_sequence(&root_id), "it is gone now");
    }

    #[tokio::test]
    async fn a_snapshot_puts_the_rows_back() {
        let mut model = demo_model().await;
        let before = model.snapshot();
        let internal = bucket_id(&model, "Internal");
        model.set_weight(internal, 0);
        assert_eq!(model.bucket(internal).expect("Internal").weight, 0);

        model.restore(&before);
        assert_eq!(
            model.bucket(internal).expect("Internal").weight,
            10,
            "the weight of the demo bucket is back"
        );
    }

    #[tokio::test]
    async fn an_empty_database_has_a_root_row_and_nothing_else() {
        let db = autosched_db::testing::memory_db().await;
        let data = crate::data::BucketData::load(&db, &demo::settings(), demo::now())
            .await
            .expect("bucket data");
        let model = BucketModel::new(data);

        assert!(model.is_empty());
        let rows = model.rows(&HashSet::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, RowId::Root);
        assert!(!rows[0].expandable, "there is nothing to expand");
        assert_eq!(model.stats(None).sequences, 0);
        assert_eq!(model.stats(None).remaining_hours, 0.0);
    }

    /// A sequence closed for more than a week leaves the tree, its placement
    /// row staying (spec 08 §Work buckets: it must never come back to Triage).
    #[tokio::test]
    async fn an_old_closed_sequence_has_no_row_but_keeps_its_placement() {
        let model = demo_model().await;
        let log40 = demo::issue_id("LOG-40");

        assert!(
            model.sequence(&log40).is_none(),
            "LOG-40 was closed 30 days ago"
        );
        assert!(
            !row_names(&model, &everything(&model))
                .iter()
                .any(|name| name == "LOG-40"),
            "and its row is not in the tree"
        );
        assert_eq!(
            model.parent_of(&RowId::Sequence(log40.clone())),
            Some(None),
            "the placement row stays in the database"
        );
        assert_eq!(
            model.row_of("LOG-40"),
            None,
            "nothing to locate for a ticket the tree does not show"
        );
        assert_eq!(
            model.stats(None).sequences,
            8,
            "the hidden sequence is not counted either"
        );
    }

    /// A member closed for more than a week leaves the inspector with its
    /// subtree, even when the member itself is recent; one closed inside the
    /// week stays (spec 08 §Work buckets).
    #[tokio::test]
    async fn an_old_closed_member_leaves_the_inspector_with_its_subtree() {
        let model = demo_model().await;
        let newsletter = model
            .sequence(&demo::issue_id("REMY-20"))
            .expect("REMY-20 is placed");

        assert!(
            !model
                .graph
                .node(&demo::issue_id("REMY-7"))
                .expect("REMY-7 is cached")
                .hidden_from_buckets(model.now()),
            "REMY-7 is recent: only its hidden parent takes it (and its subtree) out"
        );
        assert_eq!(
            newsletter
                .members
                .iter()
                .map(|member| member.identifier.as_str())
                .collect::<Vec<_>>(),
            ["REMY-20", "REMY-21"],
            "REMY-22 (60 days) is gone; its child REMY-7 (3 days) goes with it; REMY-21 (2 days) stays"
        );
    }
}
