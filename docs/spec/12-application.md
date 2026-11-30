# The application (shell, settings, status, diagnostics)

Autosched is a **desktop application only**. There is no command-line
interface for the user: everything is visible and operable from the UI. The
binary accepts only developer flags (`--db <path>` to open another database,
`--demo` to open a seeded throwaway database); everything else is in the UI.
Tests and the e2e harness drive the libraries and the real UI, never a CLI.

## 1. Main window

```
┌────────────────────────────────────────────────────────────────────────┐
│ Autosched                       [⟳ Sync now] [Export to Everhour…] [⚙] │  title bar
├──────────────┬─────────────────────────────────────────────────────────┤
│ Triage    8  │                                                         │
│ Work buckets │                 current page                            │
│ Scheduling   │                                                         │
│ Work log     │                                                         │
│ Activity  ⚠1 │                                                         │
│              │                                                         │
│ ───────────  │                                                         │
│ ● Linear 2m  │                                                         │
│ ● Reports 1m │                                                         │
│ ● Backup 3s  │                                                         │
│ ● Estimates  │                                                         │
└──────────────┴─────────────────────────────────────────────────────────┘
```

- **Sidebar navigation** (GPUI Kit `Sidebar`; ids `("nav", page)`): Triage
  (badge = real count), Work buckets, Scheduling, Work log, Activity (badge =
  unacknowledged errors). `secondary-1…5`. Last page persisted
  (`setting["ui.last_page"]`). The three main pages are specified in 08.
- **Status panel** at the bottom of the sidebar (id `status-panel`): its first
  row is the work in progress — "Working on REMY-454 · 12 min ago" (id
  `status-working`), the manual marker of spec 08 §Quick actions, when there is
  one — then one row per background job (Linear sync — one row per Linear account, Work reports, Backup, Estimates; Everhour
  only if configured): coloured dot (ok / running / failing / not configured),
  label, relative time of last success ("2 min ago"), spinner while running.
  Clicking a row opens Activity filtered on that job. "Not configured" rows
  link to the relevant Settings section — they state a real fact, they are
  not fake controls.
- **Title bar actions**: `sync-now` (runs Linear sync + work-report ingestion
  now; disabled only while they run, with a spinner), `everhour-export`
  (spec 11 §3b; present only when Everhour is configured), `open-settings`.
- Errors from background jobs raise a `Notification` with a one-line
  message and a **Details** action opening the job run in Activity.

## 2. Settings (separate window, id root `settings-window`)

All configuration lives in **SQLite** (`setting` table, one JSON value per
section key `config.<section>`), edited here, validated on save, applied live
(jobs restart with the new values; no restart of the app). Secrets live in
the **OS keyring** (Secret Service) under service `autosched`, never in
SQLite (the DB is backed up to S3). There is no TOML config file.

Sections (left list, form on the right — GPUI Kit `Form`/`Field`/`Input`/
`Switch`/`Select`/`NumberInput`):

| Section | Fields | Actions |
| --- | --- | --- |
| Linear | list of **Linear accounts** (add/remove): name, API key (secret), detected workspace + user (read-only, from `viewer`), enabled | **Test connection** per account (runs `viewer`, shows workspace/user or the error) |
| General | timezone | — |
| Work hours | days, start, end, meeting fraction | live preview: "focus hours this week: 22.5h" |
| Work reports | this machine's name, reports directory (read-only path), remote machines table (name, ssh destination, path, ssh args as shell words) with add/remove, excluded directories, idle gap, trailing pad, plugin status per machine (configured? loaded by OpenCode? which version? still running? uploading?) | **Test** per remote (ssh listing), **Install plugin** (local and per remote; it enables the public package in the machine's OpenCode config, and its success line says OpenCode fetches it from GitHub and has to be restarted there) |
| Estimation | OpenRouter API key (secret), chat model, embedding model, max calls per run | **Test connection**; shows cache stats (aspects, embeddings, last model metrics) |
| Scheduling | Hard deadline label, review state names, default strategy | — |
| Backup | enabled, endpoint, region, bucket, prefix, access key + secret (secrets) | **Test** (list prefix), **Back up now**, **Restore…** (choose generation, confirm dialog, restores to a new file and reopens) |
| Everhour | list of **Everhour accounts** (add/remove): name, API key (secret), detected user (read-only), enabled; day boundary (global) | **Test connection** per account |
| About | DB path and size, app version, data counts | **Open data folder** |

Several Linear and Everhour accounts are supported (spec 13). Secrets are
stored in the keyring per account (`linear/<account id>`,
`everhour/<account id>`).

First start with an empty DB shows the Settings window on Linear with a
short welcome line; the main window pages show truthful empty states
("Connect Linear in Settings to load your tickets" with a button opening
that section).

The former TOML `Config` becomes the typed `Settings` model in
`autosched-db` (same sections/fields, serde JSON, validation methods
returning field-level errors shown under each field). `Secrets` is a trait
(`get/set/delete(name)`) with a keyring implementation and an in-memory one
for tests; injected through `Services`.

## 3. Activity & diagnostics page (id `activity-view`)

Full visibility on what the app did and why.

- **Job runs** table (new table `job_run`: id, job, trigger
  (`schedule`/`manual`/`startup`/`settings`), started_at, finished_at, status
  `running|ok|error`, summary_json, error_chain text). Columns: job, trigger,
  start, duration, status, summary ("synced 12 issues, 3 relations";
  "ingested 240 events from 2 machines, 1 remote failed"). Filter by job and
  status. Kept: last 1000 runs.
- Selecting a run shows its full summary and, for errors, the **error
  chain** (every `source()` level, plus the hint of §4) and the log lines
  emitted during the run.
- **Log** (new table `log_entry`: ts, level, target, message, job_run_id
  null): a `tracing` layer writes `INFO`+ events of the app's crates to SQLite
  (ring buffer, last 20 000 rows), viewable with level filter and search.
- **Health cards** at the top: Linear (last sync, issue count, rate-limit
  state), Work reports (machines seen and their last event, invalid lines
  count), Backup (current generation, last shipped, WAL size), Estimates
  (model, n samples, CV MAE, calls made / cache hits of last run), Everhour.

## 4. Errors

- Library errors keep their typed chains (`thiserror`), the app wraps them
  with context (`anyhow::Context`) naming the operation ("Linear sync: fetch
  page 2 of mine issues").
- A small `diagnose(&anyhow::Error) -> Option<Hint>` maps known failures to
  actionable hints shown in notifications and Activity: invalid/missing
  API key → "Check the key in Settings › Account"; HTTP 429 → "rate limited,
  retrying at 14:02"; ssh exit 255 → "cannot reach laptop: check the ssh
  destination in Settings › Work reports"; S3 403 → "check bucket
  credentials"; DB locked/corrupt → "…".
- Never show raw debug output (`{:?}`) to the user; never swallow an error.

## 5. Background jobs (runtime)

A `JobRunner` (in `crates/app`, tokio side) owns the periodic jobs (Linear
sync every 5 min, work-report ingestion every 2 min, estimation after each
sync that changed issues, replication continuously), records each run in
`job_run`, publishes the status of the whole job set on one `watch` channel
that the status panel renders (one row per job), and `DataChanged` events that
pages reload on. Manual
triggers (Sync now, Back up now, Test buttons) go through the same runner so
they appear in Activity too. Jobs whose settings are incomplete report
"not configured" instead of running.
