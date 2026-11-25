/**
 * Live-event uploader (spec 05 §3a).
 *
 * Replaces the old `live/<date>.jsonl` file writer of the live plugin: events
 * are buffered in memory, sealed into the **outbox** every `flushSeconds` and
 * uploaded one `PUT` per chunk, oldest first. The capture path only pushes a
 * line onto an array (< 5 ms, no IO, no network); everything else happens on the
 * flush timer.
 *
 * The outbox (`$XDG_STATE_HOME/autosched/work-report-outbox/<machine>`, dir
 * `0700`, files `0600`) survives restarts: a chunk is deleted only after its
 * `PUT` succeeded, so a crash, a machine offline for days or a bad credential
 * loses nothing. Object names carry the timestamp of the **upload attempt**, not
 * of the seal, so the keys of one machine grow with that machine's clock even
 * when a backlog is flushed late — which is what the ingestion cursor of §5
 * relies on. A retried `PUT` gets a new name (`n` counts every attempt);
 * ingestion dedupes event ids, so a duplicate object is harmless.
 *
 * Every port is injected: the clock, the timer, the credentials reader and the
 * `ObjectPut` (a fake in tests, `Bun.S3Client` in the composition root).
 */

import { chmodSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { CredentialsResult, UploadCredentials } from "./credentials.ts";
import { compactUtc, hourFolders, serializeEvent } from "./events.ts";
import type { UploadStatus, UploadStatusSink } from "./heartbeat.ts";
import type { WorkEvent } from "./types.ts";
import type { EventSink } from "./writer.ts";

/** Default flush interval: one sealed chunk per minute (spec 05 §3a). */
export const DEFAULT_FLUSH_MS = 60_000;

/** The outbox directory mode (spec 05 §3a). */
const OUTBOX_DIR_MODE = 0o700;

/** The outbox file mode (spec 05 §3a). */
const OUTBOX_FILE_MODE = 0o600;

/** One upload: the object key, its body, and the credentials to use. */
export interface PutTarget {
  key: string;
  body: string;
  credentials: UploadCredentials;
}

/** The output port: the only thing that touches the network (spec 05 §3a). */
export interface ObjectPut {
  /** `PUT` the object, or throw. */
  put(target: PutTarget): Promise<void>;
}

/** A scheduled callback that can be cancelled. */
export interface TimerHandle {
  cancel(): void;
}

/** The timer port (injectable so tests drive the flush deterministically). */
export type Scheduler = (callback: () => void, ms: number) => TimerHandle;

/** The production scheduler: an unref'd interval so it never holds the process. */
export const intervalScheduler: Scheduler = (callback, ms) => {
  const timer = setInterval(callback, ms);
  timer.unref?.();
  return { cancel: () => clearInterval(timer) };
};

export interface UploaderOptions {
  /** `$XDG_STATE_HOME/autosched/work-report-outbox/<machine>` (spec 05 §3a). */
  outboxDir: string;
  machine: string;
  /** Re-read at every flush, so fixing the file needs no restart (spec 05 §3a). */
  readCredentials: () => CredentialsResult;
  objectPut: ObjectPut;
  /** Upload progress to publish, written at once (spec 05 §3a). */
  heartbeat?: UploadStatusSink;
  now?: () => number;
  schedule?: Scheduler;
  flushMs?: number;
  pid?: number;
  /** Called with a failure that must be logged once instead of thrown. */
  onError?: (error: unknown) => void;
}

/**
 * The object key of one attempt (spec 05 §3a):
 * `<prefix>/work-reports/<machine>/live/<YYYY>/<MM>/<DD>/<HH>/<UTC
 * YYYYMMDDTHHMMSS.mmmZ>-<pid>-<n>.jsonl`. The folders are the UTC hour of the
 * same instant as the stamp (zero-padded), so full keys sort in time order and
 * one folder holds a bounded number of objects.
 */
export function objectKey(prefix: string, machine: string, pid: number, n: number, at: number): string {
  const name = `${compactUtc(at)}-${pid}-${n}.jsonl`;
  const cleanPrefix = prefix.trim().replace(/^\/+|\/+$/g, "");
  return [cleanPrefix, "work-reports", machine, "live", hourFolders(at), name]
    .filter((part) => part.length > 0)
    .join("/");
}

export class Uploader implements EventSink {
  private readonly outboxDir: string;
  private readonly machine: string;
  private readonly readCredentials: () => CredentialsResult;
  private readonly objectPut: ObjectPut;
  private readonly heartbeat?: UploadStatusSink;
  private readonly now: () => number;
  private readonly schedule: Scheduler;
  private readonly flushMs: number;
  private readonly pid: number;
  private readonly onError: (error: unknown) => void;
  private readonly timer: TimerHandle;

  /** Serialised lines of the current chunk, sealed at the next flush. */
  private chunk: string[] = [];
  /** Per-process counter of upload attempts (`n` of the object name). */
  private attempts = 0;
  /** Per-process counter of sealed chunks (outbox file name). */
  private seals = 0;
  private status: UploadStatus;
  private closed = false;
  /** The upload currently running (or the last one), for serialisation. */
  private inFlight?: Promise<void>;

  constructor(options: UploaderOptions) {
    this.outboxDir = options.outboxDir;
    this.machine = options.machine;
    this.readCredentials = options.readCredentials;
    this.objectPut = options.objectPut;
    this.heartbeat = options.heartbeat;
    this.now = options.now ?? (() => Date.now());
    this.schedule = options.schedule ?? intervalScheduler;
    this.flushMs = options.flushMs ?? DEFAULT_FLUSH_MS;
    this.pid = options.pid ?? process.pid;
    this.onError =
      options.onError ?? ((error) => console.error("[autosched] work-report upload failed", error));
    this.status = { last_ok: null, last_error: null, pending: this.listOutbox().length };
    this.timer = this.schedule(() => void this.flush(), this.flushMs);
  }

  /** Buffer one event. Warm: no IO, no network, no throw (spec 05 §3). */
  append(event: WorkEvent): boolean {
    if (this.closed) return false;
    this.chunk.push(serializeEvent(event));
    return true;
  }

  /** Upload what a previous run left in the outbox (spec 05 §3a). Never rejects. */
  async start(): Promise<void> {
    await this.enqueue();
  }

  /** Seal the buffered chunk and upload the outbox (the periodic tick). */
  async flush(): Promise<void> {
    if (this.closed) return;
    this.seal();
    await this.enqueue();
  }

  /** Plugin cleanup: seal the chunk and try one last upload (spec 05 §3a). */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.timer.cancel();
    this.seal();
    await this.enqueue();
  }

  /**
   * Serialise the uploads: a `start()` still in flight when OpenCode stops must
   * not race the `close()` upload over the same chunk. Never rejects.
   */
  private enqueue(): Promise<void> {
    const next = (this.inFlight ?? Promise.resolve()).then(() => this.uploadOutbox());
    this.inFlight = next.catch((error) => this.onError(error));
    return this.inFlight;
  }

  /** The outbox files, oldest first (`*.jsonl` only; `.tmp` files are ignored). */
  private listOutbox(): string[] {
    try {
      return readdirSync(this.outboxDir)
        .filter((name) => name.endsWith(".jsonl"))
        .sort()
        .map((name) => join(this.outboxDir, name));
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") this.onError(error);
      return [];
    }
  }

  /**
   * Write the buffered chunk to the outbox atomically, in a `0700` directory
   * with a `0600` file. The chunk is kept when the write fails, so the next flush
   * retries it (spec 05 §3a).
   */
  private seal(): void {
    if (this.chunk.length === 0) return;
    const body = this.chunk.join("");
    const file = join(
      this.outboxDir,
      `${compactUtc(this.now())}-${this.pid}-${String(this.seals++).padStart(6, "0")}.jsonl`,
    );
    const temporary = `${file}.tmp`;
    try {
      mkdirSync(this.outboxDir, { recursive: true, mode: OUTBOX_DIR_MODE });
      chmodSync(this.outboxDir, OUTBOX_DIR_MODE);
      // A leftover temporary file (a crash between write and rename) must not
      // hand its mode to the sealed chunk.
      rmSync(temporary, { force: true });
      writeFileSync(temporary, body, { encoding: "utf8", mode: OUTBOX_FILE_MODE });
      renameSync(temporary, file);
      this.chunk = [];
    } catch (error) {
      this.onError(error);
    }
  }

  /** Upload the outbox, oldest first, deleting each chunk only after its `PUT`. */
  private async uploadOutbox(): Promise<void> {
    const files = this.listOutbox();
    if (files.length === 0) {
      this.succeed(null, 0);
      return;
    }

    let result: CredentialsResult;
    try {
      result = this.readCredentials();
    } catch (error) {
      this.fail(error instanceof Error ? error.message : String(error), files.length);
      return;
    }
    if (!result.ok) {
      this.fail(result.reason, files.length);
      return;
    }

    for (let index = 0; index < files.length; index += 1) {
      const file = files[index]!;
      let body: string;
      try {
        body = readFileSync(file, "utf8");
      } catch (error) {
        // Another process of this machine may have uploaded and deleted it.
        if ((error as NodeJS.ErrnoException).code === "ENOENT") continue;
        this.fail(error instanceof Error ? error.message : String(error), files.length - index);
        return;
      }

      // The name is taken when the upload starts, not when the chunk was sealed
      // (spec 05 §3a), and `n` counts attempts so a retry gets a fresh key.
      const key = objectKey(result.credentials.prefix, this.machine, this.pid, ++this.attempts, this.now());
      try {
        await this.objectPut.put({ key, body, credentials: result.credentials });
      } catch (error) {
        this.fail(error instanceof Error ? error.message : String(error), files.length - index);
        return;
      }

      try {
        rmSync(file, { force: true });
      } catch (error) {
        this.onError(error);
      }
      this.succeed(this.now(), files.length - index - 1);
    }
  }

  /** Publish progress; the heartbeat sink writes it immediately (spec 05 §3a). */
  private publish(next: UploadStatus): void {
    const changed =
      next.pending !== this.status.pending ||
      next.last_ok !== this.status.last_ok ||
      next.last_error !== this.status.last_error;
    this.status = next;
    if (changed) this.heartbeat?.upload(next);
  }

  private succeed(at: number | null, pending: number): void {
    const lastOk = at === null ? this.status.last_ok : new Date(at).toISOString();
    this.publish({ last_ok: lastOk, last_error: null, pending });
  }

  /** Record a failure and log it once per distinct reason (spec 05 §3a). */
  private fail(reason: string, pending: number): void {
    const changed = reason !== this.status.last_error;
    this.publish({ last_ok: this.status.last_ok, last_error: reason, pending });
    if (changed) this.onError(new Error(reason));
  }
}
