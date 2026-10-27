# Autosched work-report plugin

Captures **when** a Linear ticket was actually worked on from OpenCode
conversations, as JSONL events that `autosched worklog` ingests. TypeScript,
runs on [bun], targets the **OpenCode V2** plugin API.

Spec: `docs/spec/05-work-reports.md` §1–§4.

```
src/index.ts      OpenCode V2 server plugin (live capture)
src/service.ts    live capture state machine (hook/event → events), testable without OpenCode
src/detector.ts   pure marker detection, shared by the plugin and the backfill
src/backfill.ts   history backfill CLI (read-only copy of the OpenCode DB)
src/opencode-db.ts  V2 (`session_v2`/`session_message`) + legacy (`session`/`message`/`part`) readers
src/events.ts     event ids, timestamps, file layout, serialisation
src/writer.ts     synchronous JSONL appender
schema/work-event.schema.json  the on-disk contract (validated by TS and Rust tests)
```

## Install (until `autosched plugin install` lands in T16)

OpenCode auto-discovers **immediate plugin package directories** under
`.opencode/plugins/` in a project and, globally, under the config directory
(verified against <https://opencode.ai/v2/docs/plugins>):

```text
~/.config/opencode/plugins/
└── autosched-work-report/     # this directory (package.json + src/)
```

So no `opencode.json` edit is needed — copying this directory to
`~/.config/opencode/plugins/autosched-work-report/` and installing its
dependencies there is enough:

```bash
mkdir -p ~/.config/opencode/plugins
cp -r plugins/work-report ~/.config/opencode/plugins/autosched-work-report
cd ~/.config/opencode/plugins/autosched-work-report && bun install
```

(If you prefer to keep it elsewhere, add the absolute directory to the
`plugins` array of `~/.config/opencode/opencode.jsonc` — that file is JSONC;
the installer must preserve its content or print the line to add.)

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

## Backfill

```bash
bun run src/backfill.ts [--db ~/.local/share/opencode/opencode.db] [--out <dir>] [--since <iso>] \
                        [--machine <name>] [--team-keys a,b] [--feature-skills a,b] \
                        [--threshold 0.6] [--temp-dir <dir>]
```

* the live database is **never** opened for writing: `.db`, `-wal` and `-shm`
  are copied into a private temp directory (default `$TMPDIR`, override with
  `--temp-dir`) which is removed again, and the copy is opened `readonly: true`;
* prefers `session_v2` + `session_message`, falls back to the legacy
  `session`/`message`/`part` tables;
* writes `backfill/<YYYY-MM-DD>.jsonl` (one file per day of the message),
  regenerating the directory so repeated runs are idempotent;
* emits an `end` event for sessions that are already archived;
* a session whose rows cannot be read (damaged page in a 13 GB database) is
  reported and skipped instead of aborting the whole run;
* prints a summary: sessions, messages, events, markers by source, files, and
  the top 20 tickets.

Example:

```bash
bun run src/backfill.ts --out /tmp/opencode/wr-test --temp-dir /var/tmp \
  --team-keys FAH,ARC,HOR,MAZ,LOG,GAZ,DSP,IMA,CARPT,POW,KFF,BON,LEF,CAWLW,HRS,REMY
```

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

| source | confidence | signal |
| --- | --- | --- |
| `linear_tool` | 0.9 | tool whose name mentions `linear` + `issue` (or a code-mode executor calling one) with ≤ 2 distinct tickets in its input — a call naming more issues is a batch *read* and yields nothing |
| `skill` | 0.9 | a feature skill was activated (`SkillID`, falling back to the skill name) and the ticket is in the user text of the turn |
| `git_branch` | 0.85 | shell tool running `git checkout`/`git switch`/`git worktree add` with a ticket **in the branch argument** (`git checkout main && grep -rn FAH-84 src/` is a read, not work) |
| `linear_url` | 0.8 | user text contains `linear.app/<ws>/issue/<KEY-N>` (a leading host boundary keeps `evil-linear.app` from matching) |
| `user_intent` | 0.8 | ticket within 40 chars of an intent word, or a ≤ 80 char user message with exactly one ticket |
| `commit` | 0.7 | shell `git commit` whose **message** contains a ticket — the `-m`/`--message` values (including `-am`, repeated `-m`) or a `-F -` heredoc; `git commit -F <file>` is not opened, and a ticket elsewhere in the command does not count |
| `user_mention` | 0.4 | any other ticket in user text (always emitted, ignored by interval computation) |

Ticket regex `\b([A-Za-z][A-Za-z0-9]{1,9})-(\d{1,6})\b` (case-insensitive so
branch names match, canonicalised to upper case, leading zeros stripped),
minus a deny list (`UTF-8`, `SHA-*`, `ISO-8601`, `HTTP-2`, `CVE-*`, `RFC-*`, …)
and, when configured, the `teamKeys` allow-list. Assistant *text* never creates
markers.

## Development

```bash
bun install
bun test          # 100+ tests: detector table, event contract, live capture, backfill
bun run typecheck # tsc --noEmit
```

`test/helpers.ts` validates every emitted event against
`schema/work-event.schema.json` with `ajv` (2020-12), so the TypeScript side
cannot drift from the contract the Rust ingestion relies on.

[bun]: https://bun.sh
