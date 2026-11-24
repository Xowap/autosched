/**
 * The production {@link ObjectPut}: Bun's built-in S3 client (spec 05 §3a).
 *
 * OpenCode runs plugins in Bun, so no npm dependency is needed. Requests are
 * path-style (`virtualHostedStyle: false`), which is what S3-compatible stores
 * other than AWS expect (DigitalOcean Spaces, MinIO, SeaweedFS). The client is
 * built per attempt so credentials that changed on disk are picked up at the
 * next flush — the uploader re-reads the file every time (spec 05 §3a).
 */

import type { ObjectPut } from "./uploader.ts";

export function s3ObjectPut(): ObjectPut {
  return {
    async put({ key, body, credentials }) {
      const client = new Bun.S3Client({
        bucket: credentials.bucket,
        endpoint: credentials.endpoint,
        region: credentials.region,
        accessKeyId: credentials.access_key_id,
        secretAccessKey: credentials.secret_access_key,
        virtualHostedStyle: false,
      });
      await client.write(key, body, { type: "application/x-ndjson" });
    },
  };
}
