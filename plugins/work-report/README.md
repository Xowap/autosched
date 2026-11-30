# Autosched work-report plugin

Captures **when** a Linear ticket was actually worked on from OpenCode
conversations, as JSONL events that the Autosched app ingests (Work reports job). TypeScript,
runs on [bun], targets the **OpenCode V2** plugin API.

Live events are **uploaded to the S3 bucket used for backups** (one object per
minute of activity); the history backfill stays on the machine's disk. Spec:
`docs/spec/05-work-reports.md` §1–§4.

```
src/index.ts        OpenCode V2 server plugin (live capture; composition root)
src/service.ts      live capture state machine (hook/event → events), testable without OpenCode
src/uploader.ts     batches events into the outbox and PUTs them to S3 (spec §3a)
src/credentials.ts  upload credentials file loader (mode/owner checks, §3a)
src/s3.ts           the production `ObjectPut`: Bun's built-in S3 client (§3a)
src/detector.ts     pure marker detection, shared by the plugin and the backfill
src/tickets.ts      ticket pattern, deny list, team-key filter, Linear URLs, evidence excerpts
src/tool-signals.ts assistant-side signals: `linear_tool` (reads only), `git_branch`, `commit`
src/user-text.ts    user-text rules R1–R7, suppressions S1–S4, `skill`
src/backfill.ts     history backfill orchestration + CLI (read-only copy of the OpenCode DB)
src/opencode-db.ts  V2 (`session_v2`/`session_message`) + legacy (`session`/`message`/`part`) readers
src/events.ts       event ids, timestamps, S3 object names, serialisation
src/writer.ts       synchronous JSONL appender (the **backfill** only)
src/heartbeat.ts    `plugin.json`: proof that OpenCode loaded the plugin, plus upload status
schema/work-event.schema.json  the on-disk contract (validated by TS and Rust tests)
```

## Install

The plugin is public, in this repository at `plugins/work-report`. OpenCode
installs and updates packages itself, so **Settings › Work reports › Install
plugin** only adds this entry to the `plugins` array of the machine's global
`~/.config/opencode/opencode.json` (or `opencode.jsonc`):

```json
{
  "plugins": [
    {
      "package": "github:Xowap/autosched#main::path:plugins/work-report",
      "options": { "machine": "…", "dir": "…", "credentials": "…" }
    }
  ]
}
```

The `#main` ref makes OpenCode fetch the plugin on start and update it on start
and every 24 hours. The application runs no package manager and no network: it
edits the config (preserving every other byte, and with a backup under
`~/.local/share/autosched/plugin-backups/`), writes the **upload credentials**
of §3a on that machine (through the shell's stdin, `umask 077`, a temporary
`0600` file and a `mv`, never through argv), and refuses to install while
Settings › Backup has no endpoint/bucket or no backup key. It also removes the
directory an older Autosched copied the plugin into, so OpenCode does not load
two copies.

**OpenCode has to be restarted** afterwards: a running `opencode serve` only
discovers plugins when it starts.

Manually, add the entry above to `plugins` in your global
`opencode.json(c)` (or point `package` at a local directory while developing;
relative paths resolve from the config file). The plugin has no runtime
dependency — `@opencode/plugin` is a type-only import — so nothing has to be
installed next to it.

The history backfill is a separate copy: **Install plugin** writes these
sources to `~/.local/share/autosched/backfill/<version>/`, and *Import history*
runs `bun run …/src/backfill.ts` there. It imports only its own files and Bun
built-ins, so it needs no `node_modules` either.

Plugin options (`plugins: [{ "package": "…", "options": { … } }]`):

| option | default | meaning |
| --- | --- | --- |
| `machine` | `os.hostname()` | machine name written into every event |
| `dir` | `$XDG_DATA_HOME/autosched/work-reports/<machine>` | machine directory (heartbeat + backfill files) |
| `threshold` | `0.6` | minimum marker confidence (user mentions are always emitted) |
| `teamKeys` | *(unset)* | if set, only these Linear team keys are accepted |
| `featureSkills` | `["model-w-feature"]` | skills that count as "feature implementation" for the `skill` signal |
| `credentials` | `$XDG_CONFIG_HOME/autosched/work-report-upload.json` | upload credentials file (§3a) |
| `flushSeconds` | `60` | how often the buffered chunk is sealed and uploaded (§3a) |

