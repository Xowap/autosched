/**
 * Read-only access to an OpenCode history database (spec 05 §4).
 *
 * The user's live database is written by a running OpenCode server, so we never
 * touch it: `openDatabaseCopy` copies `.db`, `-wal` and `-shm` into a private
 * temp directory and opens the copy `readonly: true` (equivalent to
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
  /** Session title (`session_v2.title` / `session.title`), when set. */
  title: string | null;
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

interface ReadOptions {
  /** Only messages with `ts >= since` (epoch ms). */
  since?: number;
}

export interface DatabaseCopy {
  /** Read-only handle on the copy. */
  db: Database;
  /** Close the copy and delete the temp directory it lives in. */
  dispose(): void;
}

const AUX_SUFFIXES = ["-wal", "-shm"];

/** Copy `dbPath` (+ `-wal`, `-shm`) into a fresh temp dir and open it read-only. */
export function openDatabaseCopy(dbPath: string, tempRoot?: string): DatabaseCopy {
  if (!existsSync(dbPath)) throw new Error(`database not found: ${dbPath}`);
  const dir = mkdtempSync(join(tempRoot ?? tmpdir(), "autosched-backfill-"));
  const target = join(dir, basename(dbPath));
  copyFileSync(dbPath, target);
  for (const suffix of AUX_SUFFIXES) {
    const side = `${dbPath}${suffix}`;
    if (existsSync(side)) copyFileSync(side, `${target}${suffix}`);
  }
  const db = new Database(target, { readonly: true, create: false });
  return {
    db,
    dispose() {
      db.close();
      rmSync(dir, { recursive: true, force: true });
    },
  };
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

// ---------------------------------------------------------------------------
// V2
// ---------------------------------------------------------------------------

interface V2MessageRow {
  session_id: string;
  message_id: string;
  type: string;
  ts: number;
  data: string;
}

function parseJson(value: string): Record<string, unknown> {
  return JSON.parse(value) as Record<string, unknown>;
}

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : {};
}

/**
 * Skill identifier of a `skill` tool call. OpenCode V2 rows carry
 * `{"id": "model-w-feature"}`; legacy rows and a few plugin paths use
 * `{"name": "model-w-feature"}` — prefer the id.
 */
function skillIdentifier(input: unknown): string | undefined {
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

export function v2Message(row: V2MessageRow): MessageRow {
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

/** Columns both `session_v2` and the legacy `session` table provide. */
interface SessionColumns {
  id: string;
  parent_id: string | null;
  directory: string;
  title: string | null;
  time_created: number;
  time_archived: number | null;
}

function toSession(row: SessionColumns): SessionRow {
  return {
    id: row.id,
    parentId: row.parent_id,
    directory: row.directory,
    title: row.title,
    timeCreated: row.time_created,
    timeArchived: row.time_archived,
  };
}

export function readV2Sessions(db: Database): SessionRow[] {
  const statement = db.query(
    `SELECT id, parent_id, directory, title, time_created, time_archived
     FROM session_v2
     ORDER BY time_created, id`,
  );
  return (statement.all() as SessionColumns[]).map(toSession);
}

/** V2 messages of one session, in `seq` order. */
export function readV2SessionMessages(db: Database, sessionId: string, options: ReadOptions = {}): MessageRow[] {
  const since = options.since;
  const sql = `SELECT m.session_id AS session_id, m.id AS message_id, m.type AS type,
                      m.time_created AS ts, m.data AS data
               FROM session_message m
               WHERE m.session_id = ? AND m.type IN ('user', 'assistant')
                 ${since !== undefined ? "AND m.time_created >= ?" : ""}
               ORDER BY m.seq`;
  const rows = (
    since !== undefined ? db.query(sql).all(sessionId, since) : db.query(sql).all(sessionId)
  ) as V2MessageRow[];
  return rows.map(v2Message);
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

export function readLegacySessions(db: Database): SessionRow[] {
  const statement = db.query(
    `SELECT id, parent_id, directory, title, time_created, time_archived
     FROM session
     ORDER BY time_created, id`,
  );
  return (statement.all() as SessionColumns[]).map(toSession);
}

/**
 * Legacy messages of one session: one row per part, grouped back into messages
 * by `message_id` because `part` is where text and tool calls live.
 */
export function readLegacySessionMessages(
  db: Database,
  sessionId: string,
  options: ReadOptions = {},
): MessageRow[] {
  const sql = `SELECT p.message_id AS message_id, p.session_id AS session_id, m.time_created AS ts,
                      m.data AS mdata, p.data AS pdata
               FROM part p
               JOIN message m ON m.id = p.message_id
               WHERE m.session_id = ?
                 AND json_extract(m.data, '$.role') IN ('user', 'assistant')
                 AND json_extract(p.data, '$.type') IN ('text', 'tool')
                 ${options.since !== undefined ? "AND m.time_created >= ?" : ""}
               ORDER BY m.time_created, m.id, p.id`;
  const rows = (
    options.since !== undefined ? db.query(sql).all(sessionId, options.since) : db.query(sql).all(sessionId)
  ) as LegacyPartRow[];

  const messages: MessageRow[] = [];
  let current: MessageRow | undefined;
  for (const row of rows) {
    if (!current || current.messageId !== row.message_id) {
      if (current) messages.push(current);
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
  if (current) messages.push(current);
  return messages;
}
