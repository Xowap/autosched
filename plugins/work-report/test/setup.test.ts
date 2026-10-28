/**
 * Plugin wiring tests (spec 05 §3 and review R2): the real `setup()` is driven
 * with a fake OpenCode context — hook registration, subscribed event types,
 * malformed hook payloads and the cleanup path.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Plugin } from "@opencode/plugin";
import { HEARTBEAT_FILE, type Heartbeat } from "../src/heartbeat.ts";
import { setup, readPromptEvent } from "../src/index.ts";
import { WATCHED_EVENTS } from "../src/service.ts";
import { cleanupDir, readJsonlFiles, tempDir } from "./helpers.ts";

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

interface FakeCalls {
  hookName?: string;
  types: string[];
  signal?: AbortSignal;
  disposed: number;
  prompt?: (event: unknown) => unknown;
}

function fakeContext(options: Record<string, unknown>) {
  const calls: FakeCalls = { types: [], disposed: 0 };
  const ctx = {
    options,
    location: { directory: "/repo" },
    session: {
      hook: async (name: string, callback: (event: unknown) => unknown) => {
        calls.hookName = name;
        calls.prompt = callback;
        return {
          dispose: async () => {
            calls.disposed += 1;
          },
        };
      },
      get: async () => ({ parentID: null, location: { directory: "/repo" } }),
    },
    event: {
      subscribe: (subscribeOptions: { types?: readonly string[]; signal?: AbortSignal }) => {
        calls.types = [...(subscribeOptions.types ?? [])];
        calls.signal = subscribeOptions.signal;
        return (async function* () {
          while (!subscribeOptions.signal?.aborted) {
            await new Promise((resolve) => setTimeout(resolve, 5));
          }
        })();
      },
    },
  };
  return { ctx: ctx as unknown as Plugin.Context, calls };
}

function captureErrors<T>(body: () => Promise<T>): Promise<{ result: T; logs: string[] }> {
  const logs: string[] = [];
  const original = console.error;
  console.error = (...args: unknown[]) => {
    logs.push(args.map((arg) => String(arg)).join(" "));
  };
  return body()
    .then((result) => ({ result, logs }))
    .finally(() => {
      console.error = original;
    });
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 25));

describe("setup()", () => {
  test("writes the heartbeat of the loaded plugin in the machine directory", async () => {
    const dir = tempDir("autosched-setup-");
    dirs.push(dir);
    const { ctx } = fakeContext({ dir, machine: "zbook" });

    const cleanup = await setup(ctx);

    const heartbeat = JSON.parse(readFileSync(join(dir, HEARTBEAT_FILE), "utf8")) as Heartbeat;
    const version = JSON.parse(
      readFileSync(new URL("../package.json", import.meta.url), "utf8"),
    ) as { version: string };
    expect(heartbeat.version).toBe(version.version);
    expect(heartbeat.pid).toBe(process.pid);
    expect(Date.parse(heartbeat.loaded_at)).toBeGreaterThan(0);
    expect(heartbeat.last_seen).toBe(heartbeat.loaded_at);
    await cleanup();
  });

  test("registers the prompt hook and subscribes to every watched event type", async () => {
    const dir = tempDir("autosched-setup-");
    dirs.push(dir);
    const { ctx, calls } = fakeContext({ dir, machine: "zbook" });

    const cleanup = await setup(ctx);
    expect(calls.hookName).toBe("prompt");
    expect(calls.types.sort()).toEqual([...WATCHED_EVENTS].sort());
    expect(calls.types).toContain("session.renamed");
    await cleanup();
  });

  test("cleanup aborts the event stream and disposes the hook registration", async () => {
    const dir = tempDir("autosched-setup-");
    dirs.push(dir);
    const { ctx, calls } = fakeContext({ dir, machine: "zbook" });

    const cleanup = await setup(ctx);
    const signal = calls.signal;
    expect(signal?.aborted).toBe(false);
    await cleanup();
    expect(signal?.aborted).toBe(true);
    expect(calls.disposed).toBe(1);
  });

  test("malformed prompt payloads never throw and write nothing", async () => {
    const dir = tempDir("autosched-setup-");
    dirs.push(dir);
    const { ctx, calls } = fakeContext({ dir, machine: "zbook" });
    const cleanup = await setup(ctx);

    const { logs } = await captureErrors(async () => {
      expect(() => calls.prompt?.(undefined)).not.toThrow();
      expect(() => calls.prompt?.(null)).not.toThrow();
      expect(() => calls.prompt?.({})).not.toThrow();
      expect(() => calls.prompt?.({ sessionID: "ses_1" })).not.toThrow();
      expect(() => calls.prompt?.("nonsense")).not.toThrow();
      expect(() => calls.prompt?.({ sessionID: "ses_1", messageID: "msg_1", prompt: null })).not.toThrow();
      await settle();
    });

    expect(logs.filter((line) => line.includes("[autosched]")).length).toBe(6);
    expect(readJsonlFiles(dir)).toEqual([]);
    await cleanup();
  });

  test("a well-formed prompt is captured with the configured directory", async () => {
    const dir = tempDir("autosched-setup-");
    dirs.push(dir);
    const { ctx, calls } = fakeContext({ dir, machine: "zbook" });
    const cleanup = await setup(ctx);

    calls.prompt?.({
      sessionID: "ses_1",
      messageID: "msg_1",
      prompt: { text: "Implement FAH-84", skills: [{ id: "model-w-feature" }] },
    });
    await settle();

    const events = readJsonlFiles(dir).flatMap((entry) => entry.events);
    expect(events.map((event) => event.kind)).toEqual(["activity", "marker"]);
    expect(events[0]).toMatchObject({ session_id: "ses_1", machine: "zbook", directory: "/repo", role: "user" });
    expect(events[1]).toMatchObject({ kind: "marker", ticket: "FAH-84", source: "user_intent" });
    await cleanup();
  });
});

describe("readPromptEvent", () => {
  test("accepts a full payload and defaults missing text/skills", () => {
    expect(readPromptEvent({ sessionID: "ses_1", messageID: "msg_1", prompt: {} })).toEqual({
      sessionID: "ses_1",
      messageID: "msg_1",
      text: "",
      skills: [],
    });
  });

  test("reads skill ids and ignores malformed attachments", () => {
    const payload = readPromptEvent({
      sessionID: "ses_1",
      messageID: "msg_1",
      prompt: { text: "go", skills: [{ id: "model-w-feature" }, { name: "other" }, null, "x"] },
    });
    expect(payload?.skills).toEqual(["model-w-feature"]);
  });

  test("rejects payloads without identifiers", () => {
    expect(readPromptEvent(undefined)).toBeUndefined();
    expect(readPromptEvent(null)).toBeUndefined();
    expect(readPromptEvent({})).toBeUndefined();
    expect(readPromptEvent({ sessionID: "ses_1" })).toBeUndefined();
    expect(readPromptEvent({ messageID: "msg_1" })).toBeUndefined();
    expect(readPromptEvent({ sessionID: "  ", messageID: "msg_1" })).toBeUndefined();
  });
});
