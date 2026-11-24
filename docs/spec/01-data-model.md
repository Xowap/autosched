# Data model (SQLite via sea-orm)

- Crates: `autosched-migration` (one `mYYYYMMDD_NNNNNN_name.rs` per migration,
  registered in `Migrator`), `autosched-db` (entities in `src/entity/`,
  repositories in `src/repo/`).
- Connection: `sqlite://<path>?mode=rwc`. On connect, execute
  `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
  PRAGMA busy_timeout=5000; PRAGMA wal_autocheckpoint=0;` (checkpoints are owned
  by the replicator, see 07). Run `Migrator::up` at startup.
- Timestamps: stored as `TEXT` RFC3339 UTC via `chrono::DateTime<Utc>`.
- Never edit an existing migration once committed; add a new one.
- `autosched-db` exposes a test helper `autosched_db::testing::memory_db()`
  returning a migrated in-memory connection.

## Tables

### `issue` — Linear cache
| column | type | notes |
| --- | --- | --- |
| `id` | text PK | Linear UUID |
| `identifier` | text unique | e.g. `KFF-129` |
| `title` | text | |
| `description` | text null | markdown |
| `url` | text | |
| `team_key` | text | |
| `project_name` | text null | |
| `state_name` | text | |
| `state_id` | text null | Linear UUID of the workflow state (02 §Mutations); null for rows cached before the column existed |
| `state_type` | text | `triage`/`backlog`/`unstarted`/`started`/`completed`/`canceled`/`duplicate` (duplicate = canceled) |
| `priority` | int | Linear: 0 none, 1 urgent, 2 high, 3 medium, 4 low |
| `linear_estimate` | real null | points declared in Linear |
| `due_date` | text null | `YYYY-MM-DD` |
| `labels_json` | text | JSON array of label names |
| `parent_id` | text null | Linear UUID (not FK — parent may not be cached) |
| `sort_order` | real | |
| `sub_issue_sort_order` | real null | order among siblings |
| `creator_id` | text null | |
| `assignee_id` | text null | |
| `created_at`, `updated_at` | text | |
| `started_at`, `completed_at`, `canceled_at`, `archived_at` | text null | |
| `is_mine` | bool | creator or assignee == me (computed at sync) |
| `raw_json` | text | full GraphQL node, for future use |
| `synced_at` | text | |

### `issue_relation`
`id` PK (Linear relation UUID), `issue_id`, `related_issue_id`, `type`
(`blocks` / `duplicate` / `related`). Semantics: for `type = blocks`,
`issue_id` blocks `related_issue_id`. Index on `related_issue_id`.

### `bucket`
`id` int PK autoincrement, `parent_id` int null FK → bucket (cascade delete
forbidden: deleting a non-empty bucket moves its children to its parent),
`name` text, `weight` int CHECK 0..=1000 default 10, `position` real (order
among siblings), `created_at`, `updated_at`. A NULL parent means "child of the
implicit root".

### `placement`
`issue_id` text PK (root issue of a work sequence), `bucket_id` int null
(NULL = implicit root bucket), `position` real, `placed_at`.

### `discard`
`issue_id` text PK, `discarded_at`, `reason` text null. Discarded sequences
leave triage; an "Undo / Show discarded" affordance can restore them.

### `snooze`
`issue_id` text PK (a ticket, not necessarily a sequence root), `until` text
RFC3339 UTC (the next working morning), `snoozed_at` text. A snooze in force
(`until > now`) removes the ticket and its subtree from scheduling and badges
its rows; it does not close the ticket and never writes to Linear. One row per
ticket: snoozing again moves `until`; **Unsnooze** deletes the row. Expired rows
are kept but inactive (spec 03 §Snoozed tickets).

### `work_event` — raw work reports (append-only, idempotent)
| column | notes |
| --- | --- |
| `id` | text PK = `<machine>:<event_id>` |
| `machine` | text |
| `kind` | `marker` / `activity` / `end` |
| `ts` | text RFC3339 |
| `session_id`, `parent_session_id` | text / text null |
| `ticket` | text null (identifier, for `marker`) |
| `role` | text null (`user` / `assistant`, for `activity`) |
| `source` | text null (marker source) |
| `confidence` | real null |
| `payload_json` | text (the whole JSON line) |
Index on (`session_id`, `ts`), on `ticket`.

### `work_interval` — derived, fully recomputable
`id` PK, `ticket` text, `start` text, `end` text, `machine` text,
`session_id` text, `computed_at`. Recomputed from `work_event` after ingestion
(delete + insert in one transaction).

### `ingest_cursor`
`source` text PK (e.g. `local`, `remote:laptop`, `file:<path>`, `s3:<machine>`), `position`
text (opaque: byte offset per file JSON; for `s3:` the newest ingested key's timestamp), `updated_at`.

### `estimate_aspect`
`issue_id`, `aspect` (see 06), `text`, `content_hash` (hash of the issue
content the text was derived from), `model`, `created_at`. PK (`issue_id`, `aspect`).

### `embedding`
`issue_id`, `aspect`, `model`, `dim` int, `vector` blob (little-endian f32),
`content_hash`, `text_hash` (sha256 of the aspect text; index `(text_hash, model)`, spec 06 §0). PK (`issue_id`, `aspect`, `model`).

### `estimate`
`issue_id` PK, `hours` real, `p10` real, `p90` real, `model_version` text,
`method` text (`gbm` / `knn` / `prior`), `content_hash` (extraction key the
prediction was computed from), `created_at`.

### `model_artifact`
`version` text PK, `kind`, `blob` (serialized model), `metrics_json`,
`trained_at`, `n_samples` int, `is_active` bool.

### `setting`
`key` text PK, `value_json` text. Holds UI state (selected strategy, last tab,
strategy parameter overrides, sync cursors such as `linear.last_sync`).
