//! Shared helpers for the `autosched-db` integration tests.
#![allow(dead_code)]

use autosched_core::worklog::{EventKind, MarkerSource, Role, WorkEvent, WorkInterval};
use autosched_db::row::{
    EmbeddingRow, EstimateAspectRow, EstimateRow, IssueRelationRow, IssueRow, ModelArtifactRow,
};
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};

/// A fixed timestamp: `at(seconds)` counts from the Unix epoch.
pub fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).expect("valid timestamp")
}

/// The "now" used by most tests (2027-01-01T00:00:00Z-ish, deterministic).
pub fn now() -> DateTime<Utc> {
    at(1_800_000_000)
}

/// An issue row with sensible defaults; override fields directly.
pub fn issue(id: &str, identifier: &str) -> IssueRow {
    let team_key = identifier
        .split('-')
        .next()
        .unwrap_or(identifier)
        .to_owned();
    IssueRow {
        id: id.to_owned(),
        identifier: identifier.to_owned(),
        title: format!("Issue {identifier}"),
        description: None,
        url: format!("https://linear.app/acme/issue/{identifier}"),
        team_key,
        project_name: None,
        state_name: "Todo".to_owned(),
        state_id: None,
        state_type: "unstarted".to_owned(),
        priority: 3,
        linear_estimate: None,
        due_date: None,
        labels_json: "[]".to_owned(),
        parent_id: None,
        sort_order: 1.0,
        sub_issue_sort_order: None,
        creator_id: Some("user-me".to_owned()),
        assignee_id: Some("user-me".to_owned()),
        created_at: at(0),
        updated_at: at(0),
        started_at: None,
        completed_at: None,
        canceled_at: None,
        archived_at: None,
        is_mine: true,
        account_id: None,
        raw_json: "{}".to_owned(),
        synced_at: at(0),
    }
}

/// A relation row of type `blocks`: `issue_id` blocks `related_issue_id`.
pub fn blocks(id: &str, issue_id: &str, blocked_id: &str) -> IssueRelationRow {
    IssueRelationRow {
        id: id.to_owned(),
        issue_id: issue_id.to_owned(),
        related_issue_id: blocked_id.to_owned(),
        relation_type: "blocks".to_owned(),
    }
}

/// A work event of the JSONL contract (docs/spec/05-work-reports.md §1); the
/// kind-specific fields are filled in where they are meaningful.
pub fn work_event(machine: &str, id: &str, kind: EventKind, ts: DateTime<Utc>) -> WorkEvent {
    WorkEvent {
        v: autosched_core::worklog::WORK_EVENT_VERSION,
        id: id.to_owned(),
        kind,
        ts,
        machine: machine.to_owned(),
        session_id: "ses_1".to_owned(),
        parent_session_id: None,
        directory: Some("/home/remys/dev/x".to_owned()),
        role: (kind == EventKind::Activity).then_some(Role::User),
        message_id: Some(format!("msg-{id}")),
        ticket: Some("KFF-1".to_owned()),
        source: (kind == EventKind::Marker).then_some(MarkerSource::LinearTool),
        confidence: (kind == EventKind::Marker).then_some(0.9),
        evidence: None,
    }
}

/// A derived work interval (the row id and `computed_at` are the database's).
pub fn interval(ticket: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> WorkInterval {
    WorkInterval {
        ticket: ticket.to_owned(),
        start,
        end,
        session_id: "ses_1".to_owned(),
        machine: "zbook".to_owned(),
    }
}

/// An `estimate` row.
pub fn estimate(issue_id: &str, hours: f64) -> EstimateRow {
    EstimateRow {
        issue_id: issue_id.to_owned(),
        hours,
        p10: hours * 0.5,
        p90: hours * 2.0,
        model_version: "v1".to_owned(),
        method: "prior".to_owned(),
        content_hash: "hash-1".to_owned(),
        created_at: now(),
    }
}

/// An `estimate_aspect` row.
pub fn aspect(issue_id: &str, name: &str, text: &str) -> EstimateAspectRow {
    EstimateAspectRow {
        issue_id: issue_id.to_owned(),
        aspect: name.to_owned(),
        text: text.to_owned(),
        content_hash: "hash-1".to_owned(),
        model: "deepseek/deepseek-v4.1-flash".to_owned(),
        created_at: now(),
    }
}

/// An `embedding` row built from `f32`s.
pub fn embedding(issue_id: &str, name: &str, vector: &[f32]) -> EmbeddingRow {
    EmbeddingRow::from_vector(
        issue_id,
        name,
        "qwen/qwen3-embedding-8b",
        vector,
        "hash-1",
        "text-hash-1",
    )
}

/// A `model_artifact` row.
pub fn artifact(version: &str, is_active: bool) -> ModelArtifactRow {
    ModelArtifactRow {
        version: version.to_owned(),
        kind: "gbm".to_owned(),
        blob: vec![1, 2, 3],
        metrics_json: r#"{"mae":1.2}"#.to_owned(),
        trained_at: now(),
        n_samples: 42,
        is_active,
    }
}

/// Run a raw SQL query and return the rows.
pub async fn raw(db: &impl ConnectionTrait, sql: &str) -> Vec<QueryResult> {
    db.query_all_raw(Statement::from_string(DbBackend::Sqlite, sql.to_owned()))
        .await
        .expect("raw query")
}

/// Run a raw SQL statement (DDL/DML).
pub async fn raw_exec(db: &impl ConnectionTrait, sql: &str) -> Result<u64, sea_orm::DbErr> {
    db.execute_unprepared(sql)
        .await
        .map(|result| result.rows_affected())
}

/// Value of a `PRAGMA`, as text. Pragmas return a single column whose name
/// varies (`journal_mode`, `timeout`, ...), sometimes as text, sometimes as
/// an integer.
pub async fn pragma(db: &impl ConnectionTrait, name: &str) -> String {
    let row = raw(db, &format!("PRAGMA {name}"))
        .await
        .into_iter()
        .next()
        .expect("a pragma returns one row");
    if let Ok(text) = row.try_get_by_index::<String>(0) {
        return text;
    }
    row.try_get_by_index::<i64>(0)
        .expect("pragma value is text or an integer")
        .to_string()
}

/// Names of the user tables in the database, sorted.
pub async fn table_names(db: &impl ConnectionTrait) -> Vec<String> {
    raw(
        db,
        "SELECT name FROM sqlite_master WHERE type = 'table' \
         AND name NOT LIKE 'sqlite_%' AND name <> 'seaql_migrations' ORDER BY name",
    )
    .await
    .iter()
    .map(|row| row.try_get::<String>("", "name").expect("table name"))
    .collect()
}

/// Column names of `table`, in declaration order.
pub async fn column_names(db: &impl ConnectionTrait, table: &str) -> Vec<String> {
    raw(db, &format!("PRAGMA table_info(\"{table}\")"))
        .await
        .iter()
        .map(|row| row.try_get::<String>("", "name").expect("column name"))
        .collect()
}
