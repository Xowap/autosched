/**
 * JSONL writer for the work-report contract (spec 05 §1).
 *
 * The **backfill** writes `backfill/<YYYY-MM-DD>.jsonl` with it; the live plugin
 * uploads to S3 instead (`src/uploader.ts`, spec 05 §3a) and no longer writes
 * `live/` files.
 *
 * Synchronous append (`appendFileSync`) on purpose: the backfill must never
 * interleave half-written lines when several events land in the same tick, and
 * must be able to swallow errors without rejecting.
 */

import { appendFileSync, mkdirSync, rmSync } from "node:fs";
import { dirname } from "node:path";
import { eventPath, serializeEvent } from "./events.ts";
import type { EventStream, WorkEvent } from "./types.ts";

export interface JsonlWriterOptions {
  /** Out directory of the stream (`<machine dir>/backfill` for the backfill). */
  dir: string;
  stream: EventStream;
  /** Called with any IO error instead of throwing. */
  onError?: (error: unknown) => void;
}

/**
 * Minimal sink the live service writes to (injectable for tests: a memory sink,
 * or the live `Uploader`).
 */
export interface EventSink {
  /** Buffer/append one event; returns `false` when it was dropped. */
  append(event: WorkEvent): boolean;
}

export class JsonlWriter implements EventSink {
  readonly dir: string;
  readonly stream: EventStream;
  private readonly onError: (error: unknown) => void;

  constructor(options: JsonlWriterOptions) {
    this.dir = options.dir;
    this.stream = options.stream;
    this.onError =
      options.onError ??
      ((error) => {
        console.error("[autosched] write failed", error);
      });
  }

  /** Path of the file an event with `ts` goes to. */
  pathFor(ts: string | number): string {
    return eventPath(this.dir, this.stream, ts);
  }

  /** Append one event. Returns `false` when the write failed (error reported once). */
  append(event: WorkEvent): boolean {
    return this.appendLine(serializeEvent(event), event.ts);
  }

  private appendLine(line: string, ts: string | number): boolean {
    const path = this.pathFor(ts);
    try {
      mkdirSync(dirname(path), { recursive: true });
      appendFileSync(path, line, { encoding: "utf8" });
      return true;
    } catch (error) {
      this.onError(error);
      return false;
    }
  }

  /** Delete every previously generated file of this stream (backfill idempotency). */
  reset(): void {
    try {
      rmSync(this.streamDir(), { recursive: true, force: true });
      mkdirSync(this.streamDir(), { recursive: true });
    } catch (error) {
      this.onError(error);
    }
  }

  streamDir(): string {
    return `${this.dir}/${this.stream}`;
  }
}
