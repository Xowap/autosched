/**
 * Real-S3 integration test (spec 05 §3a): the production `ObjectPut` must talk
 * to an actual S3 API, not a mock.
 *
 * It starts a throwaway SeaweedFS gateway in Docker, creates a bucket through
 * the S3 API, uploads the outbox with the real `Bun.S3Client` port and reads the
 * object back. The container is always removed by name (like
 * `crates/e2e/src/seaweed.rs`); without Docker the test is skipped with a
 * printed reason.
 */

import { afterAll, describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { loadCredentials } from "../src/credentials.ts";
import { makeActivity } from "../src/events.ts";
import { s3ObjectPut } from "../src/s3.ts";
import { Uploader } from "../src/uploader.ts";
import { cleanupDir, tempDir } from "./helpers.ts";

const IMAGE = "chrislusf/seaweedfs";
const CONTAINER_PORT = "8333";
const READY_TIMEOUT_MS = 60_000;

const dirs: string[] = [];
afterAll(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

/** Why Docker cannot run the test, or `undefined` when it can. */
function dockerUnavailable(): string | undefined {
  const version = Bun.spawnSync(["docker", "--version"]);
  if (!version.success) return "the docker CLI is not available";
  const info = Bun.spawnSync(["docker", "info"]);
  if (!info.success) return "the docker daemon is not reachable";
  return undefined;
}

const skipReason = dockerUnavailable();
if (skipReason) console.log(`[t39] real-S3 integration test skipped: ${skipReason}`);

function docker(args: string[]): { ok: boolean; stdout: string; stderr: string } {
  const result = Bun.spawnSync(["docker", ...args]);
  return {
    ok: result.success,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

async function waitForGateway(endpoint: string): Promise<void> {
  const deadline = Date.now() + READY_TIMEOUT_MS;
  let last = "no answer";
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`${endpoint}/`);
      if (response.status > 0) return;
    } catch (error) {
      last = error instanceof Error ? error.message : String(error);
    }
    await Bun.sleep(250);
  }
  throw new Error(`the SeaweedFS gateway at ${endpoint} did not answer within ${READY_TIMEOUT_MS} ms (${last})`);
}

describe("S3 upload (integration)", () => {
  test.skipIf(skipReason !== undefined)(
    "uploads the outbox through the real Bun.S3Client and reads it back",
    async () => {
      const name = `t39-s3-${Math.random().toString(36).slice(2, 10)}`;
      const work = tempDir("autosched-s3-");
      dirs.push(work);
      const accessKey = "t39-access";
      const secretKey = "t39-secret";
      const bucket = "t39-bucket";
      const prefix = "backups/autosched";

      const identityDir = join(work, "seaweed");
      mkdirSync(identityDir, { recursive: true });
      writeFileSync(
        join(identityDir, "s3.json"),
        JSON.stringify({
          identities: [
            {
              name: "t39",
              credentials: [{ accessKey, secretKey }],
              actions: ["Admin", "Read", "Write", "List", "Tagging"],
            },
          ],
        }),
      );

      try {
        const run = docker([
          "run",
          "--rm",
          "-d",
          "--name",
          name,
          "-p",
          `127.0.0.1::${CONTAINER_PORT}`,
          "-v",
          `${identityDir}:/etc/seaweedfs:ro`,
          IMAGE,
          "server",
          "-s3",
          "-s3.config=/etc/seaweedfs/s3.json",
        ]);
        expect(run.ok).toBe(true);

        const published = docker(["port", name, CONTAINER_PORT]).stdout
          .split("\n")
          .map((line) => line.trim())
          .find((line) => line.startsWith("127.0.0.1:"));
        expect(published).toBeDefined();
        const endpoint = `http://${published}`;
        await waitForGateway(endpoint);

        // Create the bucket through the S3 API itself, like the e2e fixture.
        const created = Bun.spawnSync([
          "curl",
          "-s",
          "-o",
          "/dev/null",
          "-w",
          "%{http_code}",
          "--aws-sigv4",
          "aws:amz:us-east-1:s3",
          "--user",
          `${accessKey}:${secretKey}`,
          "-X",
          "PUT",
          `${endpoint}/${bucket}`,
        ]);
        expect(created.stdout.toString().trim()).toBe("200");

        // The plugin's credentials file: 0600 in a 0700 directory.
        const configDir = join(work, "config");
        mkdirSync(configDir, { recursive: true, mode: 0o700 });
        chmodSync(configDir, 0o700);
        const credentialsPath = join(configDir, "work-report-upload.json");
        writeFileSync(
          credentialsPath,
          JSON.stringify({
            endpoint,
            region: "us-east-1",
            bucket,
            prefix,
            access_key_id: accessKey,
            secret_access_key: secretKey,
          }),
          { mode: 0o600 },
        );
        chmodSync(credentialsPath, 0o600);

        const events = [makeActivity(baseContext(), Date.parse("2026-10-20T09:12:03.120Z"), "user", "m1")];
        const outbox = join(work, "outbox", "zbook");
        const uploader = new Uploader({
          outboxDir: outbox,
          machine: "zbook",
          pid: process.pid,
          readCredentials: () => loadCredentials(credentialsPath),
          objectPut: s3ObjectPut(),
          flushMs: 3_600_000,
        });
        for (const event of events) uploader.append(event);
        await uploader.flush();
        await uploader.close();

        // Read the object back through a fresh client.
        const client = new Bun.S3Client({
          bucket,
          endpoint,
          region: "us-east-1",
          accessKeyId: accessKey,
          secretAccessKey: secretKey,
          virtualHostedStyle: false,
        });
        const listing = await client.list({ prefix: `${prefix}/work-reports/zbook/live/` });
        const keys = (listing.contents ?? []).map((object) => object.key).filter((key) => key !== undefined);
        expect(keys).toHaveLength(1);
        const key = keys[0]!;
        expect(key).toMatch(
          new RegExp(
            `^${prefix}/work-reports/zbook/live/\\d{4}/\\d{2}/\\d{2}/\\d{2}/\\d{8}T\\d{6}\\.\\d{3}Z-${process.pid}-\\d+\\.jsonl$`,
          ),
        );

        const body = await client.file(key).text();
        expect(body).toBe(`${JSON.stringify(events[0])}\n`);
        // The chunk was deleted from the outbox after its PUT succeeded.
        expect(readdirSync(outbox).filter((entry) => entry.endsWith(".jsonl"))).toEqual([]);
      } finally {
        docker(["rm", "-f", name]);
      }
    },
    120_000,
  );
});

function baseContext() {
  return { machine: "zbook", sessionId: "ses_1", parentSessionId: null, directory: "/repo" };
}
