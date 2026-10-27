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

export default Plugin.define({
  id: "autosched.work-report",
  async setup(ctx) {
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

    // Capture user prompts without touching them.
    await ctx.session.hook("prompt", (event) => {
      const attached = event.prompt.skills;
      const skills: string[] = Array.isArray(attached)
        ? attached.flatMap((skill) => (typeof skill?.id === "string" ? [String(skill.id)] : []))
        : [];
      void service
        .onPrompt({
          sessionID: String(event.sessionID),
          messageID: String(event.messageID),
          text: event.prompt.text ?? "",
          skills,
        })
        .catch((error) => console.error("[autosched] work-report prompt hook failed", error));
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

    return () => {
      controller.abort();
      service.close();
    };
  },
});
