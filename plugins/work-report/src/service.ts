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
 *  - nothing ever throws out of a hook.
 */

import { detect } from "./detector.ts";
import { makeActivity, makeEnd, makeMarker } from "./events.ts";
import type { EventContext } from "./events.ts";
import type { DetectorOptions, MessageInput, WorkEvent } from "./types.ts";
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

const EVENTS = {
  created: "session.created",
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

  private readonly sessions = new Map<string, SessionInfo>();
  private readonly buffers = new Map<string, AssistantBuffer>();
  private readonly toolNames = new Map<string, string>();
  private readonly currentAssistant = new Map<string, string>();
  private readonly pendingSkills = new Map<string, string[]>();
  private readonly lastUserText = new Map<string, string>();
  private readonly emitted = new Set<string>();

  constructor(options: ServiceOptions) {
    this.machine = options.machine;
    this.detector = options.detector ?? {};
    this.fallbackDirectory = options.fallbackDirectory ?? "";
    this.now = options.now ?? (() => Date.now());
    this.resolveSession = options.resolveSession;
    this.onError = options.onError ?? ((error) => console.error("[autosched] work-report plugin error", error));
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

      const markers = detect({ role: "user", text: input.text, tools: [], skills: [] }, this.detector);
      for (const marker of markers) this.emit(makeMarker(ctx, ts, input.messageID, marker));
    } catch (error) {
      this.onError(error);
    }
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
          });
          return;
        }
        case EVENTS.archived:
        case EVENTS.deleted: {
          this.flushSession(sessionID);
          const ctx = this.context(sessionID, await this.sessionInfo(sessionID));
          this.emit(makeEnd(ctx, ts));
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

  private emit(event: WorkEvent): void {
    if (this.emitted.has(event.id)) return;
    this.emitted.add(event.id);
    this.writer.append(event);
  }
}
