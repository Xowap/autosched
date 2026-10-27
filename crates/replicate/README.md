# autosched-replicate

Litestream-like continuous backup of the Autosched SQLite database to an
S3-compatible bucket, in-process: the app is the only writer, so the shipper
reads the `-wal` file itself instead of hooking into SQLite. Spec:
`docs/spec/07-replication.md`.

## Public API

```rust
// The composition root builds the store (AmazonS3 for DO Spaces) and the clock.
let handle = Replicator::start(db_path, conn, store, prefix, config);

handle.status();           // tokio::sync::watch::Receiver<Status> — for the status bar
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
(level 3).

Each `wal/<seq>` object is the 32-byte WAL header of its run plus **the frames
written since the previous object**, up to and including the last commit frame.
The objects of one generation are therefore consecutive byte ranges of one WAL:
restore replays them in `seq` order and continues the cumulative checksum chain
from one object to the next, only restarting it at the object whose header
carries new salts (a checkpoint between two objects). Shipping the whole WAL
prefix every tick instead would re-upload the same pages at every tick — up to
`checkpoint_bytes` (4 MiB) per second, i.e. gigabytes a day for a WAL that
never grows past a few hundred kilobytes — so only the new frames go out.

## What it does

* On start, on generation rollover (default: daily) and whenever retention
  runs: `PRAGMA wal_checkpoint(TRUNCATE)`, copy the database file, upload
  `snapshot.db.zst`, `meta.json`, `latest.json` (in that order — a reader never
  sees a generation whose snapshot is missing). The snapshot is a byte copy
  rather than the `VACUUM INTO` the spec first asked for: `VACUUM` renumbers
  pages, so the WAL frames shipped afterwards would overwrite unrelated pages of
  the copy and `PRAGMA integrity_check` would fail.
* Every tick (1 s, or on demand): read the `-wal` file, verify the frames
  (salts + checksum chain), upload the new committed frames. Frames of an open
  or torn transaction are never shipped.
* Checkpoint when the WAL grew past 4 MiB or 10 minutes passed *and* every
  committed frame is on S3. A checkpoint resets the WAL (new salts, offset 32);
  the shipper follows the new run inside the same generation.
* A change to the database file that this task did not make means somebody else
  checkpointed the WAL. Rows checkpointed away before we ever read them cannot
  be shipped any more, so the next cycle starts a new generation (a fresh
  snapshot) instead of continuing with one that lost rows — the WAL header alone
  cannot see those frames.
* Retention keeps the newest 7 generations, ordered by the write time of their
  objects (not by id: two generations can share a second).
* Failures are retried with exponential backoff (max 60 s) and surface through
  `Status::last_error`; the app keeps working offline and catches up later.

## Restore

`restore()` resolves the generation (`latest.json` unless one is named),
downloads the snapshot to `<to>.restoring`, applies every WAL object in `seq`
order and only then renames the file into place, keeping the previous file as
`<to>.bak` (a restore without `force` refuses to overwrite it).

An object that does not fit the chain — corrupt, truncated, or missing from the
middle of the WAL — makes the restore fail with `InvalidWalObject` instead of
quietly returning a database that lost transactions; deleting the damaged tail
restores the state before it.

## Tests

```bash
cargo test -p autosched-replicate
```

Unit tests cover the WAL parser and checksum against a real WAL written by
SQLite and against vectors computed by an independent implementation (both byte
orders), and pin the content of a shipped object against the WAL file itself.
Integration tests run real databases in temp dirs against
`object_store::memory::InMemory` and `LocalFileSystem`: ship → checkpoint →
write more → ship → restore, uncommitted frames never shipped, generation
rollover + retention, restore refusals/backups, a hole in the WAL chain and
store failures.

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
