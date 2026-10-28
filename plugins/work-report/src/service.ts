/**
 * Live capture service (spec 05 §3).
 *
 * Turns OpenCode V2 hook/event traffic into work-report JSONL events. All state
 * is in-memory and the class is IO-free apart from the injected `JsonlWriter`,
 * which makes the whole live path unit-testable with a fake event stream.
 *
 * Capture policy:
 *  - one `activity` per user prompt and one per assistant message id (first seen);
 *  - assistant tool calls are buffered per assistant message and evaluated when
 *    the step ends (or when the buffer goes stale), so a ticket matched by
 *    several tool calls yields exactly one marker;
 *  - markers are emitted into `live/<YYYY-MM-DD>.jsonl`;
 *  - session titles arrive late (`session.created` / `session.renamed`, spec 05
 *    §2 R5/R6): every user prompt is remembered, and when a title shows up the
 *    prompts of that session are re-evaluated — the extra markers are written
 *    with the **original message `ts`** and therefore the same deterministic id,
 *    which ingestion resolves in favour of the highest confidence (spec 05 §5);
 *  - the heartbeat (spec 05 §3) is refreshed whenever an event passes through,
 *    throttled to one write per interval by `HeartbeatWriter`;
 *  - nothing ever throws out of a hook.
 */

import { detect } from "./detector.ts";
import { makeActivity, makeEnd, makeMarker } from "./events.ts";
import type { EventContext } from "./events.ts";
import type { HeartbeatSink } from "./heartbeat.ts";
import type { DetectorOptions, MessageInput, WorkEvent } from "./types.ts";
import { KIND_MARKER } from "./types.ts";
import { JsonlWriter, type EventSink } from "./writer.ts";

/** Structural view of the events we consume (keeps `@opencode/client` out of our imports). */
export interface ServiceEvent {
  type: string;
  created?: number;
  data?: Record<string, unknown>;
}

export interface PromptInput {
  sessionID: string;
  messageID: string;
  text: string;
  /** Skill ids selected on the prompt (OpenCode `PromptInput.SkillAttachment`). */
  skills?: string[];
}

export interface SessionInfo {
  parentID: string | null;
  directory: string;
  /** Session title when known (`session.created` / `session.renamed` / `session.get`). */
  title?: string;
  /**
   * True when this plugin observed the session's creation, so the first prompt
   * it sees really is the session's first message (R3/R5). Sessions resolved
   * from `resolveSession` cannot know.
   */
  fromCreation?: boolean;
}

export interface ServiceOptions {
  /** Machine directory: the parent of `live/` and `backfill/`. */
  dir: string;
  machine: string;
  detector?: DetectorOptions;
  /** Directory used when a session's own location is unknown (usually the plugin's location). */
  fallbackDirectory?: string;
  now?: () => number;
  writer?: EventSink;
  /**
   * The heartbeat to refresh while events flow (spec 05 §3): the app reads it
   * to tell an installed plugin from one OpenCode really loaded.
   */
  heartbeat?: HeartbeatSink;
  /** Optional lookup for sessions created before the plugin loaded. */
  resolveSession?: (sessionID: string) => Promise<SessionInfo | undefined>;
  onError?: (error: unknown) => void;
}

interface AssistantBuffer {
  sessionID: string;
  messageID: string;
  /** Timestamp (ms) of the first event seen for this assistant message. */
  ts: number;
  lastSeen: number;
  tools: { name: string; input: unknown }[];
  skills: string[];
}

/** Events older than this are flushed even without a step boundary. */
const STALE_BUFFER_MS = 10 * 60 * 1000;

/**
 * User prompts kept per session so a late session title can be applied to them
 * (R5/R6). Sessions are short (median 4 prompts); the cap only protects a
 * long-lived plugin against pathological sessions.
 */
const MAX_REMEMBERED_PROMPTS = 64;

/** A user prompt kept until the session title is known. */
interface PromptRecord {
  messageID: string;
  ts: number;
  text: string;
  /** True when this is the session's first user message (R3/R5). */
  firstInSession: boolean;
}

const EVENTS = {
  created: "session.created",
  renamed: "session.renamed",
  archived: "session.archived",
  deleted: "session.deleted",
  stepStarted: "session.step.started",
  stepEnded: "session.step.ended",
  stepFailed: "session.step.failed",
  textEnded: "session.text.ended",
  toolInputStarted: "session.tool.input.started",
  toolCalled: "session.tool.called",
  skillActivated: "session.skill.activated",
} as const;

