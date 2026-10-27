//! Object keys and manifests of the bucket layout
//! (`docs/spec/07-replication.md` §Object layout).
//!
//! ```text
//! <prefix>/generations/<gen_id>/snapshot.db.zst
//! <prefix>/generations/<gen_id>/wal/<seq:016x>.wal.zst
//! <prefix>/generations/<gen_id>/meta.json
//! <prefix>/latest.json
//! ```

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The name of the segment that holds the generations.
pub const GENERATIONS: &str = "generations";
/// Key of the full database image, relative to a generation.
pub const SNAPSHOT: &str = "snapshot.db.zst";
/// Key of the generation manifest, relative to a generation.
pub const META: &str = "meta.json";
/// Key of the pointer to the current generation, relative to the prefix.
pub const LATEST: &str = "latest.json";

fn join(prefix: &str, tail: &str) -> String {
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
        tail.to_owned()
    } else {
        format!("{prefix}/{tail}")
    }
}

/// `<prefix>/generations`.
pub fn generations_prefix(prefix: &str) -> String {
    join(prefix, GENERATIONS)
}

/// `<prefix>/generations/<gen_id>`.
pub fn generation_prefix(prefix: &str, generation: &str) -> String {
    format!("{}/{}", generations_prefix(prefix), generation)
}

/// `<prefix>/generations/<gen_id>/snapshot.db.zst`.
pub fn snapshot_key(prefix: &str, generation: &str) -> String {
    format!("{}/{}", generation_prefix(prefix, generation), SNAPSHOT)
}

/// `<prefix>/generations/<gen_id>/meta.json`.
pub fn meta_key(prefix: &str, generation: &str) -> String {
    format!("{}/{}", generation_prefix(prefix, generation), META)
}

/// `<prefix>/generations/<gen_id>/wal/<seq:016x>.wal.zst` — the fixed width
/// makes the lexicographic object order the shipping order.
pub fn wal_key(prefix: &str, generation: &str, seq: u64) -> String {
    format!(
        "{}/wal/{seq:016x}.wal.zst",
        generation_prefix(prefix, generation)
    )
}

/// `<prefix>/latest.json`.
pub fn latest_key(prefix: &str) -> String {
    join(prefix, LATEST)
}

/// The generation a `<prefix>/generations/<gen_id>/…` key belongs to.
pub fn generation_of(key: &str) -> Option<&str> {
    let mut segments = key.split('/');
    segments.find(|segment| *segment == GENERATIONS)?;
    segments.next().filter(|segment| !segment.is_empty())
}

/// A new generation id: `<UTC yyyymmddThhmmss>-<8 hex random>`, so that
/// lexicographic order is time order.
pub fn new_generation_id(now: DateTime<Utc>) -> String {
    format!(
        "{}-{:08x}",
        now.format("%Y%m%dT%H%M%S"),
        rand::random::<u32>()
    )
}

/// `<gen_id>/meta.json`: everything restore and debugging need to know about
/// a generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationMeta {
    /// Generation id.
    pub gen_id: String,
    /// When the snapshot was taken.
    pub created_at: DateTime<Utc>,
    /// Page size of the database.
    pub page_size: u32,
    /// Salt-1 of the WAL that was in force when the generation started, or
    /// `None` when the generation started on an empty WAL (the normal case:
    /// we checkpoint before snapshotting).
    pub base_salt: Option<u32>,
    /// Version of the binary that wrote it.
    pub app_version: String,
}

/// `<prefix>/latest.json`: the generation restore picks by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    /// Id of the newest generation.
    pub gen_id: String,
    /// When it was last written to.
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn keys_follow_the_layout() {
        assert_eq!(
            snapshot_key("autosched", "20260101T000000-deadbeef"),
            "autosched/generations/20260101T000000-deadbeef/snapshot.db.zst"
        );
        assert_eq!(
            wal_key("autosched", "g", 42),
            "autosched/generations/g/wal/000000000000002a.wal.zst"
        );
        assert_eq!(
            meta_key("autosched", "g"),
            "autosched/generations/g/meta.json"
        );
        assert_eq!(latest_key("autosched"), "autosched/latest.json");
        assert_eq!(latest_key(""), "latest.json");
        assert_eq!(latest_key("/autosched/"), "autosched/latest.json");
    }

    #[test]
    fn generation_is_read_back_from_a_key() {
        assert_eq!(
            generation_of(
                "autosched/generations/20260101T000000-deadbeef/wal/0000000000000000.wal.zst"
            ),
            Some("20260101T000000-deadbeef")
        );
        assert_eq!(generation_of("autosched/latest.json"), None);
    }

    #[test]
    fn generation_ids_sort_by_time() {
        let first = new_generation_id(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
        let second = new_generation_id(Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap());
        assert!(first < second, "{first} < {second}");
        assert!(first.starts_with("20260101T000000-"), "{first}");
        assert_eq!(first.len(), "20260101T000000-".len() + 8);
        assert!(
            first[17..].chars().all(|c| c.is_ascii_hexdigit()),
            "{first}"
        );
    }

    #[test]
    fn wal_keys_sort_by_sequence() {
        assert!(wal_key("p", "g", 9) < wal_key("p", "g", 10));
        assert!(wal_key("p", "g", 0) < wal_key("p", "g", u64::MAX / 2));
    }
}
