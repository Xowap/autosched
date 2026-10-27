/**
 * Read-only access to an OpenCode history database (spec 05 §4).
 *
 * The user's live database is written by a running OpenCode server, so we never
 * touch it: `copyDatabaseToTemp` copies `.db`, `-wal` and `-shm` into a private
 * temp directory and the copy is opened with `readonly: true` (equivalent to
 * `?mode=ro`).
 *
 * Two schemas are supported:
 *  - OpenCode V2: `session_v2` + `session_message` (`data` JSON);
 *  - legacy: `session` + `message` + `part` (`message.data.role`,
 *    `part.data.type` ∈ `text` / `tool`).
 */

import { Database } from "bun:sqlite";
import { copyFileSync, existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";

export type DbSource = "session_v2" | "legacy" | "none";

export interface SessionRow {
  id: string;
  parentId: string | null;
  directory: string;
  timeCreated: number;
  timeArchived: number | null;
}

export interface MessageRow {
  sessionId: string;
  messageId: string;
  role: "user" | "assistant";
  /** Epoch milliseconds. */
  ts: number;
  text: string;
  tools: { name: string; input: unknown }[];
  skills: string[];
}

export interface ReadOptions {
  /** Only messages with `ts >= since` (epoch ms). */
  since?: number;
}

export interface TempDatabase {
  /** Path of the read-only copy. */
  path: string;
  dir: string;
  cleanup(): void;
}

const AUX_SUFFIXES = ["-wal", "-shm"];

/** Copy `dbPath` (+ `-wal`, `-shm`) into a fresh temp dir; never mutates the source. */
export function copyDatabaseToTemp(dbPath: string, tempRoot?: string): TempDatabase {
  if (!existsSync(dbPath)) throw new Error(`database not found: ${dbPath}`);
  const dir = mkdtempSync(join(tempRoot ?? tmpdir(), "autosched-backfill-"));
  const target = join(dir, basename(dbPath));
  copyFileSync(dbPath, target);
  for (const suffix of AUX_SUFFIXES) {
    const side = `${dbPath}${suffix}`;
    if (existsSync(side)) copyFileSync(side, `${target}${suffix}`);
  }
  return {
    path: target,
    dir,
    cleanup() {
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

/** Open a copy read-only. */
export function openReadOnly(path: string): Database {
  return new Database(path, { readonly: true, create: false });
}

function tableNames(db: Database): Set<string> {
  const rows = db.query("SELECT name FROM sqlite_master WHERE type = 'table'").all() as { name: string }[];
  return new Set(rows.map((row) => row.name));
}

/** Which schema should the backfill read? */
export function detectSource(db: Database): DbSource {
  const tables = tableNames(db);
  if (tables.has("session_v2") && tables.has("session_message")) {
    const row = db
      .query("SELECT count(*) AS n FROM session_message WHERE type IN ('user', 'assistant')")
      .get() as { n: number } | null;
    if ((row?.n ?? 0) > 0) return "session_v2";
  }
  if (tables.has("session") && tables.has("message") && tables.has("part")) {
    const row = db.query("SELECT count(*) AS n FROM message").get() as { n: number } | null;
    if ((row?.n ?? 0) > 0) return "legacy";
  }
  return "none";
}

export function countSessions(db: Database, source: DbSource): number {
  const table = source === "session_v2" ? "session_v2" : "session";
  const row = db.query(`SELECT count(*) AS n FROM ${table}`).get() as { n: number } | null;
  return row?.n ?? 0;
}

// ---------------------------------------------------------------------------
// V2
// ---------------------------------------------------------------------------

interface V2Row {
  session_id: string;
  message_id: string;
  type: string;
  ts: number;
  data: string;
  parent_id: string | null;
  directory: string;
}

function parseJson(value: string): Record<string, unknown> {
  try {
    const parsed = JSON.parse(value);
    return parsed && typeof parsed === "object" ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

/**
 * Skill identifier of a `skill` tool call. OpenCode V2 rows carry
 * `{"id": "model-w-feature"}`; legacy rows and a few plugin paths use
 * `{"name": "model-w-feature"}` — prefer the id.
 */
export function skillIdentifier(input: unknown): string | undefined {
  const record = asRecord(input);
  for (const key of ["id", "name"]) {
    const value = record[key];
    if (typeof value === "string" && value.trim().length > 0) return value.trim();
  }
  return undefined;
}

/** Normalise one assistant content part into a `{name, input}` tool call. */
function v2ToolFromPart(part: Record<string, unknown>): { name: string; input: unknown } | undefined {
  if (part.type !== "tool") return undefined;
  const name = typeof part.name === "string" ? part.name : typeof part.tool === "string" ? part.tool : "";
  if (!name) return undefined;
  const state = asRecord(part.state);
  const input = state.input !== undefined ? state.input : part.input;
  return { name, input };
}

export function v2Message(row: V2Row): MessageRow {
  const data = parseJson(row.data);
  const role = row.type === "user" ? "user" : "assistant";
  const text = typeof data.text === "string" ? data.text : "";
  const tools: { name: string; input: unknown }[] = [];
  const skills: string[] = [];
  if (role === "assistant" && Array.isArray(data.content)) {
    for (const raw of data.content) {
      const part = asRecord(raw);
      if (part.type === "text" && typeof part.text === "string") {
        // Assistant text is never scanned for markers; keep it out of `text`.
        continue;
      }
      const tool = v2ToolFromPart(part);
      if (!tool) continue;
      tools.push(tool);
      if (tool.name === "skill") {
        const skill = skillIdentifier(tool.input);
        if (skill) skills.push(skill);
      }
    }
  }
  return {
    sessionId: row.session_id,
    messageId: row.message_id,
    role,
    ts: row.ts,
    text,
    tools,
    skills,
  };
}

export function sessionFromV2(row: V2SessionRow): SessionRow {
  return {
    id: row.id,
    parentId: row.parent_id ?? null,
    directory: row.directory ?? "",
    timeCreated: row.time_created,
    timeArchived: row.time_archived ?? null,
  };
}

interface V2SessionRow {
  id: string;
  parent_id: string | null;
  directory: string | null;
  time_created: number;
  time_archived: number | null;
}

export function* readV2Sessions(db: Database): Generator<SessionRow> {
  const statement = db.query(
    `SELECT id, parent_id, directory, time_created, time_archived
     FROM session_v2
     ORDER BY time_created, id`,
  );
  for (const row of statement.iterate() as IterableIterator<V2SessionRow>) {
    yield sessionFromV2(row);
  }
}

/** V2 messages of one session, in `seq` order. */
export function* readV2SessionMessages(
  db: Database,
  sessionId: string,
  options: ReadOptions = {},
): Generator<MessageRow> {
  const since = options.since;
  const sql = `SELECT m.session_id AS session_id, m.id AS message_id, m.type AS type,
                      m.time_created AS ts, m.data AS data
               FROM session_message m
               WHERE m.session_id = ? AND m.type IN ('user', 'assistant')
                 ${since !== undefined ? "AND m.time_created >= ?" : ""}
               ORDER BY m.seq`;
  const statement = db.query(sql);
  const rows = (
    since !== undefined ? statement.iterate(sessionId, since) : statement.iterate(sessionId)
  ) as IterableIterator<Omit<V2Row, "parent_id" | "directory">>;
  for (const row of rows) {
    yield v2Message({ ...row, parent_id: null, directory: "" });
  }
}

// ---------------------------------------------------------------------------
// legacy (OpenCode V1)
// ---------------------------------------------------------------------------

interface LegacyMessageRow {
  message_id: string;
  session_id: string;
  ts: number;
  mdata: string;
}

interface LegacyPartRow extends LegacyMessageRow {
  pdata: string;
}

export function* readLegacySessions(db: Database): Generator<SessionRow> {
  const statement = db.query(
    `SELECT id, parent_id, directory, time_created, time_archived
     FROM session
     ORDER BY time_created, id`,
  );
  const rows = statement.iterate() as IterableIterator<{
    id: string;
    parent_id: string | null;
    directory: string | null;
    time_created: number;
    time_archived: number | null;
  }>;
  for (const row of rows) yield sessionFromV2(row);
}

/**
 * Legacy messages of one session: one row per part, grouped back into messages
 * by `message_id` because `part` is where text and tool calls live.
 */
export function* readLegacySessionMessages(
  db: Database,
  sessionId: string,
  options: ReadOptions = {},
): Generator<MessageRow> {
  const sql = `SELECT p.message_id AS message_id, p.session_id AS session_id, m.time_created AS ts,
                      m.data AS mdata, p.data AS pdata
               FROM part p
               JOIN message m ON m.id = p.message_id
               WHERE m.session_id = ?
                 AND json_extract(m.data, '$.role') IN ('user', 'assistant')
                 AND json_extract(p.data, '$.type') IN ('text', 'tool')
                 ${options.since !== undefined ? "AND m.time_created >= ?" : ""}
               ORDER BY m.time_created, m.id, p.id`;
  const statement = db.query(sql);
  const rows = (
    options.since !== undefined ? statement.iterate(sessionId, options.since) : statement.iterate(sessionId)
  ) as IterableIterator<LegacyPartRow>;

  let current: MessageRow | undefined;
  for (const row of rows) {
    if (!current || current.messageId !== row.message_id) {
      if (current) yield current;
      const data = parseJson(row.mdata);
      current = {
        sessionId: row.session_id,
        messageId: row.message_id,
        role: data.role === "assistant" ? "assistant" : "user",
        ts: row.ts,
        text: "",
        tools: [],
        skills: [],
      };
    }
    const part = parseJson(row.pdata);
    if (part.type === "text" && current.role === "user" && typeof part.text === "string") {
      current.text = part.text;
    } else if (part.type === "tool" && current.role === "assistant") {
      const name = typeof part.tool === "string" ? part.tool : typeof part.name === "string" ? part.name : "";
      const state = asRecord(part.state);
      const input = state.input !== undefined ? state.input : part.input;
      if (name) {
        current.tools.push({ name, input });
        if (name === "skill") {
          const skill = skillIdentifier(input);
          if (skill) current.skills.push(skill);
        }
      }
    }
  }
  if (current) yield current;
}
