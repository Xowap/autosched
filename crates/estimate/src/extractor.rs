//! Aspect extraction: the [`AspectExtractor`] port, its OpenRouter
//! implementation and the deterministic fake (spec 06 §1, §2).

use std::future::Future;
use std::pin::Pin;

use crate::aspects::{Aspects, IssueContent, SizeHint, Uncertainty};
use crate::error::Result;
use crate::openrouter::{ChatMessage, OpenRouterClient};

/// Boxed future returned by [`AspectExtractor::extract`]; the trait stays
/// object-safe so the pipeline can take a `&dyn AspectExtractor`.
pub type ExtractFuture<'a> = Pin<Box<dyn Future<Output = Result<Aspects>> + Send + 'a>>;

/// Turns the content of one issue into its seven aspects (spec 06 §1).
///
/// Adapter (GoF): the pipeline depends on this port, the composition root
/// injects [`OpenRouterExtractor`] (or [`FakeExtractor`] for tests and
/// `--offline` runs). The model name is part of the port because the stored
/// `estimate_aspect` rows record which model produced them.
pub trait AspectExtractor: Send + Sync {
    /// The chat model the extractor asks (stored with every row).
    fn model(&self) -> &str;

    /// Extract the aspects of one issue.
    ///
    /// Fails only when the extraction could not produce the payload of
    /// spec 06 §1, retry included; the caller logs the failure and skips the
    /// issue.
    fn extract<'a>(&'a self, content: &'a IssueContent) -> ExtractFuture<'a>;
}

/// The real extractor: one chat completion per issue, `response_format:
/// json_object`, one retry when the reply does not match the contract.
pub struct OpenRouterExtractor {
    client: OpenRouterClient,
    model: String,
}

impl OpenRouterExtractor {
    /// An extractor asking `model` through `client`.
    pub fn new(client: OpenRouterClient, model: impl Into<String>) -> Self {
        Self {
            client,
            model: model.into(),
        }
    }

    async fn extract_inner(&self, content: &IssueContent) -> Result<Aspects> {
        let messages = [
            ChatMessage::System(IssueContent::system_prompt().to_owned()),
            ChatMessage::User(content.prompt()),
        ];
        let reply = self.client.chat(&self.model, &messages).await?;
        match Aspects::parse_json(&content.identifier, &reply) {
            Ok(aspects) => Ok(aspects),
            Err(error) => {
                tracing::warn!(
                    identifier = content.identifier.as_str(),
                    error = %error,
                    "invalid aspect JSON, retrying once"
                );
                let retry = self
                    .client
                    .chat(
                        &self.model,
                        &[
                            ChatMessage::System(IssueContent::system_prompt().to_owned()),
                            ChatMessage::User(content.prompt()),
                            ChatMessage::Assistant(reply),
                            ChatMessage::User(format!(
                                "That reply is not valid: {error}. Reply with the JSON object \
                                 only, with all seven keys."
                            )),
                        ],
                    )
                    .await?;
                Aspects::parse_json(&content.identifier, &retry)
            }
        }
    }
}

impl AspectExtractor for OpenRouterExtractor {
    fn model(&self) -> &str {
        &self.model
    }

    fn extract<'a>(&'a self, content: &'a IssueContent) -> ExtractFuture<'a> {
        Box::pin(self.extract_inner(content))
    }
}

/// The model name stored by [`FakeExtractor`].
pub const FAKE_EXTRACTOR_MODEL: &str = "fake/extractor-heuristic";

/// A deterministic, offline extractor (spec 06 §2: tests and `--offline`
/// dev runs).
///
/// It reads the issue text with a handful of keyword rules and fills the
/// seven aspects with derivations of the words the issue already carries, so
/// that a fake embedding of the aspects still reflects the issue's
/// vocabulary. It never touches the network.
#[derive(Debug, Clone, Default)]
pub struct FakeExtractor;

impl FakeExtractor {
    /// A fake extractor.
    pub fn new() -> Self {
        Self
    }
}

impl AspectExtractor for FakeExtractor {
    fn model(&self) -> &str {
        FAKE_EXTRACTOR_MODEL
    }

    fn extract<'a>(&'a self, content: &'a IssueContent) -> ExtractFuture<'a> {
        Box::pin(async move { Ok(fake_aspects(content)) })
    }
}

