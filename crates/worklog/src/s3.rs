//! S3 live-event ingestion (spec 05 §5).
//!
//! The live plugin of plugin ≥ 0.2.0 does not write a file on the machine: it
//! uploads one object per minute of activity under the **backup** bucket and
//! prefix (spec 05 §1, §3a), so a machine reachable by no shell still reports.
//! This module is the reader of that side: it discovers the machines by
//! listing `<prefix>/work-reports/` with a delimiter, then per machine reads
//! the objects under `<prefix>/work-reports/<machine>/live/` that its cursor
//! did not cover.
//!
//! Object keys are `<YYYY>/<MM>/<DD>/<HH>/<UTC YYYYMMDDTHHMMSS.mmmZ>-<pid>-<n>.jsonl`,
//! the folders being the zero-padded UTC hour of the object's stamp, taken when
//! the upload *starts* (spec 05 §1, §3a): keys of one machine therefore grow
//! with that machine's clock even when a backlog is uploaded late, and
//! lexicographic order is time order. The per-machine cursor
//! `ingest_cursor["s3:<machine>"]` is the timestamp of the newest key ingested;
//! a run lists the objects **after** the key head (folders and stamp) of
//! `cursor − 10 min`, an overlap that covers two OpenCode processes of one
//! machine and in-flight `PUT`s. Objects are immutable, so they are read whole
//! (`GET`) and re-read events are deduped by id — and never counted as
//! ingested. The listing recurses under `<machine>/live/`, so the hour folders
//! do not change which objects a run sees.
//!
//! The store is a [`object_store::ObjectStore`] injected by the caller: the
//! app builds the backup's `AmazonS3`, tests use `InMemory`. Nothing here reads
//! the environment or the keyring.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use futures::TryStreamExt as _;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectMeta, ObjectStore, ObjectStoreExt as _};
use sea_orm::DatabaseConnection;

use autosched_core::worklog::WorkEvent;

use crate::error::Result;
use crate::jsonl;

/// Prefix of the `ingest_cursor.source` of a machine's S3 live events
/// (spec 01: `s3:<machine>`).
const S3_SOURCE_PREFIX: &str = "s3:";

/// The directory the work reports live under in the bucket, under the backup
/// prefix (spec 05 §1).
const WORK_REPORTS_DIR: &str = "work-reports";

/// The live-event directory of one machine (spec 05 §1).
const LIVE_DIR: &str = "live";

/// How far back of the cursor a run lists, to cover two OpenCode processes of
/// one machine and in-flight `PUT`s (spec 05 §5: the 10-minute overlap).
const OVERLAP_MINUTES: i64 = 10;

/// The `ingest_cursor.source` of one machine's live events (spec 01).
fn s3_source(machine: &str) -> String {
    format!("{S3_SOURCE_PREFIX}{machine}")
}

/// What one S3 live-event ingestion run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct S3IngestSummary {
    /// Names of the machines that had at least one new object, sorted: a caller
    /// counts them across the other report sources without counting one machine
    /// twice (spec 05 §5).
    pub machines: Vec<String>,
    /// Objects read.
    pub objects: usize,
    /// Bytes read.
    pub bytes: u64,
    /// Complete lines read, valid or not.
    pub lines: usize,
    /// Lines that were not valid events.
    pub invalid: usize,
    /// Events **written** to `work_event`: new rows plus the ones whose
    /// confidence was upgraded. A re-read of the overlap window writes nothing
    /// and is not counted (spec 05 §5).
    pub events: usize,
}

