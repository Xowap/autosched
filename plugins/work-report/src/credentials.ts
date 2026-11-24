/**
 * Upload credentials of the work-report plugin (spec 05 §3a).
 *
 * One JSON file per machine, `$XDG_CONFIG_HOME/autosched/work-report-upload.json`
 * (default `~/.config/autosched/`), holding the endpoint, region, bucket, prefix
 * and key of the **upload** key — deliberately not the backup key: the file sits
 * on machines where AI agents run arbitrary shell commands as the same user, so
 * it must be revocable on its own.
 *
 * The file is read like `ssh` reads a private key: it must be the user's, mode
 * `0600` in a `0700` directory, and nothing the plugin logs may ever contain a
 * value from it. It is re-read at every flush, so fixing a permission or a typo
 * needs no restart; a refusal is a {@link CredentialsResult} the uploader reports
 * once (spec 05 §3a).
 */

import { readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

/** What `work-report-upload.json` holds (spec 05 §3a). */
export interface UploadCredentials {
  endpoint: string;
  region: string;
  bucket: string;
  prefix: string;
  access_key_id: string;
  secret_access_key: string;
}

/** Either the credentials, or a reason that never contains a secret value. */
export type CredentialsResult = { ok: true; credentials: UploadCredentials } | { ok: false; reason: string };

/**
 * `$XDG_CONFIG_HOME/autosched/work-report-upload.json` (default
 * `~/.config/autosched/work-report-upload.json`), spec 05 §3a.
 */
export function defaultCredentialsPath(): string {
  const base = process.env.XDG_CONFIG_HOME?.trim() ? process.env.XDG_CONFIG_HOME.trim() : join(homedir(), ".config");
  return join(base, "autosched", "work-report-upload.json");
}

/** The six fields of the file, all required non-empty strings. */
const FIELDS = ["endpoint", "region", "bucket", "prefix", "access_key_id", "secret_access_key"] as const;

function octal(mode: number): string {
  return (mode & 0o777).toString(8).padStart(3, "0");
}

function currentUid(): number | undefined {
  return typeof process.getuid === "function" ? process.getuid() : undefined;
}

/** `undefined` when nobody but the owner can read or write `path`. */
function permissionProblem(path: string, kind: "file" | "directory"): string | undefined {
  let stats: ReturnType<typeof statSync>;
  try {
    stats = statSync(path);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code ?? "unknown";
    return `${kind} ${path} cannot be inspected (${code})`;
  }
  if (kind === "file" && !stats.isFile()) return `${path} is not a regular file`;
  const mode = stats.mode & 0o777;
  if (mode & 0o077) return `${kind} ${path} mode ${octal(stats.mode)} is readable by group or other`;
  const uid = currentUid();
  if (uid !== undefined && stats.uid !== uid) return `${kind} ${path} is not owned by the current user`;
  return undefined;
}

/**
 * Load and validate the credentials file. Never throws and never returns a
 * reason quoting a value from the file (spec 05 §3a).
 */
export function loadCredentials(path: string): CredentialsResult {
  const fileProblem = permissionProblem(path, "file");
  if (fileProblem) return { ok: false, reason: fileProblem };
  const dirProblem = permissionProblem(dirname(path), "directory");
  if (dirProblem) return { ok: false, reason: dirProblem };

  let raw: string;
  try {
    raw = readFileSync(path, "utf8");
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code ?? "unknown";
    return { ok: false, reason: `credentials file ${path} cannot be read (${code})` };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    // Never the parser's message: it quotes the offending token, which may be
    // (part of) the secret the file is supposed to protect.
    return { ok: false, reason: `credentials file ${path} is not valid JSON` };
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return { ok: false, reason: `credentials file ${path} is not a JSON object` };
  }

  const record = parsed as Record<string, unknown>;
  const credentials = {} as UploadCredentials;
  for (const field of FIELDS) {
    const value = record[field];
    if (value === undefined) return { ok: false, reason: `credentials file ${path} is missing field "${field}"` };
    if (typeof value !== "string" || value.length === 0) {
      return { ok: false, reason: `credentials file ${path} field "${field}" is not a non-empty string` };
    }
    credentials[field] = value;
  }
  return { ok: true, credentials };
}