A leading `~` in `dir` or `credentials` is expanded on the machine that runs the
plugin (a remote machine's Settings entry is a `~` path).

Events are buffered in memory and uploaded once a minute (option
`flushSeconds`); the capture path itself never touches the network, adds < 5 ms
per event, and hooks never throw — any failure is logged as `[autosched] …` and
capture continues.

## Upload to S3 (spec 05 §3a)

* **Batching.** Every `flushSeconds` a non-empty chunk is written atomically into
  the **outbox** `$XDG_STATE_HOME/autosched/work-report-outbox/<machine>/`
  (default `~/.local/state/…`, directory `0700`, files `0600`), then the outbox is
  uploaded oldest first, one `PUT` per chunk. A chunk is deleted only after its
  `PUT` succeeded, so a crash, a machine offline for days or a bad credential
  loses nothing. Nothing is uploaded when nothing happened. Plugin cleanup seals
  the last chunk and tries one final upload; a plugin that starts uploads
  whatever the outbox still holds.
* **Object names.** `<prefix>/work-reports/<machine>/live/<YYYY>/<MM>/<DD>/<HH>/<UTC
  YYYYMMDDTHHMMSS.mmmZ>-<pid>-<n>.jsonl`, with the timestamp taken when the
  upload **starts**, not when the chunk was sealed, and `n` a per-process counter
  that counts attempts. The folders are the zero-padded UTC hour of that same
  instant, so a folder holds at most ~60 objects per process and the full keys
  still sort in time order. The keys of one machine therefore grow with that
  machine's clock even when a backlog is flushed late (which is what the app's
  ingestion cursor relies on); a `PUT` that failed after the store kept the
  object is retried under a new name, which is harmless — ingestion dedupes event
  ids.
* **Client.** `Bun.S3Client` (OpenCode runs plugins in Bun, so no dependency),
  path-style requests (`virtualHostedStyle: false`), behind the injected
  `ObjectPut` port (`src/s3.ts` in production, a fake in tests).

### Credentials

One file per machine, `$XDG_CONFIG_HOME/autosched/work-report-upload.json`
(default `~/.config/autosched/`, plugin option `credentials`):

```json
{
  "endpoint": "https://fra1.digitaloceanspaces.com",
  "region": "fra1",
  "bucket": "autosched-backup",
  "prefix": "backups/autosched",
  "access_key_id": "DO00EXAMPLEKEY",
  "secret_access_key": "…"
}
```

The file is read like `ssh` reads a private key: it must be **the user's, mode
`0600` in a `0700` directory**, and the plugin refuses a file any other user can
read — without uploading anything, while the events stay in the outbox. It is
re-read at **every flush**, so fixing a permission or a typo needs no restart,
and a refusal is logged once (`[autosched] …`); secret values never appear in a
log, an error message or the heartbeat.

The key is the **backup key** of Settings › Backup (keyring items
`backup/access_key`, `backup/secret_key`): the plugin uploads with the same key
the database is backed up with, and there is no separate setting. The file sits
on machines where AI agents run arbitrary shell commands as the same user, so
the user guide recommends a DigitalOcean **limited-access** Spaces key scoped to
this bucket only — not a Full Access key — plus **bucket versioning** (Spaces
cannot scope a key to a prefix, so versioning is what keeps a leaked key from
destroying backups). The credentials are never put in `opencode.json` (shared,
often generated by IaC),
never in the environment (every tool call of every agent would inherit them),
never in argv, never in a log, and never in SQLite (the database is backed up to
the same bucket).

## Heartbeat

OpenCode discovers plugins when it **starts**, so a plugin installed while an
`opencode serve` is already running is never loaded by it — the machine looks
installed and captures nothing. The plugin therefore writes
`<machine dir>/plugin.json` the moment it is loaded (option `dir`, default
`$XDG_DATA_HOME/autosched/work-reports/<machine>`):

```json
{"version":"0.2.0","loaded_at":"2026-10-28T08:51:00.000Z",
 "last_seen":"2026-10-28T09:12:03.120Z","pid":12345,
 "upload":{"last_ok":"2026-10-28T09:11:02.000Z","last_error":null,"pending":0}}
```

* `version` is this plugin's own `package.json` version, `pid` the OpenCode
  process that loaded it (the `opencode serve` the interface talks to) — the app
  asks that machine whether it still runs, which is how it tells *loaded* from
  *capturing*;
* `last_seen` is refreshed while events flow, at most once every 2 minutes
  (a busy session does not rewrite it per event);
* `upload` is the upload progress (§3a): `last_ok` the instant of the last
  successful `PUT`, `last_error` the last failure (never a secret), `pending` the
  chunks still in the outbox. A change between succeeding and failing is written
  **at once** — the 2-minute throttle applies to `last_seen` only;
