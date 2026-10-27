#!/usr/bin/env bun
/**
 * History backfill for the Autosched work-report (spec 05 §4).
 *
 * ```
 * bun run backfill.ts [--db ~/.local/share/opencode/opencode.db] [--out <dir>]
 *                     [--since <iso>] [--machine <name>] [--team-keys a,b]
 *                     [--threshold 0.6] [--feature-skills a,b] [--temp-dir <dir>]
 * ```
 *
 * The OpenCode database is copied (`db`, `-wal`, `-shm`) to a temp directory and
 * opened read-only, so the running OpenCode server is never disturbed. Every
 * message is fed through the same `detect()` the live plugin uses, and the
 * resulting events are written to `<out>/backfill/<YYYY-MM-DD>.jsonl`
 * (regenerated from scratch: the backfill is idempotent).
 *
 * `<out>` is the *machine directory* — the parent of `live/` and `backfill/` —
 * and defaults to `$XDG_DATA_HOME/autosched/work-reports/<machine>`.
 */

import { existsSync } from "node:fs";
import { resolve } from "node:path";
import { detect } from "./detector.ts";
import { defaultMachine, defaultMachineDir, makeActivity, makeEnd, makeMarker } from "./events.ts";
import type { EventContext } from "./events.ts";
import {
  copyDatabaseToTemp,
  countSessions,
  detectSource,
  openReadOnly,
  readLegacySessionMessages,
  readLegacySessions,
  readV2SessionMessages,
  readV2Sessions,
  type DbSource,
  type SessionRow,
} from "./opencode-db.ts";
import { DEFAULT_FEATURE_SKILLS } from "./detector.ts";
import { JsonlWriter } from "./writer.ts";
import type { DetectorOptions, WorkEvent } from "./types.ts";

