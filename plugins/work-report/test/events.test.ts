/**
 * Contract tests for the JSONL event format (spec 05 §1): id derivation,
 * timestamps, file layout and JSON-schema conformance.
 */

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { join } from "node:path";
import {
  backfillPath,
  dayOf,
  defaultMachineDir,
  EVENT_VERSION,
  eventId,
  formatTs,
  hourFolders,
  makeActivity,
  makeEnd,
  makeMarker,
  serializeEvent,
} from "../src/events.ts";
import { assertValidEvent, validateWorkEvent } from "./helpers.ts";
import type { EventContext } from "../src/events.ts";

const ctx: EventContext = {
  machine: "zbook",
  sessionId: "ses_abc",
  parentSessionId: null,
  directory: "/home/remys/dev/foo",
};

describe("event identity", () => {
  test("id matches the documented sha1 formula", () => {
    const expected = createHash("sha1")
      .update("ses_abc|msg_1|activity||user")
      .digest("hex");
    expect(eventId("activity", { sessionId: "ses_abc", messageId: "msg_1", role: "user" })).toBe(expected);
  });

  test("marker id uses an empty role", () => {
    const expected = createHash("sha1").update("ses_abc|msg_1|marker|KFF-129|").digest("hex");
    expect(eventId("marker", { sessionId: "ses_abc", messageId: "msg_1", ticket: "KFF-129" })).toBe(expected);
  });

  test("end id uses empty message and ticket", () => {
    const expected = createHash("sha1").update("ses_abc||end||").digest("hex");
    expect(eventId("end", { sessionId: "ses_abc" })).toBe(expected);
  });

  test("the marker id does not depend on the detection source", () => {
    const marker = { ticket: "KFF-129", source: "git_branch" as const, confidence: 0.85, evidence: "x" };
    const other = { ...marker, source: "user_intent" as const, confidence: 0.8 };
    expect(makeMarker(ctx, 1, "msg_1", marker).id).toBe(makeMarker(ctx, 1, "msg_1", other).id);
  });

  test("live capture and backfill of the same message produce the same id", () => {
    const live = makeActivity(ctx, 1_700_000_000_000, "user", "msg_1");
    const backfill = makeActivity(ctx, 1_700_000_005_000, "user", "msg_1");
    expect(live.id).toBe(backfill.id);
    expect(live.ts).not.toBe(backfill.ts);
  });
});

describe("timestamps and paths", () => {
  test("formatTs is ISO-8601 with millisecond precision", () => {
    expect(formatTs(0)).toBe("1970-01-01T00:00:00.000Z");
    expect(formatTs(Date.parse("2026-10-20T09:12:03.120Z"))).toBe("2026-10-20T09:12:03.120Z");
    expect(formatTs(1_700_000_000_123)).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
  });

  test("dayOf uses the UTC day", () => {
    expect(dayOf(Date.parse("2026-10-20T23:59:59.999Z"))).toBe("2026-10-20");
    expect(dayOf(Date.parse("2026-10-21T00:00:00.000Z"))).toBe("2026-10-21");
  });

  test("hourFolders lays out zero-padded UTC hour folders", () => {
    expect(hourFolders(Date.parse("2026-01-05T04:05:06.007Z"))).toBe("2026/01/05/04");
    expect(hourFolders(Date.parse("2026-01-05T04:59:59.999Z"))).toBe("2026/01/05/04");
    expect(hourFolders(Date.parse("2026-01-05T05:00:00.000Z"))).toBe("2026/01/05/05");
    expect(hourFolders(Date.parse("2025-12-31T23:00:00.000Z"))).toBe("2025/12/31/23");
  });

  test("backfillPath lays out one file per UTC day", () => {
    const ts = Date.parse("2026-10-20T09:12:03.120Z");
    expect(backfillPath("/data/wr/zbook", ts)).toBe("/data/wr/zbook/backfill/2026-10-20.jsonl");
  });

  test("defaultMachineDir honours XDG_DATA_HOME", () => {
    const previous = process.env.XDG_DATA_HOME;
    try {
      process.env.XDG_DATA_HOME = "/xdg";
      expect(defaultMachineDir("zbook")).toBe(join("/xdg", "autosched", "work-reports", "zbook"));
      delete process.env.XDG_DATA_HOME;
      expect(defaultMachineDir("zbook")).toBe(
        join(process.env.HOME ?? "", ".local", "share", "autosched", "work-reports", "zbook"),
      );
    } finally {
      if (previous === undefined) delete process.env.XDG_DATA_HOME;
      else process.env.XDG_DATA_HOME = previous;
    }
  });
});

describe("serialisation", () => {
  test("one JSON object per line, newline terminated", () => {
    const event = makeActivity(ctx, 1, "user", "msg_1");
    const line = serializeEvent(event);
    expect(line.endsWith("\n")).toBe(true);
    expect(line.split("\n")).toHaveLength(2);
    expect(JSON.parse(line)).toEqual(event);
  });

  test("activities validate against the schema", () => {
    const event = makeActivity(ctx, Date.parse("2026-10-20T09:12:03.120Z"), "assistant", "msg_2");
    assertValidEvent(event);
    expect(event.v).toBe(EVENT_VERSION);
    expect(event.parent_session_id).toBeNull();
  });

  test("markers validate against the schema", () => {
    const event = makeMarker(ctx, Date.parse("2026-10-20T09:12:03.120Z"), "msg_2", {
      ticket: "KFF-129",
      source: "linear_tool",
      confidence: 0.9,
      evidence: "tools.linear.get_issue FAH-84",
    });
    assertValidEvent(event);
    expect(event.kind).toBe("marker");
  });

  test("end events validate against the schema", () => {
    const event = makeEnd({ ...ctx, parentSessionId: "ses_parent" }, Date.parse("2026-10-21T09:00:00.000Z"));
    assertValidEvent(event);
    expect(event.parent_session_id).toBe("ses_parent");
  });

  test("a nested child session carries its parent id", () => {
    const event = makeActivity({ ...ctx, parentSessionId: "ses_parent" }, 1, "user", "msg_3");
    assertValidEvent(event);
    expect(event.parent_session_id).toBe("ses_parent");
  });

  test("the schema rejects malformed events", () => {
    const base = makeActivity(ctx, 1, "user", "msg_1");
    expect(validateWorkEvent({ ...base, v: 2 })).toBe(false);
    expect(validateWorkEvent({ ...base, id: "not-a-sha1" })).toBe(false);
    expect(validateWorkEvent({ ...base, ts: "2026-10-20 09:12:03" })).toBe(false);
    expect(validateWorkEvent({ ...base, kind: "marker" })).toBe(false);
    expect(validateWorkEvent({ ...base, extra: true })).toBe(false);
    const marker = makeMarker(ctx, 1, "msg_1", {
      ticket: "kff-129",
      source: "linear_tool",
      confidence: 0.9,
      evidence: "x",
    });
    expect(validateWorkEvent(marker)).toBe(false);
    expect(validateWorkEvent({ ...marker, confidence: 1.5 })).toBe(false);
  });
});
