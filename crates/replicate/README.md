# autosched-replicate

Litestream-like continuous backup of the Autosched SQLite database to an
S3-compatible bucket, in-process: the app is the only writer, so the shipper
reads the `-wal` file itself instead of hooking into SQLite. Spec:
`docs/spec/07-replication.md`.

## Public API

```rust
// The composition root builds the store (AmazonS3 for DO Spaces) and the clock.
let handle = Replicator::start(db_path, conn, store, prefix, config).await;

handle.status();      // tokio::sync::watch::Receiver<Status> — for the status bar
handle.ship_now().await;   // one cycle, immediately
handle.shutdown().await;   // ships what is pending, then stops

restore(store, prefix, None /* latest */, &target, /*force=*/false).await;
```

Everything is injected (connection, `ObjectStore`, prefix, `Clock`); the crate
never reads the environment and never builds an S3 client.

## Bucket layout

```
<prefix>/generations/<gen_id>/snapshot.db.zst
<prefix>/generations/<gen_id>/wal/<seq:016x>.wal.zst
<prefix>/generations/<gen_id>/meta.json
<prefix>/latest.json
```

`gen_id` is `<UTC yyyymmddThhmmss>-<8 hex random>`. Every object is zstd
(level 3). Each `wal/<seq>` object is a **complete WAL prefix**: the 32-byte
WAL header of its run plus every frame up to and including the last commit
frame at shipping time. That makes each object verifiable against its own
header (salts + the cumulative checksum chain) and idempotent when the objects
are applied in `seq` order.

## What it does

* On start, on generation rollover (default: daily) and whenever retention
  runs: `PRAGMA wal_checkpoint(TRUNCATE)`, copy the database, upload
  `snapshot.db.zst`, `meta.json`, `latest.json` (in that order — a reader never
  sees a generation whose snapshot is missing).
* Every tick (1 s, or on demand): read the `-wal` file, verify the frames,
  upload the frames up to the last commit frame. Frames of an open or torn
  transaction are never shipped.
* Checkpoint when the WAL grew past 4 MiB or 10 minutes passed *and* every
  committed frame is on S3. A checkpoint resets the WAL (new salts, offset 32);
  the shipper follows the new run inside the same generation.
* A checkpoint the shipper did not run (nobody else should, but the app may
  reopen the database) is detected from the database file itself: the frames it
  moved into the file can no longer be shipped, so the next cycle starts a new
  generation instead of continuing with a snapshot that is missing rows.
* Retention keeps the newest 7 generations, ordered by the write time of their
  objects (not by id: two generations can share a second).
* Failures are retried with exponential backoff (max 60 s) and surface through
  `Status::last_error`; the app keeps working offline and catches up later.

## Deliberate deviation from the spec

The spec says to snapshot with `VACUUM INTO '<tmp>'`. That cannot work: WAL
frames address the pages of the **live** database file, and `VACUUM INTO`
rewrites the database so its objects end up on different page numbers
(`sqlite_schema.rootpage` moves; measured on the real Autosched schema, the
indexes come last in the VACUUMed file). Applying frames to a VACUUMed copy
overwrites unrelated pages and `PRAGMA integrity_check` reports
`wrong # of entries in index …`.

The snapshot is therefore a byte copy of the live database file, taken right
after our own TRUNCATE checkpoint (WAL mode keeps the main file stable except
during checkpoints, which this task owns). Page layout is preserved, and the
tests in `tests/shipping.rs` restore and compare `SELECT` results against the
source.

## Tests

```bash
cargo test -p autosched-replicate
```

Unit tests cover the WAL parser and checksum against a real WAL written by
SQLite and against vectors computed by an independent implementation (both byte
orders). Integration tests run real databases in temp dirs against
`object_store::memory::InMemory` and `LocalFileSystem`: ship → checkpoint →
write more → ship → restore, uncommitted frames never shipped, generation
rollover + retention, restore refusals/backups and store failures.

### Manual test against real DigitalOcean Spaces

Not needed for CI, and never run by the test suite. With credentials in the
environment (never in the repository):

```bash
export DO_SPACES_KEY=…  DO_SPACES_SECRET=…
# a tiny ad-hoc binary (or `cargo test -- --ignored`) that builds
# AmazonS3Builder::new()
#     .with_endpoint("https://ams3.digitaloceanspaces.com")
#     .with_region("ams3")
#     .with_bucket_name("<bucket>")
#     .with_access_key_id(env("DO_SPACES_KEY"))
#     .with_secret_access_key(env("DO_SPACES_SECRET"))
#     .with_virtual_hosted_style_request(false)
# and runs the same ship/restore round trip as the integration tests.
```
