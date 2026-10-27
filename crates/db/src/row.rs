//! Plain row types returned (and accepted) by the repositories.
//!
//! They mirror the entity columns one to one but depend only on `chrono`
//! types, so callers that do not need sea-orm can stay away from it. The
//! conversions to [`autosched_core`] domain types (`IssueNode`, ...) are
//! added on top of these rows later.

use chrono::NaiveDate;
use sea_orm::entity::prelude::*;

use crate::entity;
use crate::error::Result;

row_dto! {
    /// A cached Linear issue (`issue` table).
    entity::issue::Entity => IssueRow {
        /// Linear UUID.
        id: String,
        /// e.g. `KFF-129`.
        identifier: String,
        title: String,
        description: Option<String>,
        url: String,
        team_key: String,
        project_name: Option<String>,
        state_name: String,
        /// `triage` / `backlog` / `unstarted` / `started` / `completed` / `canceled`.
        state_type: String,
        /// Linear priority: 0 none, 1 urgent, 2 high, 3 medium, 4 low.
        priority: i32,
        linear_estimate: Option<f64>,
        due_date: Option<NaiveDate>,
        /// JSON array of label names.
        labels_json: String,
        parent_id: Option<String>,
        sort_order: f64,
        sub_issue_sort_order: Option<f64>,
        creator_id: Option<String>,
        assignee_id: Option<String>,
        created_at: DateTimeUtc,
        updated_at: DateTimeUtc,
        started_at: Option<DateTimeUtc>,
        completed_at: Option<DateTimeUtc>,
        canceled_at: Option<DateTimeUtc>,
        archived_at: Option<DateTimeUtc>,
        /// Creator or assignee == me (computed at sync).
        is_mine: bool,
        /// Full GraphQL node, for future use.
        raw_json: String,
        synced_at: DateTimeUtc,
    }
}

row_dto! {
    /// A Linear issue relation (`issue_relation` table).
    entity::issue_relation::Entity => IssueRelationRow {
        /// Linear relation UUID.
        id: String,
        /// For `relation_type == "blocks"`, this issue blocks `related_issue_id`.
        issue_id: String,
        related_issue_id: String,
        /// `blocks` / `duplicate` / `related`.
        relation_type: String,
    }
}

row_dto! {
    /// A work bucket (`bucket` table).
    entity::bucket::Entity => BucketRow {
        id: i32,
        /// `None` = child of the implicit root.
        parent_id: Option<i32>,
        name: String,
        /// `0..=1000`; `0` kills the bucket.
        weight: i32,
        /// Order among siblings.
        position: f64,
        created_at: DateTimeUtc,
        updated_at: DateTimeUtc,
    }
}

row_dto! {
    /// A placement of a work sequence (root issue) in a bucket.
    entity::placement::Entity => PlacementRow {
        /// Root issue of the work sequence.
        issue_id: String,
        /// `None` = implicit root bucket.
        bucket_id: Option<i32>,
        /// Order among the siblings of a bucket.
        position: f64,
        placed_at: DateTimeUtc,
    }
}

row_dto! {
    /// A discarded work sequence.
    entity::discard::Entity => DiscardRow {
        /// Root issue of the discarded work sequence.
        issue_id: String,
        discarded_at: DateTimeUtc,
        reason: Option<String>,
    }
}

row_dto! {
    /// A raw work report event (`work_event` table, append-only).
    entity::work_event::Entity => WorkEventRow {
        /// `<machine>:<event_id>`.
        id: String,
        machine: String,
        /// `marker` / `activity` / `end`.
        kind: String,
        ts: DateTimeUtc,
        session_id: String,
        parent_session_id: Option<String>,
        /// Issue identifier, for `marker` events.
        ticket: Option<String>,
        /// `user` / `assistant`, for `activity` events.
        role: Option<String>,
        /// Marker source.
        source: Option<String>,
        confidence: Option<f64>,
        /// The whole JSON line.
        payload_json: String,
    }
}

row_dto! {
    /// A derived work interval (`work_interval` table).
    entity::work_interval::Entity => WorkIntervalRow {
        id: i32,
        ticket: String,
        start: DateTimeUtc,
        end: DateTimeUtc,
        machine: String,
        session_id: String,
        computed_at: DateTimeUtc,
    }
}

row_dto! {
    /// An ingestion cursor for one source (`ingest_cursor` table).
    entity::ingest_cursor::Entity => IngestCursorRow {
        /// e.g. `local`, `remote:laptop`, `file:<path>`.
        source: String,
        /// Opaque: per-file byte offsets as JSON.
        position: String,
        updated_at: DateTimeUtc,
    }
}

row_dto! {
    /// An extracted text aspect of an issue (`estimate_aspect` table).
    entity::estimate_aspect::Entity => EstimateAspectRow {
        issue_id: String,
        /// `title` / `description` / `size_hint` / `uncertainty` / ...
        aspect: String,
        text: String,
        /// Hash of the issue content the text was derived from.
        content_hash: String,
        model: String,
        created_at: DateTimeUtc,
    }
}

row_dto! {
    /// A vector for one issue aspect (`embedding` table).
    entity::embedding::Entity => EmbeddingRow {
        issue_id: String,
        aspect: String,
        model: String,
        dim: i32,
        /// Little-endian `f32`s; see [`crate::vector`] to encode/decode.
        vector: Vec<u8>,
        content_hash: String,
    }
}

impl EmbeddingRow {
    /// Build a row from an in-memory vector, encoding it as little-endian
    /// `f32`s and deriving `dim` from its length.
    pub fn from_vector(
        issue_id: impl Into<String>,
        aspect: impl Into<String>,
        model: impl Into<String>,
        vector: &[f32],
        content_hash: impl Into<String>,
    ) -> Self {
        Self {
            issue_id: issue_id.into(),
            aspect: aspect.into(),
            model: model.into(),
            dim: vector.len() as i32,
            vector: crate::vector::encode_f32_le(vector),
            content_hash: content_hash.into(),
        }
    }

    /// Decode [`Self::vector`] into `f32`s.
    pub fn decode(&self) -> Result<Vec<f32>> {
        crate::vector::decode_f32_le(&self.vector)
    }
}

row_dto! {
    /// A predicted estimate for an issue (`estimate` table).
    entity::estimate::Entity => EstimateRow {
        issue_id: String,
        hours: f64,
        p10: f64,
        p90: f64,
        model_version: String,
        /// `gbm` / `knn` / `prior`.
        method: String,
        created_at: DateTimeUtc,
    }
}

row_dto! {
    /// A serialized trained model (`model_artifact` table).
    entity::model_artifact::Entity => ModelArtifactRow {
        version: String,
        kind: String,
        blob: Vec<u8>,
        metrics_json: String,
        trained_at: DateTimeUtc,
        n_samples: i32,
        is_active: bool,
    }
}

row_dto! {
    /// A key/value setting (`setting` table).
    entity::setting::Entity => SettingRow {
        key: String,
        value_json: String,
    }
}

/// Every cached issue plus every relation, as loaded from the database.
///
/// This is the raw input for `autosched_core`'s graph builder; the conversion
/// into `IssueGraph` lives with the core types.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IssueGraphData {
    /// All cached issues.
    pub issues: Vec<IssueRow>,
    /// All cached relations.
    pub relations: Vec<IssueRelationRow>,
}
