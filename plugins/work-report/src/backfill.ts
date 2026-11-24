#!/usr/bin/env bun
/**
 * History backfill for the Autosched work-report (spec 05 §4).
 *
 * ```
 * bun run backfill.ts [--db ~/.local/share/opencode/opencode.db] [--out <dir>]
 *                     [--since <iso>] [--machine <name>] [--team-keys a,b]
 *                     [--temp-dir <dir>]
 * ```
 *
 * The OpenCode database is copied (`db`, `-wal`, `-shm`) to a temp directory and
 * opened read-only, so the running OpenCode server is never disturbed. Every
 * message is fed through the same `detect()` the live plugin uses, and the
 * resulting events are written to `<out>/backfill/<YYYY-MM-DD>.jsonl`
 * (regenerated from scratch: the backfill is idempotent).
 *
 * `<out>` is the *machine directory* — the parent of `backfill/` (and of the
 * legacy `live/` tree an older plugin wrote) — and defaults to
 * `$XDG_DATA_HOME/autosched/work-reports/<machine>`. This is the
 * composition root of the backfill: it resolves the environment (home directory,
 * host name) and the CLI arguments, then injects them.
 */

import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { detect } from "./detector.ts";
import { defaultMachine, defaultMachineDir, makeActivity, makeEnd, makeMarker } from "./events.ts";
import type { EventContext } from "./events.ts";
import {
  detectSource,
  openDatabaseCopy,
  readLegacySessionMessages,
  readLegacySessions,
  readV2SessionMessages,
  readV2Sessions,
  type DbSource,
  type SessionRow,
} from "./opencode-db.ts";
import { JsonlWriter } from "./writer.ts";
import type { DetectorOptions, WorkEvent } from "./types.ts";

export interface BackfillOptions {
  /** Path of the live OpenCode database. */
  dbPath: string;
  /** Machine directory (parent of `backfill/`). */
  outDir: string;
  machine: string;
  detector: DetectorOptions;
  /** Only messages at or after this epoch-ms instant. */
  since?: number;
  /** Where the read-only copy is made (defaults to the OS temp dir). */
  tempRoot?: string;
  log?: (line: string) => void;
}

export interface BackfillSummary {
  db: string;
  source: DbSource;
  out: string;
  /** Sessions that yielded at least one message. */
  sessions: number;
  totalSessions: number;
  messages: number;
  markers: number;
  markersBySource: Record<string, number>;
  topTickets: { ticket: string; count: number }[];
  files: number;
  /** Sessions that could not be read (damaged pages); never fatal. */
  skippedSessions: string[];
}

function sessionContext(machine: string, session: SessionRow): EventContext {
  return {
    machine,
    sessionId: session.id,
    parentSessionId: session.parentId,
    directory: session.directory,
  };
}

/** Run the backfill. Synchronous: `bun:sqlite` is synchronous. */
export function runBackfill(options: BackfillOptions): BackfillSummary {
  const log = options.log ?? ((line: string) => console.log(line));
  const copy = openDatabaseCopy(options.dbPath, options.tempRoot);
  try {
    const db = copy.db;
    const source = detectSource(db);
    if (source === "none") throw new Error(`no OpenCode sessions found in ${options.dbPath}`);

    const writer = new JsonlWriter({ dir: options.outDir });
    writer.reset();
    const files = new Set<string>();
    const markersBySource: Record<string, number> = {};
    const ticketCounts = new Map<string, number>();
    const skippedSessions: string[] = [];
    let sessionsRead = 0;
    let messages = 0;
    let markers = 0;

    const emit = (event: WorkEvent) => {
      writer.append(event);
      files.add(writer.pathFor(event.ts));
    };

    const allSessions = source === "session_v2" ? readV2Sessions(db) : readLegacySessions(db);
    for (const session of allSessions) {
      const ctx = sessionContext(options.machine, session);
      const subagent = session.parentId !== null;
      let lastUserText = "";
      let seenUserMessage = false;
      let read = 0;
      try {
        const sessionMessages =
          source === "session_v2"
            ? readV2SessionMessages(db, session.id, { since: options.since })
            : readLegacySessionMessages(db, session.id, { since: options.since });
        for (const message of sessionMessages) {
          read += 1;
          messages += 1;
          const firstInSession = message.role === "user" && !seenUserMessage;
          if (message.role === "user") {
            lastUserText = message.text;
            seenUserMessage = true;
          }
          emit(makeActivity(ctx, message.ts, message.role, message.messageId));

          const detected = detect(
            {
              role: message.role,
              text: message.text,
              tools: message.tools,
              skills: message.skills,
              userText: lastUserText,
              firstInSession,
              sessionTitle: session.title ?? undefined,
              subagent,
            },
            options.detector,
          );
          for (const marker of detected) {
            emit(makeMarker(ctx, message.ts, message.messageId, marker));
            markers += 1;
            markersBySource[marker.source] = (markersBySource[marker.source] ?? 0) + 1;
            ticketCounts.set(marker.ticket, (ticketCounts.get(marker.ticket) ?? 0) + 1);
          }
        }
      } catch (error) {
        // A damaged page in the live database must not abort the whole
        // backfill: report the session and carry on (we only ever read).
        skippedSessions.push(session.id);
        log(`  ! skipped session ${session.id}: ${error instanceof Error ? error.message : String(error)}`);
      }
      if (read > 0) sessionsRead += 1;

      // Sessions archived before the plugin was installed still get their `end`
      // event, so interval derivation can close their runs.
      if (session.timeArchived === null) continue;
      if (options.since !== undefined && session.timeArchived < options.since) continue;
      emit(makeEnd(sessionContext(options.machine, session), session.timeArchived));
    }

    const topTickets = [...ticketCounts.entries()]
      .map(([ticket, count]) => ({ ticket, count }))
      .sort((a, b) => b.count - a.count || a.ticket.localeCompare(b.ticket))
      .slice(0, 20);

    return {
      db: options.dbPath,
      source,
      out: writer.backfillDir(),
      sessions: sessionsRead,
      totalSessions: allSessions.length,
      messages,
      markers,
      markersBySource,
      topTickets,
      files: files.size,
      skippedSessions,
    };
  } finally {
    copy.dispose();
  }
}

