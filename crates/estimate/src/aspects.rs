//! The aspect payload of `docs/spec/06-estimation.md` §1: the normalized
//! descriptions an LLM produces for one issue, the prompt that asks for them,
//! the `content_hash` they are keyed by, and their mapping to
//! `estimate_aspect` rows.

use autosched_db::row::EstimateAspectRow;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// The seven aspect keys of spec 06 §1, in the order they are asked for and
/// stored: the five text aspects first (they are the ones embedded, spec 06
/// §2), then the two ordinals.
pub const ASPECT_KEYS: [&str; 7] = [
    "outcome",
    "work_type",
    "technical_scope",
    "complexity",
    "domain",
    "size_hint",
    "uncertainty",
];

/// The five text aspects embedded separately (spec 06 §2, §4).
pub const TEXT_ASPECTS: [&str; 5] = [
    "outcome",
    "work_type",
    "technical_scope",
    "complexity",
    "domain",
];

/// Version of the extraction prompt and of the aspect contract (spec 06 §0).
///
/// It is part of the extraction cache key: bump it whenever the system prompt,
/// the aspect keys or the parsing rules change, so every issue is re-extracted
/// with the new prompt.
pub const PROMPT_VERSION: &str = "aspects-v2";

/// How much of an issue description is handed to the model (spec 06 §1).
pub const DESCRIPTION_LIMIT: usize = 6000;

/// How many child titles are handed to the model (spec 06 §1).
pub const CHILDREN_LIMIT: usize = 30;

/// The `size_hint` aspect: the model's opinion of the ticket size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeHint {
    /// XS.
    Xs,
    /// S.
    S,
    /// M.
    M,
    /// L.
    L,
    /// XL.
    Xl,
}

impl SizeHint {
    /// Every hint, from the smallest to the largest.
    pub const ALL: [SizeHint; 5] = [
        SizeHint::Xs,
        SizeHint::S,
        SizeHint::M,
        SizeHint::L,
        SizeHint::Xl,
    ];

    /// The canonical text of the spec (`XS`, `S`, …).
    pub fn text(self) -> &'static str {
        match self {
            SizeHint::Xs => "XS",
            SizeHint::S => "S",
            SizeHint::M => "M",
            SizeHint::L => "L",
            SizeHint::Xl => "XL",
        }
    }

    /// Parse `text`, ignoring case and anything after the first token; `None`
    /// when it is not one of the five hints.
    pub fn parse(text: &str) -> Option<Self> {
        let token = text.split_whitespace().next()?.to_ascii_uppercase();
        match token.as_str() {
            "XS" => Some(SizeHint::Xs),
            "S" => Some(SizeHint::S),
            "M" => Some(SizeHint::M),
            "L" => Some(SizeHint::L),
            "XL" => Some(SizeHint::Xl),
            _ => None,
        }
    }

    /// Ordinal `0..=4` used as a feature (spec 06 §4).
    pub fn ordinal(self) -> usize {
        match self {
            SizeHint::Xs => 0,
            SizeHint::S => 1,
            SizeHint::M => 2,
            SizeHint::L => 3,
            SizeHint::Xl => 4,
        }
    }

    /// The hint of ordinal `ordinal`, if it is in `0..=4`.
    pub fn from_ordinal(ordinal: usize) -> Option<Self> {
        Self::ALL.get(ordinal).copied()
    }

    /// The nominal hours of the hint (spec 06 §5, `prior`): XS 0.5, S 1.5,
    /// M 4, L 10, XL 24.
    pub fn hours(self) -> f64 {
        match self {
            SizeHint::Xs => 0.5,
            SizeHint::S => 1.5,
            SizeHint::M => 4.0,
            SizeHint::L => 10.0,
            SizeHint::Xl => 24.0,
        }
    }
}

/// The `uncertainty` aspect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Uncertainty {
    /// low.
    Low,
    /// medium.
    Medium,
    /// high.
    High,
}