/** Event types the live plugin subscribes to. */
export const WATCHED_EVENTS = Object.values(EVENTS);

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

export class WorkReportService {
  private readonly writer: EventSink;
  private readonly machine: string;
  private readonly detector: DetectorOptions;
  private readonly fallbackDirectory: string;
  private readonly now: () => number;
  private readonly resolveSession?: (sessionID: string) => Promise<SessionInfo | undefined>;
  private readonly onError: (error: unknown) => void;
  private readonly heartbeat?: HeartbeatSink;

  private readonly sessions = new Map<string, SessionInfo>();
  private readonly buffers = new Map<string, AssistantBuffer>();
  private readonly toolNames = new Map<string, string>();
  private readonly currentAssistant = new Map<string, string>();
  private readonly pendingSkills = new Map<string, string[]>();
  private readonly lastUserText = new Map<string, string>();
  private readonly prompts = new Map<string, PromptRecord[]>();
  private readonly firstPromptSeen = new Set<string>();
  /** Best confidence already written per event id (see `emit`). */
  private readonly emitted = new Map<string, number>();

  constructor(options: ServiceOptions) {
    this.machine = options.machine;
    this.detector = options.detector ?? {};
    this.fallbackDirectory = options.fallbackDirectory ?? "";
    this.now = options.now ?? (() => Date.now());
    this.resolveSession = options.resolveSession;
    this.onError = options.onError ?? ((error) => console.error("[autosched] work-report plugin error", error));
    this.heartbeat = options.heartbeat;
    this.writer = options.writer ?? new JsonlWriter({ dir: options.dir, stream: "live", onError: this.onError });
  }

  /** `ctx.session.hook("prompt", …)` — capture a user prompt, never mutate it. */
  async onPrompt(input: PromptInput): Promise<void> {
    try {
      const ts = this.now();
      const session = await this.sessionInfo(input.sessionID);
      const ctx = this.context(input.sessionID, session);
      this.emit(makeActivity(ctx, ts, "user", input.messageID));
      this.lastUserText.set(input.sessionID, input.text);

      // Skills selected on the prompt are attached to the assistant message
      // that consumes them (the `skill` signal is emitted once, from the
      // assistant turn, exactly like the backfill does).
      for (const skill of input.skills ?? []) this.rememberSkill(input.sessionID, skill);

      const firstInSession = session.fromCreation === true && !this.firstPromptSeen.has(input.sessionID);
      this.firstPromptSeen.add(input.sessionID);
      // Only a message evaluated while the title is unknown can still gain an
      // R5/R6 marker: once the title is known there is nothing to remember.
      if (session.title === undefined) {
        const remembered = this.promptList(input.sessionID);
        remembered.push({ messageID: input.messageID, ts, text: input.text, firstInSession });
        if (remembered.length > MAX_REMEMBERED_PROMPTS) remembered.shift();
      }

      const markers = detect(this.userMessage(session, input.text, firstInSession), this.detector);
      for (const marker of markers) this.emit(makeMarker(ctx, ts, input.messageID, marker));
    } catch (error) {
      this.onError(error);
    }
  }

  /** The `MessageInput` of a user prompt, with the session context it needs. */
  private userMessage(session: SessionInfo, text: string, firstInSession: boolean): MessageInput {
    return {
      role: "user",
      text,
      tools: [],
      skills: [],
      firstInSession,
      sessionTitle: session.title,
      subagent: session.parentID !== null,
    };
  }

