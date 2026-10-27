//! The `tracing` events of the app, in SQLite (`docs/spec/12-application.md`
//! §3).
//!
//! [`SqliteLogs`] is a `tracing_subscriber::Layer`: every `INFO`+ event of the
//! app's own crates (`autosched_*`) is written to `log_entry`, with the
//! `job_run_id` of the run whose span emitted it — that is what Activity shows
//! under a selected run.
//!
//! Logging never blocks. The layer only formats the event and hands it to a
//! channel; [`LogWriter`] drains it on the tokio runtime in batches, writes
//! them in one transaction and keeps the ring buffer of [`KEEP`] lines. A full
//! channel is impossible (it is unbounded), a dead writer is not: if the writer
//! task is gone the layer drops the line rather than panicking inside the
//! logging path.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use autosched_core::clock::Clock;
use autosched_db::repo::logs::{self, Level, NewEntry};
use sea_orm::DatabaseConnection;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::span::Attributes;
use tracing::{Event, Id, Level as TracingLevel, Metadata, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

/// Target prefix of this application's crates (`autosched_app`,
/// `autosched_db`, `autosched_linear`, …).
const OURS: &str = "autosched";

/// How many lines one drain writes at once.
const BATCH: usize = 256;

/// How many lines the Activity page can show (spec 12 §3).
pub const KEEP: u64 = logs::KEEP;

/// The `tracing` layer that writes the app's events to `log_entry`.
pub struct SqliteLogs {
    clock: Arc<dyn Clock>,
    entries: mpsc::UnboundedSender<NewEntry>,
    /// `job_run_id` of every live span that carries one, keyed by span id: the
    /// layer cannot read a span's fields on the way out, so it reads them when
    /// the span is created.
    runs: Mutex<HashMap<Id, i32>>,
}

impl SqliteLogs {
    /// The layer and the writer that drains it.
    ///
    /// The layer goes to the `tracing` subscriber (which owns it); the writer
    /// is spawned on the runtime.
    pub fn new(clock: Arc<dyn Clock>) -> (Self, LogWriter) {
        let (entries, receiver) = mpsc::unbounded_channel();
        let layer = Self {
            clock,
            entries,
            runs: Mutex::new(HashMap::new()),
        };
        (layer, LogWriter { receiver })
    }

    /// Whether an event is one this layer stores: ours, `INFO` and above.
    fn is_ours(metadata: &Metadata<'_>) -> bool {
        let target = metadata.target();
        let ours = target == OURS
            || target
                .strip_prefix(OURS)
                .is_some_and(|rest| rest.starts_with('_'));
        ours && *metadata.level() <= TracingLevel::INFO
    }

    /// Record the line, if the writer is still there.
    fn send(&self, entry: NewEntry) {
        if self.entries.send(entry).is_err() {
            // The writer task ended (the process is shutting down): a lost log
            // line must never fail the work that emitted it.
        }
    }

    /// The `job_run_id` of the innermost live span, when there is one.
    fn current_run(
        &self,
        ctx: &Context<'_, impl Subscriber + for<'a> LookupSpan<'a>>,
    ) -> Option<i32> {
        let id = ctx.current_span().id()?.clone();
        let runs = self.runs.lock().expect("the runs lock is not poisoned");
        runs.get(&id).copied()
    }
}

impl<S> Layer<S> for SqliteLogs
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        Self::is_ours(metadata)
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        // The layer stores `INFO`+ of our crates; `tracing_subscriber` uses
        // this to skip building the events it cannot want.
        Some(LevelFilter::INFO)
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        // Only the spans of the runner carry a run id; the rest never match.
        if attrs.metadata().fields().field("job_run_id").is_none() {
            return;
        }
        let mut visitor = RunIdVisitor { job_run_id: None };
        attrs.record(&mut visitor);
        if let Some(run_id) = visitor.job_run_id {
            let mut runs = self.runs.lock().expect("the runs lock is not poisoned");
            runs.insert(id.clone(), run_id);
        }
    }

    fn on_close(&self, id: Id, _ctx: Context<'_, S>) {
        let mut runs = self.runs.lock().expect("the runs lock is not poisoned");
        runs.remove(&id);
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if !Self::is_ours(event.metadata()) {
            return;
        }
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let Some(level) = Level::ALL
            .into_iter()
            .find(|level| level.key() == event.metadata().level().as_str())
        else {
            return;
        };
        let entry = NewEntry::new(
            self.clock.now(),
            level,
            event.metadata().target(),
            visitor.message,
            self.current_run(&ctx),
        );
        self.send(entry);
    }
}

/// Reads the `job_run_id` of a span being created.
struct RunIdVisitor {
    job_run_id: Option<i32>,
}

