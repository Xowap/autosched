/**
 * Live capture tests (spec 05 §3) — drive `WorkReportService` with a fake V2
 * hook/event stream and inspect the JSONL it writes.
 */

import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { workEventSchema, assertValidEvent, cleanupDir, readJsonlFiles, tempDir, validateWorkEvent } from "./helpers.ts";
import { WorkReportService, type ServiceEvent } from "../src/service.ts";
import { eventId } from "../src/events.ts";

const T0 = Date.parse("2026-10-20T09:12:03.120Z");
const T1 = T0 + 1_000;
const T2 = T0 + 2_000;
const T3 = T0 + 3_000;

const dirs: string[] = [];

function makeService(overrides: Partial<ConstructorParameters<typeof WorkReportService>[0]> = {}) {
  const dir = tempDir("autosched-live-");
  dirs.push(dir);
  const service = new WorkReportService({
    dir,
    machine: "zbook",
    now: () => T0,
    fallbackDirectory: "/home/remys/dev/foo",
    ...overrides,
  });
  return { service, dir };
}

function events(dir: string) {
  return readJsonlFiles(dir).flatMap((entry) => entry.events);
}

function fileNames(dir: string) {
  return readJsonlFiles(dir).map((entry) => entry.file.replace(`${dir}/`, ""));
}

function created(sessionID: string, options: { parentID?: string; directory?: string } = {}): ServiceEvent {
  return {
    type: "session.created",
    created: T0,
    data: {
      sessionID,
      parentID: options.parentID,
      location: { directory: options.directory ?? "/home/remys/dev/foo" },
    },
  };
}

afterEach(() => {
  for (const dir of dirs.splice(0)) cleanupDir(dir);
});

