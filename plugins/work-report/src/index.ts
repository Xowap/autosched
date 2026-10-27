/**
 * Autosched work-report plugin (OpenCode V2 server part).
 *
 * Captures user prompts, assistant messages, tool calls and skill activations
 * into the JSONL work-report contract of spec 05 §1, so `autosched worklog`
 * can tell when a Linear ticket was actually worked on.
 *
 * Design constraints from the spec:
 *  - never mutate the prompt (the hook is read-only for us);
 *  - never throw out of a hook — catch, `console.error` with the `[autosched]`
 *    prefix, continue;
 *  - no network calls on the capture path.
 */

import { Plugin } from "@opencode/plugin";
import { defaultMachine, defaultMachineDir } from "./events.ts";
import { WorkReportService, type ServiceEvent, WATCHED_EVENTS } from "./service.ts";
import type { DetectorOptions } from "./types.ts";

export const PLUGIN_ID = "autosched.work-report";

interface PluginConfig {
  machine: string;
  dir: string;
  detector: DetectorOptions;
}

function asString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
}

function asNumber(value: unknown): number | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string") {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return undefined;
}

function asStringArray(value: unknown): string[] | undefined {
  if (Array.isArray(value)) {
    const strings = value.filter((item): item is string => typeof item === "string" && item.trim().length > 0);
    return strings.map((item) => item.trim());
  }
  if (typeof value === "string") {
    const parts = value.split(",").map((part) => part.trim()).filter(Boolean);
    return parts.length > 0 ? parts : undefined;
  }
  return undefined;
}

/** Options from `plugins: [{ package: …, options: {…} }]` (spec 05 §3). */
export function readOptions(options: Readonly<Record<string, unknown>> | undefined): PluginConfig {
  const source = options ?? {};
  const machine = asString(source.machine) ?? defaultMachine();
  const dir = asString(source.dir) ?? defaultMachineDir(machine);
  const detector: DetectorOptions = {};
  const threshold = asNumber(source.threshold);
  if (threshold !== undefined) detector.threshold = threshold;
  const teamKeys = asStringArray(source.teamKeys);
  if (teamKeys) detector.teamKeys = teamKeys;
  const featureSkills = asStringArray(source.featureSkills);
  if (featureSkills) detector.featureSkills = featureSkills;
  return { machine, dir, detector };
}

const WATCHED = [...WATCHED_EVENTS] as const;

/** Skill ids selected on a prompt (`PromptInput.SkillAttachment.id`). */
function promptSkills(prompt: unknown): string[] {
  const attached = (prompt as { skills?: unknown } | null | undefined)?.skills;
  if (!Array.isArray(attached)) return [];
  return attached.flatMap((skill) => {
    const id = (skill as { id?: unknown } | null | undefined)?.id;
    return typeof id === "string" && id.length > 0 ? [id] : [];
  });
}

export interface PromptPayload {
  sessionID: string;
  messageID: string;
  text: string;
  skills: string[];
}

/**
 * Validate a `session.hook("prompt", …)` payload. Returns `undefined` when
 * OpenCode handed us something unusable, so the hook can log and return instead
 * of writing an event with empty identifiers.
 */
export function readPromptEvent(event: unknown): PromptPayload | undefined {
  const record = (event ?? {}) as { sessionID?: unknown; messageID?: unknown; prompt?: unknown };
  const sessionID = asString(record.sessionID);
  const messageID = asString(record.messageID);
  const prompt = record.prompt;
  if (!sessionID || !messageID || !prompt || typeof prompt !== "object") return undefined;
  const text = (prompt as { text?: unknown }).text;
  return {
    sessionID,
    messageID,
    text: typeof text === "string" ? text : "",
    skills: promptSkills(prompt),
  };
}

export type Cleanup = () => Promise<void> | void;

/**
 * Plugin setup. Exported (and dependency-free apart from `ctx`) so the hook
 * registration, the subscribed event types and the cleanup path can be tested
 * with a fake context.
 */
export async function setup(ctx: Plugin.Context): Promise<Cleanup> {
  const config = readOptions(ctx.options);

  const service = new WorkReportService({
    dir: config.dir,
    machine: config.machine,
    detector: config.detector,
    fallbackDirectory: ctx.location?.directory ?? "",
    resolveSession: async (sessionID) => {
      const info = await ctx.session.get({ sessionID: sessionID as never });
      return {
        parentID: (info.parentID as string | undefined) ?? null,
        directory: info.location?.directory ?? "",
      };
    },
  });

  // Capture user prompts without touching them. The hook body is fully guarded:
  // a malformed payload must never surface as an exception to OpenCode.
  const registration = await ctx.session.hook("prompt", (event) => {
    try {
      const payload = readPromptEvent(event);
      if (!payload) {
        console.error("[autosched] work-report prompt hook: malformed payload");
        return;
      }
      void service
        .onPrompt(payload)
        .catch((error) => console.error("[autosched] work-report prompt hook failed", error));
    } catch (error) {
      console.error("[autosched] work-report prompt hook failed", error);
    }
  });

  const controller = new AbortController();
  void (async () => {
    try {
      for await (const event of ctx.event.subscribe({ types: WATCHED, signal: controller.signal })) {
        await service.onEvent(event as unknown as ServiceEvent);
      }
    } catch (error) {
      if (!controller.signal.aborted) {
        console.error("[autosched] work-report event stream failed", error);
      }
    }
  })();

  return async () => {
    controller.abort();
    service.close();
    await registration.dispose();
  };
}

export default Plugin.define({
  id: PLUGIN_ID,
  setup,
});
