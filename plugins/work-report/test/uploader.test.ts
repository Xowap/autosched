/**
 * The live uploader (spec 05 §3a): in-memory batching, the outbox, the S3
 * object names and the upload status. Every port is a fake — clock, timer,
 * credentials reader and `ObjectPut` — so nothing touches the network.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { compactUtc, formatTs, makeActivity, serializeEvent } from "../src/events.ts";
import type { CredentialsResult, UploadCredentials } from "../src/credentials.ts";
import { DEFAULT_FLUSH_MS, Uploader, objectKey, type Scheduler, type TimerHandle } from "../src/uploader.ts";
import type { WorkEvent } from "../src/types.ts";
import { cleanupDir, FakeObjectPut, RecordingHeartbeat, tempDir } from "./helpers.ts";

const T0 = Date.parse("2026-10-20T09:12:03.120Z");

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

const CREDENTIALS: UploadCredentials = {
  endpoint: "http://127.0.0.1:8333",
  region: "us-east-1",
  bucket: "autosched-backup",
  prefix: "backups/autosched",
  access_key_id: "upload-key",
  secret_access_key: "upload-secret",
};

const VALID: CredentialsResult = { ok: true, credentials: CREDENTIALS };

/** A scheduler that records the callback and counts cancellations. */
class FakeScheduler {
  callback?: () => void;
  ms?: number;
  cancelled = 0;
  readonly schedule: Scheduler = (callback, ms) => {
    this.callback = callback;
    this.ms = ms;
    const handle: TimerHandle = { cancel: () => (this.cancelled += 1) };
    return handle;
  };
}

function activity(ts: number, messageId: string): WorkEvent {
  return makeActivity(
    { machine: "zbook", sessionId: "ses_1", parentSessionId: null, directory: "/repo" },
    ts,
    "user",
    messageId,
  );
}

interface Harness {
  uploader: Uploader;
  objectPut: FakeObjectPut;
  heartbeat: RecordingHeartbeat;
  scheduler: FakeScheduler;
  outboxDir: string;
  clock: { now: number };
  reads: { count: number };
  errors: unknown[];
}

function harness(overrides: Partial<ConstructorParameters<typeof Uploader>[0]> = {}): Harness {
  const outboxDir = tempDir("autosched-outbox-");
  dirs.push(outboxDir);
  const objectPut = new FakeObjectPut();
  const heartbeat = new RecordingHeartbeat();
  const scheduler = new FakeScheduler();
  const clock = { now: T0 };
  const reads = { count: 0 };
  const errors: unknown[] = [];
  const uploader = new Uploader({
    outboxDir,
    machine: "zbook",
    pid: 4242,
    readCredentials: () => {
      reads.count += 1;
      return VALID;
    },
    objectPut,
    heartbeat,
    now: () => clock.now,
    schedule: scheduler.schedule,
    onError: (error) => errors.push(error),
    ...overrides,
  });
  return { uploader, objectPut, heartbeat, scheduler, outboxDir, clock, reads, errors };
}

function outboxFiles(dir: string): string[] {
  try {
    return readdirSync(dir)
      .filter((name) => name.endsWith(".jsonl"))
      .sort();
  } catch {
    return [];
  }
}

