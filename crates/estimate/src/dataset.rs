//! The two sides of the training data: the cached issues with their aspects
//! and embeddings, and the labels derived from the work intervals
//! (`docs/spec/06-estimation.md` §3).

use std::collections::HashMap;

use autosched_core::worklog::{Attribution, WorkInterval, worked_hours};
use autosched_db::repo;
use autosched_db::row::IssueRow;
use chrono::NaiveDate;
use sea_orm::DatabaseConnection;

use crate::aspects::{Aspects, IssueContent, TEXT_ASPECTS};
use crate::error::{Error, Result};
use crate::features::{AspectEmbeddings, NumericInput};

/// Fewest worked hours an issue needs to become a label (spec 06 §3).
pub const MIN_LABEL_HOURS: f64 = 0.25;

/// One cached issue, ready for the pipeline: the content the extraction is
/// built from, the fields the numeric features need, and its Linear state.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedIssue {
    /// Title, description, labels, parent and children titles.
    pub content: IssueContent,
    /// Linear priority (`0 none … 4 low`).
    pub priority: u8,
    /// Due date, when the issue has one.
    pub due_date: Option<NaiveDate>,
    /// `state_type == completed` (spec 06 §3).
    pub completed: bool,
    /// Not completed, canceled or duplicate: an issue to predict.
    pub open: bool,
}

impl CachedIssue {
    /// The numeric features of spec 06 §4 for this issue.
    pub fn numeric(&self, aspects: &Aspects) -> NumericInput {
        NumericInput {
            description_chars: self
                .content
                .description
                .as_deref()
                .map_or(0, |description| description.chars().count()),
            children: self.content.children_titles.len(),
            priority: self.priority,
            linear_estimate: self.content.linear_estimate,
            size_hint: aspects.size_hint,
            uncertainty: aspects.uncertainty,
            has_due_date: self.due_date.is_some(),
            label_count: self.content.labels.len(),
        }
    }
}

/// Every cached issue of the database, with parent and children titles
/// resolved, ordered by identifier.
///
/// Fails when a stored row cannot be read as an issue (an unknown state type,
/// a priority outside `0..=4`, a `labels_json` that is not a list of strings):
/// the sync validates those, so a bad row is a real inconsistency.
pub fn cached_issues(issues: &[IssueRow]) -> Result<Vec<CachedIssue>> {
    let mut titles: HashMap<&str, &str> = HashMap::with_capacity(issues.len());
    for issue in issues {
        titles.insert(issue.id.as_str(), issue.title.as_str());
    }
    let mut children: HashMap<&str, Vec<&IssueRow>> = HashMap::new();
    for issue in issues {
        if let Some(parent) = issue.parent_id.as_deref() {
            children.entry(parent).or_default().push(issue);
        }
    }

    let mut cached = Vec::with_capacity(issues.len());
    for issue in issues {
        let node = issue.to_issue_node()?;
        let mut child_titles: Vec<&IssueRow> =
            children.get(issue.id.as_str()).cloned().unwrap_or_default();
        child_titles.sort_by(|a, b| {
            a.sub_issue_sort_order
                .partial_cmp(&b.sub_issue_sort_order)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    a.sort_order
                        .partial_cmp(&b.sort_order)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(a.identifier.cmp(&b.identifier))
        });
        let children_titles: Vec<String> = child_titles
            .iter()
            .map(|child| child.title.clone())
            .collect();

        cached.push(CachedIssue {
            content: IssueContent {
                issue_id: issue.id.clone(),
                identifier: issue.identifier.clone(),
                title: issue.title.clone(),
                description: issue.description.clone(),
                labels: node.labels.clone(),
                team_key: issue.team_key.clone(),
                project_name: issue.project_name.clone(),
                parent_title: issue
                    .parent_id
                    .as_deref()
                    .and_then(|parent| titles.get(parent))
                    .map(|title| (*title).to_owned()),
                children_titles,
                linear_estimate: issue.linear_estimate,
            },
            priority: node.priority,
            due_date: node.due_date,
            completed: node.state_type == autosched_core::issue::StateType::Completed,
            open: !node.state_type.is_closed(),
        });
    }
    Ok(cached)
}

