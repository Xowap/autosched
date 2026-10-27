//! `autosched estimate show KFF-129`: the aspects, the estimate and the
//! nearest neighbours of one issue (`docs/spec/06-estimation.md` §6).

use std::collections::HashMap;

use autosched_db::repo;
use autosched_db::row::{EmbeddingRow, EstimateAspectRow, EstimateRow};
use sea_orm::DatabaseConnection;

use crate::aspects::{ASPECT_KEYS, TEXT_ASPECTS};
use crate::dataset;
use crate::error::{Error, Result};
use crate::regressor::cosine;

/// How many neighbours `show` reports.
pub const NEIGHBOURS: usize = 10;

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

/// What `estimate show` prints (spec 06 §6).
#[derive(Debug, Clone, PartialEq)]
pub struct ShowReport {
    /// e.g. `KFF-129`.
    pub identifier: String,
    /// Hash of the current issue content.
    pub content_hash: String,
    /// Whether the stored aspects were extracted from that content.
    pub aspects_current: bool,
    /// The stored `(aspect, text)` rows, in spec 06 §1 order.
    pub aspects: Vec<(String, String)>,
    /// The stored estimate.
    pub estimate: Option<EstimateRow>,
    /// The nearest issues, closest first.
    pub neighbours: Vec<Neighbour>,
}

/// The aspects, the estimate and the nearest neighbours of one issue.
///
/// The neighbours are the cosine neighbours of the issue's concatenated
/// normalized aspect embeddings among the other issues that carry the same
/// five embeddings of `embedding_model` — the space the `knn` of spec 06 §5
/// predicts in.
///
/// Fails when the identifier is unknown, or when the issue has no complete
/// set of current aspect embeddings (run `estimate run` first).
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
    let content_hash = issue.content.content_hash();

    let (aspect_rows, embedding_rows) = dataset::grouped_rows(db).await?;
    let rows = aspect_rows.get(&issue.content.issue_id);
    let aspects_current = rows.is_some_and(|rows| {
        rows.len() == ASPECT_KEYS.len() && rows.iter().all(|row| row.content_hash == content_hash)
    });
    let aspects = ordered_aspects(rows.map(Vec::as_slice).unwrap_or(&[]));

    let estimate = repo::estimates::get_estimate(db, &issue.content.issue_id).await?;
    let hours = dataset::worked_hours_split(db).await?;
    let estimates: HashMap<String, f64> = repo::estimates::estimates(db)
        .await?
        .into_iter()
        .map(|row| (row.issue_id, row.hours))
        .collect();

    let target = concatenated(
        embedding_rows.get(&issue.content.issue_id),
        &content_hash,
        embedding_model,
    )?
    .ok_or_else(|| {
        Error::Model(format!(
            "{identifier} has no complete {embedding_model} embeddings; run `autosched estimate run`"
        ))
    })?;

    let mut neighbours = Vec::new();
    for other in &cached {
        if other.content.issue_id == issue.content.issue_id {
            continue;
        }
        let other_hash = other.content.content_hash();
        let Some(candidate) = concatenated(
            embedding_rows.get(&other.content.issue_id),
            &other_hash,
            embedding_model,
        )?
        else {
            continue;
        };
        neighbours.push(Neighbour {
            identifier: other.content.identifier.clone(),
            similarity: cosine(&candidate, &target)?,
            worked_hours: hours.get(&other.content.identifier).copied(),
            estimated_hours: estimates.get(&other.content.issue_id).copied(),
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
        identifier: issue.content.identifier.clone(),
        content_hash,
        aspects_current,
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
/// aspects carry a current vector for `embedding_model`.
fn concatenated(
    rows: Option<&Vec<EmbeddingRow>>,
    content_hash: &str,
    embedding_model: &str,
) -> Result<Option<Vec<f32>>> {
    let Some(rows) = rows else {
        return Ok(None);
    };
    let mut vectors: Vec<f32> = Vec::new();
    for aspect in TEXT_ASPECTS {
        let Some(row) = rows.iter().find(|row| {
            row.aspect == aspect && row.model == embedding_model && row.content_hash == content_hash
        }) else {
            return Ok(None);
        };
        vectors.extend(row.decode()?);
    }
    Ok(Some(vectors))
}