  /** One event from `ctx.event.subscribe(...)`. Never throws. */
  async onEvent(event: ServiceEvent): Promise<void> {
    try {
      const data = (event.data ?? {}) as Record<string, unknown>;
      const sessionID = str(data.sessionID);
      if (!sessionID) return;
      const ts = typeof event.created === "number" ? event.created : this.now();

      switch (event.type) {
        case EVENTS.created: {
          const location = (data.location ?? {}) as Record<string, unknown>;
          this.sessions.set(sessionID, {
            parentID: str(data.parentID) ?? null,
            directory: str(location.directory) ?? this.fallbackDirectory,
            title: str(data.title),
            fromCreation: true,
          });
          return;
        }
        case EVENTS.renamed: {
          // The title is generated from the conversation, so it usually arrives
          // after the prompts: apply it retroactively (R5/R6, spec 05 §2).
          const title = str(data.title);
          if (!title) return;
          const session = await this.sessionInfo(sessionID);
          this.sessions.set(sessionID, { ...session, title });
          this.emitTitleMarkers(sessionID);
          return;
        }
        case EVENTS.archived:
        case EVENTS.deleted: {
          this.flushSession(sessionID);
          const ctx = this.context(sessionID, await this.sessionInfo(sessionID));
          this.emit(makeEnd(ctx, ts));
          this.prompts.delete(sessionID);
          this.firstPromptSeen.delete(sessionID);
          return;
        }
        case EVENTS.stepStarted: {
          const messageID = str(data.assistantMessageID);
          if (!messageID) return;
          this.switchAssistant(sessionID, messageID, ts);
          return;
        }
        case EVENTS.stepEnded:
        case EVENTS.stepFailed: {
          const messageID = str(data.assistantMessageID);
          if (messageID) {
            this.ensureActivity(sessionID, messageID, ts);
            this.flushAssistant(sessionID, messageID);
          }
          this.sweepStale(ts, messageID ? this.key(sessionID, messageID) : undefined);
          return;
        }
        case EVENTS.toolInputStarted: {
          const callID = str(data.id);
          const name = str(data.name);
          if (callID && name) this.toolNames.set(this.key(sessionID, callID), name);
          return;
        }
        case EVENTS.toolCalled: {
          const messageID = str(data.assistantMessageID);
          const callID = str(data.id);
          if (!messageID) return;
          this.ensureActivity(sessionID, messageID, ts);
          const buffer = this.buffer(sessionID, messageID, ts);
          buffer.tools.push({
            name: (callID ? this.toolNames.get(this.key(sessionID, callID)) : undefined) ?? "unknown",
            input: data.input,
          });
          buffer.lastSeen = ts;
          this.sweepStale(ts, this.key(sessionID, messageID));
          return;
        }
        case EVENTS.skillActivated: {
          // `SkillID` is the stable identifier (`model-w-feature`); `SkillName`
          // is a display name.
          const skill = str(data.id) ?? str(data.name);
          if (skill) this.rememberSkill(sessionID, skill);
          return;
        }
        case EVENTS.textEnded: {
          const messageID = str(data.assistantMessageID);
          if (messageID) {
            this.ensureActivity(sessionID, messageID, ts);
            this.switchAssistant(sessionID, messageID, ts);
          }
          this.sweepStale(ts);
          return;
        }
        default:
          return;
      }
    } catch (error) {
      this.onError(error);
    }
  }

  /** Flush everything (plugin unload). */
  close(): void {
    for (const buffer of [...this.buffers.values()]) this.flushAssistant(buffer.sessionID, buffer.messageID);
    this.buffers.clear();
  }

  /** Remember a skill activation until the assistant turn that consumes it is flushed. */
  private rememberSkill(sessionID: string, skill: string): void {
    const pending = this.pendingSkillList(sessionID);
    if (!pending.includes(skill)) pending.push(skill);
  }

  private key(sessionID: string, id: string): string {
    return `${sessionID}\u0000${id}`;
  }

  /** User prompts of a session, kept until its title is known (R5/R6). */
  private promptList(sessionID: string): PromptRecord[] {
    const existing = this.prompts.get(sessionID);
    if (existing) return existing;
    const created: PromptRecord[] = [];
    this.prompts.set(sessionID, created);
    return created;
  }

  /**
   * Re-evaluate the remembered prompts of a session now that its title is known.
   * Markers are written with the original message `ts` and id, so a title that
   * arrives late produces exactly the events the backfill produces.
   */
  private emitTitleMarkers(sessionID: string): void {
    const session = this.sessionOf(sessionID);
    const ctx = this.context(sessionID, session);
    for (const prompt of this.promptList(sessionID)) {
      const markers = detect(this.userMessage(session, prompt.text, prompt.firstInSession), this.detector);
      for (const marker of markers) this.emit(makeMarker(ctx, prompt.ts, prompt.messageID, marker));
    }
  }

  /** Skills remembered for a session until the next assistant message consumes them. */
  private pendingSkillList(sessionID: string): string[] {
    const existing = this.pendingSkills.get(sessionID);
    if (existing) return existing;
    const created: string[] = [];
    this.pendingSkills.set(sessionID, created);
    return created;
  }

