# Autosched

Autosched is a single-user desktop app that answers one question: **what should
I work on next?**

It reads your Linear tickets, your past working time (detected from OpenCode
sessions) and your deadlines, and suggests the next ticket to pick up — with an
explanation of why it is next. It is a Rust application built with
[GPUI Kit](https://crates.io/crates/gpui-kit) (GPUI); all state lives in a local
SQLite database, secrets in the OS keyring, and the database can be replicated
continuously to an S3 bucket (DigitalOcean Spaces).

There is **no CLI**: everything — configuration, sync status, errors,
diagnostics — is visible and operable in the app.

![Triage, the shell and the status panel](docs/images/shell.png)

## What it does

| Page | What it is for |
| --- | --- |
| **Triage** | Every open ticket of yours that is not in the system yet. Assign it to a bucket, or discard it (with Undo). |
| **Work buckets** | A file-explorer-like tree of buckets and work sequences. Weights say how much of your time a bucket deserves (weight `0` kills it), and the order of a bucket's children is the queue Scheduling follows. |
| **Scheduling** | Hierarchical *surplus round robin* over that tree: an ordered list of suggested tickets, five strategies (plus a *Custom* copy you can tune), a top pick per strategy, and an explanation panel (weight breakdown, deadline math, history). |
| **Work log** | The time the work-report pipeline detected, per day and per ticket: wall clock per day and ISO week, the intervals a ticket was worked in, the sessions and the markers behind them, and every signal the rules ignored — with the reason. |
| **Activity** | What the app did and why: health cards, the job runs (with the error chain and an actionable hint), and the log. |
| **Settings** | All configuration, in a window of its own: Linear and Everhour accounts, time zone, work hours, work reports, estimation, scheduling, backup. |
| **Export to Everhour…** | Posts past work time to Everhour, only on the days Everhour is still empty. A preview window shows the plan before anything is sent. |

![Work buckets](docs/images/buckets.png)
![Scheduling](docs/images/schedule.png)
![Work log](docs/images/worklog.png)
![Activity](docs/images/activity.png)

## Build & run

Requires a stable Rust toolchain (edition 2024; developed on 1.98), a
Vulkan-capable graphics driver (Mesa's `lavapipe` works without a GPU), and a
Secret Service for the keyring (GNOME Keyring, KWallet, …) — the API keys are
stored there, never in the database.

```bash
cargo build -p autosched-app     # the first GPUI build is slow (the GPUI
                                 # dependency graph takes tens of minutes)
target/debug/autosched           # opens ~/.local/share/autosched/autosched.db
```

Two developer flags, and nothing else on the command line:

```bash
target/debug/autosched --db /tmp/other.db   # open another database
                                            # (AUTOSCHED_DB is the equivalent)
target/debug/autosched --demo               # a seeded throwaway database with a
                                            # fixed "now" and a throwaway keyring
```

`--demo` seeds the demo dataset (spec 09) into a temporary directory and reads
nothing of your machine: its work reports, its plugin and its secrets live
inside that directory, and it runs no command on any machine (no plugin
install, no history import, no Restore). `--db` also accepts `~/…`.

## First-time setup

Everything is configured in **Settings** (the title bar's *Settings…*, or
`Ctrl+,`). On a first start with an empty database the Settings window opens by
itself on **Linear**.

1. **Linear** — *Add Linear account*, paste a personal API key, *Test
   connection* (it reads `viewer` and shows the workspace and user it found),
   then *Save*. Sync starts immediately and runs every 5 minutes; tickets appear
   on Triage as they land. Several workspaces can be connected.
2. **Triage** — assign each ticket to a bucket (*Assign to bucket…*, `a`) or
   discard it (`d`). This is what makes the rest of the app say anything: a
   ticket that is in no bucket is never scheduled.
3. **Work buckets & Scheduling** — build the tree, set weights, drag rows into
   the queue order you want, and read the suggestions. Both work with no other
   configuration.
4. **Everhour** (optional) — *Add Everhour account*, paste your Everhour API
   key, *Test connection*, *Save*. The *Export to Everhour…* action appears in
   the title bar once an account is configured.
5. **Estimation** (optional) — an OpenRouter API key. Aspects and embeddings
   are then extracted after each sync and each issue gets an estimated effort
   (`~4h` on its row). Paid calls are capped per run (500 by default) and
   cached, so a re-run costs nothing unless something changed.
6. **Backup** (optional) — S3 endpoint, region, bucket, prefix and the two
   keys; *Test connection*, then enable it. The database is then replicated
   continuously to the bucket, and *Restore…* can bring it back.
7. **Work reports** — *Install plugin* enables the public OpenCode work-report
   plugin in this machine's OpenCode config (each configured remote machine has
   its own *Install plugin*), and *Import history* rebuilds the work reports
   from OpenCode's own database and re-reads them, so the Work log is filled
   with the work you already did. OpenCode fetches and updates the plugin from
   GitHub itself.
   **OpenCode has to be restarted on that machine**: a running `opencode serve`
   only discovers plugins when it starts, and the plugin row says
   *configured, not loaded by OpenCode yet* until it has been restarted (then
   *loaded 2 min ago · v0.1.0*, or *OpenCode is not running — loaded 3 d ago ·
   v0.1.0* once that OpenCode has stopped).
   With an OpenRouter key configured, **Estimation › Train on history** then
   fetches the tickets the reports name, estimates them and trains the model.

The status panel at the bottom of the sidebar shows a row per background job
(one per Linear account, Work reports, Backup, Estimates, Everhour). A row that
says *not configured* links to the Settings section that would configure it.

![Settings › Linear](docs/images/settings-linear.png)

## Where your data lives

| What | Where |
| --- | --- |
| Database | `~/.local/share/autosched/autosched.db` (plus its `-wal` and `-shm`); `--db` / `AUTOSCHED_DB` override it |
| Configuration | In that database, in the `setting` table (`config.<section>`). There is no configuration file and no environment variable for it |
| Secrets | The OS keyring, service `autosched`, as items labelled `Autosched: <name>`: `linear/<account id>`, `everhour/<account id>`, `openrouter/api_key`, `backup/access_key`, `backup/secret_key` |
| Work reports | `~/.local/share/autosched/work-reports/<machine>/{live,backfill}/<date>.jsonl` and the plugin's heartbeat `plugin.json` (`$XDG_DATA_HOME` honoured). Generated by the plugin and the backfill on each machine; remote ones are read over `ssh` |
| Work-report plugin | `~/.config/opencode/plugins/autosched-work-report` (`$XDG_CONFIG_HOME` honoured). An installation it replaces is copied to `~/.local/share/autosched/plugin-backups` first |
| Backups | Your bucket, under `<prefix>/generations/<generation>/` (snapshot + WAL objects, zstd-compressed) |

Nothing of this is uploaded anywhere except to the services you configure — see
*Privacy* below.

## Backup & restore

The backup is **off by default**. When it is on, Autosched ships the database to
your S3 bucket continuously: a generation starts at every app start (and once a
day), each generation begins with a byte copy of the database file, and the WAL
frames committed since then are shipped every second as zstd-compressed objects.
The last 7 generations are kept.

**Restore…** (Settings › Backup, only while the backup is configured) asks which
generation to restore, then downloads it into a file **beside** the database in
use (`<db>.restored`) — the database you are working in is left alone until the
app can swap it in safely. That swap happens on the next start, before the
database is opened: the file that was in use is kept as `<db>.bak-<UTC stamp>`
(its own name, so a restore never overwrites the copy of the restore before it),
and the process then reopens on the restored database. The restore is recorded
in Activity, in the restored database. A first start with no local database
offers *Restore from backup…* when replication is configured.

## Privacy

What leaves your machine, and to whom:

- **Linear** — the sync reads your tickets (and the ancestors, descendants and
  blockers needed to understand them). The only write is the *Mark done* /
  *Mark canceled* quick action, which sets the ticket's state.
- **OpenRouter** (only with a key configured) — the estimation pipeline sends
  the ticket's title, description (truncated to 6000 characters), labels, team
  key, project, parent title, children titles and Linear estimate, to extract
  normalised aspects, then the aspect texts to compute embeddings. Results are
  cached (by content hash, model and prompt version), so nothing is sent twice.
- **Everhour** (only with an account configured) — the export reads the time
  records of the range it is planning and resolves tasks; *Apply* posts the
  planned time records (`task`, `date`, seconds, comment
  `autosched: <identifier>`). Nothing is posted to a day that already holds
  time.
- **Your S3 bucket** (only with the backup enabled) — the database file and its
  WAL, zstd-compressed. Secrets are not in them.
- **Nothing else.** Work reports are read from your own machines (over `ssh`
  for the remote ones) and never leave the database; API keys never reach
  SQLite, a log line or a fixture.

## Development

The specs in `docs/spec/` are the source of truth; `docs/plan.md` is the task
board. `AGENTS.md` carries the ground rules (crate boundaries, dependency
injection, no fake UI).

```
crates/
  core/        autosched-core      PURE: domain types + algorithms. No IO, no async, no DB
  db/          autosched-db        sea-orm entities, repositories, connection setup
  migration/   autosched-migration sea-orm-migration migrations, one file per migration
  linear/      autosched-linear    Linear GraphQL client + sync into the db
  worklog/     autosched-worklog   work-report ingestion (local + ssh), interval glue
  estimate/    autosched-estimate  aspect extraction, embeddings, regression model
  replicate/   autosched-replicate WAL shipping to S3 + restore
  everhour/    autosched-everhour  Everhour REST client + export planning
  app/         autosched-app       binary `autosched`: the GPUI Kit desktop application
  e2e/         autosched-e2e       the end-to-end harness (dev-only, run by scripts/e2e.sh)
plugins/
  work-report/                     OpenCode V2 plugin (TypeScript, bun) + backfill
                                   script (its README documents its options)
docs/
  spec/                            the specs (source of truth)
  plan.md                          the task board
  images/                          the screenshots of this README
```

```bash
scripts/check.sh                # the gate: fmt, clippy, all tests except crates/e2e,
                                # and the plugin tests (needs `bun`)
scripts/check.sh --no-app       # the same, skipping the slow GPUI crate
cargo test -p autosched-core    # a fast loop on one crate
cargo run -p autosched-app -- --demo

# screenshots of every page/section, then look at the PNGs
cargo run -p autosched-app --features test-support --bin autosched-shots -- --out target/shots
cd plugins/work-report && bun test

# the live app on a private, invisible display (never your desktop)
scripts/isolated-app.sh start            # --demo by default; `stop` when done
scripts/isolated-app.sh shot /tmp/opencode/app.png

# end to end (spec 10): needs Xvfb, dbus-launch, xdotool, ImageMagick `import`,
# dconf, at-spi-bus-launcher, python3-pyatspi and Docker with the
# chrislusf/seaweedfs image (and `curl`); `scripts/e2e.sh` checks all of them
# first and fails with a clear message when one is missing
scripts/e2e.sh
```

`scripts/limited.sh` runs any command in a resource-capped systemd scope —
use it for cargo, shots and app launches (`scripts/limited.sh cargo test …`),
so a runaway test cannot exhaust the machine. `scripts/e2e.sh` and the isolated
app already go through it.

Developer environment variables (read **only** in `crates/app/src/main.rs`):
`AUTOSCHED_DB`, `AUTOSCHED_NOW` (an RFC 3339 timestamp freezes the clock),
`AUTOSCHED_LOG` (a `tracing` filter), `AUTOSCHED_TEST_KEYRING` (a file-backed
secret store, so tests never touch the user's keyring).

The [user guide](docs/user-guide.md) explains the pages, the scheduling rules,
the work-time detection and the export in detail.