describe("Uploader (spec 05 §3a)", () => {
  test("batches the events of a flush interval into one chunk", async () => {
    const { uploader, objectPut, outboxDir } = harness();
    uploader.append(activity(T0, "m1"));
    uploader.append(activity(T0, "m2"));

    // Nothing is sealed or uploaded before the flush.
    expect(outboxFiles(outboxDir)).toEqual([]);
    expect(objectPut.puts).toHaveLength(0);

    await uploader.flush();

    expect(objectPut.puts).toHaveLength(1);
    const lines = objectPut.puts[0]!.body.split("\n").filter((line) => line.length > 0);
    expect(lines).toHaveLength(2);
    expect(JSON.parse(lines[0]!)).toMatchObject({ message_id: "m1", machine: "zbook" });
    expect(JSON.parse(lines[1]!)).toMatchObject({ message_id: "m2" });
    // The chunk is deleted only after its successful PUT.
    expect(outboxFiles(outboxDir)).toEqual([]);
  });

  test("uploads nothing when nothing happened (and never reads credentials)", async () => {
    const { uploader, objectPut, heartbeat, reads } = harness();
    await uploader.start();
    await uploader.flush();
    expect(objectPut.puts).toHaveLength(0);
    expect(reads.count).toBe(0);
    expect(heartbeat.statuses).toEqual([]);
  });

  test("schedules the flush with flushSeconds", async () => {
    const { uploader, objectPut, scheduler } = harness({ flushMs: 1_000 });
    expect(scheduler.ms).toBe(1_000);
    uploader.append(activity(T0, "t1"));
    scheduler.callback?.();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(objectPut.puts).toHaveLength(1);
    await uploader.close();
  });

  test("the default flush interval is 60 s", () => {
    const { scheduler } = harness();
    expect(scheduler.ms).toBe(DEFAULT_FLUSH_MS);
    expect(DEFAULT_FLUSH_MS).toBe(60_000);
  });

  test("a failing PUT keeps the chunks and retries them in order next tick", async () => {
    const { uploader, objectPut, outboxDir, clock, heartbeat } = harness();
    objectPut.fail = new Error("503 Service Unavailable");

    uploader.append(activity(T0, "a1"));
    clock.now = T0 + 60_000;
    await uploader.flush();
    uploader.append(activity(T0, "a2"));
    clock.now = T0 + 120_000;
    await uploader.flush();

    // Both chunks are still in the outbox; two PUTs were attempted.
    expect(outboxFiles(outboxDir)).toHaveLength(2);
    expect(objectPut.puts).toHaveLength(2);
    expect(heartbeat.statuses.at(-1)).toEqual({
      last_ok: null,
      last_error: "503 Service Unavailable",
      pending: 2,
    });

    // The store recovers: the backlog is uploaded oldest first.
    objectPut.fail = undefined;
    objectPut.puts.length = 0;
    clock.now = T0 + 180_000;
    await uploader.flush();

    expect(outboxFiles(outboxDir)).toEqual([]);
    expect(objectPut.puts).toHaveLength(2);
    expect(objectPut.puts[0]!.body).toContain('"message_id":"a1"');
    expect(objectPut.puts[1]!.body).toContain('"message_id":"a2"');
    expect(objectPut.puts[0]!.key < objectPut.puts[1]!.key).toBe(true);
    expect(heartbeat.statuses.at(-1)).toEqual({
      last_ok: formatTs(T0 + 180_000),
      last_error: null,
      pending: 0,
    });
  });

  test("a retried PUT gets a fresh name", async () => {
    const { uploader, objectPut } = harness();
    objectPut.fail = new Error("timeout");
    uploader.append(activity(T0, "r"));
    await uploader.flush();
    const first = objectPut.puts[0]!.key;

    objectPut.fail = undefined;
    await uploader.flush();
    expect(objectPut.puts).toHaveLength(2);
    expect(objectPut.puts[1]!.key).not.toBe(first);
    expect(objectPut.puts[1]!.body).toBe(objectPut.puts[0]!.body);
  });

  test("object names use the attempt time, path style, and grow with the counter", async () => {
    const { uploader, objectPut, outboxDir, clock } = harness();
    objectPut.fail = new Error("offline");
    for (let index = 1; index <= 3; index += 1) {
      uploader.append(activity(T0, `k${index}`));
      clock.now = T0 + index * 60_000;
      await uploader.flush();
    }
    expect(outboxFiles(outboxDir)).toHaveLength(3);

    objectPut.fail = undefined;
    objectPut.puts.length = 0;
    // Long after the seals: every attempt carries this instant, not the seal time.
    const attempt = T0 + 10 * 60_000;
    clock.now = attempt;
    await uploader.flush();

    expect(objectPut.puts).toHaveLength(3);
    const keys = objectPut.puts.map((put) => put.key);
    expect(keys).toEqual([...keys].sort());
    for (const key of keys) {
      expect(key).toMatch(
        /^backups\/autosched\/work-reports\/zbook\/live\/\d{4}\/\d{2}\/\d{2}\/\d{2}\/\d{8}T\d{6}\.\d{3}Z-4242-\d+\.jsonl$/,
      );
      expect(key.startsWith(`backups/autosched/work-reports/zbook/live/2026/10/20/09/${compactUtc(attempt)}-`)).toBe(
        true,
      );
    }
  });

  test("objectKey joins an empty prefix without a leading slash", () => {
    expect(objectKey("", "zbook", 7, 1, T0)).toBe(
      "work-reports/zbook/live/2026/10/20/09/20261020T091203.120Z-7-1.jsonl",
    );
    expect(objectKey("/backups/", "zbook", 7, 1, T0)).toBe(
      "backups/work-reports/zbook/live/2026/10/20/09/20261020T091203.120Z-7-1.jsonl",
    );
  });

  test("the folders carry the same instant as the stamp, zero-padded", () => {
    expect(objectKey("backups", "zbook", 1, 0, Date.parse("2026-01-05T04:05:06.007Z"))).toBe(
      "backups/work-reports/zbook/live/2026/01/05/04/20260105T040506.007Z-1-0.jsonl",
    );
  });

  test("full keys sort in time order across hour, day, month and year boundaries", () => {
    const instants = [
      "2025-12-31T23:59:59.999Z",
      "2026-01-01T00:00:00.000Z",
      "2026-01-01T00:59:59.999Z",
      "2026-01-01T01:00:00.000Z",
      "2026-01-09T09:00:00.000Z",
      "2026-01-10T09:00:00.000Z",
      "2026-02-01T00:00:00.000Z",
      "2026-10-20T09:12:03.120Z",
      "2026-10-20T10:00:00.000Z",
      "2026-10-21T00:00:00.000Z",
    ].map(Date.parse);
    const keys = instants.map((ms, index) => objectKey("backups", "zbook", 1, index, ms));

    expect(keys).toEqual([...keys].sort());
    expect(keys[0]).toBe("backups/work-reports/zbook/live/2025/12/31/23/20251231T235959.999Z-1-0.jsonl");
    expect(keys[1]).toBe("backups/work-reports/zbook/live/2026/01/01/00/20260101T000000.000Z-1-1.jsonl");
    expect(keys.at(-1)).toBe("backups/work-reports/zbook/live/2026/10/21/00/20261021T000000.000Z-1-9.jsonl");
  });

  test("seals with the outbox modes (dir 0700, file 0600) and survives a restart", async () => {
    const { uploader, objectPut, outboxDir } = harness();
    objectPut.fail = new Error("offline");
    uploader.append(activity(T0, "old"));
    await uploader.flush();

    expect(statSync(outboxDir).mode & 0o777).toBe(0o700);
    const [file] = outboxFiles(outboxDir);
    expect(file).toBeDefined();
    expect(statSync(join(outboxDir, file!)).mode & 0o777).toBe(0o600);

    // A new process uploads what the previous one left behind (spec 05 §3a).
    const recovered = new FakeObjectPut();
    const second = new Uploader({
      outboxDir,
      machine: "zbook",
      pid: 777,
      readCredentials: () => VALID,
      objectPut: recovered,
      now: () => T0 + 3_600_000,
      schedule: new FakeScheduler().schedule,
    });
    await second.start();
    expect(recovered.puts).toHaveLength(1);
    expect(recovered.puts[0]!.body).toContain('"message_id":"old"');
    expect(outboxFiles(outboxDir)).toEqual([]);
    await second.close();
  });

  test("a credentials refusal keeps the chunks, reports once and recovers", async () => {
    const errors: unknown[] = [];
    let result: CredentialsResult = {
      ok: false,
      reason: "credentials file /home/x/work-report-upload.json mode 644 is readable by group or other",
    };
    const { uploader, objectPut, heartbeat, outboxDir } = harness({
      readCredentials: () => result,
      onError: (error) => errors.push(error),
    });

    uploader.append(activity(T0, "c1"));
    await uploader.flush();

    expect(objectPut.puts).toHaveLength(0);
    expect(outboxFiles(outboxDir)).toHaveLength(1);
    expect(errors).toHaveLength(1);
    expect(String(errors[0])).toContain("readable by group or other");
    expect(heartbeat.statuses.at(-1)).toEqual({
      last_ok: null,
      last_error: result.ok ? "" : result.reason,
      pending: 1,
    });

    // The same refusal is not logged again.
    await uploader.flush();
    expect(errors).toHaveLength(1);

    // Fixing the file needs no restart: the next flush reads it again.
    result = VALID;
    await uploader.flush();
    expect(objectPut.puts).toHaveLength(1);
    expect(outboxFiles(outboxDir)).toEqual([]);
    expect(heartbeat.statuses.at(-1)).toEqual({ last_ok: formatTs(T0), last_error: null, pending: 0 });
  });

  test("close seals the chunk, uploads it once and cancels the timer", async () => {
    const { uploader, objectPut, scheduler } = harness();
    uploader.append(activity(T0, "x"));
    await uploader.close();

    expect(objectPut.puts).toHaveLength(1);
    expect(objectPut.puts[0]!.body).toBe(serializeEvent(activity(T0, "x")));
    expect(scheduler.cancelled).toBe(1);
    // Idempotent, and events appended after close are dropped.
    expect(uploader.append(activity(T0, "y"))).toBe(false);
    await uploader.close();
    expect(objectPut.puts).toHaveLength(1);
  });

  test("a failing seal keeps the chunk and never throws", async () => {
    const root = tempDir("autosched-seal-");
    dirs.push(root);
    // A regular file where the outbox should be: `mkdirSync`/`readdirSync` fail.
    const blocker = join(root, "file");
    writeFileSync(blocker, "");
    const objectPut = new FakeObjectPut();
    const errors: unknown[] = [];
    const broken = new Uploader({
      outboxDir: join(blocker, "outbox"),
      machine: "zbook",
      pid: 5,
      readCredentials: () => VALID,
      objectPut,
      now: () => T0,
      schedule: new FakeScheduler().schedule,
      onError: (error) => errors.push(error),
    });
    broken.append(activity(T0, "keep"));
    await expect(broken.flush()).resolves.toBeUndefined();
    expect(objectPut.puts).toHaveLength(0);
    expect(errors.length).toBeGreaterThan(0);
    await expect(broken.close()).resolves.toBeUndefined();
  });
});