/// Every cached issue as [`CachedIssue`].
pub async fn all_cached_issues(db: &DatabaseConnection) -> Result<Vec<CachedIssue>> {
    cached_issues(&repo::issues::list(db).await?)
}

/// The cached issues worth paying for (spec 06 §0): the open ones, which get
/// predicted, and the completed ones that are labels (spec 06 §3). Closed
/// issues nobody reported work on would cost calls and teach nothing.
pub async fn pipeline_issues(db: &DatabaseConnection) -> Result<Vec<CachedIssue>> {
    let hours = worked_hours_split(db).await?;
    Ok(all_cached_issues(db)
        .await?
        .into_iter()
        .filter(|issue| issue.open || is_label(issue, &hours))
        .collect())
}

/// `true` when `issue` is a training label: completed with at least
/// [`MIN_LABEL_HOURS`] worked hours of its own (spec 06 §3).
fn is_label(issue: &CachedIssue, hours: &HashMap<String, f64>) -> bool {
    issue.completed
        && hours
            .get(&issue.content.identifier)
            .is_some_and(|worked| *worked >= MIN_LABEL_HOURS)
}

/// One issue that has everything the pipeline needs: current aspects and the
/// five aspect embeddings of one embedding model.
#[derive(Clone, Debug, PartialEq)]
pub struct IssueFeatures {
    /// The issue itself.
    pub issue: CachedIssue,
    /// Its seven aspects.
    pub aspects: Aspects,
    /// Its five aspect embeddings, in [`TEXT_ASPECTS`] order.
    pub embeddings: AspectEmbeddings,
}

impl IssueFeatures {
    /// Linear UUID.
    pub fn issue_id(&self) -> &str {
        &self.issue.content.issue_id
    }

    /// e.g. `KFF-129`.
    pub fn identifier(&self) -> &str {
        &self.issue.content.identifier
    }

    /// The numeric features of spec 06 §4.
    pub fn numeric(&self) -> NumericInput {
        self.issue.numeric(&self.aspects)
    }

    /// `sha256` of the five embedded aspect texts, in [`TEXT_ASPECTS`] order:
    /// what `model_version` hashes (spec 06 §0).
    pub fn aspect_text_hashes(&self) -> [String; TEXT_ASPECTS.len()] {
        self.aspects
            .texts()
            .map(|text| crate::embedder::text_hash(&text))
    }
}

/// The issues whose aspect texts and embeddings are complete, ready to be
/// turned into features.
///
/// An issue is skipped — never guessed at — when it has no aspects yet, when
/// its seven aspect rows are not one coherent set, or when one of the five
/// aspect embeddings of `embedding_model` is missing for the text it carries
/// (spec 06 §0: vectors are keyed by the text, not by the issue).
pub async fn complete_issues(
    db: &DatabaseConnection,
    embedding_model: &str,
) -> Result<Vec<IssueFeatures>> {
    let cached = all_cached_issues(db).await?;
    let (aspect_rows, embedding_rows) = grouped_rows(db).await?;

    let mut complete = Vec::new();
    for issue in cached {
        let Some(rows) = aspect_rows.get(&issue.content.issue_id) else {
            continue;
        };
        // The stored rows are what this crate wrote (seven rows in one
        // transaction), so an inconsistent set is a real corruption and is
        // reported rather than skipped. Whether the set is *current* is the
        // caller's question (`run` re-extracts by extraction key); here only
        // the texts matter, because that is what the vectors are keyed by.
        let aspects = Aspects::from_rows(&issue.content.identifier, rows)?;

        let Some(rows) = embedding_rows.get(&issue.content.issue_id) else {
            continue;
        };
        let missing = missing_embeddings(&aspects, rows, embedding_model);
        if !missing.is_empty() {
            continue;
        }
        let vectors = stored_vectors(&aspects, rows, embedding_model)?;
        let embeddings: AspectEmbeddings = vectors.try_into().map_err(|_| {
            Error::Model("the five aspect embeddings could not be collected".to_owned())
        })?;
        complete.push(IssueFeatures {
            issue,
            aspects,
            embeddings,
        });
    }
    Ok(complete)
}