impl Uncertainty {
    /// The canonical text of the spec (`low`, `medium`, `high`).
    pub fn text(self) -> &'static str {
        match self {
            Uncertainty::Low => "low",
            Uncertainty::Medium => "medium",
            Uncertainty::High => "high",
        }
    }

    /// Parse `text`, ignoring case and anything after the first token.
    pub fn parse(text: &str) -> Option<Self> {
        match text
            .split_whitespace()
            .next()?
            .to_ascii_lowercase()
            .as_str()
        {
            "low" => Some(Uncertainty::Low),
            "medium" => Some(Uncertainty::Medium),
            "high" => Some(Uncertainty::High),
            _ => None,
        }
    }

    /// Ordinal `0..=2` used as a feature (spec 06 §4).
    pub fn ordinal(self) -> usize {
        match self {
            Uncertainty::Low => 0,
            Uncertainty::Medium => 1,
            Uncertainty::High => 2,
        }
    }

    /// The uncertainty of ordinal `ordinal`, if it is in `0..=2`.
    pub fn from_ordinal(ordinal: usize) -> Option<Self> {
        match ordinal {
            0 => Some(Uncertainty::Low),
            1 => Some(Uncertainty::Medium),
            2 => Some(Uncertainty::High),
            _ => None,
        }
    }
}

/// The seven aspects of one issue, as returned by the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Aspects {
    /// One sentence: the concrete deliverable when done.
    pub outcome: String,
    /// One of `feature|bugfix|research|devops|refactor|design|content|admin|
    /// meeting|support|planning`, then a short justification.
    pub work_type: String,
    /// Systems, layers and technologies touched.
    pub technical_scope: String,
    /// Unknowns, risks, external dependencies, number of distinct steps.
    pub complexity: String,
    /// Business / client context in generic terms.
    pub domain: String,
    /// Size hint.
    pub size_hint: SizeHint,
    /// Uncertainty.
    pub uncertainty: Uncertainty,
}