impl Visit for RunIdVisitor {
    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "job_run_id" {
            self.job_run_id = i32::try_from(value).ok();
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "job_run_id" {
            self.job_run_id = i32::try_from(value).ok();
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "job_run_id" {
            self.job_run_id = format!("{value:?}").parse().ok();
        }
    }
}

/// Formats one event the way the Activity page reads it: the message, then
/// every other field as `key=value`.
#[derive(Default)]
struct MessageVisitor {
    message: String,
}

impl MessageVisitor {
    /// Append one field.
    fn push(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message.push_str(&value);
        } else {
            self.message.push(' ');
            self.message.push_str(field.name());
            self.message.push('=');
            self.message.push_str(&value);
        }
    }
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.push(field, value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, value.to_string());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, value.to_string());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.push(field, value.to_string());
    }
}

/// Drains the layer into SQLite.
pub struct LogWriter {
    receiver: mpsc::UnboundedReceiver<NewEntry>,
}

impl LogWriter {
    /// Write what the layer captures into `db` until the layer is dropped, in
    /// batches, keeping the last [`KEEP`] lines.
    pub async fn run(mut self, db: DatabaseConnection) {
        // A batch is written as it arrives; the prune runs with it so the ring
        // buffer never lags more than one batch behind.
        let mut batch: Vec<NewEntry> = Vec::with_capacity(BATCH);
        while let Some(entry) = self.receiver.recv().await {
            batch.push(entry);
            while batch.len() < BATCH {
                match self.receiver.try_recv() {
                    Ok(entry) => batch.push(entry),
                    Err(_) => break,
                }
            }

            if let Err(error) = logs::insert(&db, &batch).await {
                // The database is the app's own; a write that fails here is
                // logged to stderr through the `fmt` layer, never swallowed
                // into another database write.
                eprintln!("autosched: cannot store {} log lines: {error}", batch.len());
            } else if let Err(error) = logs::prune(&db, KEEP).await {
                eprintln!("autosched: cannot prune the log: {error}");
            }
            batch.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use autosched_core::clock::FixedClock;
    use autosched_db::repo::logs::LogFilter;
    use autosched_db::row::LogEntryRow;
    use chrono::{TimeZone as _, Utc};
    use tracing_subscriber::layer::SubscriberExt as _;

    fn fixed_clock() -> Arc<dyn Clock> {
        Arc::new(FixedClock::new(
            Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
                .single()
                .unwrap(),
        ))
    }

    /// Run `body` with the layer installed, and return the lines it stored.
    async fn capture(db: &DatabaseConnection, body: impl FnOnce()) -> Vec<LogEntryRow> {
        let (layer, writer) = SqliteLogs::new(fixed_clock());
        let writer_task = tokio::spawn(writer.run(db.clone()));
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), body);

        // The writer drains on the runtime: wait for it, with a deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let stored = logs::list(db, &LogFilter::new()).await.unwrap();
            if !stored.is_empty() {
                writer_task.abort();
                return stored;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never stored the captured lines"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn it_stores_the_apps_own_events_with_their_fields() {
        let db = autosched_db::testing::memory_db().await;

        let stored = capture(&db, || {
            tracing::info!(files = 3, "ingested the work reports");
            tracing::error!(error = %"boom", "the sync failed");
            tracing::debug!("nothing to see");
            // Another crate's event is not ours to store.
            tracing::info!(target: "reqwest::connect", "connecting");
        })
        .await;

        assert_eq!(stored.len(), 2, "INFO+ of the app's crates only");
        assert_eq!(stored[0].level, "ERROR", "newest first");
        assert_eq!(stored[0].message, "the sync failed error=boom");
        assert_eq!(stored[1].level, "INFO");
        assert_eq!(stored[1].message, "ingested the work reports files=3");
        assert_eq!(stored[1].ts, fixed_clock().now());
        assert_eq!(stored[0].job_run_id, None);
    }

    #[tokio::test]
    async fn an_event_inside_a_run_span_carries_its_run() {
        let db = autosched_db::testing::memory_db().await;

        let stored = capture(&db, || {
            {
                let span = tracing::info_span!("run", job_run_id = 7_i64, job = "backup");
                let _entered = span.enter();
                tracing::warn!("shipping failed");
            }
            // The span is closed: an event after it is not part of run 7.
            tracing::info!("outside any run");
        })
        .await;

        assert_eq!(stored.len(), 2);
        let inside = logs::list(&db, &LogFilter::new().job_run_id(7))
            .await
            .unwrap();
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].message, "shipping failed");
        let outside = logs::list(&db, &LogFilter::new().search("outside"))
            .await
            .unwrap();
        assert_eq!(outside[0].job_run_id, None);
    }
}
