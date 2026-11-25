/**
 * Event construction: ids, timestamps, paths and serialisation.
 *
 * Pure helpers for the JSONL contract of spec 05 §1 — shared by live capture
 * and backfill so that the two produce byte-identical lines for the same input.
 */

import { createHash } from "node:crypto";
import { homedir, hostname } from "node:os";
import { join } from "node:path";
import type { ActivityEvent, EndEvent, EventKind, Marker, MarkerEvent, WorkEvent, WorkEventBase } from "./types.ts";
import { KIND_ACTIVITY, KIND_END, KIND_MARKER } from "./types.ts";

export const EVENT_VERSION = 1 as const;

interface EventIdentity {
  sessionId: string;
  messageId?: string | null;
  ticket?: string | null;
  role?: "user" | "assistant" | null;
}

function sha1Hex(input: string): string {
  return createHash("sha1").update(input, "utf8").digest("hex");
}

/**
 * `id = sha1(session_id + "|" + (message_id ?? "") + "|" + kind + "|" +
 * (ticket ?? "") + "|" + (role ?? ""))` (spec 05 §1).
 */
export function eventId(kind: EventKind, identity: EventIdentity): string {
  return sha1Hex(
    [
      identity.sessionId,
      identity.messageId ?? "",
      kind,
      identity.ticket ?? "",
      identity.role ?? "",
    ].join("|"),
  );
}

/** `2026-10-20T09:12:03.120Z` — `toISOString()` already has exactly 3 decimals. */
export function formatTs(ms: number): string {
  return new Date(ms).toISOString();
}

/**
 * `20261020T091203.120Z`: the fixed-width UTC timestamp of an S3 object name
 * (spec 05 §3a). Lexicographic order is chronological order, which is what the
 * ingestion cursor of §5 relies on.
 */
export function compactUtc(ms: number): string {
  return new Date(ms).toISOString().replace(/[-:]/g, "");
}

/**
 * `YYYY/MM/DD/HH`: the zero-padded UTC folders of a live object key (spec 05
 * §3a). They are those of the same instant as the object's stamp, so full keys
 * sort in time order — no folder ever needs thousands of files.
 */
export function hourFolders(ms: number): string {
  return new Date(ms).toISOString().slice(0, 13).replace(/-/g, "/").replace("T", "/");
}

/** UTC day (`YYYY-MM-DD`) an event belongs to; one file per day. */
export function dayOf(ts: string | number): string {
  return new Date(ts).toISOString().slice(0, 10);
}

/**
 * Absolute path of the backfill JSONL file for an event:
 * `<machine dir>/backfill/<day>.jsonl` (spec 05 §1). The live plugin uploads to
 * S3 instead and never writes files.
 */
export function backfillPath(dir: string, ts: string | number): string {
  return join(dir, "backfill", `${dayOf(ts)}.jsonl`);
}

export function defaultMachine(): string {
  return hostname() || "unknown";
}

/**
 * `$XDG_DATA_HOME/autosched/work-reports/<machine>` (default
 * `~/.local/share/autosched/work-reports/<machine>`), spec 05 §1.
 */
export function defaultMachineDir(machine: string): string {
  const base = process.env.XDG_DATA_HOME?.trim()
    ? process.env.XDG_DATA_HOME.trim()
    : join(homedir(), ".local", "share");
  return join(base, "autosched", "work-reports", machine);
}

/**
 * `$XDG_STATE_HOME/autosched/work-report-outbox/<machine>` (default
 * `~/.local/state/autosched/work-report-outbox/<machine>`), spec 05 §3a: the
 * sealed chunks waiting for an upload. Outside the report tree, so ingestion
 * never reads it.
 */
export function defaultOutboxDir(machine: string): string {
  const base = process.env.XDG_STATE_HOME?.trim()
    ? process.env.XDG_STATE_HOME.trim()
    : join(homedir(), ".local", "state");
  return join(base, "autosched", "work-report-outbox", machine);
}

export interface EventContext {
  machine: string;
  sessionId: string;
  parentSessionId: string | null;
  directory: string;
}

function base(kind: EventKind, ts: number, ctx: EventContext, identity: EventIdentity): WorkEventBase {
  return {
    v: EVENT_VERSION,
    id: eventId(kind, identity),
    ts: formatTs(ts),
    machine: ctx.machine,
    session_id: ctx.sessionId,
    parent_session_id: ctx.parentSessionId,
    directory: ctx.directory,
  };
}

export function makeActivity(
  ctx: EventContext,
  ts: number,
  role: "user" | "assistant",
  messageId: string,
): ActivityEvent {
  return {
    ...base(KIND_ACTIVITY, ts, ctx, { sessionId: ctx.sessionId, messageId, role }),
    kind: KIND_ACTIVITY,
    role,
    message_id: messageId,
  };
}

export function makeMarker(ctx: EventContext, ts: number, messageId: string, marker: Marker): MarkerEvent {
  return {
    ...base(KIND_MARKER, ts, ctx, {
      sessionId: ctx.sessionId,
      messageId,
      ticket: marker.ticket,
    }),
    kind: KIND_MARKER,
    ticket: marker.ticket,
    source: marker.source,
    confidence: marker.confidence,
    evidence: marker.evidence,
    message_id: messageId,
  };
}

export function makeEnd(ctx: EventContext, ts: number): EndEvent {
  return {
    ...base(KIND_END, ts, ctx, { sessionId: ctx.sessionId }),
    kind: KIND_END,
  };
}

/** One JSON object per line, `\n` terminated (spec 05 §1). */
export function serializeEvent(event: WorkEvent): string {
  return `${JSON.stringify(event)}\n`;
}