/// The heuristic behind [`FakeExtractor`].
fn fake_aspects(content: &IssueContent) -> Aspects {
    let description = content.description_excerpt();
    let haystack = format!("{} {}", content.title, description).to_lowercase();
    let has = |word: &str| {
        haystack
            .split(|c: char| !c.is_alphanumeric())
            .any(|token| token == word)
    };

    let work_type = if ["fix", "bug", "broken", "crash", "regression", "hotfix"]
        .iter()
        .any(|word| has(word))
    {
        "bugfix — the ticket reports something broken"
    } else if ["deploy", "docker", "ci", "pipeline", "infra", "migration"]
        .iter()
        .any(|word| has(word))
    {
        "devops — infrastructure and rollout work"
    } else if ["refactor", "cleanup", "rename", "extract"]
        .iter()
        .any(|word| has(word))
    {
        "refactor — behaviour-preserving rework"
    } else if ["investigate", "spike", "research", "evaluate", "audit"]
        .iter()
        .any(|word| has(word))
    {
        "research — open questions before any code"
    } else if ["documentation", "docs", "readme", "post", "content"]
        .iter()
        .any(|word| has(word))
    {
        "content — writing rather than code"
    } else {
        "feature — new capability for the user"
    };

    let words: Vec<&str> = description
        .split_whitespace()
        .chain(content.title.split_whitespace())
        .collect();
    let scope = words.iter().take(60).copied().collect::<Vec<_>>().join(" ");

    let size_hint = match description.chars().count() {
        0..=199 => SizeHint::Xs,
        200..=599 => SizeHint::S,
        600..=1_499 => SizeHint::M,
        1_500..=3_999 => SizeHint::L,
        _ => SizeHint::Xl,
    };
    let uncertainty = if ["unknown", "maybe", "unclear", "tbd", "risk"]
        .iter()
        .any(|word| has(word))
    {
        Uncertainty::High
    } else if size_hint == SizeHint::Xs {
        Uncertainty::Low
    } else {
        Uncertainty::Medium
    };

    let domain = content
        .project_name
        .clone()
        .unwrap_or_else(|| content.team_key.clone());
    let outcome = format!("{}.", content.title.trim_end_matches('.'));

    Aspects {
        outcome,
        work_type: work_type.to_owned(),
        technical_scope: if scope.is_empty() {
            format!("team {} system", content.team_key)
        } else {
            format!("Systems: {scope}")
        },
        complexity: format!(
            "{} distinct words, {} labels, {} sub-issues; uncertainty {}",
            words.len(),
            content.labels.len(),
            content.children_titles.len(),
            uncertainty.text(),
        ),
        domain: format!("domain {domain}"),
        size_hint,
        uncertainty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(title: &str, description: &str) -> IssueContent {
        IssueContent {
            issue_id: "id".to_owned(),
            identifier: "KFF-1".to_owned(),
            title: title.to_owned(),
            description: Some(description.to_owned()),
            labels: Vec::new(),
            team_key: "KFF".to_owned(),
            project_name: Some("Portal".to_owned()),
            parent_title: None,
            children_titles: Vec::new(),
            linear_estimate: None,
        }
    }

    #[tokio::test]
    async fn fake_extractor_is_deterministic_and_reads_the_text() {
        use crate::AspectExtractor as _;
        let extractor = FakeExtractor::new();
        let issue = content(
            "Fix the export crash",
            "The CSV export is broken for large tenants.",
        );
        let first = extractor.extract(&issue).await.expect("extract");
        let second = extractor.extract(&issue).await.expect("extract again");
        assert_eq!(first, second);
        assert_eq!(extractor.model(), FAKE_EXTRACTOR_MODEL);
        assert!(first.work_type.starts_with("bugfix"));
        assert_eq!(first.domain, "domain Portal");
        assert!(first.outcome.contains("Fix the export crash"));
        assert!(first.technical_scope.contains("CSV"));
    }

    #[tokio::test]
    async fn fake_extractor_size_hint_follows_the_description_length() {
        use crate::AspectExtractor as _;
        let extractor = FakeExtractor::new();
        let short = extractor
            .extract(&content("Tiny", "small"))
            .await
            .expect("extract");
        assert_eq!(short.size_hint, SizeHint::Xs);

        let long = extractor
            .extract(&content("Huge", &"word ".repeat(4_000)))
            .await
            .expect("extract");
        assert_eq!(long.size_hint, SizeHint::Xl);

        let uncertain = extractor
            .extract(&content("Investigate", "the answer is unclear"))
            .await
            .expect("extract");
        assert_eq!(uncertain.uncertainty, Uncertainty::High);
        assert!(uncertain.work_type.starts_with("research"));
    }
}
