# Autosched work-report plugin

Captures **when** a Linear ticket was actually worked on from OpenCode
conversations, as JSONL events that the Autosched app ingests (Work reports job). TypeScript,
runs on [bun], targets the **OpenCode V2** plugin API.

Spec: `docs/spec/05-work-reports.md` §1–§4.

```
src/index.ts        OpenCode V2 server plugin (live capture; composition root)
src/service.ts      live capture state machine (hook/event → events), testable without OpenCode
src/detector.ts     pure marker detection, shared by the plugin and the backfill
src/tickets.ts      ticket pattern, deny list, team-key filter, Linear URLs, evidence excerpts
src/tool-signals.ts assistant-side signals: `linear_tool` (reads only), `git_branch`, `commit`
src/user-text.ts    user-text rules R1–R7, suppressions S1–S4, `skill`
src/backfill.ts     history backfill orchestration + CLI (read-only copy of the OpenCode DB)
src/opencode-db.ts  V2 (`session_v2`/`session_message`) + legacy (`session`/`message`/`part`) readers
src/events.ts       event ids, timestamps, file layout, serialisation
src/writer.ts       synchronous JSONL appender
src/heartbeat.ts    `plugin.json`: proof that OpenCode loaded the plugin
schema/work-event.schema.json  the on-disk contract (validated by TS and Rust tests)
```

## Install

**Settings › Work reports › Install plugin** does this for you, on this machine
or on any of the configured remote machines (`docs/spec/05-work-reports.md` §3):
it copies this plugin's runtime files (`package.json`, `bun.lock`, `src/**`) to
`~/.config/opencode/plugins/autosched-work-report/` and runs `bun install`
there, keeping the installation it replaces under
`~/.local/share/autosched/plugin-backups/`.

Manually, OpenCode auto-discovers **immediate plugin package directories** under
`.opencode/plugins/` in a project and, globally, under the config directory
(verified against <https://opencode.ai/v2/docs/plugins>), so copying this
directory and installing its dependencies is enough — but **OpenCode has to be
restarted** afterwards: a running `opencode serve` only discovers plugins when it
starts.

```bash
mkdir -p ~/.config/opencode/plugins
cp -r plugins/work-report ~/.config/opencode/plugins/autosched-work-report
cd ~/.config/opencode/plugins/autosched-work-report && bun install
```

(Keeping it elsewhere works too: add the absolute directory to the `plugins`
array of `~/.config/opencode/opencode.jsonc`.)

Plugin options (`plugins: [{ "package": "…", "options": { … } }]`):

| option | default | meaning |
| --- | --- | --- |
| `machine` | `os.hostname()` | machine name written into every event |
| `dir` | `$XDG_DATA_HOME/autosched/work-reports/<machine>` | machine directory (parent of `live/` and `backfill/`) |
| `threshold` | `0.6` | minimum marker confidence (user mentions are always emitted) |
| `teamKeys` | *(unset)* | if set, only these Linear team keys are accepted |
| `featureSkills` | `["model-w-feature"]` | skills that count as "feature implementation" for the `skill` signal |

Events are appended to `live/<YYYY-MM-DD>.jsonl` with `fs.appendFileSync`
(nothing is buffered across days, no network, < 5 ms per event). Hooks never
throw: any failure is logged as `[autosched] …` and capture continues.

## Heartbeat

OpenCode discovers plugins when it **starts**, so a plugin installed while an
`opencode serve` is already running is never loaded by it — the machine looks
installed and captures nothing. The plugin therefore writes
`<machine dir>/plugin.json` the moment it is loaded (option `dir`, default
`$XDG_DATA_HOME/autosched/work-reports/<machine>`):

```json
{"version":"0.1.0","loaded_at":"2026-10-28T08:51:00.000Z",
 "last_seen":"2026-10-28T09:12:03.120Z","pid":12345}
```

* `version` is this plugin's own `package.json` version, `pid` the OpenCode
  process that loaded it (the `opencode serve` the interface talks to) — the app
  asks that machine whether it still runs, which is how it tells *loaded* from
  *capturing*;
* `last_seen` is refreshed while events flow, at most once every 2 minutes
  (a busy session does not rewrite it per event);
* the write is atomic (a pid-private temporary file, then a rename), so the app
  never reads half a record, and a failure is an `[autosched]` log line — never
  a thrown hook.

The Autosched app reads it to say, per machine: *not installed* / *installed,
not loaded by OpenCode yet — restart OpenCode on `<machine>`* / *loaded
`<ago>` · v`<version>`* / *OpenCode is not running — loaded `<ago>` ·
v`<version>`* (the process the heartbeat names is gone: nothing captures until
an OpenCode runs there again) / a version mismatch, which means the installed
files are newer than the ones OpenCode is running. Ingestion ignores it: report
files are `*.jsonl` only. `test/heartbeat.test.ts` covers the write, the refresh
throttle and the failure path.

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
One JSON object per line, `\n` terminated, in
`$XDG_DATA_HOME/autosched/work-reports/<machine>/{live,backfill}/<YYYY-MM-DD>.jsonl`:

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
remembered prompts are re-evaluated and the extra markers are written with the
**original message `ts`**, hence the same deterministic id. When such a marker
improves one already written for that id (a `user_mention` upgraded to a
`user_intent`), the better line is written too and ingestion keeps the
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
bun test          # detector table, event contract, live capture, backfill
bun run typecheck # tsc --noEmit
```

`test/helpers.ts` validates every emitted event against
`schema/work-event.schema.json` with `ajv` (2020-12), so the TypeScript side
cannot drift from the contract the Rust ingestion relies on.

[bun]: https://bun.sh
