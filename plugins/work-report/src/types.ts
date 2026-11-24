/**
 * Shared types for the Autosched work-report plugin.
 *
 * The on-disk contract is `plugins/work-report/schema/work-event.schema.json`
 * (spec 05 §1). Everything here is pure data: no IO, no OpenCode imports, so it
 * can be reused by the live plugin (`src/index.ts`) and by the history backfill
 * (`src/backfill.ts`).
 */

/**
 * Marker provenance, in decreasing order of credibility (this is also the
 * tie-break order).
 *
 * `manual` is the exception: no rule of this module produces it. It is what the
 * application writes itself when the user says **Start working**
 * (`docs/spec/08-ui.md` §Quick actions), at confidence 1.0, and it is listed
 * here because the on-disk contract (spec 05 §1) accepts it.
 */
export type MarkerSource =
  | "linear_tool"
  | "skill"
  | "git_branch"
  | "linear_url"
  | "user_intent"
  | "commit"
  | "user_mention"
  | "manual";

/**
 * Tie-break order for equal-confidence signals. The event id is derived from
 * `(session, message, kind, ticket, role)` and therefore does **not** include
 * the source: one message can only ever contribute one marker per ticket, so a
 * ticket matched by several rules must be resolved deterministically.
 */
export const SOURCE_PRIORITY: readonly MarkerSource[] = [
  "linear_tool",
  "skill",
  "git_branch",
  "linear_url",
  "user_intent",
  "commit",
  "user_mention",
  "manual",
];

/**
 * Confidence per signal source (spec 05 §2 table). A rule with its own value
 * (R5/R6/R7 of `user-text.ts`) passes it explicitly.
 */
export const MARKER_CONFIDENCE: Readonly<Record<MarkerSource, number>> = {
  linear_tool: 0.9,
  skill: 0.9,
  git_branch: 0.85,
  linear_url: 0.85,
  user_intent: 0.85,
  commit: 0.7,
  user_mention: 0.4,
  // The user said so himself; nothing this module detects is ever that sure.
  manual: 1.0,
};

/** One assistant tool call: the tool name and its decoded input. */
export interface ToolCall {
  name: string;
  input: unknown;
}

/** A detected (ticket, signal) pair for one message. */
export interface Marker {
  ticket: string;
  source: MarkerSource;
  confidence: number;
  /** Short excerpt (≤ 200 chars) that justified the marker. */
  evidence: string;
}

/** Input of `detect()`, mirroring spec 05 §2. */
export interface MessageInput {
  role: "user" | "assistant";
  text: string;
  /** Assistant tool calls: the tool name and its decoded input. */
  tools: ToolCall[];
  /** Skills activated in this turn. */
  skills: string[];
  /**
   * Text of the user prompt this assistant turn answers. Only used by the
   * `skill` rule for assistant messages, because the ticket must come from the
   * user text (spec 05 §2: "assistant *text* never creates markers").
   */
  userText?: string;
  /**
   * True when this is the session's first user message (R3 pasted ticket body,
   * R5 single-id session title). The live plugin sees the first prompt of every
   * session it observes; the backfill knows it from `seq`.
   */
  firstInSession?: boolean;
  /**
   * Session title, when known: live from `session.created` / `session.renamed`,
   * backfill from `session_v2.title` (R5/R6/R7-title).
   */
  sessionTitle?: string;
  /** True when the session is a subagent session (`parentID` set) → R7. */
  subagent?: boolean;
}

export interface DetectorOptions {
  /** Markers below this confidence are not emitted (default 0.6). */
  threshold?: number;
  /** If non-empty, only these Linear team keys are accepted. */
  teamKeys?: readonly string[];
  /** Skills that count as "this is a feature implementation" (default `["model-w-feature"]`). */
  featureSkills?: readonly string[];
}

export const KIND_ACTIVITY = "activity";
export const KIND_MARKER = "marker";
export const KIND_END = "end";

export type EventKind = typeof KIND_ACTIVITY | typeof KIND_MARKER | typeof KIND_END;

/**
 * Live events are uploaded to S3 (spec 05 §3a); the history backfill writes
 * `backfill/`. `live/` is kept for the legacy `live/<date>.jsonl` files that
 * plugin versions before 0.2.0 wrote, which ingestion still reads.
 */
export type EventStream = "live" | "backfill";

/** Fields every event carries; `id` is `sha1(session_id|message_id|kind|ticket|role)`. */
export interface WorkEventBase {
  /** Contract version. */
  v: 1;
  /** `sha1(session_id|message_id|kind|ticket|role)`, stable across live capture and backfill. */
  id: string;
  ts: string;
  machine: string;
  session_id: string;
  parent_session_id: string | null;
  /**
   * Working directory of the session; `null` for a `manual` event, which ran in
   * no OpenCode session (spec 08 §Quick actions).
   */
  directory: string | null;
}

/** One `activity` per user message and one per assistant message. */
export interface ActivityEvent extends WorkEventBase {
  kind: typeof KIND_ACTIVITY;
  role: "user" | "assistant";
  message_id: string;
}

/** Work on `ticket` starts in this session at `ts`. */
export interface MarkerEvent extends WorkEventBase {
  kind: typeof KIND_MARKER;
  ticket: string;
  source: MarkerSource;
  confidence: number;
  evidence: string;
  message_id: string;
}

/** Explicit end of work in a session (archived/deleted). */
export interface EndEvent extends WorkEventBase {
  kind: typeof KIND_END;
}

export type WorkEvent = ActivityEvent | MarkerEvent | EndEvent;
