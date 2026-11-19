# Autosched — Overview

Autosched is a **single-user desktop assistant** (for Rémy) that answers one
question: *"What should I work on next?"*, based on his Linear tickets, his
past working time, and his deadlines.

It is a Rust application built with **GPUI** through **GPUI Kit**
(`gpui-kit = "0.8.1"`, see the `gpui-kit` skill). All state lives in a local
**SQLite** database managed with **sea-orm 2.x** and **sea-orm-migration**,
continuously replicated to a **DigitalOcean Spaces (S3)** bucket by WAL
shipping.

## The three main pages (spec 08), inside the full application (spec 12)

| Tab | Purpose |
| --- | --- |
| **Triage** | Every open issue created by or assigned to the user that is not yet "in the system" (not placed in a bucket, not discarded). The user discards it or assigns it to a work bucket. |
| **Work buckets** | File-explorer-like tree. A bucket contains buckets and work sequences. Drag & drop to move things. Each bucket has a weight in `[0, 1000]` (default 10; 0 = killed). |
| **Scheduling** | Hierarchical *surplus round robin* that outputs an ordered list of suggested **tickets** (heads), with selectable strategies (deadline-first, overlooked-first, …) and an explanation of why each was chosen. |

## Glossary

| Term | Meaning |
| --- | --- |
| **Issue** | A Linear issue, cached locally. |
| **Mine** | Issue whose creator or assignee is the configured user ("me"). |
| **Work sequence** | A *root* issue plus all its descendants, flattened. The unit placed into buckets and triaged. |
| **Root** | Topmost ancestor of an issue *that is mine*. Ancestors that are not mine are context only. |
| **Leaf** | Issue in a sequence that has no (non-canceled) children. |
| **Head** | The next actionable leaf of a sequence: not done, not in review, mine-and-assigned-to-me-or-unassigned, with no active blocker (on itself or any ancestor). Ordered by Linear's sub-issue order, depth first. A sequence without a head is *idle* and is not schedulable. |
| **Active blocker** | An issue `B` with a `blocks` relation to `A` where `B` is not completed/canceled. |
| **Bucket** | User-defined grouping node with a weight. The implicit root bucket has weight 1 and cannot be deleted. |
| **Work report** | Raw activity events emitted by the OpenCode `work-report` plugin (or the history backfill) on any machine. |
| **Work interval** | `[start, end]` during which a ticket was being worked on, derived from work reports. |
| **Estimate** | Predicted total effort (hours) of an issue, produced by the estimation pipeline. Remaining = max(estimate − worked, floor). |
| **Hard deadline** | Issue carrying the Linear label `Hard Deadline` (case-insensitive, configurable). Its `dueDate` is a strict constraint; other due dates are soft. |
| **Snoozed** | A ticket the user deferred until the next working morning (03 §Snoozed tickets). It is not scheduled, not counted as remaining work and not part of a hard promise; it is not closed and still blocks what it blocks. |

## Architecture

```mermaid
flowchart LR
  subgraph machines[Machines running OpenCode]
    P[work-report plugin] --> J[(JSONL work reports)]
    B[backfill script<br/>reads opencode.db] --> J
  end
  J -- local fs / ssh --> WL[autosched-worklog]
  L[Linear GraphQL] --> LS[autosched-linear]
  OR[OpenRouter<br/>chat + embeddings] --> ES[autosched-estimate]
  LS --> DB[(SQLite<br/>sea-orm)]
  WL --> DB
  ES --> DB
  DB --> CORE[autosched-core<br/>pure algorithms]
  CORE --> UI[autosched-app<br/>GPUI Kit desktop app]
  DB --> REP[autosched-replicate] --> S3[(DO Spaces)]
```

### Workspace layout

```
Cargo.toml                    # workspace, shared deps, dev profile opts
crates/
  core/        autosched-core      # PURE: domain types + algorithms. No IO, no async, no DB.
  db/          autosched-db        # sea-orm entities, repositories, connection setup
  migration/   autosched-migration # sea-orm-migration migrations (one file per migration)
  linear/      autosched-linear    # Linear GraphQL client + sync into db
  worklog/     autosched-worklog   # work-report ingestion (local + ssh) and interval derivation glue
  estimate/    autosched-estimate  # aspect extraction, embeddings, regression model
  replicate/   autosched-replicate # WAL shipping to S3 + restore
  app/         autosched-app       # binary `autosched`: the GPUI Kit desktop application (no CLI)
plugins/
  work-report/                     # OpenCode V2 plugin (TypeScript, bun) + backfill script
docs/spec/                         # these specs (source of truth)
```

Dependency direction: `core` ← everybody. `db` ← `linear`, `worklog`,
`estimate`, `replicate`, `app`. Only `app` depends on `gpui-kit`.

### Runtime model

- `app` starts a **tokio multi-thread runtime on a dedicated thread**; its
  `Handle` lives in `Services` (a cheap `Clone` struct built in `main.rs`,
  the composition root, and **injected** into `AppView::new` and from there
  into each child view — no GPUI `Global`, no global state). All DB/network work runs on
  tokio. UI code calls it via `services.spawn(fut)` which returns a
  `futures::channel::oneshot::Receiver`, awaited inside `cx.spawn(...)`, then
  updates entities with `this.update(cx, ...)`. Never block the GPUI main
  thread and never call tokio APIs directly from GPUI executors.
- Long-running background jobs (Linear sync every 5 min, work-report ingestion
  every 2 min, WAL shipper every 1 s, estimation queue) run as tokio tasks
  owned by `Services` and publish change notifications through a
  `tokio::sync::broadcast` channel that the UI forwards into GPUI
  (`DataChanged { kind }`) so views reload.

### Configuration

All configuration is stored in SQLite and edited in the **Settings window**
(spec 12 §2); secrets (API keys) are stored in the OS keyring. There is no
config file and no CLI. Settings sections and their defaults:

| Section | Fields (defaults) |
| --- | --- |
| Linear accounts (spec 13) | per account: name, API key (keyring), `base_url` (`https://api.linear.app/graphql`, test override only), enabled |
| General | timezone (`Europe/Madrid`) |
| Scheduling | hard deadline label (`Hard Deadline`), review state names (`In Review`, `Review`, `To be tested`, `QA`), default strategy (Balanced) |
| Estimation | OpenRouter API key (keyring), `base_url` (`https://openrouter.ai/api/v1`), chat model (`deepseek/deepseek-v4.1-flash`), embedding model (`openai/text-embedding-3-small`), max calls per run (500) |
| Work hours | days (Mon–Fri), start (09:00), end (18:00), meeting fraction (0.5) |
| Work reports | machine name (hostname), idle gap (20 min), trailing pad (5 min), excluded directories (`~/offworld-nexus/autosched`), remote machines (name, ssh destination, reports path `~/.local/share/autosched/work-reports`, ssh args) |
| Backup | enabled (false), endpoint (`https://ams3.digitaloceanspaces.com`), region (`ams3`), bucket, prefix (`autosched`), access key + secret (keyring) |
| Everhour accounts (spec 13) | per account: name, API key (keyring), `base_url` (`https://api.everhour.com`), enabled; day boundary (04:00) |

The database path defaults to `~/.local/share/autosched/autosched.db`; the
developer flag `--db <path>` opens another one (and `AUTOSCHED_NOW` fixes the
clock for tests/demo). These, and the keyring, are read only in `main.rs`.

### Non-goals

- No multi-user support, no server component.
- Autosched only writes to Linear through the "Mark done / Mark canceled" quick actions (spec 02 §Mutations); everything else is a read-only sync.
