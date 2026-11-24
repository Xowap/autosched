/**
 * The plugin's heartbeat (spec 05 §3): the file the app reads to tell an
 * installation that OpenCode really loaded from one that landed after the
 * running process had already discovered its plugins.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { HEARTBEAT_FILE, HEARTBEAT_INTERVAL_MS, HeartbeatWriter, type Heartbeat } from "../src/heartbeat.ts";
import { cleanupDir, tempDir } from "./helpers.ts";

const T0 = Date.parse("2026-10-28T08:51:00.000Z");

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

function makeDir(): string {
  const dir = tempDir("autosched-heartbeat-");
  dirs.push(dir);
  return dir;
}

/** The record of `dir`, as the app reads it. */
function heartbeats(dir: string): Heartbeat | undefined {
  try {
    return JSON.parse(readFileSync(join(dir, HEARTBEAT_FILE), "utf8")) as Heartbeat;
  } catch {
    return undefined;
  }
}

function writer(dir: string, overrides: Partial<ConstructorParameters<typeof HeartbeatWriter>[0]> = {}) {
  return new HeartbeatWriter({ dir, version: "0.1.0", pid: 4242, now: () => T0, ...overrides });
}

describe("HeartbeatWriter", () => {
  test("writes version, pid and both timestamps when OpenCode loads the plugin", () => {
    const dir = makeDir();
    writer(dir).loaded();

    expect(heartbeats(dir)).toEqual({
      version: "0.1.0",
      loaded_at: "2026-10-28T08:51:00.000Z",
      last_seen: "2026-10-28T08:51:00.000Z",
      pid: 4242,
      upload: { last_ok: null, last_error: null, pending: 0 },
    });
    // The write is atomic: the pid-private temporary file is gone.
    expect(readdirSync(dir)).toEqual([HEARTBEAT_FILE]);
  });

  test("creates the machine directory if the plugin reports first", () => {
    const dir = join(makeDir(), "not-yet");
    writer(dir).loaded();
    expect(heartbeats(dir)?.version).toBe("0.1.0");
  });

  test("refreshes last_seen at most once per interval, keeping loaded_at", () => {
    const dir = makeDir();
    const first = writer(dir);
    first.loaded(T0);

    // Events flow within the interval: the file is not rewritten.
    first.touch(T0 + 1_000);
    first.touch(T0 + HEARTBEAT_INTERVAL_MS - 1);
    expect(heartbeats(dir)?.last_seen).toBe("2026-10-28T08:51:00.000Z");

    // The interval has passed: last_seen moves, loaded_at does not.
    first.touch(T0 + HEARTBEAT_INTERVAL_MS);
    expect(heartbeats(dir)).toEqual({
      version: "0.1.0",
      loaded_at: "2026-10-28T08:51:00.000Z",
      last_seen: "2026-10-28T08:53:00.000Z",
      pid: 4242,
      upload: { last_ok: null, last_error: null, pending: 0 },
    });

    // A second process (OpenCode restarted) starts its own loaded_at.
    const second = writer(dir, { pid: 99, now: () => T0 + 3_600_000 });
    second.loaded();
    expect(heartbeats(dir)).toMatchObject({ loaded_at: "2026-10-28T09:51:00.000Z", pid: 99 });
    expect(readdirSync(dir)).toEqual([HEARTBEAT_FILE]);
  });

  test("a first touch without a load writes straight away", () => {
    const dir = makeDir();
    writer(dir).touch(T0 + 5_000);
    expect(heartbeats(dir)?.last_seen).toBe("2026-10-28T08:51:05.000Z");
  });

  test("records upload status at once, without waiting for the last_seen throttle (spec 05 §3a)", () => {
    const dir = makeDir();
    const heartbeat = writer(dir);
    heartbeat.loaded(T0);

    // Within the refresh interval: a status change still writes immediately.
    heartbeat.upload({ last_ok: null, last_error: "uploads are failing", pending: 3 });
    expect(heartbeats(dir)).toEqual({
      version: "0.1.0",
      loaded_at: "2026-10-28T08:51:00.000Z",
      last_seen: "2026-10-28T08:51:00.000Z",
      pid: 4242,
      upload: { last_ok: null, last_error: "uploads are failing", pending: 3 },
    });

    // Recovery is written as promptly as the failure.
    heartbeat.upload({ last_ok: "2026-10-28T08:51:00.000Z", last_error: null, pending: 0 });
    expect(heartbeats(dir)?.upload).toEqual({
      last_ok: "2026-10-28T08:51:00.000Z",
      last_error: null,
      pending: 0,
    });
    expect(readdirSync(dir)).toEqual([HEARTBEAT_FILE]);
  });

  test("keeps the latest upload block across a last_seen refresh (spec 05 §3a)", () => {
    const dir = makeDir();
    const heartbeat = writer(dir);
    heartbeat.loaded(T0);
    heartbeat.upload({ last_ok: "2026-10-28T08:51:30.000Z", last_error: null, pending: 2 });

    // An event then flows and the refresh throttle has passed: the new record
    // moves `last_seen` and still carries what the uploader last reported — the
    // heartbeat can never lose the upload block to a `loaded`/`touch` write.
    heartbeat.touch(T0 + HEARTBEAT_INTERVAL_MS);
    expect(heartbeats(dir)).toEqual({
      version: "0.1.0",
      loaded_at: "2026-10-28T08:51:00.000Z",
      last_seen: "2026-10-28T08:53:00.000Z",
      pid: 4242,
      upload: { last_ok: "2026-10-28T08:51:30.000Z", last_error: null, pending: 2 },
    });
  });

  test("reports a write that cannot happen instead of throwing", () => {
    const dir = makeDir();
    // A file where the machine directory should be: `mkdirSync` fails, and the
    // capture path must keep running.
    writeFileSync(join(dir, "blocked"), "");
    const errors: unknown[] = [];
    const blocked = writer(join(dir, "blocked"), { onError: (error) => errors.push(error) });

    expect(() => blocked.loaded()).not.toThrow();
    expect(() => blocked.touch(T0 + HEARTBEAT_INTERVAL_MS)).not.toThrow();
    expect(errors).toHaveLength(2);
  });
});
