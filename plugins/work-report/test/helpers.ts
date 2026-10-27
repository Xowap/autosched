/**
 * Test helpers: JSON-schema validation of every emitted event, plus builders for
 * the two OpenCode database shapes the backfill understands.
 */

import { Database } from "bun:sqlite";
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import Ajv2020, { type ValidateFunction } from "ajv/dist/2020.js";
import addFormats from "ajv-formats";
import type { WorkEvent } from "../src/types.ts";
import type { EventSink } from "../src/writer.ts";

const schemaUrl = new URL("../schema/work-event.schema.json", import.meta.url);
export const workEventSchema = JSON.parse(readFileSync(schemaUrl, "utf8")) as object;

const ajv = new Ajv2020({ allErrors: true, strict: false });
addFormats(ajv);
export const validateWorkEvent: ValidateFunction = ajv.compile(workEventSchema);

/** Throws with the schema errors when `event` does not satisfy the contract. */
export function assertValidEvent(event: WorkEvent): void {
  if (!validateWorkEvent(event)) {
    throw new Error(
      `event does not match work-event.schema.json: ${JSON.stringify(validateWorkEvent.errors)}\n${JSON.stringify(event)}`,
    );
  }
}

/** In-memory sink for service tests. */
export class MemorySink implements EventSink {
  readonly dir: string;
  readonly events: WorkEvent[] = [];
  fail = false;

  constructor(dir = "/tmp/autosched-memory") {
    this.dir = dir;
  }

  append(event: WorkEvent): boolean {
    if (this.fail) return false;
    this.events.push(event);
    return true;
  }

  ofKind(kind: WorkEvent["kind"]): WorkEvent[] {
    return this.events.filter((event) => event.kind === kind);
  }
}

export function tempDir(prefix = "autosched-test-"): string {
  return mkdtempSync(join(tmpdir(), prefix));
}

export function cleanupDir(dir: string): void {
  rmSync(dir, { recursive: true, force: true });
}

export interface V2Fixture {
  sessions: {
    id: string;
    parent_id?: string | null;
    directory: string;
    time_created: number;
    time_archived?: number | null;
  }[];
  messages: {
    id: string;
    session_id: string;
    /** `user` | `assistant` */
    type: string;
    seq: number;
    time_created: number;
    /** Raw `data` JSON string or object. */
    data: string | Record<string, unknown>;
  }[];
}

/** Create a temp OpenCode V2 database from fixture rows. */
export function makeV2Db(path: string, fixture: V2Fixture): void {
  const db = new Database(path, { create: true });
  db.run(`CREATE TABLE session_v2 (
    id text PRIMARY KEY,
    parent_id text,
    slug text NOT NULL DEFAULT '',
    directory text NOT NULL,
    version text NOT NULL DEFAULT '2.0.0',
    time_created integer NOT NULL,
    time_updated integer NOT NULL DEFAULT 0,
    time_archived integer
  )`);
  db.run(`CREATE TABLE session_message (
    id text PRIMARY KEY,
    session_id text NOT NULL,
    type text NOT NULL,
    seq integer NOT NULL,
    time_created integer NOT NULL,
    time_updated integer NOT NULL DEFAULT 0,
    data text NOT NULL
  )`);
  // Same indexes as the real OpenCode database: the backfill relies on
  // `session_message_session_seq_idx` to read one session at a time.
  db.run("CREATE INDEX session_message_session_seq_idx ON session_message (session_id, seq)");
  db.run("CREATE INDEX session_message_session_type_seq_idx ON session_message (session_id, type, seq)");
  db.run("CREATE INDEX session_message_time_created_idx ON session_message (time_created)");
  const insertSession = db.query(
    "INSERT INTO session_v2 (id, parent_id, directory, time_created, time_updated, time_archived) VALUES (?, ?, ?, ?, ?, ?)",
  );
  for (const session of fixture.sessions) {
    insertSession.run(
      session.id,
      session.parent_id ?? null,
      session.directory,
      session.time_created,
      session.time_created,
      session.time_archived ?? null,
    );
  }
  const insertMessage = db.query(
    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
  );
  for (const message of fixture.messages) {
    insertMessage.run(
      message.id,
      message.session_id,
      message.type,
      message.seq,
      message.time_created,
      message.time_created,
      typeof message.data === "string" ? message.data : JSON.stringify(message.data),
    );
  }
  db.close();
}

export interface LegacyFixture {
  sessions: { id: string; parent_id?: string | null; directory: string; time_created: number }[];
  /** `raw` overrides the stored `data` JSON (used to simulate damaged rows). */
  messages: { id: string; session_id: string; time_created: number; role: "user" | "assistant"; raw?: string }[];
  parts: { id: string; message_id: string; session_id: string; time_created: number; data: Record<string, unknown> }[];
}

/** Create a temp legacy (OpenCode V1) database from fixture rows. */
export function makeLegacyDb(path: string, fixture: LegacyFixture): void {
  const db = new Database(path, { create: true });
  db.run(`CREATE TABLE session (
    id text PRIMARY KEY,
    parent_id text,
    directory text NOT NULL,
    time_created integer NOT NULL,
    time_updated integer NOT NULL DEFAULT 0,
    time_archived integer
  )`);
  db.run(`CREATE TABLE message (
    id text PRIMARY KEY,
    session_id text NOT NULL,
    time_created integer NOT NULL,
    time_updated integer NOT NULL DEFAULT 0,
    data text NOT NULL
  )`);
  db.run(`CREATE TABLE part (
    id text PRIMARY KEY,
    message_id text NOT NULL,
    session_id text NOT NULL,
    time_created integer NOT NULL,
    time_updated integer NOT NULL DEFAULT 0,
    data text NOT NULL
  )`);
  const insertSession = db.query(
    "INSERT INTO session (id, parent_id, directory, time_created, time_updated) VALUES (?, ?, ?, ?, ?)",
  );
  for (const session of fixture.sessions) {
    insertSession.run(session.id, session.parent_id ?? null, session.directory, session.time_created, session.time_created);
  }
  const insertMessage = db.query(
    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?)",
  );
  for (const message of fixture.messages) {
    insertMessage.run(
      message.id,
      message.session_id,
      message.time_created,
      message.time_created,
      message.raw ?? JSON.stringify({ role: message.role, time: { created: message.time_created } }),
    );
  }
  const insertPart = db.query(
    "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?)",
  );
  for (const part of fixture.parts) {
    insertPart.run(part.id, part.message_id, part.session_id, part.time_created, part.time_created, JSON.stringify(part.data));
  }
  db.close();
}

/** Read every line of every JSONL file under `dir` (recursive). */
export function readJsonlFiles(dir: string): { file: string; events: WorkEvent[] }[] {
  const out: { file: string; events: WorkEvent[] }[] = [];
  const walk = (current: string) => {
    for (const entry of readdirSync(current)) {
      const full = join(current, entry);
      if (statSync(full).isDirectory()) {
        walk(full);
      } else if (entry.endsWith(".jsonl")) {
        const events = readFileSync(full, "utf8")
          .split("\n")
          .filter((line) => line.trim().length > 0)
          .map((line) => JSON.parse(line) as WorkEvent);
        out.push({ file: full, events });
      }
    }
  };
  walk(dir);
  return out;
}