export function formatSummary(summary: BackfillSummary): string {
  const bySource = Object.entries(summary.markersBySource)
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([source, count]) => `${source}=${count}`)
    .join(" ");
  const lines = [
    "autosched work-report backfill",
    `  db:            ${summary.db}`,
    `  source:        ${summary.source}${summary.source === "legacy" ? " (legacy fallback)" : ""}`,
    `  out:           ${summary.out}`,
    `  sessions:      ${summary.sessions} of ${summary.totalSessions}`,
    `  messages:      ${summary.messages}`,
    `  markers:       ${summary.markers}`,
    `  by source:     ${bySource || "(none)"}`,
    `  files:         ${summary.files}`,
  ];
  if (summary.skippedSessions.length > 0) {
    lines.push(
      `  skipped:       ${summary.skippedSessions.length} unreadable session(s): ${summary.skippedSessions.join(", ")}`,
    );
  }
  lines.push("  top tickets:");
  for (const { ticket, count } of summary.topTickets) lines.push(`    ${ticket.padEnd(12)} ${count}`);
  if (summary.topTickets.length === 0) lines.push("    (none)");
  return lines.join("\n");
}

/** Every option the CLI knows; anything else is an error (fail fast). */
const OPTIONS = new Set(["db", "out", "since", "machine", "team-keys", "temp-dir", "help"]);

const USAGE = `autosched work-report backfill — rebuild work-report JSONL from OpenCode history

Usage: bun run src/backfill.ts [options]

Options:
  --db <path>        OpenCode database (default ~/.local/share/opencode/opencode.db)
  --out <dir>        machine data dir (default $XDG_DATA_HOME/autosched/work-reports/<machine>)
  --since <iso>      only messages at or after this instant (e.g. 2026-10-01 or 2026-10-01T00:00:00Z)
  --machine <name>   machine name written into every event (default os.hostname())
  --team-keys <a,b>  only accept these Linear team keys
  --temp-dir <dir>   where to copy the database before reading it (default $TMPDIR)
  --help             show this help
`;

/** `--key value` and `--key=value`; `--help` is stored as an empty value. */
function parseArgs(argv: string[]): Map<string, string> {
  const values = new Map<string, string>();
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] ?? "";
    if (!arg.startsWith("--")) continue;
    const [key = "", inline] = arg.slice(2).split(/=(.*)/s, 2);
    const next = argv[i + 1];
    if (inline !== undefined) {
      values.set(key, inline);
    } else if (next !== undefined && !next.startsWith("--")) {
      values.set(key, next);
      i += 1;
    } else {
      values.set(key, "");
    }
  }
  return values;
}

function defaultDbPath(): string {
  return join(homedir(), ".local", "share", "opencode", "opencode.db");
}

function parseSince(value: string | undefined): number | undefined {
  if (!value) return undefined;
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) throw new Error(`invalid --since value: ${value}`);
  return parsed;
}

export function main(argv: string[], log: (line: string) => void = console.log): number {
  const values = parseArgs(argv);
  const unknown = [...values.keys()].filter((key) => !OPTIONS.has(key));
  if (unknown.length > 0) {
    log(`error: unknown option(s): ${unknown.map((key) => `--${key}`).join(", ")}`);
    return 1;
  }
  if (values.has("help")) {
    log(USAGE);
    return 0;
  }
  const dbPath = values.get("db") ?? defaultDbPath();
  if (!existsSync(dbPath)) {
    log(`error: database not found: ${dbPath}`);
    return 1;
  }
  const machine = values.get("machine") ?? defaultMachine();
  const detector: DetectorOptions = {};
  const teamKeys = values.get("team-keys");
  if (teamKeys) detector.teamKeys = teamKeys.split(",").map((key) => key.trim()).filter(Boolean);

  const summary = runBackfill({
    dbPath,
    outDir: values.get("out") ?? defaultMachineDir(machine),
    machine,
    detector,
    since: parseSince(values.get("since")),
    tempRoot: values.get("temp-dir"),
    log,
  });
  log(formatSummary(summary));
  return 0;
}

if (import.meta.main) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (error) {
    console.error(`[autosched] backfill failed: ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  }
}
