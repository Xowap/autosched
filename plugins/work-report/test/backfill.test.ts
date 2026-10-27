/**
 * Backfill tests (spec 05 §4): read-only copy of an OpenCode database, V2 and
 * legacy schemas, idempotency and the printed summary.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  cleanupDir,
  makeLegacyDb,
  makeV2Db,
  readJsonlFiles,
  tempDir,
  assertValidEvent,
  validateWorkEvent,
  type LegacyFixture,
  type V2Fixture,
} from "./helpers.ts";
import { formatSummary, main, runBackfill } from "../src/backfill.ts";
import { v2Message } from "../src/opencode-db.ts";
import { eventId, formatTs, makeActivity } from "../src/events.ts";
import type { MarkerEvent, WorkEvent } from "../src/types.ts";

const DAY1 = Date.parse("2026-10-20T09:12:03.120Z");
const DAY2 = Date.parse("2026-10-21T14:03:00.000Z");
const DB_DIR = "/home/remys/dev/foo";

const dirs: string[] = [];
function scratch(prefix = "autosched-backfill-test-"): string {
  const dir = tempDir(prefix);
  dirs.push(dir);
  return dir;
}

afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

function v2Fixture(): V2Fixture {
  return {
    sessions: [
      { id: "ses_1", directory: DB_DIR, time_created: DAY1 },
      { id: "ses_child", parent_id: "ses_1", directory: DB_DIR, time_created: DAY1 + 1_000 },
      { id: "ses_archived", directory: DB_DIR, time_created: DAY1, time_archived: DAY2 },
    ],
    messages: [
      {
        id: "msg_u1",
        session_id: "ses_1",
        type: "user",
        seq: 1,
        time_created: DAY1,
        data: { text: "Implement FAH-84", time: { created: DAY1 } },
      },
      {
        id: "msg_a1",
        session_id: "ses_1",
        type: "assistant",
        seq: 2,
        time_created: DAY1 + 500,
        data: {
          agent: "build",
          model: { providerID: "google", id: "gemini-3-flash-preview" },
          content: [
            { type: "text", text: "Implement FAH-84" },
            {
              type: "tool",
              id: "c1",
              name: "bash",
              state: {
                status: "completed",
                input: { command: "git switch -c feature/fah-84-cta" },
                content: [{ type: "text", text: "Switched to a new branch" }],
                metadata: { exit: 0 },
              },
              time: { created: DAY1 + 400, completed: DAY1 + 400 },
            },
          ],
          finish: "tool-calls",
          time: { created: DAY1 + 500, completed: DAY1 + 600 },
        },
      },
      {
        id: "msg_u2",
        session_id: "ses_1",
        type: "user",
        seq: 3,
        time_created: DAY2,
        data: { text: "https://linear.app/with-madrid/issue/KFF-129/seminal", time: { created: DAY2 } },
      },
      {
        id: "msg_a2",
        session_id: "ses_1",
        type: "assistant",
        seq: 4,
        time_created: DAY2 + 500,
        data: {
          agent: "build",
          content: [
            {
              type: "tool",
              id: "c2",
              name: "skill",
              state: { status: "completed", input: { id: "model-w-feature" } },
            },
          ],
          finish: "tool-calls",
          time: { created: DAY2 + 500 },
        },
      },
      {
        id: "msg_c1",
        session_id: "ses_child",
        type: "user",
        seq: 1,
        time_created: DAY1 + 1_000,
        data: {
          text:
            "as discussed in the previous messages about the ingestion pipeline, the rework of the loader " +
            "and the retry policy, we should look at LOG-12 later maybe, not sure yet",
        },
      },
    ],
  };
}

function writeV2(dir: string): string {
  const path = join(dir, "opencode.db");
  makeV2Db(path, v2Fixture());
  return path;
}

describe("runBackfill (OpenCode V2)", () => {
  test("writes schema-valid events into backfill/<day>.jsonl", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");

    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: {},
      tempRoot: root,
    });

    expect(summary.source).toBe("session_v2");
    expect(summary.sessions).toBe(2);
    expect(summary.totalSessions).toBe(3);
    expect(summary.messages).toBe(5);
    expect(summary.markers).toBe(5);
    expect(summary.skippedSessions).toEqual([]);

    const files = readJsonlFiles(out);
    expect(files.map((entry) => entry.file.replace(`${out}/`, "")).sort()).toEqual([
      "backfill/2026-10-20.jsonl",
      "backfill/2026-10-21.jsonl",
    ]);
    for (const entry of files) {
      for (const event of entry.events) assertValidEvent(event);
    }

    const all = files.flatMap((entry) => entry.events);
    expect(all.filter((event) => event.kind === "end")).toHaveLength(1);
    expect(all.find((event) => event.kind === "end")).toMatchObject({ session_id: "ses_archived", ts: formatTs(DAY2) });
  });

  test("detects markers with the shared detector", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const summary = runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });

    const markers = readJsonlFiles(out)
      .flatMap((entry) => entry.events)
      .filter((event): event is MarkerEvent => event.kind === "marker");

    const byTicket = markers.map((marker) => `${marker.ticket}:${marker.source}`).sort();
    expect(byTicket).toEqual([
      "FAH-84:git_branch",
      "FAH-84:user_intent",
      "KFF-129:linear_url",
      "KFF-129:skill",
      "LOG-12:user_mention",
    ]);
    expect(summary.markersBySource).toEqual({
      git_branch: 1,
      skill: 1,
      user_intent: 1,
      linear_url: 1,
      user_mention: 1,
    });

    // The `skill` tool call on msg_a2 is evaluated against the user text of the
    // session turn (the KFF-129 URL), exactly like the live plugin does.
    expect(markers.find((marker) => marker.message_id === "msg_a2")).toMatchObject({
      ticket: "KFF-129",
      source: "skill",
      confidence: 0.9,
    });

    // Assistant text ("Implement FAH-84" on msg_a1) never creates markers: the
    // only msg_a1 marker comes from its shell tool call.
    expect(markers.find((marker) => marker.message_id === "msg_a1")?.source).toBe("git_branch");

    expect(summary.topTickets).toEqual([
      { ticket: "FAH-84", count: 2 },
      { ticket: "KFF-129", count: 2 },
      { ticket: "LOG-12", count: 1 },
    ]);
  });

  test("child sessions carry the parent id and the day of each message", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    const child = events.find((event) => event.session_id === "ses_child");
    expect(child).toMatchObject({ parent_session_id: "ses_1", directory: DB_DIR, machine: "zbook" });
    expect(child?.ts).toBe(formatTs(DAY1 + 1_000));
  });

  test("live capture and backfill of the same message agree on the id", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    const activity = events.find((event) => event.kind === "activity" && event.message_id === "msg_u1");
    const live = makeActivity(
      { machine: "zbook", sessionId: "ses_1", parentSessionId: null, directory: DB_DIR },
      DAY1 + 12_345,
      "user",
      "msg_u1",
    );
    expect(activity?.id).toBe(live.id);
    expect(activity?.id).toBe(eventId("activity", { sessionId: "ses_1", messageId: "msg_u1", role: "user" }));
  });

  test("re-running the backfill is idempotent", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    const first = readJsonlFiles(out)
      .map((entry) => readFileSync(entry.file, "utf8"))
      .sort();

    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    const second = readJsonlFiles(out)
      .map((entry) => readFileSync(entry.file, "utf8"))
      .sort();
    expect(second).toEqual(first);
  });

  test("stale backfill files are removed", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const stale = join(out, "backfill", "2020-01-01.jsonl");
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    writeFileSync(stale, '{"stale":true}\n');
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    expect(existsSync(stale)).toBe(false);
  });

  test("--since drops older messages and ends", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: {},
      since: DAY2,
      tempRoot: root,
    });
    expect(summary.messages).toBe(2);
    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    // The archived session still gets its `end` event (it happened on DAY2).
    expect(events.filter((event) => event.kind === "end")).toHaveLength(1);
    expect(events.every((event) => event.ts >= formatTs(DAY2))).toBe(true);
    const messageIds = [
      ...new Set(events.map((event) => ("message_id" in event ? event.message_id : undefined)).filter(Boolean)),
    ];
    expect(messageIds).toEqual(["msg_u2", "msg_a2"]);
  });

  test("a raised threshold drops the markers under it and always keeps user mentions", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: { threshold: 0.85 },
      tempRoot: root,
    });
    expect(summary.markersBySource).toEqual({ git_branch: 1, linear_url: 1, skill: 1, user_intent: 1, user_mention: 1 });

    const strict = scratch();
    const strictOut = join(strict, "wr");
    const strictSummary = runBackfill({
      dbPath,
      outDir: strictOut,
      machine: "zbook",
      detector: { threshold: 0.95 },
      tempRoot: strict,
    });
    expect(strictSummary.markersBySource).toEqual({ user_mention: 1 });
  });

  test("the team-key filter is applied", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: { teamKeys: ["LOG"] },
      tempRoot: root,
    });
    expect(summary.markersBySource).toEqual({ user_mention: 1 });
  });

  test("the source database is never modified and the copy is cleaned up", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const before = statSync(dbPath);
    const tempRoot = scratch("autosched-backfill-temp-");

    runBackfill({ dbPath, outDir: join(root, "wr"), machine: "zbook", detector: {}, tempRoot });

    const after = statSync(dbPath);
    expect(after.size).toBe(before.size);
    expect(after.mtimeMs).toBe(before.mtimeMs);
    // The private copy directory is removed again.
    expect(readdirSync(tempRoot)).toEqual([]);
  });
});

describe("runBackfill (legacy schema)", () => {
  function legacyFixture(): LegacyFixture {
    return {
      sessions: [{ id: "ses_old", directory: "/home/remys/dev/activeseed", time_created: DAY1 }],
      messages: [
        { id: "m1", session_id: "ses_old", time_created: DAY1, role: "user" },
        { id: "m2", session_id: "ses_old", time_created: DAY1 + 500, role: "assistant" },
        { id: "m3", session_id: "ses_old", time_created: DAY1 + 900, role: "assistant" },
      ],
      parts: [
        { id: "p1", message_id: "m1", session_id: "ses_old", time_created: DAY1, data: { type: "text", text: "Implement FAH-84" } },
        {
          id: "p2",
          message_id: "m2",
          session_id: "ses_old",
          time_created: DAY1 + 500,
          data: {
            type: "tool",
            callID: "c1",
            tool: "bash",
            state: { status: "completed", input: { command: "git checkout -b feature/fah-84-cta" }, output: "" },
          },
        },
        {
          id: "p3",
          message_id: "m2",
          session_id: "ses_old",
          time_created: DAY1 + 600,
          data: { type: "tool", callID: "c2", tool: "skill", state: { input: { id: "model-w-feature" } } },
        },
        { id: "p4", message_id: "m2", session_id: "ses_old", time_created: DAY1 + 700, data: { type: "step-finish" } },
        // Legacy rows (and a few plugin paths) carry the skill under `name`.
        {
          id: "p5",
          message_id: "m3",
          session_id: "ses_old",
          time_created: DAY1 + 900,
          data: { type: "tool", callID: "c3", tool: "skill", state: { input: { name: "model-w-feature" } } },
        },
      ],
    };
  }

  test("falls back to session/message/part and still detects markers", () => {
    const root = scratch();
    const dbPath = join(root, "opencode.db");
    makeLegacyDb(dbPath, legacyFixture());
    const out = join(root, "wr");

    const summary = runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    expect(summary.source).toBe("legacy");
    expect(formatSummary(summary)).toContain("legacy fallback");
    expect(summary.messages).toBe(3);
    // One marker per (message, ticket): on m2 the skill activation (0.9) wins
    // over the git branch signal (0.85) for FAH-84. m3 activates the same skill
    // through the `name` shape instead of `id`.
    expect(summary.markersBySource).toEqual({ user_intent: 1, skill: 2 });
    expect(summary.skippedSessions).toEqual([]);

    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    for (const event of events) assertValidEvent(event);
    const skill = events.find((event) => event.kind === "marker" && event.source === "skill");
    expect(skill).toMatchObject({ ticket: "FAH-84", message_id: "m2", confidence: 0.9 });
  });

  test("session titles, first messages and subagent sessions feed the rules (R3/R6/R7)", () => {
    const root = scratch();
    const dbPath = join(root, "opencode.db");
    makeV2Db(dbPath, {
      sessions: [
        // R6: the id is in the title, the message only mentions it.
        { id: "ses_titled", directory: "/repo", title: "Fix the LOG-170 return error", time_created: DAY1 },
        // R3: a pasted ticket body as the first message of the session.
        { id: "ses_body", directory: "/repo", time_created: DAY1 },
        // R7: a subagent session whose prompt carries the `Ticket identifier:` field.
        { id: "ses_sub", parent_id: "ses_titled", directory: "/repo", time_created: DAY1 },
      ],
      messages: [
        {
          id: "m_titled_1",
          session_id: "ses_titled",
          type: "user",
          seq: 1,
          time_created: DAY1,
          data: { text: "LOG-170" },
        },
        {
          id: "m_body_1",
          session_id: "ses_body",
          type: "user",
          seq: 1,
          time_created: DAY1,
          data: {
            text: "# Adjust Global-e ID retrieval\n## Current Behavior: reads `code`\nMetadata: https://linear.app/with-madrid/issue/LOG-160/adjust",
          },
        },
        {
          id: "m_body_2",
          session_id: "ses_body",
          type: "user",
          seq: 2,
          time_created: DAY1 + 1_000,
          data: { text: "# same body again\nMetadata: https://linear.app/with-madrid/issue/LOG-160/adjust" },
        },
        {
          id: "m_sub_1",
          session_id: "ses_sub",
          type: "user",
          seq: 1,
          time_created: DAY1,
          data: { text: "Fetch and filter the following ticket. **Ticket identifier**: GAZ-202 **Project context**: …" },
        },
      ],
    });
    const out = join(root, "wr");
    const summary = runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });

    const markers = readJsonlFiles(out)
      .flatMap((entry) => entry.events)
      .filter((event): event is MarkerEvent => event.kind === "marker")
      .map((marker) => `${marker.message_id}:${marker.ticket}:${marker.source}:${marker.confidence}`);
    expect(markers.sort()).toEqual([
      // The title is known up front, so the R6 marker replaces the mention.
      "m_body_1:LOG-160:linear_url:0.85",
      // The pasted body is only the first message: the second one falls back to
      // the url rule.
      "m_body_2:LOG-160:linear_url:0.85",
      // `ses_sub` is a subagent session: the canned field is the strongest signal.
      "m_sub_1:GAZ-202:skill:0.95",
      "m_titled_1:LOG-170:user_intent:0.65",
    ]);
    expect(summary.markersBySource).toEqual({ linear_url: 2, skill: 1, user_intent: 1 });
  });

  test("a damaged session is skipped, never fatal", () => {
    const root = scratch();
    const dbPath = join(root, "opencode.db");
    const fixture: LegacyFixture = {
      sessions: [
        { id: "ses_bad", directory: "/repo", time_created: DAY1 },
        { id: "ses_good", directory: "/repo", time_created: DAY1 + 1_000 },
      ],
      messages: [
        { id: "b1", session_id: "ses_bad", time_created: DAY1, role: "user", raw: "{not json" },
        { id: "g1", session_id: "ses_good", time_created: DAY1 + 1_000, role: "user" },
      ],
      parts: [
        { id: "pb1", message_id: "b1", session_id: "ses_bad", time_created: DAY1, data: { type: "text", text: "Implement FAH-84" } },
        {
          id: "pg1",
          message_id: "g1",
          session_id: "ses_good",
          time_created: DAY1 + 1_000,
          data: { type: "text", text: "Implement KFF-129" },
        },
      ],
    };
    makeLegacyDb(dbPath, fixture);
    const out = join(root, "wr");
    const lines: string[] = [];

    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: {},
      tempRoot: root,
      log: (line) => lines.push(line),
    });

    expect(summary.skippedSessions).toEqual(["ses_bad"]);
    expect(lines.join("\n")).toContain("skipped session ses_bad");
    expect(summary.sessions).toBe(1);
    expect(summary.messages).toBe(1);

    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    for (const event of events) assertValidEvent(event);
    expect(events.every((event) => event.session_id === "ses_good")).toBe(true);
    expect(events.some((event) => event.kind === "marker" && event.ticket === "KFF-129")).toBe(true);
    expect(formatSummary(summary)).toContain("skipped:       1 unreadable session(s): ses_bad");
  });

  test("a session with unparseable message JSON is skipped, never fatal", () => {
    const root = scratch();
    const dbPath = join(root, "opencode.db");
    makeV2Db(dbPath, {
      sessions: [
        { id: "ses_bad", directory: "/repo", time_created: DAY1 },
        { id: "ses_good", directory: "/repo", time_created: DAY1 + 1_000 },
      ],
      messages: [
        { id: "b1", session_id: "ses_bad", type: "user", seq: 1, time_created: DAY1, data: "{not json" },
        { id: "g1", session_id: "ses_good", type: "user", seq: 1, time_created: DAY1 + 1_000, data: { text: "Implement KFF-129" } },
      ],
    });
    const out = join(root, "wr");
    const lines: string[] = [];

    const summary = runBackfill({
      dbPath,
      outDir: out,
      machine: "zbook",
      detector: {},
      tempRoot: root,
      log: (line) => lines.push(line),
    });

    expect(summary.skippedSessions).toEqual(["ses_bad"]);
    expect(lines.join("\n")).toContain("skipped session ses_bad");
    expect(summary.sessions).toBe(1);
    const events = readJsonlFiles(out).flatMap((entry) => entry.events);
    for (const event of events) assertValidEvent(event);
    expect(events.every((event) => event.session_id === "ses_good")).toBe(true);
    expect(events.some((event) => event.kind === "marker" && event.ticket === "KFF-129")).toBe(true);
  });
});

describe("skill tool parts", () => {
  test("a V2 assistant row detects skills from both the {id} and the {name} shape", () => {
    const message = v2Message({
      session_id: "ses_1",
      message_id: "msg_a",
      type: "assistant",
      ts: DAY1,
      data: JSON.stringify({
        content: [
          { type: "tool", id: "c1", name: "skill", state: { status: "completed", input: { id: "model-w-feature" } } },
          { type: "tool", id: "c2", name: "skill", state: { status: "completed", input: { name: "acme-feature" } } },
          { type: "tool", id: "c3", name: "bash", state: { input: { command: "ls" } } },
          { type: "tool", id: "c4", name: "skill", state: { input: {} } },
        ],
      }),
    });
    expect(message.skills).toEqual(["model-w-feature", "acme-feature"]);
    expect(message.tools.map((tool) => tool.name)).toEqual(["skill", "skill", "bash", "skill"]);
  });
});

describe("backfill CLI", () => {
  test("--help prints usage and exits 0", () => {
    const lines: string[] = [];
    expect(main(["--help"], (line) => lines.push(line))).toBe(0);
    expect(lines.join("\n")).toContain("--out <dir>");
  });

  test("a missing database is reported without throwing", () => {
    const lines: string[] = [];
    expect(main(["--db", "/definitely/not/here.db"], (line) => lines.push(line))).toBe(1);
    expect(lines.join("\n")).toContain("database not found");
  });

  test("the CLI runs the backfill end to end and prints the summary", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    const lines: string[] = [];
    const code = main(
      ["--db", dbPath, "--out", out, "--machine", "zbook", "--temp-dir", root, "--since", "2026-10-01"],
      (line) => lines.push(line),
    );
    expect(code).toBe(0);
    const text = lines.join("\n");
    expect(text).toContain("autosched work-report backfill");
    expect(text).toContain("source:        session_v2");
    expect(text).toContain("top tickets:");
    expect(readdirSync(join(out, "backfill")).length).toBeGreaterThan(0);
  });

  test("an unknown option is rejected without touching the database", () => {
    const lines: string[] = [];
    expect(main(["--db", "/tmp/x.db", "--typo", "1"], (line) => lines.push(line))).toBe(1);
    expect(lines.join("\n")).toContain("unknown option(s): --typo");
  });

  test("formatSummary lists every counter", () => {
    const text = formatSummary({
      db: "/db",
      source: "session_v2",
      out: "/out/backfill",
      sessions: 1,
      totalSessions: 2,
      messages: 3,
      markers: 4,
      markersBySource: { linear_tool: 4 },
      topTickets: [{ ticket: "FAH-84", count: 4 }],
      files: 6,
      skippedSessions: [],
    });
    expect(text).toContain("sessions:      1 of 2");
    expect(text).toContain("linear_tool=4");
    expect(text).toContain("FAH-84");
    expect(text).toContain("files:         6");
  });

  test("only the documented schema is emitted (no extra keys)", () => {
    const root = scratch();
    const dbPath = writeV2(root);
    const out = join(root, "wr");
    runBackfill({ dbPath, outDir: out, machine: "zbook", detector: {}, tempRoot: root });
    const events: WorkEvent[] = readJsonlFiles(out).flatMap((entry) => entry.events);
    for (const event of events) expect(validateWorkEvent(event)).toBe(true);
  });
});
