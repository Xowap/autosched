/**
 * Autosched work-report plugin (OpenCode V2 server part).
 *
 * Captures user prompts, assistant messages, tool calls and skill activations
 * into the JSONL work-report contract of spec 05 §1, and uploads them to S3
 * (spec 05 §3a), so `autosched worklog` can tell when a Linear ticket was
 * actually worked on.
 *
 * Design constraints from the spec:
 *  - never mutate the prompt (the hook is read-only for us);
 *  - never throw out of a hook — catch, `console.error` with the `[autosched]`
 *    prefix, continue;
 *  - no network calls on the capture path (events are buffered and uploaded by
 *    `Uploader` on its timer).
 *
 * It also writes the heartbeat the app reads to tell "the plugin is installed"
 * from "OpenCode actually loaded it" (spec 05 §3, `src/heartbeat.ts`).
 *
 * This module is the composition root for the live path: it resolves the OpenCode
 * options, the host name, the data/state/config directories (the only place
 * `process.env` and `os.hostname()` are read) and injects them — with the S3
 * `ObjectPut`, the clock and the flush timer — into `Uploader` and
 * `WorkReportService`.
 */

import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { Plugin } from "@opencode/plugin";
import { defaultCredentialsPath, loadCredentials } from "./credentials.ts";
import { defaultMachine, defaultMachineDir, defaultOutboxDir } from "./events.ts";
import { HeartbeatWriter } from "./heartbeat.ts";
import { s3ObjectPut } from "./s3.ts";
import { intervalScheduler, Uploader } from "./uploader.ts";
import { WorkReportService, WATCHED_EVENTS } from "./service.ts";
import type { DetectorOptions } from "./types.ts";

const PLUGIN_ID = "autosched.work-report";

/** Flush interval when the option is absent (spec 05 §3a). */
const DEFAULT_FLUSH_SECONDS = 60;

export interface PluginConfig {
  machine: string;
  dir: string;
  outboxDir: string;
  credentials: string;
  flushSeconds: number;
  detector: DetectorOptions;
}

function asString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
}

/** Option lists are JSON arrays; anything else is ignored (spec 05 §3). */
function asStringArray(value: unknown): string[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const strings = value.filter((item): item is string => typeof item === "string" && item.trim().length > 0);
  return strings.length > 0 ? strings.map((item) => item.trim()) : undefined;
}

function asPositiveNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : undefined;
}

/**
 * Expand a `~` path the way a shell would (spec 05 §3).
 *
 * The installer writes the report directory and the credentials path into
 * `opencode.json` as they are configured, and a remote machine's entry is a
 * `~` path (the application does not know that machine's home). This process
 * runs on the machine, so it can resolve the home itself; `join` on a literal
 * `~/…` would create a directory named `~`.
 */
export function expandHome(path: string): string {
  if (path === "~") return homedir();
  if (path.startsWith("~/")) return join(homedir(), path.slice(2));
  return path;
}

/** Options from `plugins: [{ package: …, options: {…} }]` (spec 05 §3). */
export function readOptions(options: Readonly<Record<string, unknown>> | undefined): PluginConfig {
  const source = options ?? {};
  const machine = asString(source.machine) ?? defaultMachine();
  const detector: DetectorOptions = {};
  const threshold = source.threshold;
  if (typeof threshold === "number" && Number.isFinite(threshold)) detector.threshold = threshold;
  const teamKeys = asStringArray(source.teamKeys);
  if (teamKeys) detector.teamKeys = teamKeys;
  const featureSkills = asStringArray(source.featureSkills);
  if (featureSkills) detector.featureSkills = featureSkills;
  const dir = asString(source.dir);
  const credentials = asString(source.credentials);
  return {
    machine,
    dir: dir ? expandHome(dir) : defaultMachineDir(machine),
    outboxDir: defaultOutboxDir(machine),
    credentials: credentials ? expandHome(credentials) : defaultCredentialsPath(),
    flushSeconds: asPositiveNumber(source.flushSeconds) ?? DEFAULT_FLUSH_SECONDS,
    detector,
  };
}