  private async sessionInfo(sessionID: string): Promise<SessionInfo> {
    const known = this.sessions.get(sessionID);
    if (known) return known;
    if (this.resolveSession) {
      try {
        const resolved = await this.resolveSession(sessionID);
        if (resolved) {
          this.sessions.set(sessionID, resolved);
          return resolved;
        }
      } catch (error) {
        this.onError(error);
      }
    }
    const fallback: SessionInfo = { parentID: null, directory: this.fallbackDirectory };
    this.sessions.set(sessionID, fallback);
    return fallback;
  }

  private context(sessionID: string, session: SessionInfo): EventContext {
    return {
      machine: this.machine,
      sessionId: sessionID,
      parentSessionId: session.parentID,
      directory: session.directory,
    };
  }

  private ensureActivity(sessionID: string, messageID: string, ts: number): void {
    this.emit(makeActivity(this.context(sessionID, this.sessionOf(sessionID)), ts, "assistant", messageID));
  }

  private switchAssistant(sessionID: string, messageID: string, ts: number): void {
    const previous = this.currentAssistant.get(sessionID);
    if (previous && previous !== messageID) this.flushAssistant(sessionID, previous);
    this.currentAssistant.set(sessionID, messageID);
    // Create the buffer now so skills arriving without a tool call still land on
    // this assistant message.
    this.buffer(sessionID, messageID, ts);
  }

  /** Known location of a session, or the plugin's own directory. */
  private sessionOf(sessionID: string): SessionInfo {
    return this.sessions.get(sessionID) ?? { parentID: null, directory: this.fallbackDirectory };
  }

  private buffer(sessionID: string, messageID: string, ts: number): AssistantBuffer {
    const key = this.key(sessionID, messageID);
    let buffer = this.buffers.get(key);
    if (!buffer) {
      buffer = { sessionID, messageID, ts, lastSeen: ts, tools: [], skills: [] };
      this.buffers.set(key, buffer);
    }
    return buffer;
  }

  private flushAssistant(sessionID: string, messageID: string): void {
    const key = this.key(sessionID, messageID);
    const buffer = this.buffers.get(key);
    if (!buffer) return;
    buffer.skills.push(...this.pendingSkillList(sessionID));
    this.pendingSkills.set(sessionID, []);
    this.buffers.delete(key);

    const input: MessageInput = {
      role: "assistant",
      text: "",
      tools: buffer.tools,
      skills: buffer.skills,
      userText: this.lastUserText.get(sessionID) ?? "",
    };
    const ctx = this.context(sessionID, this.sessionOf(sessionID));
    for (const marker of detect(input, this.detector)) {
      this.emit(makeMarker(ctx, buffer.ts, messageID, marker));
    }
  }

  private flushSession(sessionID: string): void {
    for (const buffer of [...this.buffers.values()]) {
      if (buffer.sessionID === sessionID) this.flushAssistant(sessionID, buffer.messageID);
    }
  }

  /** Flush buffers with no traffic for a while (missing step boundary safety net). */
  private sweepStale(now: number, keep?: string): void {
    for (const buffer of [...this.buffers.values()]) {
      if (keep && this.key(buffer.sessionID, buffer.messageID) === keep) continue;
      if (now - buffer.lastSeen >= STALE_BUFFER_MS) this.flushAssistant(buffer.sessionID, buffer.messageID);
    }
  }

  /**
   * Write an event once. The only exception is a marker re-evaluated with a
   * *better* source or confidence: the event id does not include either, so a
   * message first captured as a low-confidence `user_mention` and later
   * re-evaluated with a session title gets the same id — that upgrade is written
   * so ingestion can keep the highest-confidence version of the id
   * (spec 05 §5). Equal or weaker versions are dropped. Non-marker events have
   * no confidence and are never rewritten.
   */
  private emit(event: WorkEvent): void {
    // Every event is a sign of life, including the ones this class drops as
    // duplicates below: refresh the heartbeat the app reads to tell an
    // installed plugin from a loaded one (spec 05 §3, `heartbeat.ts`). It is
    // throttled there, so this costs nothing on the capture path.
    this.heartbeat?.touch(this.now());
    const isMarker = event.kind === KIND_MARKER;
    const written = this.emitted.get(event.id);
    if (written !== undefined && (!isMarker || event.confidence <= written)) return;
    this.emitted.set(event.id, isMarker ? event.confidence : 0);
    this.writer.append(event);
  }
}
