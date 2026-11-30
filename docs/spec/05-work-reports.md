# Work reports: OpenCode plugin, history backfill, ingestion, intervals

Goal: know **when** each ticket was worked on, from OpenCode conversations on
any machine. Output example:

```
KFF-129: worked on from [2026-10-20 09:12, 2026-10-20 11:40], [2026-10-21 14:03, 2026-10-21 15:10]  (3h35m)
```

## 1. Event format (JSONL, shared contract)

One JSON object per line, UTF-8, `\n` terminated. **Live events go to S3**
(§3a): one object per minute of activity, under the bucket and prefix of the
backup (spec 07):
`<backup prefix>/work-reports/<machine>/live/<YYYY>/<MM>/<DD>/<HH>/<YYYYMMDDTHHMMSS.mmmZ>-<pid>-<n>.jsonl`
(one folder per UTC hour: at most ~60 objects per folder per process).
The history **backfill** stays on the machine's disk, under
`$XDG_DATA_HOME/autosched/work-reports/<machine>/` (default
`~/.local/share/autosched/work-reports/<machine>/`), in
`backfill/<YYYY-MM-DD>.jsonl`. `live/<YYYY-MM-DD>.jsonl` files written there by
plugin versions before 0.2.0 are still ingested, never written again.
`<machine>` = `os.hostname()` unless overridden by plugin option `machine`.

The same machine directory holds the plugin's **heartbeat** `plugin.json` (§3),
which is *not* an event file: ingestion reads `*.jsonl` only, locally and on a
remote machine. Only the Work reports section reads the heartbeat, and only to
answer whether an OpenCode really loaded the plugin there.

```jsonc
// common fields
{ "v": 1, "id": "<sha1 hex>", "kind": "activity" | "marker" | "end",
  "ts": "2026-10-20T09:12:03.120Z", "machine": "zbook",
  "session_id": "ses_…", "parent_session_id": "ses_…" | null,
  "directory": "/home/remys/dev/foo" }
// activity: one per user message and one per assistant message
{ …, "kind": "activity", "role": "user" | "assistant", "message_id": "…" }
// marker: work on `ticket` starts in this session at `ts`
{ …, "kind": "marker", "ticket": "KFF-129", "source": "linear_tool" | "user_intent" | "linear_url"
     | "skill" | "git_branch" | "commit" | "user_mention" | "manual",
  "confidence": 0.9, "evidence": "short excerpt ≤ 200 chars", "message_id": "…" }
// end: explicit end of work in a session (session archived/deleted)
{ …, "kind": "end" }
```

`manual` is not a detector source: it is what the application's own **Start
working** command writes (spec 08 §Quick actions) — a marker at confidence 1.0
in the session `manual`, or the `end` that closes it. Such an event has no
OpenCode session behind it, so its `directory` is `null`, and an `end` carries
no `ticket`, `message_id` or `role`, like every other `end`.

`id = sha1(session_id + "|" + (message_id ?? "") + "|" + kind + "|" + (ticket ?? "") + "|" + (role ?? ""))`
so live capture and backfill of the same message produce the **same id**
(ingestion dedupes on `machine:id`). A JSON Schema lives at
`plugins/work-report/schema/work-event.schema.json`; Rust and TS tests both
validate fixtures against it.

## 2. Marker detection (TypeScript, `plugins/work-report/src/detector.ts`)

One shared, pure module used by both the live plugin and the backfill script.

```ts
interface MessageInput {
  role: "user" | "assistant"; text: string;
  tools: { name: string; input: unknown }[];   // assistant tool calls
  skills: string[];                             // skills activated in this turn
}
detect(msg: MessageInput, opts: DetectorOptions): Marker[]   // { ticket, source, confidence, evidence }
```

