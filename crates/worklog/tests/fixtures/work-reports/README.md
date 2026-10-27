# Work-report fixture

`backfill/*.jsonl` are slices of the **real** output of the work-report plugin's
history backfill (`plugins/work-report/src/backfill.ts`) on the author's
machine: three files, 246 lines, 27 markers over seven tickets, seven sessions
(two of them child sessions).

What was changed for the commit:

* the `evidence` excerpt of every `marker` line was replaced by
  `[excerpt scrubbed for the committed fixture]` — it quoted real prompts and
  Linear ticket bodies. `evidence` is not used by ingestion nor by interval
  derivation, so the fixture keeps its value;
* nothing else: timestamps, ids, sessions, machines, directories and marker
  confidences are exactly what the plugin wrote.

The slice starts at the beginning of each day's file, so a session may be cut
in the middle and a child session may appear without its parent — that is what
partially copied data looks like, and ingestion must cope with it.

`crates/worklog/tests/fixture_ingest.rs` ingests this tree and locks the 26
intervals and the seven report lines derived from it (spec 05 §6).
