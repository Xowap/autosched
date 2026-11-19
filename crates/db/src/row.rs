//! Plain row types returned (and accepted) by the repositories.
//!
//! They mirror the entity columns one to one but depend only on `chrono`
//! types, so callers that do not need sea-orm can stay away from it. Types
//! that exist in `autosched-core` ([`autosched_core::issue::IssueNode`],
//! `WorkEvent`, `WorkInterval`) are *not* mirrored: the repositories take and
//! return the core types and convert here.

use autosched_core::issue::{IssueNode, StateType};
use chrono::NaiveDate;
use sea_orm::entity::prelude::*;

use crate::entity;
use crate::error::{Error, Result};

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
        /// Linear UUID of the workflow state (spec 02 §Mutations).
        state_id: Option<String>,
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
        /// Creator or assignee == the account's viewer (computed at sync).
        is_mine: bool,
        /// The Linear account this issue came from (spec 13).
        account_id: Option<i32>,
        /// Full GraphQL node, for future use.
        raw_json: String,
        synced_at: DateTimeUtc,
    }
}

impl IssueRow {
    /// The issue-graph node of `autosched-core` (spec 03).
    ///
    /// Fails on a row the sync should never have written: an unknown
    /// `state_type` ([`Error::UnknownStateType`]), a priority outside Linear's
    /// `0..=4` ([`Error::InvalidPriority`]) or a `labels_json` that is not a
    /// JSON array of strings ([`Error::Json`]).
    pub fn to_issue_node(&self) -> Result<IssueNode> {
        Ok(IssueNode {
            id: self.id.clone(),
            identifier: self.identifier.clone(),
            title: self.title.clone(),
            url: self.url.clone(),
            state_type: self.state_type()?,
            state_name: self.state_name.clone(),
            priority: u8::try_from(self.priority)
                .ok()
                .filter(|priority| *priority <= 4)
                .ok_or_else(|| Error::InvalidPriority {
                    id: self.id.clone(),
                    priority: self.priority,
                })?,
            due_date: self.due_date,
            labels: serde_json::from_str(&self.labels_json)?,
            parent_id: self.parent_id.clone(),
            sub_issue_sort_order: self.sub_issue_sort_order,
            sort_order: self.sort_order,
            assignee_id: self.assignee_id.clone(),
            creator_id: self.creator_id.clone(),
            is_mine: self.is_mine,
            archived: self.archived_at.is_some(),
            closed_at: self.completed_at.or(self.canceled_at),
            created_at: self.created_at,
        })
    }

