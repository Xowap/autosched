/**
 * The upload credentials loader (spec 05 §3a): the file is the user's, mode
 * `0600` in a `0700` directory, must be well-formed, and nothing the plugin
 * reports may ever quote a value from it.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { defaultCredentialsPath, loadCredentials } from "../src/credentials.ts";
import { cleanupDir, tempDir } from "./helpers.ts";

const SECRET = "SUPERSECRETVALUE";

const CREDENTIALS = {
  endpoint: "https://fra1.digitaloceanspaces.com",
  region: "fra1",
  bucket: "autosched-backup",
  prefix: "backups/autosched",
  access_key_id: "DO00EXAMPLEKEY",
  secret_access_key: SECRET,
};

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

/** A credentials file with the given modes and content. */
function credentialsFile(options: { mode?: number; dirMode?: number; content?: string; name?: string } = {}): string {
  const dir = tempDir("autosched-credentials-");
  dirs.push(dir);
  chmodSync(dir, options.dirMode ?? 0o700);
  const path = join(dir, options.name ?? "work-report-upload.json");
  writeFileSync(path, options.content ?? JSON.stringify(CREDENTIALS));
  chmodSync(path, options.mode ?? 0o600);
  return path;
}

describe("loadCredentials", () => {
  test("loads a well-formed 0600 file in a 0700 directory", () => {
    const result = loadCredentials(credentialsFile());
    expect(result).toEqual({ ok: true, credentials: CREDENTIALS });
  });

  test("refuses a file group or other can read", () => {
    const result = loadCredentials(credentialsFile({ mode: 0o644 }));
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.reason).toContain("readable by group or other");
  });

  test("refuses a group-writable file", () => {
    const result = loadCredentials(credentialsFile({ mode: 0o660 }));
    expect(result.ok).toBe(false);
  });

  test("refuses credentials in a directory group or other can read", () => {
    const result = loadCredentials(credentialsFile({ dirMode: 0o755 }));
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.reason).toContain("directory");
      expect(result.reason).toContain("readable by group or other");
    }
  });

  test("refuses a missing file", () => {
    const dir = tempDir("autosched-credentials-");
    dirs.push(dir);
    const result = loadCredentials(join(dir, "nope.json"));
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.reason).toContain("cannot be inspected");
  });

  test("refuses a directory where the file should be", () => {
    const dir = tempDir("autosched-credentials-");
    dirs.push(dir);
    chmodSync(dir, 0o700);
    const path = join(dir, "work-report-upload.json");
    mkdirSync(path, { mode: 0o700 });
    const result = loadCredentials(path);
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.reason).toContain("not a regular file");
  });

  test("refuses malformed contents", () => {
    const cases = [
      { content: "not json", contains: "not valid JSON" },
      { content: "[]", contains: "not a JSON object" },
      { content: "{}\n", contains: 'missing field "endpoint"' },
      { content: JSON.stringify({ ...CREDENTIALS, bucket: "" }), contains: 'field "bucket"' },
      { content: JSON.stringify({ ...CREDENTIALS, region: 3 }), contains: 'field "region"' },
    ];
    for (const testCase of cases) {
      const result = loadCredentials(credentialsFile({ content: testCase.content }));
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).toContain(testCase.contains);
    }
  });

  test("never quotes a secret value in a refusal", () => {
    const contents = [
      JSON.stringify({ ...CREDENTIALS, bucket: "" }),
      `{"endpoint": "https://x", "secret_access_key": "${SECRET}"`,
      JSON.stringify({ ...CREDENTIALS, access_key_id: 3 }),
      SECRET,
    ];
    for (const content of contents) {
      const result = loadCredentials(credentialsFile({ content }));
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.reason).not.toContain(SECRET);
    }
  });
});

describe("defaultCredentialsPath", () => {
  test("honours XDG_CONFIG_HOME", () => {
    const previous = process.env.XDG_CONFIG_HOME;
    process.env.XDG_CONFIG_HOME = "/tmp/xdg-config";
    try {
      expect(defaultCredentialsPath()).toBe("/tmp/xdg-config/autosched/work-report-upload.json");
    } finally {
      if (previous === undefined) delete process.env.XDG_CONFIG_HOME;
      else process.env.XDG_CONFIG_HOME = previous;
    }
  });

  test("defaults to ~/.config", () => {
    const previous = process.env.XDG_CONFIG_HOME;
    delete process.env.XDG_CONFIG_HOME;
    try {
      expect(defaultCredentialsPath()).toContain(join("autosched", "work-report-upload.json"));
    } finally {
      if (previous !== undefined) process.env.XDG_CONFIG_HOME = previous;
    }
  });
});