/// The worked hours of every ticket, split between the tickets that share an
/// instant (spec 06 §3, [`Attribution::Split`]).
pub async fn worked_hours_split(db: &DatabaseConnection) -> Result<HashMap<String, f64>> {
    let intervals: Vec<WorkInterval> = repo::worklog::intervals(db).await?;
    Ok(worked_hours(&intervals, Attribution::Split))
}

/// A labelled training example: an issue and the hours really spent on it.
#[derive(Clone, Debug, PartialEq)]
pub struct TrainingExample {
    /// The issue.
    pub issue: IssueFeatures,
    /// `worked_hours_split` of the issue's own intervals (spec 06 §3).
    pub hours: f64,
    /// `ln(hours)`.
    pub y: f64,
}

/// The labelled training set of spec 06 §3: the completed issues with at
/// least [`MIN_LABEL_HOURS`] worked hours of their own.
///
/// The hours are looked up by identifier, and only the intervals of the issue
/// itself count — a parent whose children carry the work has no label of its
/// own unless work was reported on it.
pub fn training_examples(
    issues: &[IssueFeatures],
    hours: &HashMap<String, f64>,
) -> Vec<TrainingExample> {
    let mut examples = Vec::new();
    for issue in issues {
        if !is_label(&issue.issue, hours) {
            continue;
        }
        let worked = hours[issue.identifier()];
        examples.push(TrainingExample {
            issue: issue.clone(),
            hours: worked,
            y: worked.ln(),
        });
    }
    examples.sort_by(|a, b| a.issue.identifier().cmp(b.issue.identifier()));
    examples
}

/// The aspect and embedding rows of the whole database, grouped by issue.
pub type GroupedRows = (
    HashMap<String, Vec<autosched_db::row::EstimateAspectRow>>,
    HashMap<String, Vec<autosched_db::row::EmbeddingRow>>,
);

/// Every `estimate_aspect` and `embedding` row, grouped by issue id.
pub async fn grouped_rows(db: &DatabaseConnection) -> Result<GroupedRows> {
    let mut aspects: HashMap<String, Vec<autosched_db::row::EstimateAspectRow>> = HashMap::new();
    for row in repo::estimates::aspects(db).await? {
        aspects.entry(row.issue_id.clone()).or_default().push(row);
    }
    let mut embeddings: HashMap<String, Vec<autosched_db::row::EmbeddingRow>> = HashMap::new();
    for row in repo::estimates::embeddings(db).await? {
        embeddings
            .entry(row.issue_id.clone())
            .or_default()
            .push(row);
    }
    Ok((aspects, embeddings))
}

/// One aspect text that still needs a vector (spec 06 §0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingEmbedding {
    /// `outcome`, `work_type`, … — one of [`TEXT_ASPECTS`].
    pub aspect: &'static str,
    /// The text to embed.
    pub text: String,
    /// `sha256(text)`: the cache key shared by identical texts.
    pub text_hash: String,
}

/// The text aspects of one issue that have no current vector for
/// `embedding_model`.
///
/// A stored vector counts as current when it carries the hash of the aspect's
/// text (spec 06 §0), so a row that was copied from another issue — or from
/// an earlier edit that left the text alone — is a cache hit.
pub fn missing_embeddings(
    aspects: &Aspects,
    stored: &[autosched_db::row::EmbeddingRow],
    embedding_model: &str,
) -> Vec<MissingEmbedding> {
    let mut missing = Vec::new();
    for (aspect, text) in TEXT_ASPECTS.iter().zip(aspects.texts()) {
        let hash = crate::embedder::text_hash(&text);
        let current = stored.iter().any(|row| {
            row.aspect == *aspect && row.model == embedding_model && row.text_hash == hash
        });
        if !current {
            missing.push(MissingEmbedding {
                aspect,
                text,
                text_hash: hash,
            });
        }
    }
    missing
}