Ticket regex: `\b([A-Z][A-Z0-9]{1,9})-(\d{1,6})\b`, case-insensitive for
branch names (`feature/kff-129-…` → `KFF-129`). Reject a deny-list
(`UTF-8`, `SHA-1`, `SHA-256`, `ISO-8601`, `HTTP-2`, `X-11`, `CVE-*`, `RFC-*`,
…; research §13: also a hex run of ≥ 4 characters with a ≥ 4 digit number,
`F5F6-4252`, `C00C3222-1775` — the fragments of the Linear user, project and
cursor ids pasted into conversations) and, if `opts.teamKeys` is non-empty, any
key not in it.

User-text rules are **data-driven**: they come from the analysis of the
user's real history in `docs/research/work-start-patterns.md` §7 (rules
R1–R7, suppressions S1–S4) and §12 (creating or managing a ticket is not
working on it), which is normative here. Summary:

| Signal | source | confidence |
| --- | --- | --- |
| Assistant **read** tool call on Linear (`linear_get_*`, `linear_list_*`, `linear_search_*`; code-mode `tools.linear.<same>`, `tools["linear"].<same>`) naming ≤ 2 tickets | `linear_tool` | 0.9 |
| Skill `model-w-feature` (or `opts.featureSkills`) with a ticket in the user text | `skill` | 0.9 |
| Assistant shell `git checkout/switch/worktree add` whose **branch argument** carries the ticket | `git_branch` | 0.85 |
| Assistant `git commit` whose **message** carries the ticket | `commit` | 0.7 |
| R1 user text with a Linear issue URL, message ≤ 400 chars | `linear_url` | 0.85 |
| R2 intent verb ≤ 40 chars **before** or ≤ 25 chars after the ticket (verb list from the research: implement, fix, investigate, check, checkout, work on, get going, attack, finish, continue, … EN/FR/ES), ≤ 3 distinct tickets, not a status/question shape | `user_intent` | 0.85 |
| R3 first message of a session that is a pasted ticket body (heading/fence + Linear URL, ≤ 2 tickets) | `user_intent` | 0.85 |
| R4 user text naming a branch whose slug carries the ticket | `git_branch` | 0.85 |
| R5 first message, exactly one ticket, the session title carries it, intent verb present | `user_intent` | 0.7 |
| R6 ticket in the session title and ≤ 2 tickets in the message | `user_intent` | 0.65 |
| R7 subagent session: `Linear ID:` / `Ticket identifier:` field, or ticket in the first 130 chars of the first prompt, or in the subagent's title | `skill` / `user_intent` | 0.95 / 0.85 |
| S1 a message with > 3 distinct confident tickets yields **no** markers | — | — |
| S2 status/question shapes (`-> done`, `is done`, `status`, `jfyi`, `mark … blocker`, `child of`, …) suppress `user_intent` | — | — |
| S3 anything else | `user_mention` | 0.4 |
| S4a a Linear **write** tool call (`linear_save_issue` — create, description, `stateId`, `parentId`, assignee —, `linear_save_comment`, `create_*`, `update_*`, `delete_*`, `archive_*`, `prepare_*`, or any Linear verb this build does not know) yields **no marker at all**: managing a ticket does not mark work on it | — | — |
| S4b a user message whose id is the object of a management verb — `create/open/file/add … ticket/issue/sub-issue … X`, `child/sub-issue/sequel of X`, `re-parent X`, `mark/set/update/edit/rename/assign X`, `cancel/delete/archive/duplicate/clone X`, `X as a child of`, `X -> done` — yields `user_mention` only | `user_mention` | 0.4 |