/** Skill ids selected on a prompt (`PromptInput.SkillAttachment.id`). */
function promptSkills(prompt: unknown): string[] {
  const attached = (prompt as { skills?: unknown } | null | undefined)?.skills;
  if (!Array.isArray(attached)) return [];
  return attached.flatMap((skill) => {
    const id = (skill as { id?: unknown } | null | undefined)?.id;
    return typeof id === "string" && id.length > 0 ? [id] : [];
  });
}

/**
 * The version of the plugin this module belongs to (`package.json`, spec 05 §3).
 *
 * The heartbeat says which version the running OpenCode loaded, so the app can
 * tell "the new version is installed but the old one is still running" from
 * "installed and loaded". A plugin whose own version cannot be read writes no
 * heartbeat at all (the app then reports the plugin as not loaded) and says so
 * once in the log: guessing a version would be worse than the missing file.
 */
export function pluginVersion(): string | undefined {
  try {
    const raw = readFileSync(new URL("../package.json", import.meta.url), "utf8");
    const version = (JSON.parse(raw) as { version?: unknown }).version;
    if (typeof version === "string" && version.trim().length > 0) return version.trim();
    console.error("[autosched] work-report plugin: package.json has no version");
    return undefined;
  } catch (error) {
    console.error("[autosched] work-report plugin: cannot read its version", error);
    return undefined;
  }
}

interface PromptPayload {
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

/**
 * Plugin setup. Exported (and dependency-free apart from `ctx`) so the hook
 * registration, the subscribed event types and the cleanup path can be tested
 * with a fake context.
 */
export async function setup(ctx: Plugin.Context): Promise<Plugin.Cleanup> {
  const config = readOptions(ctx.options);

  // The heartbeat (spec 05 §3): written the moment OpenCode loads this plugin,
  // so the app can tell an installation that is really running from one that
  // landed after the running `opencode serve` had already discovered its
  // plugins. Refreshed by the service while events flow.
  const version = pluginVersion();
  const heartbeat = version ? new HeartbeatWriter({ dir: config.dir, version }) : undefined;
  heartbeat?.loaded();

  // Live events are buffered and uploaded to S3 by the uploader (spec 05 §3a);
  // the capture service below only hands it events. The uploader's `start`
  // uploads what a previous run left in the outbox, without blocking plugin load.
  const uploader = new Uploader({
    outboxDir: config.outboxDir,
    machine: config.machine,
    readCredentials: () => loadCredentials(config.credentials),
    objectPut: s3ObjectPut(),
    heartbeat,
    now: () => Date.now(),
    schedule: intervalScheduler,
    flushMs: config.flushSeconds * 1000,
  });
  void uploader.start();

  const service = new WorkReportService({
    machine: config.machine,
    detector: config.detector,
    heartbeat,
    now: () => Date.now(),
    fallbackDirectory: ctx.location?.directory ?? "",
    writer: uploader,
    resolveSession: async (sessionID) => {
      const info = await ctx.session.get({ sessionID: sessionID as never });
      // A session we did not see created: we know its location and title, but
      // not whether the next prompt is its first (R3/R5).
      return {
        parentID: info.parentID ?? null,
        directory: info.location?.directory ?? "",
        title: info.title,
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
      for await (const event of ctx.event.subscribe({ types: WATCHED_EVENTS, signal: controller.signal })) {
        await service.onEvent(event);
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
    await uploader.close();
    await registration.dispose();
  };
}

// `Plugin.define` is an identity function: OpenCode only needs the object.
// Keeping the import type-only means the plugin has no runtime dependency, so
// OpenCode can install it straight from Git without a package install of its
// own (spec 05 §3).
const plugin: Plugin.Plugin = {
  id: PLUGIN_ID,
  setup,
};

export default plugin;