impl Aspects {
    /// Parse and validate the JSON object of spec 06 §1.
    ///
    /// Every one of the seven keys must be present and a non-empty string;
    /// `size_hint` and `uncertainty` must be one of their enumerated values.
    /// Anything else is an error, which the caller turns into one retry
    /// followed by a skip (spec 06 §1).
    pub fn parse_json(identifier: &str, raw: &str) -> Result<Self> {
        let value: serde_json::Value =
            serde_json::from_str(raw).map_err(|source| Error::Aspects {
                identifier: identifier.to_owned(),
                message: format!("not JSON ({source})"),
            })?;
        let object = value.as_object().ok_or_else(|| Error::Aspects {
            identifier: identifier.to_owned(),
            message: "the reply is not a JSON object".to_owned(),
        })?;

        let field = |key: &str| -> Result<String> {
            let text = object
                .get(key)
                .ok_or_else(|| Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: format!("missing key {key:?}"),
                })?
                .as_str()
                .ok_or_else(|| Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: format!("key {key:?} is not a string"),
                })?
                .trim()
                .to_owned();
            if text.is_empty() {
                return Err(Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: format!("key {key:?} is empty"),
                });
            }
            Ok(text)
        };

        let outcome = field("outcome")?;
        let work_type = field("work_type")?;
        let technical_scope = field("technical_scope")?;
        let complexity = field("complexity")?;
        let domain = field("domain")?;
        let size_hint = SizeHint::parse(&field("size_hint")?).ok_or_else(|| Error::Aspects {
            identifier: identifier.to_owned(),
            message: "size_hint is not one of XS|S|M|L|XL".to_owned(),
        })?;
        let uncertainty =
            Uncertainty::parse(&field("uncertainty")?).ok_or_else(|| Error::Aspects {
                identifier: identifier.to_owned(),
                message: "uncertainty is not one of low|medium|high".to_owned(),
            })?;

        Ok(Aspects {
            outcome,
            work_type,
            technical_scope,
            complexity,
            domain,
            size_hint,
            uncertainty,
        })
    }

    /// The five embedded texts, in [`TEXT_ASPECTS`] order.
    pub fn texts(&self) -> [String; 5] {
        [
            self.outcome.clone(),
            self.work_type.clone(),
            self.technical_scope.clone(),
            self.complexity.clone(),
            self.domain.clone(),
        ]
    }

    /// The seven `estimate_aspect` rows of one issue, in [`ASPECT_KEYS`]
    /// order.
    pub fn rows(
        &self,
        issue_id: &str,
        content_hash: &str,
        model: &str,
        created_at: DateTime<Utc>,
    ) -> Vec<EstimateAspectRow> {
        let mut rows = Vec::with_capacity(ASPECT_KEYS.len());
        let mut push = |aspect: &str, text: String| {
            rows.push(EstimateAspectRow {
                issue_id: issue_id.to_owned(),
                aspect: aspect.to_owned(),
                text,
                content_hash: content_hash.to_owned(),
                model: model.to_owned(),
                created_at,
            });
        };
        push("outcome", self.outcome.clone());
        push("work_type", self.work_type.clone());
        push("technical_scope", self.technical_scope.clone());
        push("complexity", self.complexity.clone());
        push("domain", self.domain.clone());
        push("size_hint", self.size_hint.text().to_owned());
        push("uncertainty", self.uncertainty.text().to_owned());
        rows
    }

    /// Rebuild the aspects of one issue from its stored rows.
    ///
    /// Fails when a key is missing, when the rows disagree on the
    /// `content_hash`/`model` they were extracted from, or when a stored value
    /// is not one of the enumerated ones — the stored rows are what the
    /// pipeline wrote, so a mismatch is a real inconsistency.
    pub fn from_rows(identifier: &str, rows: &[EstimateAspectRow]) -> Result<Self> {
        let mut content_hash: Option<&str> = None;
        let mut model: Option<&str> = None;
        let mut text: Vec<Option<&str>> = vec![None; ASPECT_KEYS.len()];
        for row in rows {
            let index = ASPECT_KEYS
                .iter()
                .position(|key| *key == row.aspect)
                .ok_or_else(|| Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: format!("unknown aspect {:?}", row.aspect),
                })?;
            if text[index].is_some() {
                return Err(Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: format!("duplicated aspect {:?}", row.aspect),
                });
            }
            let same_pass = content_hash.is_none_or(|hash| hash == row.content_hash.as_str())
                && model.is_none_or(|name| name == row.model.as_str());
            if !same_pass {
                return Err(Error::Aspects {
                    identifier: identifier.to_owned(),
                    message: "the stored aspects were not extracted in one pass".to_owned(),
                });
            }
            content_hash = Some(row.content_hash.as_str());
            model = Some(row.model.as_str());
            text[index] = Some(&row.text);
        }

        let mut taken: [&str; ASPECT_KEYS.len()] = [""; ASPECT_KEYS.len()];
        for (index, key) in ASPECT_KEYS.iter().enumerate() {
            taken[index] = text[index].ok_or_else(|| Error::Aspects {
                identifier: identifier.to_owned(),
                message: format!("missing aspect {key:?}"),
            })?;
        }
        let [
            outcome,
            work_type,
            technical_scope,
            complexity,
            domain,
            size_hint,
            uncertainty,
        ] = taken;

        Ok(Aspects {
            outcome: outcome.to_owned(),
            work_type: work_type.to_owned(),
            technical_scope: technical_scope.to_owned(),
            complexity: complexity.to_owned(),
            domain: domain.to_owned(),
            size_hint: SizeHint::parse(size_hint).ok_or_else(|| Error::Aspects {
                identifier: identifier.to_owned(),
                message: "stored size_hint is not one of XS|S|M|L|XL".to_owned(),
            })?,
            uncertainty: Uncertainty::parse(uncertainty).ok_or_else(|| Error::Aspects {
                identifier: identifier.to_owned(),
                message: "stored uncertainty is not one of low|medium|high".to_owned(),
            })?,
        })
    }
}

