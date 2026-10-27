---
name: autosched-rust-patterns
description: Autosched's Rust architecture patterns — crate boundaries, the tokio<->GPUI Services bridge, DataChanged notifications, sea-orm 2 entity/migration/repository conventions, the Clock, settings in SQLite + keyring secrets, the JobRunner, and test helpers. Load before touching any crate other than pure algorithm code.
---

# Autosched Rust patterns

## Crate boundaries
`core` (pure) ← `db` ← {`linear`, `worklog`, `estimate`, `replicate`} ← `app`.
Library crates expose async functions taking `&DatabaseConnection` (or a
small struct holding it). They never spawn their own runtime.

## Clock
`autosched_core::clock::Clock` trait `{ fn now(&self) -> DateTime<Utc> }` with
`SystemClock` and `FixedClock`. The app builds one from env
`AUTOSCHED_NOW` (RFC3339) when set. Never call `Utc::now()` in logic code.

## Dependency injection (no global state)
`main.rs` is the **composition root**: it reads env/config, builds concrete
implementations (DB connection, `SystemClock` or `FixedClock`, HTTP clients,
object store…) and passes them down. Libraries never read env vars, never
use statics/singletons. Views receive `Services` (cheap `Clone`) through
their constructor and pass it to child views — **not** a GPUI `Global`.
Use traits at seams that have a fake in tests (`Clock`, `Embedder`,
`AspectExtractor`, `RemoteShell`, `ObjectStore`); concrete types elsewhere.

## tokio ↔ GPUI bridge (`crates/app/src/services.rs`)
```rust
#[derive(Clone)]
pub struct Services { rt: tokio::runtime::Handle, pub db: DatabaseConnection,
                      pub clock: Arc<dyn Clock>, pub config: Arc<Config>,
                      pub events: tokio::sync::broadcast::Sender<DataChanged> }
// Passed explicitly: AppView::new(services, window, cx) -> TriageView::new(services.clone(), …)
impl Services {
    pub fn spawn<F, T>(&self, fut: F) -> futures::channel::oneshot::Receiver<T>
    where F: Future<Output = T> + Send + 'static, T: Send + 'static {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.rt.spawn(async move { let _ = tx.send(fut.await); });
        rx
    }
}
```
The runtime lives on a dedicated std thread started in `main` before GPUI.
UI usage:
```rust
let db = cx.global::<Services>().db.clone();
let rx = cx.global::<Services>().spawn(async move { repo::triage(&db).await });
cx.spawn(async move |this, cx| {
    let result = rx.await?;              // never block; await the oneshot
    this.update(cx, |view, cx| { view.apply(result); cx.notify(); })
}).detach();
```
A GPUI task forwards `events` (broadcast receiver read on tokio, re-sent
through a `futures::channel::mpsc`) to views, which reload on the relevant
`DataChanged { Issues | Buckets | Work | Estimates | Replication | Sync }`.

## sea-orm 2.x
- Check the real API in `~/.cargo/registry/src/*/sea-orm-2.*/` and
  `sea-orm-migration-2.*` (e.g. `examples/` and `src/`). sea-orm 2 differs
  from 0.12/1.x in places; never rely on memory alone.
- Entities: one module per table under `crates/db/src/entity/`, derive
  `DeriveEntityModel`; keep column names identical to `docs/spec/01-data-model.md`.
- Migrations: `crates/migration/src/mYYYYMMDD_NNNNNN_<name>.rs`, schema built
  with the `sea_query` builders (or `manager.get_connection().execute_unprepared`
  for SQLite-specific DDL like CHECK constraints); add to `Migrator::migrations()`.
- Repositories: `crates/db/src/repo/<area>.rs` free async functions returning
  `Result<_, DbErr>` or domain types from `autosched-core`. Conversions
  `Model -> core type` live in `db`.
- Transactions for multi-row writes (`db.transaction(|txn| Box::pin(async move { … }))`).
- Tests: `autosched_db::testing::memory_db().await` (migrated `sqlite::memory:`).

## Settings and secrets
`autosched_db::settings::Settings` (typed sections, serde JSON in the
`setting` table under `config.<section>`, `validate()` returning field
errors) loaded/saved through repo functions; changes publish
`DataChanged::Settings` and the `JobRunner` restarts affected jobs.
Secrets through the injected `Secrets` trait (keyring impl in the app,
in-memory impl for tests). No config file, no env reads except in `main.rs`
(`--db`, `AUTOSCHED_NOW`, `AUTOSCHED_TEST_KEYRING`, `AUTOSCHED_LOG`).

## No CLI
The binary is the desktop app. Only developer flags: `--db <path>`, `--demo`.
Operations (sync, ingest, backfill, restore, export) are UI actions running
through the `JobRunner` (spec 12 §5) and recorded in Activity.

## HTTP clients
`reqwest` with rustls, a `base_url` field for tests, `wiremock` in tests,
retries with exponential backoff on 429/5xx, `tracing` spans per request
(never log secrets or full prompts at info level).
