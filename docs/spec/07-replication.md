# Replication: WAL shipping to DigitalOcean Spaces (`autosched-replicate`)

Litestream-like continuous backup, in-process (the app is the only writer).
S3 access via the `object_store` crate (`AmazonS3Builder` with
`with_endpoint(config.endpoint)`, `with_region`, `with_bucket_name`,
`with_virtual_hosted_style_request(false)`), credentials from env vars named
in config. All objects zstd-compressed (level 3).

## Object layout

```
<prefix>/generations/<gen_id>/snapshot.db.zst          # full DB image at generation start
<prefix>/generations/<gen_id>/wal/<seq:016x>.wal.zst    # contiguous runs of committed WAL frames
<prefix>/generations/<gen_id>/meta.json                 # { gen_id, created_at, page_size, base_salt, app_version }
<prefix>/latest.json                                    # { gen_id, updated_at }
```

`gen_id` = `<UTC yyyymmddThhmmss>-<8 hex random>`; lexicographic order = time order.

## Shipping algorithm

SQLite WAL format: 32-byte header (magic, version, page size, checkpoint seq,
salt-1, salt-2, checksums), then frames of `24-byte header + page_size`
bytes. Frame header: page number, *db size after commit* (non-zero ⇒ commit
frame), salt-1, salt-2, checksum-1, checksum-2. Frames are valid only if salts
match the WAL header and the cumulative checksum chain verifies.

1. **Startup**: `PRAGMA wal_autocheckpoint=0` is set on every connection
   (01). SQLite checkpoints and deletes the WAL when the last connection
   closes, so continuity across restarts cannot be proven cheaply: **every
   process start begins a new generation** (the DB is small): `PRAGMA
   wal_checkpoint(TRUNCATE)`, then a **byte copy of the DB file** (not `VACUUM INTO`: it renumbers pages, so later WAL frames would not apply) → upload as snapshot,
   write `meta.json`, update `latest.json`. On graceful shutdown, ship
   pending frames before closing the pool.
2. **Tick (every 1 s, and on `DataChanged`)**: read the `-wal` file from the
   last shipped byte offset; parse frames, verify salts/checksums; take frames
   up to and including the **last commit frame**; if any, upload them as
   the next `wal/<seq>` object (prefixed with the 32-byte WAL header so each
   object is self-describing), advance offset. Partial transactions are never
   shipped.
3. **Checkpoint**: when the WAL exceeds 4 MiB (or every 10 min) *and* all
   frames are shipped: `PRAGMA wal_checkpoint(TRUNCATE)`. A checkpoint resets
   the WAL (new salts); the shipper detects the header change and resets its
   offset to 32 (continuing the same generation; the next object's header
   carries the new salts).
   If the WAL header changed but frames were unshipped (should not happen as
   we own checkpoints), start a new generation.
4. **New generation** daily (first tick after 24 h) to bound restore time.
   Retention: keep the last 7 generations, delete older ones.
5. Errors: retry with backoff (max 60 s), state visible in the UI status bar
   (`Replicated 3s ago` / `Replication failing: <err>`). The app keeps working
   offline and catches up later (the WAL just grows; checkpoints wait).

## Restore

Settings › Backup › **Restore…** (choose a generation; restores into a new file, then the app reopens on it):

**Restore…** lists the generations the bucket holds, newest first, one row per
generation naming the generation, when its newest object was written and how big
its snapshot is — the facts the listing holds. The id alone tells nothing: two
generations of the same second differ only in the random suffix of their id, so
the size and the time are what the user chooses on.

1. Resolve the generation (`latest.json` unless given).
2. Download + decompress the snapshot to `<to>.restoring`.
3. Download WAL objects in `seq` order. Each object holds the WAL header and
   the frames written since the previous object; the checksum chain
   continues from the previous object of the same WAL run (the header pins
   salts/page size; a new header after a checkpoint restarts the chain). A
   missing or broken object fails the restore loudly. For each, parse frames, and **apply committed
   transactions**: write each frame's page at offset `(pgno − 1) × page_size`
   into the file; after a commit frame, truncate/extend the file to
   `db_size × page_size`. Stop at the first invalid object.
4. `PRAGMA integrity_check` must return `ok`; then atomically rename to `<to>`
   (refuse to overwrite an existing DB without `--force`; keep a `.bak`).

The app runs this in two halves, because the database it restores *into* is the
one it has open: **Restore…** downloads the generation into `<db>.restored`
beside it (the database in use is left alone: a file replaced under a live
connection pool keeps the WAL its path names, and the restored file would then
recover that WAL — another database's rows, under an `ok` integrity check), and
the process that reopens on it swaps the file in **before it opens it**, keeping
the database that was in use (with its WAL) as `<db>.bak-<UTC stamp of the
staging run>` — a name of its own, so a restore never overwrites the copy the
one before it kept. The swap is two renames and the staged file's is the last:
a marker whose staged file is gone is a swap a crash interrupted, and the start
that finds one opens the restored database instead of refusing to start; a
marker with neither the staged file nor a database fails loudly. That process
records the restore in the restored database, which is where Activity reads it
(spec 12 §3).

The app offers *Restore from backup…* on first start when no local DB exists
and replication is configured.

## Tests

- Unit: WAL header/frame parser + checksum (both byte orders: magic
  `0x377f0682` = little-endian checksums, `0x377f0683` = big-endian) on WAL
  files produced by real SQLite in a temp dir.
- Integration with `object_store::memory::InMemory` (and `LocalFileSystem`):
  write rows, ship, checkpoint, write more, ship, restore into a new path,
  compare `SELECT` results; kill-in-the-middle simulation (uncommitted frames
  not shipped); generation rollover; retention.
- Optional manual test against real DO Spaces documented in the crate README.