* the write is atomic (a pid-private temporary file, then a rename), so the app
  never reads half a record, and a failure is an `[autosched]` log line — never
  a thrown hook.

The Autosched app reads it to say, per machine: *not configured* / *configured,
not loaded by OpenCode yet — restart OpenCode on `<machine>`* / *loaded
`<ago>` · v`<version>`* / *OpenCode is not running — loaded `<ago>` ·
v`<version>`* (the process the heartbeat names is gone: nothing captures until
an OpenCode runs there again); and it appends `· uploaded
<ago>` or `· uploads failing: <error> (<n> waiting)` from `upload`. Ingestion
ignores the heartbeat: it reads `*.jsonl` only. `test/heartbeat.test.ts` covers
the write, the refresh throttle and the failure path.

## Backfill

```bash
bun run src/backfill.ts [--db ~/.local/share/opencode/opencode.db] [--out <dir>] \
                        [--since <iso>] [--machine <name>] [--team-keys a,b] [--temp-dir <dir>]
```

* the live database is **never** opened for writing: `.db`, `-wal` and `-shm`
  are copied into a private temp directory (default `$TMPDIR`, override with
  `--temp-dir`), which is removed again, and the copy is opened `readonly: true`;
* prefers `session_v2` + `session_message`, falls back to the legacy
  `session`/`message`/`part` tables;
* feeds every message through the same `detect()` the live plugin uses and
  writes `backfill/<YYYY-MM-DD>.jsonl` (one file per day of the message),
  regenerating the directory so repeated runs are idempotent;
* emits an `end` event for sessions that are already archived;
* a session whose rows cannot be read (damaged page in a 13 GB database) is
  reported and skipped instead of aborting the whole run;
* prints a summary: sessions, messages, markers by source, files, and the top 20
  tickets. Unknown options are rejected (exit 1).

## Event contract

`schema/work-event.schema.json` (JSON Schema 2020-12) is the normative shape.
One JSON object per line, `\n` terminated. Live capture puts one object per
minute at `<prefix>/work-reports/<machine>/live/<YYYY>/<MM>/<DD>/<HH>/<UTC…>.jsonl`
in the backup bucket; the backfill writes
`$XDG_DATA_HOME/autosched/work-reports/<machine>/backfill/<YYYY-MM-DD>.jsonl`.
(`live/<YYYY-MM-DD>.jsonl` files written by plugin versions before 0.2.0 are
still ingested, never written again.)

```jsonc
{ "v": 1, "id": "<sha1>", "kind": "activity" | "marker" | "end",
  "ts": "2026-10-20T09:12:03.120Z", "machine": "zbook",
  "session_id": "ses_…", "parent_session_id": "ses_…" | null,
  "directory": "/home/remys/dev/foo" }
```

`id = sha1(session_id|message_id|kind|ticket|role)` with the missing parts as
empty strings, so live capture and backfill of the same message produce the
**same id** (ingestion dedupes on `machine:id`).

## Marker detection

`detect(message, options)` returns at most **one** marker per ticket and per
message (the id does not include the source, so a ticket matched by several
rules resolves to the highest-confidence one; ties follow
`linear_tool > skill > git_branch > linear_url > user_intent > commit >
user_mention`).