/// Ingest every machine's live events under `<prefix>/work-reports/`
/// (spec 05 §5).
///
/// `store` is the backup's S3 client, `prefix` the backup prefix of the stored
/// settings — the same value the plugin writes its credentials file with.
/// Store errors are returned (the bucket is either reachable or the job
/// reports why it is not); a line that is not an event is counted and skipped
/// like everywhere else in ingestion.
pub async fn ingest_s3(
    db: &DatabaseConnection,
    store: &dyn ObjectStore,
    prefix: &str,
    now: DateTime<Utc>,
) -> Result<S3IngestSummary> {
    let work_reports = work_reports_root(prefix);
    let machines = discover_machines(store, &work_reports).await?;

    let mut summary = S3IngestSummary::default();
    let mut events: Vec<WorkEvent> = Vec::new();

    for machine in machines {
        let live = format!("{work_reports}/{machine}/{LIVE_DIR}");
        let source = s3_source(&machine);
        let cursor = load_cursor(db, &source).await?;

        let mut objects: Vec<ObjectMeta> = list_after(store, &live, cursor).await?;
        if objects.is_empty() {
            continue;
        }
        objects.sort_by(|a, b| a.location.cmp(&b.location));
        summary.machines.push(machine);

        let mut newest = cursor;
        for object in objects {
            let key = object.location.to_string();
            let bytes = store.get(&object.location).await?.bytes().await?;
            let chunk = jsonl::parse_chunk(&key, 0, &bytes);
            summary.objects += 1;
            summary.bytes += bytes.len() as u64;
            summary.lines += chunk.events.len() + chunk.invalid.len();
            summary.invalid += chunk.invalid.len();
            events.extend(chunk.events);
            if let Some(ts) = key_timestamp(&key) {
                newest = Some(newest.map_or(ts, |previous| previous.max(ts)));
            }
        }
        if let Some(newest) = newest {
            save_cursor(db, &source, newest, now).await?;
        }
    }

    if !events.is_empty() {
        summary.events = autosched_db::repo::worklog::insert_events(db, &events).await?;
    }
    Ok(summary)
}

/// `<prefix>/work-reports`, with no leading or trailing slash (spec 05 §1).
fn work_reports_root(prefix: &str) -> String {
    let prefix = prefix.trim_matches('/');
    match prefix.is_empty() {
        true => WORK_REPORTS_DIR.to_owned(),
        false => format!("{prefix}/{WORK_REPORTS_DIR}"),
    }
}