/// Everything of an issue the extraction (and its `content_hash`) is built
/// from (spec 06 §1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IssueContent {
    /// Linear UUID.
    pub issue_id: String,
    /// e.g. `KFF-129`.
    pub identifier: String,
    /// Issue title.
    pub title: String,
    /// Markdown description.
    pub description: Option<String>,
    /// Label names.
    pub labels: Vec<String>,
    /// Team key (`KFF`).
    pub team_key: String,
    /// Project name.
    pub project_name: Option<String>,
    /// Title of the parent issue, when it is cached.
    pub parent_title: Option<String>,
    /// Titles of the sub-issues, in cache order.
    pub children_titles: Vec<String>,
    /// Points declared in Linear (the `estimate` field of the API).
    pub linear_estimate: Option<f64>,
}

impl IssueContent {
    /// The extraction cache key of spec 06 §0:
    /// `sha256(content + chat_model + prompt_version)`.
    ///
    /// Anything that can change the aspect texts — the issue content, the
    /// chat model, the prompt — changes this key, and only then are the
    /// aspects re-extracted. It is what `estimate_aspect.content_hash` stores.
    pub fn extraction_key(&self, chat_model: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"autosched/estimate/aspects\n");
        hasher.update(PROMPT_VERSION.as_bytes());
        hasher.update(b"\n");
        hasher.update(chat_model.as_bytes());
        hasher.update(b"\n");
        hasher.update(self.content_hash().as_bytes());
        hex::encode(hasher.finalize())
    }

    /// `sha256` of **every input of the prompt** (spec 06 §1): title,
    /// description, labels, team key, project, parent title, children titles
    /// and the Linear estimate.
    ///
    /// The parts are joined by newlines, with the description truncated and the
    /// children limited the way the model receives them (spec 06 §1); the
    /// labels and the children keep the order of the cache. A value the prompt
    /// would omit contributes nothing, so a missing parent title and an empty
    /// one hash the same. It is the issue-content half of
    /// [`Self::extraction_key`]: anything the model can see that changes makes
    /// the key change, and nothing else does.
    pub fn content_hash(&self) -> String {
        let mut hasher = Sha256::new();
        let mut part = |text: &str| {
            hasher.update(text.as_bytes());
            hasher.update(b"\n");
        };
        part(&self.title);
        part(&self.description_excerpt());
        part(&self.labels.join(","));
        part(&self.team_key);
        part(self.project_name.as_deref().unwrap_or_default());
        part(self.parent_title.as_deref().unwrap_or_default());
        for title in self.children_titles.iter().take(CHILDREN_LIMIT) {
            part(title);
        }
        part(
            &self
                .linear_estimate
                .map(|points| points.to_string())
                .unwrap_or_default(),
        );
        hex::encode(hasher.finalize())
    }

    /// The description as the model sees it: truncated to
    /// [`DESCRIPTION_LIMIT`] characters.
    pub fn description_excerpt(&self) -> String {
        let Some(description) = &self.description else {
            return String::new();
        };
        match description.char_indices().nth(DESCRIPTION_LIMIT) {
            Some((end, _)) => description[..end].to_owned(),
            None => description.clone(),
        }
    }

    /// The user message of spec 06 §1.
    pub fn prompt(&self) -> String {
        let mut prompt = String::new();
        prompt.push_str(&format!("Issue: {}\n", self.identifier));
        prompt.push_str(&format!("Title: {}\n", self.title));
        prompt.push_str(&format!("Team: {}\n", self.team_key));
        if let Some(project) = &self.project_name {
            prompt.push_str(&format!("Project: {project}\n"));
        }
        if !self.labels.is_empty() {
            prompt.push_str(&format!("Labels: {}\n", self.labels.join(", ")));
        }
        if let Some(parent) = &self.parent_title {
            prompt.push_str(&format!("Parent issue: {parent}\n"));
        }
        if !self.children_titles.is_empty() {
            prompt.push_str(&format!(
                "Sub-issues ({}):\n",
                self.children_titles.len().min(CHILDREN_LIMIT)
            ));
            for title in self.children_titles.iter().take(CHILDREN_LIMIT) {
                prompt.push_str(&format!("- {title}\n"));
            }
        }
        match self.linear_estimate {
            Some(points) => prompt.push_str(&format!("Linear estimate: {points} points\n")),
            None => prompt.push_str("Linear estimate: none\n"),
        }
        let description = self.description_excerpt();
        if !description.is_empty() {
            prompt.push_str("Description:\n");
            prompt.push_str(&description);
        }
        prompt
    }

    /// The system message: the JSON contract and the normalization rules of
    /// spec 06 §1.
    pub fn system_prompt() -> &'static str {
        "You describe software work items in normalized, English, \
         implementation-agnostic terms, so that similar work maps to similar \
         text no matter how the ticket was worded or in which language.\n\
         Answer with one JSON object and nothing else, with exactly these keys:\n\
         outcome: one sentence, the concrete deliverable when the work is done.\n\
         work_type: one of feature|bugfix|research|devops|refactor|design|\
         content|admin|meeting|support|planning, then a short justification.\n\
         technical_scope: the systems, layers and technologies touched \
         (for example \"Django REST API, PostgreSQL migration, SvelteKit form\").\n\
         complexity: unknowns, risks, external dependencies, number of \
         distinct steps.\n\
         domain: the business or client context in generic terms.\n\
         size_hint: one of XS|S|M|L|XL.\n\
         uncertainty: one of low|medium|high.\n\
         Use plain English words, not ticket identifiers or names of people."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(aspect: &str, text: &str) -> EstimateAspectRow {
        EstimateAspectRow {
            issue_id: "issue".to_owned(),
            aspect: aspect.to_owned(),
            text: text.to_owned(),
            content_hash: "hash".to_owned(),
            model: "model".to_owned(),
            created_at: DateTime::from_timestamp(0, 0).expect("ts"),
        }
    }

    #[test]
    fn parses_and_canonicalizes_a_payload() {
        let raw = r#"{
            "outcome": "  The export button downloads a CSV.  ",
            "work_type": "feature — a new endpoint",
            "technical_scope": "Django REST API, PostgreSQL",
            "complexity": "two steps, no unknowns",
            "domain": "logistics customer portal",
            "size_hint": " m ",
            "uncertainty": "HIGH"
        }"#;
        let aspects = Aspects::parse_json("KFF-1", raw).expect("valid payload");
        assert_eq!(aspects.outcome, "The export button downloads a CSV.");
        assert_eq!(aspects.work_type, "feature — a new endpoint");
        assert_eq!(aspects.size_hint, SizeHint::M);
        assert_eq!(aspects.uncertainty, Uncertainty::High);
        assert_eq!(aspects.texts().len(), 5);
        assert_eq!(
            aspects.texts(),
            [
                "The export button downloads a CSV.",
                "feature — a new endpoint",
                "Django REST API, PostgreSQL",
                "two steps, no unknowns",
                "logistics customer portal"
            ],
            "the five embedded texts, in TEXT_ASPECTS order"
        );
    }

    #[test]
    fn rejects_payloads_that_do_not_match_the_contract() {
        let cases = [
            ("not json at all", "not JSON"),
            ("[1, 2]", "not a JSON object"),
            ("{}", "missing key \"outcome\""),
            (
                r#"{"outcome":"a","work_type":"b","technical_scope":"c","complexity":"d","domain":"e","size_hint":"XXL","uncertainty":"low"}"#,
                "size_hint",
            ),
            (
                r#"{"outcome":"a","work_type":"b","technical_scope":"c","complexity":"d","domain":"e","size_hint":"M","uncertainty":"maybe"}"#,
                "uncertainty",
            ),
            (
                r#"{"outcome":"  ","work_type":"b","technical_scope":"c","complexity":"d","domain":"e","size_hint":"M","uncertainty":"low"}"#,
                "empty",
            ),
            (
                r#"{"outcome":"a","work_type":7,"technical_scope":"c","complexity":"d","domain":"e","size_hint":"M","uncertainty":"low"}"#,
                "not a string",
            ),
        ];
        for (raw, expected) in cases {
            let error = Aspects::parse_json("KFF-1", raw).expect_err(raw);
            assert!(
                error.to_string().contains("KFF-1"),
                "{error} should name the issue"
            );
            assert!(
                error.to_string().contains(expected),
                "{error} should mention {expected:?}"
            );
        }
    }

    #[test]
    fn aspect_rows_round_trip() {
        let raw = r#"{"outcome":"a","work_type":"feature","technical_scope":"c",
            "complexity":"d","domain":"e","size_hint":"XL","uncertainty":"medium"}"#;
        let aspects = Aspects::parse_json("KFF-1", raw).expect("valid");
        let created_at = DateTime::from_timestamp(1_800_000_000, 0).expect("ts");
        let rows = aspects.rows("issue-1", "hash-1", "chat-model", created_at);
        assert_eq!(rows.len(), 7);
        assert_eq!(rows.len(), ASPECT_KEYS.len());
        assert!(rows.iter().all(|row| row.content_hash == "hash-1"));
        assert!(rows.iter().all(|row| row.model == "chat-model"));
        assert_eq!(rows[5].text, "XL", "size_hint is stored canonically");
        assert_eq!(rows[6].text, "medium");
        assert_eq!(
            Aspects::from_rows("KFF-1", &rows).expect("round trip"),
            aspects
        );
    }

    #[test]
    fn from_rows_rejects_incomplete_or_mixed_sets() {
        let complete: Vec<EstimateAspectRow> = ASPECT_KEYS
            .iter()
            .map(|key| {
                row(
                    key,
                    match *key {
                        "size_hint" => "M",
                        "uncertainty" => "low",
                        _ => "text",
                    },
                )
            })
            .collect();
        assert!(Aspects::from_rows("KFF-1", &complete).is_ok());

        let mut missing = complete.clone();
        missing.remove(3);
        assert!(
            Aspects::from_rows("KFF-1", &missing)
                .expect_err("missing key")
                .to_string()
                .contains("missing aspect")
        );

        let mut mixed = complete.clone();
        mixed[2].content_hash = "other".to_owned();
        assert!(
            Aspects::from_rows("KFF-1", &mixed)
                .expect_err("mixed rows")
                .to_string()
                .contains("one pass")
        );

        let mut unknown = complete.clone();
        unknown.push(row("charisma", "text"));
        assert!(
            Aspects::from_rows("KFF-1", &unknown)
                .expect_err("unknown aspect")
                .to_string()
                .contains("unknown aspect")
        );

        let mut duplicated = complete.clone();
        duplicated.push(row("outcome", "again"));
        assert!(Aspects::from_rows("KFF-1", &duplicated).is_err());
    }

    #[test]
    fn content_hash_covers_every_prompt_input() {
        let content = IssueContent {
            issue_id: "id".to_owned(),
            identifier: "KFF-1".to_owned(),
            title: "Fix the export".to_owned(),
            description: Some("The CSV is empty".to_owned()),
            labels: vec!["bug".to_owned(), "export".to_owned()],
            team_key: "KFF".to_owned(),
            project_name: Some("Portal".to_owned()),
            parent_title: None,
            children_titles: vec!["Part one".to_owned()],
            linear_estimate: Some(3.0),
        };
        let hash = content.content_hash();
        assert_eq!(hash.len(), 64, "sha256 hex");

        // Spec 06 §1: every input of the prompt. The four parts of the old
        // hash, plus the team, the project, the parent and the Linear points.
        let mut edited: Vec<IssueContent> = Vec::new();
        let mut change = |edit: fn(&mut IssueContent)| {
            let mut other = content.clone();
            edit(&mut other);
            edited.push(other);
        };
        change(|other| other.title = "Fix the import".to_owned());
        change(|other| other.description = None);
        change(|other| other.labels = vec!["bug".to_owned()]);
        change(|other| other.children_titles.push("Part two".to_owned()));
        change(|other| other.team_key = "GAZ".to_owned());
        change(|other| other.project_name = None);
        change(|other| other.parent_title = Some("Parent".to_owned()));
        change(|other| other.linear_estimate = None);

        for other in &edited {
            assert_ne!(other.content_hash(), hash, "{other:?}");
        }

        // The identifiers are not part of the list §1 prescribes: they name the
        // issue to the storage, they do not describe the work.
        let mut renamed = content.clone();
        renamed.issue_id = "other".to_owned();
        renamed.identifier = "KFF-2".to_owned();
        assert_eq!(renamed.content_hash(), hash);
    }

    #[test]
    fn content_hash_truncates_the_description_like_the_prompt() {
        let long = "x".repeat(DESCRIPTION_LIMIT + 10);
        let mut content = IssueContent {
            issue_id: "id".to_owned(),
            identifier: "KFF-1".to_owned(),
            title: "T".to_owned(),
            description: Some(long.clone()),
            labels: Vec::new(),
            team_key: "KFF".to_owned(),
            project_name: None,
            parent_title: None,
            children_titles: Vec::new(),
            linear_estimate: None,
        };
        let truncated = content.content_hash();
        assert_eq!(
            content.description_excerpt().chars().count(),
            DESCRIPTION_LIMIT
        );
        content.description = Some("x".repeat(DESCRIPTION_LIMIT + 10_000));
        assert_eq!(content.content_hash(), truncated);

        // Multi-byte characters are cut on a boundary, never in the middle.
        content.description = Some("é".repeat(DESCRIPTION_LIMIT + 5));
        assert_eq!(
            content.description_excerpt().chars().count(),
            DESCRIPTION_LIMIT
        );
    }

    #[test]
    fn prompt_carries_the_context_of_the_issue() {
        let content = IssueContent {
            issue_id: "id".to_owned(),
            identifier: "KFF-129".to_owned(),
            title: "Fix the export".to_owned(),
            description: Some("The CSV is empty".to_owned()),
            labels: vec!["bug".to_owned()],
            team_key: "KFF".to_owned(),
            project_name: Some("Portal".to_owned()),
            parent_title: Some("Reporting".to_owned()),
            children_titles: vec!["Part one".to_owned(), "Part two".to_owned()],
            linear_estimate: Some(3.0),
        };
        let prompt = content.prompt();
        for expected in [
            "Issue: KFF-129",
            "Title: Fix the export",
            "Team: KFF",
            "Project: Portal",
            "Labels: bug",
            "Parent issue: Reporting",
            "Sub-issues (2):",
            "- Part one",
            "Linear estimate: 3 points",
            "The CSV is empty",
        ] {
            assert!(prompt.contains(expected), "{prompt} lacks {expected:?}");
        }
        assert!(IssueContent::system_prompt().contains("size_hint"));
        assert!(IssueContent::system_prompt().contains("JSON object"));
    }

    #[test]
    fn prompt_handles_missing_optional_fields() {
        let content = IssueContent {
            issue_id: "id".to_owned(),
            identifier: "KFF-1".to_owned(),
            title: "T".to_owned(),
            description: None,
            labels: Vec::new(),
            team_key: "KFF".to_owned(),
            project_name: None,
            parent_title: None,
            children_titles: Vec::new(),
            linear_estimate: None,
        };
        let prompt = content.prompt();
        assert!(prompt.contains("Linear estimate: none"));
        assert!(!prompt.contains("Description:"));
        assert!(!prompt.contains("Sub-issues"));
    }
}