Session titles are available live (`session.created` / `session.renamed`
events) and in backfill (`session_v2.title`); R5/R6 are evaluated when the
title becomes known (a late title emits the marker at the message's `ts`).
The labelled cases in `docs/research/work-start-cases.jsonl` are the
detector's acceptance test: precision ≥ 95 % and recall ≥ 65 % on the
top-level cases, ≥ 95 % / 60 % on subagent cases, reported by the test.

A **manual** marker never goes through the detector: it is the user's own
declaration, so the suppressions S1–S4 (which read a *message*) cannot drop it,
and switching to another ticket is one more marker — the previous span ends at
that instant.

Rules: assistant *text* never creates markers. If a message yields several
tickets ≥ threshold, emit all of them (work on several things at once is
allowed). Emit markers with confidence ≥ `opts.threshold` (default 0.6); the
`user_mention` ones are emitted too (they are cheap and allow later
re-thresholding) but ignored by default at interval computation.

Unit tests (`bun test`) with ≥ 25 table-driven cases, including real-looking
examples: `"Implement FAH-84"`, `"Perform a git commit. - **Linear ID**: FAH-84"`,
`"https://linear.app/with-madrid/issue/KFF-129/seminal"`, a `git switch -c
feature/kff-129-seminal` shell call, `"see UTF-8 encoding"` (no marker),
`"as discussed in LOG-12 we should…"` (mention only).

## 3. Live plugin (`plugins/work-report`, OpenCode **V2** plugin API)

- Package with `package.json` (`"type": "module"`, export `.` → `src/index.ts`).
  Exports the plugin object `{ id: "autosched.work-report", setup }` directly;
  `@opencode/plugin` is imported for its types only (`Plugin.define` is an
  identity function), so the plugin declares no runtime dependency and OpenCode
  installs it without a package build.
  Read the V2 docs: https://opencode.ai/v2/docs/build/plugins/server/ and the
  installed type definitions in `node_modules/@opencode/plugin` /
  `@opencode/client` (`SessionToolCalled`, `SessionTextEnded`, …).
- Capture:
  - user prompts via `ctx.session.hook("prompt", …)` (text + selected skills) —
    never mutate the prompt;
  - assistant messages via `ctx.event.subscribe` on `session.text.ended`,
    `session.tool.called` (tool name from the matching
    `session.tool.input.started` event), `session.skill.activated`,
    `session.created` (to learn `parentID`), `session.archived` /
    `session.deleted` (→ `end`);
  - one `activity` per user prompt and one per assistant message id (first time seen).
- Writing: events are buffered in memory and uploaded to S3 once a minute
  (§3a); the capture path itself never touches the network. Never throw out
  of hooks: catch, log via `console.error` with the `[autosched]` prefix,
  continue. Must add < 5 ms per event.
- **Heartbeat** (`plugin.json` in the machine directory, §1): written the moment
  OpenCode loads the plugin and refreshed while events flow, at most once every
  2 minutes. `{version, loaded_at, last_seen, pid}` — `version` from the
  installed `package.json`, `pid` the OpenCode process that loaded it (the
  `opencode serve` the CLI and the interface talk to, not the client in front of
  it). The write is atomic (a pid-private temporary file, then a rename) and can
  never throw: like every other write of the capture path, a failure is an
  `[autosched]` log line. It exists because an OpenCode process discovers
  plugins when it **starts**: a plugin enabled while a long-lived
  `opencode serve` is already running is never loaded by it, and without the
  heartbeat the app can only see the config entry and would report "configured"
  for a machine that captures nothing.
- **What the app says** (Settings › Work reports, spec 12 §2): the plugin row
  reads the machine's config entry and heartbeat and states which of these is
  true — `not configured`; `configured, not loaded by OpenCode yet — restart
  OpenCode on <machine> (a running `opencode serve` only discovers plugins when
  it starts)`; `loaded <ago> · v<version>`; `OpenCode is not running — loaded
  <ago> · v<version>`; or, when the old installer's directory is still there,
  `installed the old way (v<version>) — press Install plugin to switch it to the
  GitHub package`. `<ago>` is how long ago the plugin last reported (`last_seen`,
  the only field that moves while OpenCode works): the row answers *is it
  capturing?*, not *when was it installed*. The row says *not running* when the
  process the heartbeat names is gone; the next OpenCode to start loads whatever
  the config enables. Values are read on the local machine and over the same
  `Shell` port (POSIX `sh`) as the remotes: the config and heartbeat with the
  `cat … || printf %s <marker>` probe of §5, the process with `kill -0 <pid>`
  (which sends nothing, and fails exactly when no such process is left for the
  user who wrote the heartbeat). The success line of **Install plugin** repeats
  the restart, because enabling alone never loads anything into a running
  OpenCode.
- Options: `machine`, `dir`, `threshold`, `teamKeys`, `featureSkills`,
  `credentials` (path of the upload credentials, §3a), `flushSeconds`
  (default 60; the e2e harness sets it low). The installer writes `machine`,
  `dir` and `credentials` explicitly, so a machine name or report directory the
  user changed in Settings is what the plugin uses; a leading `~` (a remote
  entry's path) is expanded by the plugin on the machine that owns it.
- Install: Settings › Work reports › **Install plugin** (local, and per remote)
  adds this entry to the `plugins` array of the machine's global
  `~/.config/opencode/opencode.json` (or `opencode.jsonc` when that is the file
  the machine has):

  ```json
  {
    "package": "github:Xowap/autosched#main::path:plugins/work-report",
    "options": { "machine": "…", "dir": "…", "credentials": "…" }
  }
  ```

  The plugin lives in this repository's `plugins/work-report`, which is public
  (`Xowap/autosched`); the `#main` ref makes OpenCode fetch it on start and
  update it on start and every 24 hours. The application runs **no package
  manager and no network**: OpenCode installs the package itself, so an install
  is one small config write.
  - The edit preserves every other byte of the user's file (their MCP servers,
    models and tokens) and replaces *this* plugin's entry instead of appending a
    second one. The file must be plain JSON; a file with comments or trailing
    commas is refused with the exact entry to paste by hand, so nothing is
    rewritten to guess. The config is backed up once, before the first edit, to
    `<data dir>/autosched/plugin-backups/`; the new file and its backup are
    written `0600`, because the file may hold the user's tokens.
  - The directory the old installer copied (`~/.config/opencode/plugins/
    autosched-work-report`) is backed up there too and **removed**: OpenCode
    auto-discovers package directories, and keeping it would load the plugin
    twice.
  - A config managed by IaC (the chulak `opencode` container templates
    `~/.config/opencode/opencode.json` on every run) is edited like any other;
    the next regeneration removes the entry, and the plugin row then says
    `not configured` — the truth about what OpenCode will read.
  - The installer also writes the **upload credentials** of §3a on that machine
    and refuses to install (saying what is missing) when Settings › Backup has
    no endpoint/bucket or no backup key in the keyring.
- **Backfill sources.** The history backfill of §4 is this build's own copy:
  the installer writes `package.json` and `src/**` to
  `<data dir>/autosched/backfill/<version>/` on the machine (local and remote),
  outside any directory OpenCode discovers. It is not a package installation:
  the backfill imports only its own files and Bun built-ins, so `bun run` needs
  no `node_modules` and no registry.

## 3a. Upload to S3 (plugin ≥ 0.2.0)

- **Batching.** Events are appended to an in-memory chunk. Every
  `flushSeconds` (60) a non-empty chunk is sealed into the **outbox**
  `$XDG_STATE_HOME/autosched/work-report-outbox/<machine>/` (default
  `~/.local/state/…`; dir `0700`, file `0600`, written atomically) and the
  outbox is uploaded, oldest first, one `PUT` per chunk; a chunk is deleted
  from the outbox only after its `PUT` succeeded. Nothing is uploaded when
  nothing happened. The cleanup of the plugin (OpenCode stopping) seals the
  chunk; a plugin that starts uploads what the outbox still holds (a crash, a
  machine offline for days loses nothing). The outbox is outside the report
  tree: ingestion never reads it.
- **Object names** are taken when the upload *starts*, not when the chunk was
  sealed: `<prefix>/work-reports/<machine>/live/<YYYY>/<MM>/<DD>/<HH>/<UTC YYYYMMDDTHHMMSS.mmmZ>-<pid>-<n>.jsonl`
  (the date folders are those of the same UTC timestamp, zero-padded, so the
  full keys sort in time order exactly like the file names)
  (`n` a per-process counter). Keys of one machine therefore grow with that
  machine's clock even when a backlog is uploaded late, which is what the
  ingestion cursor of §5 relies on. A `PUT` that failed after the store kept
  the object is uploaded again under a new name: harmless, ingestion dedupes
  event ids.
- **Client.** `Bun.S3Client` (OpenCode runs plugins in Bun: no dependency),
  path-style requests, behind an injected `ObjectPut` port (fake in tests).
- **Credentials** live in one file per machine,
  `$XDG_CONFIG_HOME/autosched/work-report-upload.json` (default
  `~/.config/autosched/`, plugin option `credentials` overrides the path):
  `{ "endpoint", "region", "bucket", "prefix", "access_key_id", "secret_access_key" }`.
  Rules, all enforced:
  - the file is the user's, mode `0600` in a `0700` directory; the plugin
    refuses a file any other user can read (like `ssh` with a private key) and
    says so — events stay in the outbox until it is fixed. It is re-read at
    every flush, so fixing it needs no restart;
  - never in `opencode.json` (shared, often generated by IaC), never in the
    environment (every tool call of every agent would inherit it), never in
    argv, never logged, never in SQLite (the database is backed up to the same
    bucket);
  - the key is the **backup key** of Settings › Backup (keyring items
    `backup/access_key`, `backup/secret_key`): there is no separate setting.
    The file sits on machines where AI agents run arbitrary shell commands as
    the same user, so the user guide recommends a DigitalOcean
    *limited-access* Spaces key scoped to this bucket only (not a Full Access
    key) and bucket versioning, which is what keeps a leaked key from
    destroying backups;
  - the app's installer writes it through the machine's `Shell` **stdin**
    (`umask 077`, temporary file, `chmod 600`, `mv`), never through argv; the
    command that carries it is reported under a redacted label (`write upload
    credentials`), never as its text, in failures, logs and Activity.
- **Status.** The heartbeat (§3) gains
  `"upload": { "last_ok": <iso> | null, "last_error": <string> | null, "pending": <chunks in the outbox> }`;
  a change between succeeding and failing is written at once (the 2-minute
  throttle applies to `last_seen` only). The plugin row of Settings › Work
  reports appends `· uploaded <ago>` or `· uploads failing: <error> (<n> waiting)`.

## 4. History backfill (`plugins/work-report/src/backfill.ts`, run with `bun`)

`bun run src/backfill.ts [--db ~/.local/share/opencode/opencode.db] [--out <dir>] [--since <iso>]`

The script is run from the machine's own copy, which **Install plugin** writes to
`<data dir>/autosched/backfill/<plugin version>/` (spec 05 §3): the same sources
as `plugins/work-report/src`, no `node_modules`, no package manager.

- Opens the OpenCode DB **read-only** (`bun:sqlite`, `?mode=ro`; first copy the
  `.db`, `-wal`, `-shm` to a temp dir to avoid interfering with the running
  service).
- Preferred source (OpenCode V2): `session_v2` (id, parent_id, directory,
  time_created, time_archived) and `session_message` (`type` ∈ `user` /
  `assistant`, `data` JSON: user `{ text, … }`; assistant `{ agent, model,
  content: [{ type: "text", text } | { type: "tool", name, input?, … }] }` —
  inspect real rows to confirm the shape before coding), `time_created` in ms.
- Fallback for DBs without `session_v2`: legacy `session` / `message` / `part`
  tables (`message.data.role`, `part.data.type` = `text` / `tool`).
- Feeds every message through `detect()` and writes the same JSONL events into
  `backfill/` (one file per day of `ts`), overwriting backfill files it
  regenerates (idempotent).
- Prints a summary: sessions, messages, markers by source, top 20 tickets.
- Settings › Work reports › **Import history** runs this script locally or
  via ssh (per remote), then ingests; progress and summary in Activity.
- **A re-import replaces what the machine's reports produced.** Ingestion only
  ever inserts (below), so a marker an older detector wrote would otherwise
  survive every re-import and keep attributing work to a ticket nobody worked
  on. Before ingesting, the app forgets the sessions the machine's report tree
  covers (`covered_sessions` reads this machine's tree, `remote_covered_sessions`
  a remote one through the same listing and read commands as ingestion),
  deletes their `work_event` rows and resets that source's ingestion cursor
  (`forget_reports`), so every file of the tree is read again from byte 0 and
  the regenerated reports are the only evidence left for those sessions;
  intervals are recomputed at the end of the run as always. Two limits, both
  deliberate: a session whose report file no longer exists keeps its events, and
  a remote machine whose tree cannot be listed or read keeps all of its events
  (they are the only copy) — the run says so instead of deleting them.

## 5. Ingestion (`autosched-worklog`)

- **Named tickets are fetched.** The Linear sync only keeps *my* tickets, but
  the reports (and above all the history backfill) name tickets of every age
  and owner. Before the intervals are recomputed, every ingestion (periodic,
  history import, Train on history) fetches from Linear, by identifier, the
  tickets the confident markers name that are not cached (spec 02 §5, ≤ 20
  aliases per query; unknown identifiers remembered 7 days per account). A
  marker is "not cached" only when no enabled account has the ticket.
- **S3 (live events, every machine)**: when Settings › Backup is configured,
  list `<prefix>/work-reports/` (delimiter `/`) to discover the machines — no
  remote entry is needed for a machine's live events, so a machine reachable
  by no shell still reports. Per machine, the cursor `ingest_cursor["s3:<machine>"]`
  is the timestamp of the newest key ingested; a run lists
  `…/<machine>/live/` recursively *after* the full key (date folders
  included) of `cursor − 10 min` and reads every object listed (objects are immutable: whole-object `GET`). The 10-minute
  overlap covers two OpenCode processes of one machine and in-flight `PUT`s;
  re-read events are deduped by id and are not counted as ingested. Uses the
  backup's `object_store` client and credentials (read access).
- Local: walk `work-reports/**.jsonl`; for each file keep a byte-offset cursor in
  `ingest_cursor` (`position` JSON `{ "<relpath>": offset }`); read only
  complete lines past the offset. Backfill files that are rewritten (size
  smaller than cursor, or mtime changed) are re-read from 0 (dedupe protects).
  Only `*.jsonl` files are read, at any depth: the plugin's heartbeat
  (`plugin.json`, §3) and anything else a machine keeps in the tree are not
  events, locally and through the remote listing below.
- Remote commands are POSIX `sh`, whatever the remote user's login shell
  (fish, zsh…): `ssh … <dest> sh -s`, the command sent on stdin as one brace
  group `{ … } </dev/null` (read whole before it runs; nothing in it can read
  the rest of the script). A remote report root that does not exist yet lists
  nothing ("no work reports there yet"), like this machine's; an unreachable
  machine (another network, asleep) is a logged, non-fatal failure and its
  cursors make the next reachable run catch up.
- `LocalShell` sends its command on stdin too (`sh -s`), like `SshShell`: no
  command (and no secret in one) ever appears in a process's argv.
- **Machines behind a jump.** A remote entry's `ssh_args` are POSIX shell
  words (the Settings field parses and shows them with quoting), so a machine
  reachable only through Incus is an ordinary entry, e.g. `ssh = remy@opencode`,
  `ssh_args = -o 'ProxyCommand=incus exec chulak:opencode --project opencode -- nc 127.0.0.1 22' -o HostKeyAlias=opencode.chulak -o StrictHostKeyChecking=accept-new`.
- Remote (per configured remote machine): use the system `ssh` binary with
  `-o BatchMode=yes -o ConnectTimeout=10`:
  1. `ssh <host> "cd <path> && find . -name '*.jsonl' -printf '%P\t%s\t%T@\n'"`
  2. for each file grown past its cursor: `ssh <host> "tail -c +<offset+1> <path>/<file>"`.

  The plugin row of §3 reads the same machine over the same port, in its own
  `cat <plugin.json> 2>/dev/null || printf %s <marker>` and `kill -0 <pid>`
  probes, so nothing of the remote side needs a second transport.
  Remote failures are logged and surfaced in the UI status bar, never fatal.
- Invalid lines are counted and skipped (`warn!` with file:line).
- Insert into `work_event` with `INSERT … ON CONFLICT(id) DO UPDATE … WHERE
  excluded.confidence > work_event.confidence` (the same marker id can arrive
  first as a low-confidence mention, later upgraded — e.g. once the session
  title is known; the highest confidence wins), then
  recompute `work_interval` and publish `DataChanged::Work`.
- Schedule: every 2 minutes in the app (background job, spec 12 §5).

## 6. Interval derivation (`autosched-core::worklog`, pure)

```rust
pub struct IntervalParams { pub idle_gap: Duration /*20m*/, pub trailing_pad: Duration /*5m*/,
                            pub min_confidence: f64 /*0.6*/, pub max_tickets_per_message: usize /*3*/,
                            pub known_tickets: HashSet<String> }
pub fn derive_intervals(events: &[WorkEvent], p: &IntervalParams) -> Vec<WorkInterval>;
pub fn merge_by_ticket(intervals: &[WorkInterval]) -> BTreeMap<String, Vec<(DateTime<Utc>, DateTime<Utc>)>>;
pub fn worked_hours(intervals, mode: Attribution /* Full | Split */) -> HashMap<String, f64>;
```

0. Ignore every event of a session whose `directory` is under one of
   the configured excluded directories (e.g. the Autosched repo itself: agents
   working on Autosched mention tickets without working on them).
1. Ignore markers below `min_confidence` or whose ticket is not in
   `known_tickets` (the app always passes the identifiers of the `issue`
   table). Ignore **all** markers of a message that carries more than
   `max_tickets_per_message` (default 3) distinct confident tickets — such a
   message lists tickets, it does not start work on them.
2. Per session, sort by `ts`. The **active tickets** at time `t` = tickets of
   the markers in the latest marker *batch* (same message) at or before `t`.
   A session with no marker yet inherits its parent's active tickets as of
   the child's first event (recursively).
3. Each `activity` (and each marker) at `t` is attributed to the active tickets.
4. For each (session, ticket), group attributed timestamps into runs where
   consecutive gaps ≤ `idle_gap`; run → interval `[first, last + trailing_pad]`.
   When the active ticket set changes, the previous run ends at the switch
   instant (no pad past it). `end` events close all runs at their `ts`.
5. A **manual** marker (spec 08 §Quick actions) is an explicit span instead of
   an observed instant: it runs from its own `ts` to the next manual marker of
   its session, or to the session's next `end` — the idle gap never splits it
   and nothing is padded past its close, because the user said how long he
   worked. A span nothing closes ends at `ts + trailing_pad`, like a run nothing
   continued. Markers whose source is `manual` are marked `Accepted` in the
   report of [`marker_report`]; only their confidence and the ticket's presence
   in `known_tickets` can keep them out.
6. `merge_by_ticket` unions overlapping/adjacent intervals across sessions and machines.
7. `worked_hours(Full)` = union duration per ticket. `Split` divides any
   instant where k tickets are simultaneously active by k (used for
   estimation training labels).

Required tests: single session single ticket; idle gap splits; ticket switch;
two concurrent sessions on different tickets (both full, split halves);
child session inheritance; low-confidence markers ignored; end event;
cross-machine union; output formatting of the report line.

The **Work log** page (spec 12, 14) shows these reports per ticket and per day.