/// The five vectors of one issue, in [`TEXT_ASPECTS`] order.
///
/// Fails when one of them is missing: callers check
/// [`missing_embeddings`] first.
fn stored_vectors(
    aspects: &Aspects,
    stored: &[autosched_db::row::EmbeddingRow],
    embedding_model: &str,
) -> Result<Vec<Vec<f32>>> {
    let mut vectors = Vec::with_capacity(TEXT_ASPECTS.len());
    for (aspect, text) in TEXT_ASPECTS.iter().zip(aspects.texts()) {
        let hash = crate::embedder::text_hash(&text);
        let row = stored
            .iter()
            .find(|row| {
                row.aspect == *aspect && row.model == embedding_model && row.text_hash == hash
            })
            .ok_or_else(|| {
                Error::Model(format!(
                    "aspect {aspect:?} has no current vector for {embedding_model}"
                ))
            })?;
        vectors.push(row.decode()?);
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aspects::{SizeHint, Uncertainty};
    use chrono::DateTime;

    fn issue_row(id: &str, identifier: &str) -> IssueRow {
        IssueRow {
            id: id.to_owned(),
            identifier: identifier.to_owned(),
            title: format!("Issue {identifier}"),
            description: Some("Some description".to_owned()),
            url: format!("https://linear.app/x/issue/{identifier}"),
            team_key: identifier.split('-').next().unwrap_or("KFF").to_owned(),
            project_name: Some("Portal".to_owned()),
            state_name: "Done".to_owned(),
            state_id: None,
            state_type: "completed".to_owned(),
            priority: 2,
            linear_estimate: Some(3.0),
            due_date: Some(NaiveDate::from_ymd_opt(2027, 1, 1).expect("date")),
            labels_json: r#"["bug","export"]"#.to_owned(),
            parent_id: None,
            sort_order: 1.0,
            sub_issue_sort_order: None,
            creator_id: None,
            assignee_id: None,
            created_at: DateTime::from_timestamp(0, 0).expect("ts"),
            updated_at: DateTime::from_timestamp(0, 0).expect("ts"),
            started_at: None,
            completed_at: None,
            canceled_at: None,
            archived_at: None,
            is_mine: true,
            account_id: None,
            raw_json: "{}".to_owned(),
            synced_at: DateTime::from_timestamp(0, 0).expect("ts"),
        }
    }

    fn aspects() -> Aspects {
        Aspects {
            outcome: "a".to_owned(),
            work_type: "feature".to_owned(),
            technical_scope: "b".to_owned(),
            complexity: "c".to_owned(),
            domain: "d".to_owned(),
            size_hint: SizeHint::M,
            uncertainty: Uncertainty::Low,
        }
    }

    #[test]
    fn resolves_parent_and_children_titles() {
        let mut parent = issue_row("p", "KFF-1");
        parent.description = None;
        let mut first = issue_row("c1", "KFF-2");
        first.parent_id = Some("p".to_owned());
        first.sub_issue_sort_order = Some(2.0);
        let mut second = issue_row("c2", "KFF-3");
        second.parent_id = Some("p".to_owned());
        second.sub_issue_sort_order = Some(1.0);
        // An orphan: its parent is not cached.
        let mut orphan = issue_row("c3", "KFF-4");
        orphan.parent_id = Some("gone".to_owned());

        let cached = cached_issues(&[parent, first, second, orphan]).expect("cached");
        assert_eq!(cached.len(), 4);
        let by_id: HashMap<&str, &CachedIssue> = cached
            .iter()
            .map(|issue| (issue.content.issue_id.as_str(), issue))
            .collect();

        let parent = by_id["p"];
        assert_eq!(
            parent.content.children_titles,
            vec!["Issue KFF-3", "Issue KFF-2"],
            "ordered by sub_issue_sort_order"
        );
        assert_eq!(parent.content.parent_title, None);
        assert!(parent.completed);
        assert_eq!(parent.content.labels.len(), 2);
        assert_eq!(parent.priority, 2);
        assert_eq!(
            parent.due_date,
            Some(NaiveDate::from_ymd_opt(2027, 1, 1).expect("date"))
        );

        let child = by_id["c1"];
        assert_eq!(child.content.parent_title.as_deref(), Some("Issue KFF-1"));
        assert!(child.content.children_titles.is_empty());
        assert_eq!(by_id["c3"].content.parent_title, None);
    }

    #[test]
    fn refuses_a_row_that_cannot_be_an_issue() {
        let mut broken = issue_row("x", "KFF-9");
        broken.state_type = "invented".to_owned();
        assert!(cached_issues(&[broken]).is_err());
    }

    #[test]
    fn numeric_features_come_from_the_issue_and_the_aspects() {
        let cached = cached_issues(&[issue_row("p", "KFF-1")]).expect("cached");
        let numeric = cached[0].numeric(&aspects());
        assert_eq!(numeric.description_chars, "Some description".len());
        assert_eq!(numeric.priority, 2);
        assert_eq!(numeric.size_hint, SizeHint::M);
        assert!(numeric.has_due_date);
        assert_eq!(numeric.label_count, 2);
        assert_eq!(numeric.children, 0);
        assert_eq!(numeric.linear_estimate, Some(3.0));
    }

    #[test]
    fn labels_need_a_completed_issue_with_worked_hours() {
        fn features(row: IssueRow) -> IssueFeatures {
            let cached = cached_issues(&[row]).expect("cached");
            IssueFeatures {
                issue: cached.into_iter().next().expect("one"),
                aspects: aspects(),
                embeddings: std::array::from_fn(|_| Vec::new()),
            }
        }
        let completed = features(issue_row("a", "KFF-1"));
        let mut started = issue_row("b", "KFF-2");
        started.state_type = "started".to_owned();
        let started = features(started);
        let mut no_hours = issue_row("c", "KFF-3");
        no_hours.state_type = "completed".to_owned();
        let no_hours = features(no_hours);
        let mut tiny = issue_row("d", "KFF-4");
        tiny.state_type = "completed".to_owned();
        let tiny = features(tiny);

        let hours = HashMap::from([
            ("KFF-1".to_owned(), 4.0),
            ("KFF-2".to_owned(), 8.0),
            ("KFF-4".to_owned(), 0.24),
        ]);
        let issues = vec![completed, started, no_hours, tiny.clone()];
        let examples = training_examples(&issues, &hours);
        assert_eq!(examples.len(), 1);
        assert_eq!(examples[0].issue.identifier(), "KFF-1");
        assert_eq!(examples[0].hours, 4.0);
        assert!((examples[0].y - 4.0f64.ln()).abs() < 1e-12);

        // The 0.25 floor is inclusive.
        let hours = HashMap::from([("KFF-4".to_owned(), 0.25)]);
        let issues = vec![tiny];
        assert_eq!(training_examples(&issues, &hours).len(), 1);
    }

    #[test]
    fn missing_embeddings_are_found_per_text_and_model() {
        use autosched_db::row::EmbeddingRow;
        let aspects = aspects();
        let vector = vec![1.0, 0.0];
        let hashes = aspects
            .texts()
            .map(|text| crate::embedder::text_hash(&text));

        let none: Vec<EmbeddingRow> = Vec::new();
        let missing = missing_embeddings(&aspects, &none, "model");
        assert_eq!(missing.len(), 5);
        assert_eq!(missing[0].aspect, "outcome");
        assert_eq!(missing[0].text, "a");
        assert_eq!(missing[0].text_hash, hashes[0]);

        // A row whose text hash matches is current, whatever content hash it
        // carries: it was made from the same text (spec 06 §0).
        let complete: Vec<EmbeddingRow> = TEXT_ASPECTS
            .iter()
            .zip(&hashes)
            .map(|(aspect, hash)| {
                EmbeddingRow::from_vector("p", *aspect, "model", &vector, "any-content", hash)
            })
            .collect();
        assert!(
            missing_embeddings(&aspects, &complete, "model").is_empty(),
            "everything is current"
        );
        assert_eq!(
            missing_embeddings(&aspects, &complete, "other-model").len(),
            5,
            "another model is another vector"
        );

        // A vector embedded from a different text does not count.
        let stale: Vec<EmbeddingRow> = complete
            .iter()
            .map(|row| {
                let mut row = row.clone();
                row.text_hash = "another-text".to_owned();
                row
            })
            .collect();
        assert_eq!(missing_embeddings(&aspects, &stale, "model").len(), 5);

        // The vectors of a complete issue come back in aspect order.
        let vectors = stored_vectors(&aspects, &complete, "model").expect("vectors");
        assert_eq!(vectors.len(), 5);
        assert_eq!(vectors[0], vector);
        assert!(stored_vectors(&aspects, &stale, "model").is_err());
    }

    #[test]
    fn the_extraction_key_covers_content_model_and_prompt() {
        let cached = cached_issues(&[issue_row("p", "KFF-1")]).expect("cached");
        let content = &cached[0].content;
        let key = content.extraction_key("deepseek/deepseek-v4.1-flash");
        assert_eq!(key.len(), 64, "sha256 hex");
        assert_eq!(key, content.extraction_key("deepseek/deepseek-v4.1-flash"));
        assert_ne!(key, content.extraction_key("other/chat-model"));

        let mut edited = content.clone();
        edited.title = "Another title".to_owned();
        assert_ne!(key, edited.extraction_key("deepseek/deepseek-v4.1-flash"));
    }

    #[test]
    fn every_prompt_input_is_part_of_the_extraction_key() {
        // Spec 06 §1: the hash covers every input of the prompt, so no prompt
        // input can change what the model sees without invalidating the cache.
        let cached = cached_issues(&[issue_row("p", "KFF-1")]).expect("cached");
        let content = &cached[0].content;
        let key = content.extraction_key("model");

        let mut edits: Vec<(&str, IssueContent)> = Vec::new();
        let mut team = content.clone();
        team.team_key = "GAZ".to_owned();
        edits.push(("team key", team));
        let mut project = content.clone();
        project.project_name = Some("Primagaz".to_owned());
        edits.push(("project", project));
        let mut parent = content.clone();
        parent.parent_title = Some("A parent".to_owned());
        edits.push(("parent title", parent));
        let mut labels = content.clone();
        labels.labels = vec!["Hard Deadline".to_owned()];
        edits.push(("labels", labels));
        let mut children = content.clone();
        children.children_titles = vec!["A child".to_owned()];
        edits.push(("children titles", children));
        let mut linear_estimate = content.clone();
        linear_estimate.linear_estimate = None;
        edits.push(("Linear estimate", linear_estimate));
        let mut description = content.clone();
        description.description = Some("a description".to_owned());
        edits.push(("description", description));

        for (what, edited) in edits {
            assert_ne!(
                key,
                edited.extraction_key("model"),
                "the {what} reaches the prompt, so it must reach the key"
            );
        }

        // The identifiers are not in the list §1 prescribes for the hash: they
        // name the issue to the storage, they do not describe the work.
        let mut renamed = content.clone();
        renamed.issue_id = "other-uuid".to_owned();
        renamed.identifier = "KFF-2".to_owned();
        assert_eq!(key, renamed.extraction_key("model"));
    }
}