    /// `state_type` column as the core enum, parsed through its serde
    /// representation (`docs/spec/01-data-model.md` `issue.state_type`).
    fn state_type(&self) -> Result<StateType> {
        serde_json::from_value(serde_json::Value::String(self.state_type.clone())).map_err(|_| {
            Error::UnknownStateType {
                id: self.id.clone(),
                state_type: self.state_type.clone(),
            }
        })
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
    /// A ticket deferred to the next working morning (`snooze` table).
    entity::snooze::Entity => SnoozeRow {
        /// The snoozed issue (a ticket, not necessarily a sequence root).
        issue_id: String,
        /// When the snooze ends (the next working day's start).
        until: DateTimeUtc,
        /// When it was set.
        snoozed_at: DateTimeUtc,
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
        /// Extraction key of the issue the text came from.
        content_hash: String,
        /// `sha256` of the embedded text (spec 06 §0).
        text_hash: String,
    }
}

impl EmbeddingRow {
    /// Build a row from an in-memory vector, encoding it as little-endian
    /// `f32`s and deriving `dim` from its length.
    ///
    /// `text_hash` is the `sha256` of the text the vector was made from
    /// (`autosched_estimate::text_hash`), the key identical texts share.
    pub fn from_vector(
        issue_id: impl Into<String>,
        aspect: impl Into<String>,
        model: impl Into<String>,
        vector: &[f32],
        content_hash: impl Into<String>,
        text_hash: impl Into<String>,
    ) -> Self {
        Self {
            issue_id: issue_id.into(),
            aspect: aspect.into(),
            model: model.into(),
            dim: vector.len() as i32,
            vector: crate::vector::encode_f32_le(vector),
            content_hash: content_hash.into(),
            text_hash: text_hash.into(),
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
        /// Extraction key of the content the prediction was computed from
        /// (spec 06 §0); empty means "recompute".
        content_hash: String,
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
    /// A connected Linear workspace (`linear_account` table,
    /// `docs/spec/13-multi-account.md`).
    entity::linear_account::Entity => LinearAccountRow {
        /// Row id; the keyring name of the API key is `linear/<id>`.
        id: i32,
        /// Display name the user gave the account.
        name: String,
        /// Whether sync runs for this account.
        enabled: bool,
        /// GraphQL endpoint.
        base_url: String,
        /// Linear workspace UUID, once known.
        workspace_id: Option<String>,
        /// Linear `organization.urlKey`, once known.
        workspace_url_key: Option<String>,
        /// Linear UUID of the account's viewer.
        viewer_id: Option<String>,
        /// Display name of the account's viewer.
        viewer_name: Option<String>,
        created_at: DateTimeUtc,
    }
}

row_dto! {
    /// A connected Everhour account (`everhour_account` table,
    /// `docs/spec/13-multi-account.md`).
    entity::everhour_account::Entity => EverhourAccountRow {
        /// Row id; the keyring name of the API key is `everhour/<id>`.
        id: i32,
        /// Display name the user gave the account.
        name: String,
        /// Whether export runs for this account.
        enabled: bool,
        /// REST endpoint.
        base_url: String,
        /// Everhour user id, from the `users/me` endpoint.
        user_id: Option<String>,
        /// Everhour user name, from the `users/me` endpoint.
        user_name: Option<String>,
        created_at: DateTimeUtc,
    }
}

row_dto! {
    /// One execution of one job (`job_run` table,
    /// `docs/spec/12-application.md` §3).
    entity::job_run::Entity => JobRunRow {
        id: i32,
        /// Stable job name ([`crate::repo::jobs`] takes it as a string so the
        /// database layer does not depend on the app's job list).
        job: String,
        /// `schedule` / `manual` / `startup` / `settings`.
        trigger: String,
        /// `running` / `ok` / `error`.
        status: String,
        started_at: DateTimeUtc,
        finished_at: Option<DateTimeUtc>,
        /// One-line summary, as the job reported it (`{"text": …}`).
        summary_json: Option<String>,
        /// Every `source()` level of a failed run, formatted.
        error_chain: Option<String>,
    }
}

impl JobRunRow {
    /// The hint of `docs/spec/12-application.md` §4 stored with a failed run,
    /// when the failure is one the application knows how to fix.
    pub fn hint(&self) -> Option<String> {
        let json = self.summary_json.as_deref()?;
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        value.get("hint")?.as_str().map(str::to_owned)
    }

    /// The run's duration, once it finished.
    pub fn duration(&self) -> Option<chrono::TimeDelta> {
        self.finished_at.map(|finished| finished - self.started_at)
    }

    /// The one-line summary of the run, or `None` when it has none.
    pub fn summary(&self) -> Option<String> {
        let json = self.summary_json.as_deref()?;
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        value.get("text")?.as_str().map(str::to_owned)
    }

    /// Whether the run is still recorded as running.
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }
}

row_dto! {
    /// One `tracing` event of the app (`log_entry` table,
    /// `docs/spec/12-application.md` §3).
    entity::log_entry::Entity => LogEntryRow {
        id: i32,
        ts: DateTimeUtc,
        /// `ERROR` / `WARN` / `INFO`.
        level: String,
        target: String,
        message: String,
        /// The run the line belongs to; `None` outside a run.
        job_run_id: Option<i32>,
    }
}