/// The machines of the bucket: the directory names under `work_reports`
/// (spec 05 §5: discovered by a delimiter listing, so no remote entry is
/// needed).
async fn discover_machines(store: &dyn ObjectStore, work_reports: &str) -> Result<Vec<String>> {
    let listing = store
        .list_with_delimiter(Some(&ObjectPath::from(work_reports)))
        .await?;
    let mut machines: Vec<String> = listing
        .common_prefixes
        .iter()
        .filter_map(|prefix| prefix.filename().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .collect();
    machines.sort();
    machines.dedup();
    Ok(machines)
}

/// The `*.jsonl` objects of `live` after the cursor's key (spec 05 §5).
///
/// With no cursor, everything under `live/`. With one, `list_with_offset`
/// takes the exclusive offset of the head (hour folders and stamp) of
/// `cursor − 10 min`: `list_with_offset` is recursive and lexicographic, so the
/// overlap window is listed again (its events are deduped) and every newer
/// object — including one of a later hour, day, month or year folder, and a
/// backlog uploaded late under a fresh key — is new.
async fn list_after(
    store: &dyn ObjectStore,
    live: &str,
    cursor: Option<DateTime<Utc>>,
) -> Result<Vec<ObjectMeta>> {
    let live = ObjectPath::from(live);
    let objects: Vec<ObjectMeta> = match cursor {
        None => store.list(Some(&live)).try_collect().await?,
        Some(cursor) => {
            let marker = ObjectPath::from(format!(
                "{}/{}-0-0",
                live,
                live_key_head(cursor - Duration::minutes(OVERLAP_MINUTES))
            ));
            store
                .list_with_offset(Some(&live), &marker)
                .try_collect()
                .await?
        }
    };
    Ok(objects
        .into_iter()
        .filter(|object| is_event_object(object.location.as_ref()))
        .collect())
}

/// Whether an object under `live/` is an event file: only `*.jsonl` is read
/// (spec 05 §1, §5), a stray heartbeat or anything else is not.
fn is_event_object(key: &str) -> bool {
    key.ends_with(".jsonl")
}

/// The cursor of `source`: the timestamp of the newest key ingested, stored as
/// an RFC 3339 instant in the `position` column (spec 01).
async fn load_cursor(db: &DatabaseConnection, source: &str) -> Result<Option<DateTime<Utc>>> {
    let Some(position) = autosched_db::repo::cursors::get(db, source).await? else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(position.trim())
        .map(|instant| Some(instant.with_timezone(&Utc)))
        .map_err(|error| crate::Error::Cursor {
            cursor: source.to_owned(),
            message: error.to_string(),
        })
}

/// Persist `newest` as the cursor of `source`.
async fn save_cursor(
    db: &DatabaseConnection,
    source: &str,
    newest: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<()> {
    autosched_db::repo::cursors::set(
        db,
        source,
        &newest.to_rfc3339_opts(SecondsFormat::Millis, true),
        now,
    )
    .await?;
    Ok(())
}

/// The `<YYYY>/<MM>/<DD>/<HH>/<YYYYMMDDTHHMMSS.mmmZ>` head of a live object key
/// (spec 05 §1, §3a): the zero-padded UTC hour folders and the stamp of one
/// instant, so full keys sort in time order — the property the ingestion cursor
/// of §5 relies on. This is the one place the key layout is spelled out.
fn live_key_head(instant: DateTime<Utc>) -> String {
    format!(
        "{}/{}.{:03}Z",
        instant.format("%Y/%m/%d/%H"),
        instant.format("%Y%m%dT%H%M%S"),
        instant.timestamp_subsec_millis()
    )
}

/// The instant of an object key, from the `<stamp>-<pid>-<n>.jsonl` filename of
/// its last path segment (spec 05 §1). The folders before it are not parsed:
/// the stamp alone is what the cursor is made of.
fn key_timestamp(key: &str) -> Option<DateTime<Utc>> {
    let name = key.rsplit('/').next()?;
    let stamp = name.split('-').next()?.strip_suffix('Z')?;
    let (seconds, millis) = stamp.split_once('.')?;
    let naive = chrono::NaiveDateTime::parse_from_str(seconds, "%Y%m%dT%H%M%S").ok()?;
    let millis: u32 = millis.parse().ok()?;
    Some(DateTime::from_naive_utc_and_offset(
        naive + Duration::milliseconds(i64::from(millis)),
        Utc,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use futures::FutureExt as _;
    use object_store::memory::InMemory;

    /// A line of the JSONL contract (spec 05 §1), as the plugin writes it.
    fn activity(id: &str, machine: &str, ts: &str) -> String {
        format!(
            "{{\"v\":1,\"id\":\"{id}\",\"kind\":\"activity\",\"ts\":\"{ts}\",\
             \"machine\":\"{machine}\",\"session_id\":\"ses_1\",\"role\":\"user\",\"message_id\":\"m-{id}\"}}\n"
        )
    }

    fn marker(id: &str, machine: &str, ts: &str, ticket: &str) -> String {
        format!(
            "{{\"v\":1,\"id\":\"{id}\",\"kind\":\"marker\",\"ts\":\"{ts}\",\
             \"machine\":\"{machine}\",\"session_id\":\"ses_1\",\"ticket\":\"{ticket}\",\
             \"source\":\"user_intent\",\"confidence\":0.9,\"message_id\":\"m-{id}\"}}\n"
        )
    }

    /// Put one object at `key` in `store`.
    fn put(store: &InMemory, key: &str, body: &str) {
        store
            .put(&ObjectPath::from(key), body.as_bytes().to_vec().into())
            .now_or_never()
            .expect("put completes")
            .expect("put succeeds");
    }

    /// The key of an object the plugin would write for `machine` at `at`
    /// (spec 05 §1): the hour folders and the stamp of one instant.
    fn live_key(machine: &str, at: &str, pid: u32, n: u32) -> String {
        format!(
            "autosched/work-reports/{machine}/live/{}-{pid}-{n}.jsonl",
            live_key_head(t(at))
        )
    }

    async fn db() -> DatabaseConnection {
        autosched_db::testing::memory_db().await
    }

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[tokio::test]
    async fn an_empty_bucket_has_nothing_to_read() {
        let store = InMemory::new();
        let database = db().await;

        let summary = ingest_s3(&database, &store, "autosched", t("2026-11-24T10:00:00Z"))
            .await
            .unwrap();
        assert_eq!(summary, S3IngestSummary::default());
        assert!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn it_reads_the_live_events_of_every_machine_and_remembers_the_cursor() {
        let store = InMemory::new();
        let database = db().await;
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:15:00Z", 11, 1),
            &format!(
                "{}{}",
                activity("a", "zbook", "2026-11-24T10:15:00Z"),
                marker("m", "zbook", "2026-11-24T10:15:01Z", "KFF-129")
            ),
        );
        put(
            &store,
            &live_key("carter", "2026-11-24T10:16:00Z", 22, 1),
            &activity("b", "carter", "2026-11-24T10:16:00Z"),
        );

        let now = t("2026-11-24T10:20:00Z");
        let summary = ingest_s3(&database, &store, "autosched", now)
            .await
            .unwrap();
        assert_eq!(summary.machines, ["carter", "zbook"], "sorted by name");
        assert_eq!(summary.objects, 2);
        assert_eq!(summary.events, 3, "all three events are new");
        assert_eq!(summary.invalid, 0);

        let stored = autosched_db::repo::worklog::events(&database)
            .await
            .unwrap();
        assert_eq!(stored.len(), 3);

        // The cursor of each machine is the timestamp of its newest key.
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .as_deref(),
            Some("2026-11-24T10:15:00.000Z")
        );
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:carter")
                .await
                .unwrap()
                .as_deref(),
            Some("2026-11-24T10:16:00.000Z")
        );
    }

    #[tokio::test]
    async fn the_overlap_window_is_re_read_but_not_counted_twice() {
        let store = InMemory::new();
        let database = db().await;
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:15:00Z", 11, 1),
            &marker("a", "zbook", "2026-11-24T10:15:00Z", "KFF-129"),
        );

        let now = t("2026-11-24T10:20:00Z");
        let first = ingest_s3(&database, &store, "autosched", now)
            .await
            .unwrap();
        assert_eq!(first.events, 1);

        // A second run inside the 10-minute overlap lists the same object
        // again: its event is deduped, so nothing is counted as ingested.
        let second = ingest_s3(&database, &store, "autosched", now + Duration::minutes(2))
            .await
            .unwrap();
        assert_eq!(second.objects, 1, "the object is inside the overlap window");
        assert_eq!(second.events, 0, "a re-read event is not ingested twice");

        // A newer object, uploaded after the cursor, is new.
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:19:00Z", 11, 2),
            &marker("b", "zbook", "2026-11-24T10:19:00Z", "KFF-130"),
        );
        let third = ingest_s3(&database, &store, "autosched", now + Duration::minutes(5))
            .await
            .unwrap();
        assert_eq!(third.events, 1, "the new object is ingested");
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .as_deref(),
            Some("2026-11-24T10:19:00.000Z")
        );
    }

    #[tokio::test]
    async fn a_late_backlog_key_under_a_fresh_stamp_is_read() {
        let store = InMemory::new();
        let database = db().await;
        // The first run seals the cursor.
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:15:00Z", 11, 1),
            &marker("a", "zbook", "2026-11-24T10:15:00Z", "KFF-129"),
        );
        let now = t("2026-11-24T10:20:00Z");
        ingest_s3(&database, &store, "autosched", now)
            .await
            .unwrap();

        // A backlog of old *events* uploaded now: its key carries the upload
        // time (spec 05 §3a), so it is newer than the cursor and is read.
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:25:00Z", 11, 9),
            &marker("late", "zbook", "2026-11-24T08:00:00Z", "KFF-5"),
        );
        let summary = ingest_s3(&database, &store, "autosched", t("2026-11-24T10:30:00Z"))
            .await
            .unwrap();
        assert_eq!(summary.events, 1);
        let stored = autosched_db::repo::worklog::events(&database)
            .await
            .unwrap();
        assert!(
            stored
                .iter()
                .any(|event| event.ticket.as_deref() == Some("KFF-5"))
        );
    }

    #[tokio::test]
    async fn the_overlap_window_spans_an_hour_boundary() {
        let store = InMemory::new();
        let database = db().await;
        // 09:55 is in the 09 folder, 10:05 in the 10 one.
        put(
            &store,
            &live_key("zbook", "2026-10-20T09:55:00Z", 11, 1),
            &marker("h9", "zbook", "2026-10-20T09:55:00Z", "KFF-1"),
        );
        put(
            &store,
            &live_key("zbook", "2026-10-20T10:05:00Z", 11, 2),
            &marker("h10", "zbook", "2026-10-20T10:05:00Z", "KFF-2"),
        );

        let first = ingest_s3(&database, &store, "autosched", t("2026-10-20T10:10:00Z"))
            .await
            .unwrap();
        assert_eq!(first.events, 2);
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .as_deref(),
            Some("2026-10-20T10:05:00.000Z")
        );

        // A new object of the next hour: the cursor is 10:05, so the overlap
        // (10 minutes back) starts at 09:55 — across the boundary.
        put(
            &store,
            &live_key("zbook", "2026-10-20T10:10:00Z", 11, 3),
            &marker("h10b", "zbook", "2026-10-20T10:10:00Z", "KFF-3"),
        );
        let second = ingest_s3(&database, &store, "autosched", t("2026-10-20T10:12:00Z"))
            .await
            .unwrap();
        assert_eq!(
            second.objects, 3,
            "the whole window, across the hour folder"
        );
        assert_eq!(second.events, 1, "the two re-read events are not counted");
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .as_deref(),
            Some("2026-10-20T10:10:00.000Z")
        );
    }

    #[tokio::test]
    async fn the_overlap_window_spans_midnight_and_a_new_year() {
        let store = InMemory::new();
        let database = db().await;
        put(
            &store,
            &live_key("zbook", "2026-12-31T23:58:00Z", 11, 1),
            &marker("old", "zbook", "2026-12-31T23:58:00Z", "KFF-1"),
        );
        ingest_s3(&database, &store, "autosched", t("2027-01-01T00:00:30Z"))
            .await
            .unwrap();

        // A new object of the new year; the cursor is 23:58, so the overlap
        // reaches back into the old year's folder.
        put(
            &store,
            &live_key("zbook", "2027-01-01T00:02:00Z", 11, 2),
            &marker("new", "zbook", "2027-01-01T00:02:00Z", "KFF-2"),
        );
        let second = ingest_s3(&database, &store, "autosched", t("2027-01-01T00:05:00Z"))
            .await
            .unwrap();
        assert_eq!(second.objects, 2, "the previous year's folder is re-listed");
        assert_eq!(second.events, 1, "only the new event is ingested");
        assert_eq!(
            autosched_db::repo::cursors::get(&database, "s3:zbook")
                .await
                .unwrap()
                .as_deref(),
            Some("2027-01-01T00:02:00.000Z"),
            "the cursor crosses the year boundary"
        );
    }

    #[tokio::test]
    async fn an_invalid_line_is_counted_and_skipped() {
        let store = InMemory::new();
        let database = db().await;
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:15:00Z", 11, 1),
            &format!(
                "{}not json\n{}",
                marker("a", "zbook", "2026-11-24T10:15:00Z", "KFF-129"),
                activity("b", "zbook", "2026-11-24T10:15:30Z")
            ),
        );

        let summary = ingest_s3(&database, &store, "autosched", t("2026-11-24T10:20:00Z"))
            .await
            .unwrap();
        assert_eq!(summary.events, 2);
        assert_eq!(summary.invalid, 1);
        assert_eq!(summary.lines, 3);
    }

    #[tokio::test]
    async fn a_key_of_a_machine_that_writes_nothing_else_is_not_read() {
        let store = InMemory::new();
        let database = db().await;
        // The heartbeat the plugin writes is not an event file (spec 05 §1):
        // even under a machine directory, only `*.jsonl` is read.
        put(&store, "autosched/work-reports/zbook/plugin.json", "{}\n");
        put(
            &store,
            &live_key("zbook", "2026-11-24T10:15:00Z", 11, 1),
            &activity("a", "zbook", "2026-11-24T10:15:00Z"),
        );

        let summary = ingest_s3(&database, &store, "autosched", t("2026-11-24T10:20:00Z"))
            .await
            .unwrap();
        assert_eq!(summary.objects, 1, "the heartbeat is not an event object");
        assert_eq!(summary.events, 1);
    }

    #[test]
    fn the_root_is_joined_without_a_doubled_slash() {
        assert_eq!(work_reports_root("autosched"), "autosched/work-reports");
        assert_eq!(work_reports_root("/autosched/"), "autosched/work-reports");
        assert_eq!(work_reports_root(""), "work-reports");
    }

    #[test]
    fn a_key_head_lays_out_the_folders_and_the_stamp_of_one_instant() {
        assert_eq!(
            live_key_head(t("2026-01-05T04:05:06.007Z")),
            "2026/01/05/04/20260105T040506.007Z",
            "folders are zero-padded and share the stamp's instant"
        );
        assert_eq!(
            live_key_head(t("2025-12-31T23:59:59.999Z")),
            "2025/12/31/23/20251231T235959.999Z"
        );
    }

    #[test]
    fn a_key_carries_its_upload_instant() {
        assert_eq!(
            key_timestamp(
                "autosched/work-reports/zbook/live/2026/11/24/10/20261124T101500.123Z-42-7.jsonl"
            ),
            Some(t("2026-11-24T10:15:00.123Z"))
        );
        assert_eq!(key_timestamp("nonsense"), None);
    }
}