export interface BackfillOptions {
  /** Path of the live OpenCode database. */
  dbPath: string;
  /** Machine directory (parent of `live/` and `backfill/`). */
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
  fallbackUsed: boolean;
  sessions: number;
  totalSessions: number;
  messages: number;
  userMessages: number;
  assistantMessages: number;
  activity: number;
  markers: number;
  ends: number;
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
  const temp = copyDatabaseToTemp(options.dbPath, options.tempRoot);
  try {
    const db = openReadOnly(temp.path);
    const source = detectSource(db);
    if (source === "none") throw new Error(`no OpenCode sessions found in ${options.dbPath}`);
    // Legacy tables are the documented fallback for DBs without `session_v2`.
    const fallbackUsed = source === "legacy";

    const totalSessions = countSessions(db, source);

    const allSessions: SessionRow[] = [];
    const sessionIter = source === "session_v2" ? readV2Sessions(db) : readLegacySessions(db);
    for (const session of sessionIter) allSessions.push(session);

    const writer = new JsonlWriter({ dir: options.outDir, stream: "backfill" });
    writer.reset();
    const files = new Set<string>();

    const markersBySource: Record<string, number> = {};
    const ticketCounts = new Map<string, number>();
    const skippedSessions: string[] = [];
    let sessions = 0;
    let messages = 0;
    let userMessages = 0;
    let assistantMessages = 0;
    let activity = 0;
    let markers = 0;
    let ends = 0;

    const emit = (event: WorkEvent) => {
      writer.append(event);
      files.add(writer.pathFor(event.ts));
    };

    for (const session of allSessions) {
      const ctx = sessionContext(options.machine, session);
      let lastUserText = "";
      let read = 0;
      try {
        const iter =
          source === "session_v2"
            ? readV2SessionMessages(db, session.id, { since: options.since })
            : readLegacySessionMessages(db, session.id, { since: options.since });
        for (const message of iter) {
          read += 1;
          messages += 1;
          if (message.role === "user") {
            userMessages += 1;
            lastUserText = message.text;
          } else {
            assistantMessages += 1;
          }
          emit(makeActivity(ctx, message.ts, message.role, message.messageId));
          activity += 1;

          const detected = detect(
            {
              role: message.role,
              text: message.text,
              tools: message.tools,
              skills: message.skills,
              userText: lastUserText,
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
        log(
          `  ! skipped session ${session.id}: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
      if (read > 0) sessions += 1;
    }

    // Sessions archived before the plugin was installed still get their `end`
    // event, so interval derivation can close their runs.
    for (const session of allSessions) {
      if (session.timeArchived === null || session.timeArchived === undefined) continue;
      if (options.since !== undefined && session.timeArchived < options.since) continue;
      emit(makeEnd(sessionContext(options.machine, session), session.timeArchived));
      ends += 1;
    }

    const topTickets = [...ticketCounts.entries()]
      .map(([ticket, count]) => ({ ticket, count }))
      .sort((a, b) => b.count - a.count || a.ticket.localeCompare(b.ticket))
      .slice(0, 20);

    return {
      db: options.dbPath,
      source,
      out: writer.streamDir(),
      fallbackUsed,
      sessions,
      totalSessions,
      messages,
      userMessages,
      assistantMessages,
      activity,
      markers,
      ends,
      markersBySource,
      topTickets,
      files: files.size,
      skippedSessions,
    };
  } finally {
    temp.cleanup();
  }
}

export function formatSummary(summary: BackfillSummary): string {
  const lines: string[] = [];
  lines.push("autosched work-report backfill");
  lines.push(`  db:            ${summary.db}`);
  lines.push(`  source:        ${summary.source}${summary.fallbackUsed ? " (legacy fallback)" : ""}`);
  lines.push(`  out:           ${summary.out}`);
  lines.push(`  sessions:      ${summary.sessions} of ${summary.totalSessions}`);
  lines.push(
    `  messages:      ${summary.messages} (user ${summary.userMessages}, assistant ${summary.assistantMessages})`,
  );
  lines.push(`  events:        ${summary.activity + summary.markers + summary.ends} (activity ${summary.activity}, marker ${summary.markers}, end ${summary.ends})`);
  const bySource = Object.entries(summary.markersBySource)
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([source, count]) => `${source}=${count}`)
    .join(" ");
  lines.push(`  by source:     ${bySource || "(none)"}`);
  lines.push(`  files:         ${summary.files}`);
  if (summary.skippedSessions.length > 0) {
    lines.push(`  skipped:       ${summary.skippedSessions.length} unreadable session(s): ${summary.skippedSessions.join(", ")}`);
  }
  lines.push("  top tickets:");
  for (const { ticket, count } of summary.topTickets) {
    lines.push(`    ${ticket.padEnd(12)} ${count}`);
  }
  if (summary.topTickets.length === 0) lines.push("    (none)");
  return lines.join("\n");
}

interface ParsedArgs {
  values: Map<string, string>;
  flags: Set<string>;
}

const FLAGS = new Set(["help"]);

const USAGE = `autosched work-report backfill — rebuild work-report JSONL from OpenCode history

Usage: bun run src/backfill.ts [options]

Options:
  --db <path>            OpenCode database (default ~/.local/share/opencode/opencode.db)
  --out <dir>            machine data dir (default $XDG_DATA_HOME/autosched/work-reports/<machine>)
  --since <iso>          only messages at or after this instant (e.g. 2026-10-01 or 2026-10-01T00:00:00Z)
  --machine <name>       machine name written into every event (default os.hostname())
  --team-keys <a,b>      only accept these Linear team keys
  --feature-skills <a,b> skills that count as feature work (default ${DEFAULT_FEATURE_SKILLS.join(",")})
  --threshold <n>        minimum marker confidence (default 0.6)
  --temp-dir <dir>       where to copy the database before reading it
  --help                 show this help
`;

function parseArgs(argv: string[]): ParsedArgs {
  const values = new Map<string, string>();
  const flags = new Set<string>();
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] ?? "";
    if (!arg.startsWith("--")) continue;
    const [rawKey, inline] = arg.slice(2).split(/=(.*)/s, 2);
    const key = rawKey ?? "";
    if (inline !== undefined) {
      values.set(key, inline);
      continue;
    }
    if (FLAGS.has(key)) {
      flags.add(key);
      continue;
    }
    const next = argv[i + 1];
    if (next !== undefined && !next.startsWith("--")) {
      values.set(key, next);
      i += 1;
    } else {
      flags.add(key);
    }
  }
  return { values, flags };
}

export function defaultDbPath(): string {
  const home = process.env.HOME ?? "";
  return resolve(home, ".local", "share", "opencode", "opencode.db");
}

function parseSince(value: string | undefined): number | undefined {
  if (!value) return undefined;
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) throw new Error(`invalid --since value: ${value}`);
  return parsed;
}

export function main(argv: string[], log: (line: string) => void = console.log): number {
  const { values, flags } = parseArgs(argv);
  if (flags.has("help")) {
    log(USAGE);
    return 0;
  }
  const dbPath = values.get("db") ?? defaultDbPath();
  if (!existsSync(dbPath)) {
    log(`error: database not found: ${dbPath}`);
    return 1;
  }
  const machine = values.get("machine") ?? defaultMachine();
  const outDir = values.get("out") ?? defaultMachineDir(machine);
  const detector: DetectorOptions = {};
  const threshold = values.get("threshold");
  if (threshold !== undefined) {
    const parsed = Number(threshold);
    if (!Number.isFinite(parsed)) throw new Error(`invalid --threshold value: ${threshold}`);
    detector.threshold = parsed;
  }
  const teamKeys = values.get("team-keys");
  if (teamKeys) detector.teamKeys = teamKeys.split(",").map((key) => key.trim()).filter(Boolean);
  const featureSkills = values.get("feature-skills");
  if (featureSkills) detector.featureSkills = featureSkills.split(",").map((key) => key.trim()).filter(Boolean);

  const tempDir = values.get("temp-dir");
  const summary = runBackfill({
    dbPath,
    outDir,
    machine,
    detector,
    since: parseSince(values.get("since")),
    tempRoot: tempDir,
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
