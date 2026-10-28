/**
 * The plugin's heartbeat: `<machine dir>/plugin.json` (spec 05 §1, §3).
 *
 * An OpenCode process discovers its plugins when it **starts**. A plugin that
 * lands on a machine while `opencode serve` is already running is never loaded,
 * and nothing is captured — the real case of 2026-10-28: the plugin was
 * installed on `carter` at 08:51 while its service had been running since
 * Oct 20, and an hour and a half of work produced no report. A `package.json`
 * on disk only says "installed"; this file says "loaded", so the app can tell
 * the two apart and tell the user what to do about it.
 *
 * The record is written when OpenCode loads the plugin and refreshed while
 * events flow, at most once per {@link HEARTBEAT_INTERVAL_MS}. The write is
 * atomic — a pid-private temporary file, then `renameSync` — so the app can
 * never read half a record, and a failure is reported through `onError` and
 * swallowed like every other write of the capture path.
 */

import { mkdirSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/** Name of the heartbeat inside a machine's work-report directory (spec 05 §1). */
export const HEARTBEAT_FILE = "plugin.json";

/** How often the heartbeat is refreshed while events flow (spec 05 §3). */
export const HEARTBEAT_INTERVAL_MS = 2 * 60 * 1000;

/** What `plugin.json` holds (spec 05 §3). */
export interface Heartbeat {
  /** Version of the plugin this OpenCode process loaded. */
  version: string;
  /** When OpenCode loaded it. */
  loaded_at: string;
  /** When the plugin last saw an event. */
  last_seen: string;
  /** Process id of the OpenCode process that loaded it. */
  pid: number;
}

/** The sink the capture service refreshes (injectable for tests). */
export interface HeartbeatSink {
  /** Refresh the heartbeat while events flow (never throws). */
  touch(ts?: number): void;
}

export interface HeartbeatOptions {
  /** Machine directory: the parent of `live/` and `backfill/`, and of the file. */
  dir: string;
  /** Version of the plugin being loaded (`package.json`). */
  version: string;
  pid?: number;
  intervalMs?: number;
  now?: () => number;
  /** Called with any write error instead of throwing. */
  onError?: (error: unknown) => void;
}

export class HeartbeatWriter implements HeartbeatSink {
  readonly dir: string;
  readonly file: string;
  private readonly version: string;
  private readonly pid: number;
  private readonly intervalMs: number;
  private readonly now: () => number;
  private readonly onError: (error: unknown) => void;
  /** When OpenCode loaded the plugin; kept across refreshes. */
  private loadedAt: number;
  /** When the file was last written; `undefined` until the first one. */
  private lastWrite?: number;

  constructor(options: HeartbeatOptions) {
    this.dir = options.dir;
    this.file = join(options.dir, HEARTBEAT_FILE);
    this.version = options.version;
    this.pid = options.pid ?? process.pid;
    this.intervalMs = options.intervalMs ?? HEARTBEAT_INTERVAL_MS;
    this.now = options.now ?? (() => Date.now());
    this.onError = options.onError ?? ((error) => console.error("[autosched] heartbeat write failed", error));
    this.loadedAt = this.now();
  }

  /** Record that OpenCode has just loaded this plugin: always writes. */
  loaded(ts = this.now()): void {
    this.loadedAt = ts;
    this.write(ts);
  }

  /** Refresh the record while events flow, at most once per interval. */
  touch(ts = this.now()): void {
    if (this.lastWrite !== undefined && ts - this.lastWrite < this.intervalMs) return;
    this.write(ts);
  }

  private write(ts: number): void {
    const record: Heartbeat = {
      version: this.version,
      loaded_at: new Date(this.loadedAt).toISOString(),
      last_seen: new Date(ts).toISOString(),
      pid: this.pid,
    };
    const temporary = `${this.file}.${this.pid}.tmp`;
    try {
      mkdirSync(this.dir, { recursive: true });
      writeFileSync(temporary, `${JSON.stringify(record)}\n`, { encoding: "utf8" });
      renameSync(temporary, this.file);
      this.lastWrite = ts;
    } catch (error) {
      this.onError(error);
    }
  }
}