describe("WorkReportService (live capture)", () => {
  test("a user prompt becomes an activity plus text markers", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onPrompt({
      sessionID: "ses_1",
      messageID: "msg_user",
      text: "Implement FAH-84",
    });

    const written = events(dir);
    expect(written).toHaveLength(2);
    for (const event of written) assertValidEvent(event);
    expect(fileNames(dir)).toEqual(["live/2026-10-20.jsonl"]);

    const activity = written.find((event) => event.kind === "activity");
    expect(activity).toMatchObject({
      v: 1,
      kind: "activity",
      role: "user",
      message_id: "msg_user",
      session_id: "ses_1",
      machine: "zbook",
      directory: "/home/remys/dev/foo",
      parent_session_id: null,
      ts: "2026-10-20T09:12:03.120Z",
      id: eventId("activity", { sessionId: "ses_1", messageId: "msg_user", role: "user" }),
    });

    const marker = written.find((event) => event.kind === "marker");
    expect(marker).toMatchObject({ ticket: "FAH-84", source: "user_intent", confidence: 0.85 });
  });

  test("assistant tool calls are buffered and flushed at the step end", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onEvent({
      type: "session.step.started",
      created: T0,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    await service.onEvent({
      type: "session.tool.input.started",
      created: T1,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", id: "call_1", name: "bash" },
    });
    await service.onEvent({
      type: "session.tool.called",
      created: T1,
      data: {
        sessionID: "ses_1",
        assistantMessageID: "msg_a1",
        id: "call_1",
        input: { command: "git switch -c feature/fah-84-cta" },
        executed: true,
      },
    });
    // Nothing is written for the tool call until the step ends.
    expect(events(dir).filter((event) => event.kind === "marker")).toHaveLength(0);

    await service.onEvent({
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", finish: "stop" },
    });

    const written = events(dir);
    for (const event of written) assertValidEvent(event);
    expect(written.filter((event) => event.kind === "activity").map((event) => event.role)).toEqual(["assistant"]);
    const markers = written.filter((event) => event.kind === "marker");
    expect(markers).toHaveLength(1);
    expect(markers[0]).toMatchObject({ ticket: "FAH-84", source: "git_branch", message_id: "msg_a1", confidence: 0.85 });
  });

  test("the tool name comes from session.tool.input.started", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onEvent({
      type: "session.tool.called",
      created: T1,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", id: "call_1", input: { command: "git switch -c feature/fah-84-cta" } },
    });
    await service.onEvent({
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    // Without a name the tool is unknown, so it is not treated as a shell tool.
    expect(events(dir).filter((event) => event.kind === "marker")).toHaveLength(0);
  });

  test("linear tool calls are captured", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onEvent({
      type: "session.tool.input.started",
      created: T1,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", id: "c1", name: "linear_get_issue" },
    });
    await service.onEvent({
      type: "session.tool.called",
      created: T1,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", id: "c1", input: { issueId: "KFF-129" } },
    });
    await service.onEvent({
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    const marker = events(dir).find((event) => event.kind === "marker");
    expect(marker).toMatchObject({ ticket: "KFF-129", source: "linear_tool", confidence: 0.9 });
  });

  test("an activated feature skill uses the user text of the turn", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    await service.onEvent({
      type: "session.step.started",
      created: T0,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    await service.onEvent({
      type: "session.skill.activated",
      created: T1,
      data: { sessionID: "ses_1", id: "model-w-feature", name: "Model W: Feature", text: "<skill_content>" },
    });
    await service.onEvent({
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });

    const markers = events(dir).filter((event) => event.kind === "marker");
    const skill = markers.find((event) => event.kind === "marker" && event.source === "skill");
    expect(skill).toMatchObject({ ticket: "FAH-84", source: "skill", message_id: "msg_a1", confidence: 0.9 });
    // The prompt itself only produced the user-text marker.
    expect(markers.filter((event) => event.kind === "marker" && event.source === "user_intent")).toHaveLength(1);
  });

  test("a skill activated by name only still counts", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    await service.onEvent({
      type: "session.step.started",
      created: T0,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    await service.onEvent({
      type: "session.skill.activated",
      created: T1,
      data: { sessionID: "ses_1", name: "model-w-feature" },
    });
    await service.onEvent({
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });

    const skill = events(dir).find((event) => event.kind === "marker" && event.source === "skill");
    expect(skill).toMatchObject({ ticket: "FAH-84", source: "skill", confidence: 0.9 });
  });

  test("a duplicated event stream does not duplicate lines", async () => {
    const { service, dir } = makeService();
    const event = created("ses_1");
    await service.onEvent(event);
    await service.onEvent(event);
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });

    const ids = events(dir).map((event) => event.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids).toHaveLength(2);
  });

  test("a repeated step end does not re-emit assistant events", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    const complete = {
      type: "session.step.ended",
      created: T2,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    };
    await service.onEvent(complete);
    await service.onEvent(complete);
    expect(events(dir)).toHaveLength(1);
  });

  test("archive and delete emit an end event", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1", { parentID: "ses_parent" }));
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    await service.onEvent({ type: "session.archived", created: T3, data: { sessionID: "ses_1" } });

    const end = events(dir).find((event) => event.kind === "end");
    expect(end).toMatchObject({
      kind: "end",
      session_id: "ses_1",
      parent_session_id: "ses_parent",
      ts: "2026-10-20T09:12:06.120Z",
      id: eventId("end", { sessionId: "ses_1" }),
    });
    assertValidEvent(end!);
  });

  test("child sessions keep their parent id", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_child", { parentID: "ses_parent", directory: "/repo" }));
    await service.onPrompt({ sessionID: "ses_child", messageID: "msg_user", text: "Implement FAH-84" });
    const activity = events(dir).find((event) => event.kind === "activity");
    expect(activity).toMatchObject({ parent_session_id: "ses_parent", directory: "/repo" });
  });

  test("a late session title re-evaluates the prompts of its session", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    // First prompt: the id is not in the session title yet (`session.renamed`
    // has not fired), so the ticket is only a mention.
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "LOG-170" });
    const mention = events(dir).find((event) => event.kind === "marker");
    expect(mention).toMatchObject({
      ticket: "LOG-170",
      source: "user_mention",
      confidence: 0.4,
      ts: "2026-10-20T09:12:03.120Z",
    });

    // OpenCode generates the title a moment later.
    await service.onEvent({
      type: "session.renamed",
      created: T2,
      data: { sessionID: "ses_1", title: "Fix the LOG-170 return error" },
    });

    // The title rule is re-evaluated with the message's own `ts` and therefore
    // the message's id (spec 05 §1): the same id as the mention, now at the R6
    // confidence. Both lines are written — the id does not include the source or
    // the confidence, and ingestion keeps the highest-confidence version of an id
    // (spec 05 §5). The backfill stores only the upgraded one.
    const markers = events(dir).filter((event) => event.kind === "marker");
    expect(markers).toHaveLength(2);
    const id = eventId("marker", { sessionId: "ses_1", messageId: "msg_user", ticket: "LOG-170" });
    expect(markers[0]).toMatchObject({ id, ts: "2026-10-20T09:12:03.120Z", source: "user_mention", confidence: 0.4 });
    expect(markers[1]).toMatchObject({ id, ts: "2026-10-20T09:12:03.120Z", source: "user_intent", confidence: 0.65 });
  });

  test("a title that does not improve a marker does not rewrite it", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    // The prompt already carries the R2 confidence, so the late title has
    // nothing better to say about it.
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "yes go ahead and finish LOG-170" });
    await service.onEvent({
      type: "session.renamed",
      created: T2,
      data: { sessionID: "ses_1", title: "Fix the LOG-170 return error" },
    });

    const markers = events(dir).filter((event) => event.kind === "marker");
    expect(markers).toHaveLength(1);
    expect(markers[0]).toMatchObject({ source: "user_intent", confidence: 0.85 });
  });

  test("the session title is applied to later prompts of the same session", async () => {
    const { service, dir } = makeService();
    await service.onEvent({ ...created("ses_1"), data: { sessionID: "ses_1", title: "KFF-174 re-staging" } });
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "yes carry on here" });

    const markers = events(dir).filter((event) => event.kind === "marker");
    // No id in the message: R6 needs a ticket in the message, so nothing fires.
    expect(markers).toHaveLength(0);

    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user2", text: "yes go ahead with KFF-174" });
    const after = events(dir).filter((event) => event.kind === "marker");
    expect(after).toHaveLength(1);
    expect(after[0]).toMatchObject({ ticket: "KFF-174", source: "user_intent" });
  });

  test("a subagent session gets the R7 head rule", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_sub", { parentID: "ses_parent" }));
    await service.onPrompt({
      sessionID: "ses_sub",
      messageID: "msg_user",
      text: "Fetch and filter the following ticket. **Ticket identifier**: GAZ-202 **Project context**: …",
    });

    const markers = events(dir).filter((event) => event.kind === "marker");
    expect(markers).toHaveLength(1);
    expect(markers[0]).toMatchObject({
      ticket: "GAZ-202",
      source: "skill",
      confidence: 0.95,
      parent_session_id: "ses_parent",
    });
  });

  test("an unknown session is resolved through the injected lookup", async () => {
    const requested: string[] = [];
    const { service, dir } = makeService({
      resolveSession: async (sessionID: string) => {
        requested.push(sessionID);
        return { parentID: "ses_parent", directory: "/resolved" };
      },
    });
    await service.onPrompt({ sessionID: "ses_unknown", messageID: "msg_user", text: "Implement FAH-84" });
    expect(requested).toEqual(["ses_unknown"]);
    expect(events(dir)[0]).toMatchObject({ parent_session_id: "ses_parent", directory: "/resolved" });
  });

  test("a failing session lookup falls back to the plugin location", async () => {
    const errors: unknown[] = [];
    const { service, dir } = makeService({
      resolveSession: async () => {
        throw new Error("boom");
      },
      onError: (error) => errors.push(error),
    });
    await service.onPrompt({ sessionID: "ses_unknown", messageID: "msg_user", text: "Implement FAH-84" });
    expect(errors).toHaveLength(1);
    expect(events(dir)[0]).toMatchObject({ directory: "/home/remys/dev/foo", parent_session_id: null });
  });

  test("the prompt input object is never mutated", async () => {
    const { service } = makeService();
    const input = { sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84", skills: ["model-w-feature"] };
    const before = JSON.stringify(input);
    await service.onPrompt(input);
    expect(JSON.stringify(input)).toBe(before);
  });

  test("every event refreshes the heartbeat the app reads (spec 05 §3)", async () => {
    const touched: (number | undefined)[] = [];
    const { service } = makeService({ heartbeat: { touch: (ts) => touched.push(ts) } });

    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    await service.onEvent(created("ses_1"));
    await service.onEvent({
      type: "session.step.started",
      created: T0,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1" },
    });
    await service.onEvent({
      type: "session.tool.called",
      created: T1,
      data: { sessionID: "ses_1", assistantMessageID: "msg_a1", id: "call_1", input: { command: "ls" } },
    });

    // One touch per event written: the prompt's activity and marker, then the
    // assistant activity the tool call opens. `session.created` and
    // `step.started` write no event and do not touch it.
    expect(touched).toEqual([T0, T0, T0]);
  });

  test("write failures are reported and never thrown", async () => {
    const root = tempDir("autosched-live-");
    dirs.push(root);
    // `dir` points at a regular file, so creating `<dir>/live/` always fails.
    const notADirectory = join(root, "not-a-dir");
    writeFileSync(notADirectory, "");
    const errors: unknown[] = [];
    const service = new WorkReportService({
      dir: notADirectory,
      machine: "zbook",
      onError: (error) => errors.push(error),
    });
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    expect(() => service.close()).not.toThrow();
    expect(errors.length).toBeGreaterThan(0);
  });

  test("the schema fixture in the repo matches what the service writes", async () => {
    const { service, dir } = makeService();
    await service.onEvent(created("ses_1"));
    await service.onPrompt({ sessionID: "ses_1", messageID: "msg_user", text: "Implement FAH-84" });
    const line = JSON.parse(readFileSync(`${dir}/live/2026-10-20.jsonl`, "utf8").split("\n")[0]!);
    expect(validateWorkEvent(line)).toBe(true);
    expect(Object.keys(workEventSchema as object)).toContain("$schema");
  });
});