The rules are **data-driven**: they are R1–R7 and S1–S4 of
`docs/research/work-start-patterns.md` §7 (§12 for S4, "creating or managing a
ticket is not working on it"), derived from the user's real OpenCode history, and
`docs/research/work-start-cases.jsonl` (157 labelled cases) is the acceptance
test (`test/detector-cases.test.ts` asserts precision ≥ 95 % / recall ≥ 65 % on
the top-level cases and ≥ 95 % / 60 % on the subagent cases).

| rule | source | conf | signal |
| --- | --- | --- | --- |
| R1 | `linear_url` | 0.85 | user text contains `linear.app/<ws>/issue/<KEY-N>` and the message is ≤ 400 chars |
| R2 | `user_intent` | 0.85 | an intent verb ≤ 40 chars before the id (or ≤ 25 after it, taking the id as its object), ≤ 3 distinct ids, not a status/question shape |
| R3 | `user_intent` | 0.85 | first message of a session that is a pasted ticket body (markdown heading/fence + Linear URL, ≤ 2 ids) |
| R4 | `git_branch` | 0.85 | user text names a branch whose slug carries the id (`feature/log-160-…`, `the branch gaz-35`) |
| R5 | `user_intent` | 0.7 | first message, exactly one id, the session title carries it, intent verb present |
| R6 | `user_intent` | 0.65 | ≤ 2 ids in the message and the id is in the session title (mid-session switches) |
| R7 | `skill` / `user_intent` | 0.95 / 0.85 | subagent session: `Linear ID:` / `Ticket identifier:` field, or the id in the first 130 chars of the prompt / in the subagent title |
| S1 | — | — | more than 3 distinct ids in the message ⇒ **no** marker at all (report/plan) |
| S2 | — | — | status/question shapes suppress the user-text start rules (`-> done`, `is done`, `mark … done`, `status`, `jfyi`, `what's the status`, `depends on`, `topological`, `mark … blocker`, `child of`, `cancel`, the ticket sitting in a question, `work on that` anaphora) |
| S3 | `user_mention` | 0.4 | any other ticket in user text (always emitted, ignored by interval computation) |
| S4 | `user_mention` | 0.4 | **management is not work**: the id is the object of a management verb (`create a ticket as child of X`, `child/sub-issue/sequel of X`, `re-parent X`, `mark/set/update/assign X`, `cancel/duplicate X`, `X -> done`). A work shape next to *any* mention of the same ticket wins, so `Gather all the GAZ-207 commits … Drop a comment on GAZ-207` stays a start |

| assistant-side source | confidence | signal |
| --- | --- | --- |
| `linear_tool` | 0.9 | **read** call on Linear — `linear_get_*` / `linear_list_*` / `linear_search_*`, a code-mode executor calling one (`tools.linear.get_issue`, `tools["linear"].get_issue`) — with ≤ 2 distinct tickets in its input; a call naming more tickets is a batch *read* and yields nothing |
| — | — | S4: a Linear **write** call (`linear_save_issue` — create, description, `stateId`, `parentId`, assignee —, `linear_save_comment`, `create_*`, `update_*`, `delete_*`, `archive_*`, `prepare_*`, or an unknown Linear verb) yields **no marker**: creating, re-parenting, commenting or changing the state of a ticket is managing it, not working on it (`docs/research/work-start-patterns.md` §12) |
| `skill` | 0.9 | a feature skill was activated (`SkillID`, falling back to the skill name) and the ticket is in the user text of the turn (≤ 3 distinct ids, like S1) |
| `git_branch` | 0.85 | shell tool running `git checkout`/`git switch`/`git worktree add` with a ticket **in the branch argument** (`git checkout main && grep -rn FAH-84 src/` is a read, not work) |
| `commit` | 0.7 | shell `git commit` whose **message** contains a ticket — the `-m`/`--message` values (including `-am`, repeated `-m`) or a `-F -` heredoc; `git commit -F <file>` is not opened, and a ticket elsewhere in the command does not count |

Session context (R3/R5/R6/R7) comes in as three extra `MessageInput` fields:
`firstInSession`, `sessionTitle`, `subagent`. The live plugin learns titles from
`session.created` / `session.renamed` and applies a late title retroactively —
remembered prompts are re-evaluated and the extra markers are captured with the
**original message `ts`**, hence the same deterministic id. When such a marker
improves one already captured for that id (a `user_mention` upgraded to a
`user_intent`), the better line is captured too and ingestion keeps the
highest-confidence version of an id (spec 05 §5). The backfill has the
title up front (`session_v2.title`) and knows the first user message (`seq`) and
whether the session is a subagent session (`parent_id`).

Ticket regex `\b([A-Za-z][A-Za-z0-9]{1,9})-(\d{1,6})\b` (case-insensitive so
branch names match, canonicalised to upper case, leading zeros stripped),
minus a deny list (`UTF-8`, `SHA-*`, `ISO-8601`, `HTTP-2`, `CVE-*`, `RFC-*`, …), a
hex run of ≥ 4 characters with a ≥ 4 digit number (`F5F6-4252`: a Linear user id
or a cursor pasted into a conversation, research §13), and, when configured, the
`teamKeys` allow-list. Assistant *text* never creates markers.

## Development

```bash
bun install
bun test          # detector table, event contract, capture, upload, backfill
bun run typecheck # tsc --noEmit
```

`test/helpers.ts` validates every emitted event against
`schema/work-event.schema.json` with `ajv` (2020-12), so the TypeScript side
cannot drift from the contract the Rust ingestion relies on.

`test/s3.integration.test.ts` starts a throwaway SeaweedFS gateway with Docker,
uploads the outbox through the real `Bun.S3Client` and reads the object back
(the container is always removed by name); it is skipped with a printed reason
when Docker is unavailable.

[bun]: https://bun.sh
