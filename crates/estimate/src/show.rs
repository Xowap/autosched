//! The aspects, the estimate and the nearest neighbours of one issue, for the
//! issue details of Triage / Work buckets (`docs/spec/06-estimation.md` §6).

use std::collections::HashMap;

use autosched_db::repo;
use autosched_db::row::{EmbeddingRow, EstimateAspectRow, EstimateRow};
use sea_orm::DatabaseConnection;

use crate::aspects::{ASPECT_KEYS, TEXT_ASPECTS};
use crate::dataset;
use crate::embedder::text_hash;
use crate::error::{Error, Result};
use crate::regressor::cosine;

/// How many neighbours [`show`] reports.
const NEIGHBOURS: usize = 10;

/// One nearest neighbour of the shown issue.
#[derive(Debug, Clone, PartialEq)]
pub struct Neighbour {
    /// e.g. `KFF-130`.
    pub identifier: String,
    /// Cosine similarity of the concatenated aspect embeddings.
    pub similarity: f64,
    /// Worked hours, when the ticket has intervals.
    pub worked_hours: Option<f64>,
    /// The stored estimate, when the pipeline produced one.
    pub estimated_hours: Option<f64>,
}

/// What the issue details show for one issue (spec 06 §6): its aspects, its
/// estimate and the tickets the model would learn the most from.
#[derive(Debug, Clone, PartialEq)]
pub struct ShowReport {
    /// The stored `(aspect, text)` rows, in spec 06 §1 order; empty when the
    /// issue has not been extracted yet.
    pub aspects: Vec<(String, String)>,
    /// The stored estimate, when the pipeline produced one.
    pub estimate: Option<EstimateRow>,
    /// The nearest issues, closest first.
    pub neighbours: Vec<Neighbour>,
}

/// The aspects, the estimate and the nearest neighbours of one issue.
///
/// The neighbours are the cosine neighbours of the issue's concatenated
/// normalized aspect embeddings among the other issues that carry the same
/// five vectors for `embedding_model` — the space the `knn` of spec 06 §5
/// predicts in.
///
/// Fails when the identifier is unknown, or when the issue has no complete
/// set of vectors current for its aspect texts (the estimation job has not run
/// for it yet).
pub async fn show(
    db: &DatabaseConnection,
    identifier: &str,
    embedding_model: &str,
) -> Result<ShowReport> {
    let cached = dataset::all_cached_issues(db).await?;
    let issue = cached
        .iter()
        .find(|issue| issue.content.identifier == identifier)
        .ok_or_else(|| Error::Model(format!("unknown issue {identifier}")))?;

    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;
    let aspects = ordered_aspects(
        aspect_rows
            .get(&issue.content.issue_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    );

    let estimates: HashMap<String, EstimateRow> = repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|row| (row.issue_id.clone(), row))
        .collect();
    let estimate = estimates.get(&issue.content.issue_id).cloned();
    let hours = dataset::worked_hours_split(db).await?;

    let target = concatenated(
        embedding_rows.get(&issue.content.issue_id),
        &aspects,
        embedding_model,
    )?
    .ok_or_else(|| {
        Error::Model(format!(
            "{identifier} has no complete {embedding_model} vectors for its aspect texts; \
             run the estimation job first"
        ))
    })?;

    let mut neighbours = Vec::new();
    for other in &cached {
        if other.content.issue_id == issue.content.issue_id {
            continue;
        }
        let other_rows = aspect_rows.get(&other.content.issue_id);
        let other_aspects = ordered_aspects(other_rows.map(Vec::as_slice).unwrap_or(&[]));
        let Some(candidate) = concatenated(
            embedding_rows.get(&other.content.issue_id),
            &other_aspects,
            embedding_model,
        )?
        else {
            continue;
        };
        neighbours.push(Neighbour {
            identifier: other.content.identifier.clone(),
            similarity: cosine(&candidate, &target)?,
            worked_hours: hours.get(&other.content.identifier).copied(),
            estimated_hours: estimates.get(&other.content.issue_id).map(|row| row.hours),
        });
    }
    neighbours.sort_by(|a, b| {
        b.similarity
            .partial_cmp(&a.similarity)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.identifier.cmp(&b.identifier))
    });
    neighbours.truncate(NEIGHBOURS);

    Ok(ShowReport {
        aspects,
        estimate,
        neighbours,
    })
}

/// The stored aspect rows, in spec 06 §1 order.
fn ordered_aspects(rows: &[EstimateAspectRow]) -> Vec<(String, String)> {
    ASPECT_KEYS
        .iter()
        .filter_map(|key| {
            rows.iter()
                .find(|row| row.aspect == *key)
                .map(|row| (row.aspect.clone(), row.text.clone()))
        })
        .collect()
}

/// The concatenated aspect embeddings of one issue, when all five text
/// aspects carry a vector for the text of `aspects` (spec 06 §0).
fn concatenated(
    rows: Option<&Vec<EmbeddingRow>>,
    aspects: &[(String, String)],
    embedding_model: &str,
) -> Result<Option<Vec<f32>>> {
    let Some(rows) = rows else {
        return Ok(None);
    };
    let mut vectors: Vec<f32> = Vec::new();
    for aspect in TEXT_ASPECTS {
        let Some(text) = aspects
            .iter()
            .find(|(key, _)| key == aspect)
            .map(|(_, text)| text)
        else {
            return Ok(None);
        };
        let hash = text_hash(text);
        let Some(row) = rows.iter().find(|row| {
            row.aspect == aspect && row.model == embedding_model && row.text_hash == hash
        }) else {
            return Ok(None);
        };
        vectors.extend(row.decode()?);
    }
    Ok(Some(vectors))
}
