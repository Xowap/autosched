/**
 * The application's **Copy start prompt** command (spec 08 §Quick actions).
 *
 * The prompt the Rust side copies is fixed by two things this file holds: the
 * detector must classify it as a work start at confidence ≥ 0.85 — otherwise
 * pasting it into OpenCode would not attribute the work to the ticket — and a
 * manual event written by the application must satisfy the JSONL contract the
 * plugin and ingestion share (spec 05 §1).
 */

import { describe, expect, test } from "bun:test";
import { detect } from "../src/detector.ts";
import { assertValidEvent } from "./helpers.ts";
import type { MessageInput, WorkEvent } from "../src/types.ts";

/**
 * The prompt of `quick_actions::start_prompt` (`crates/app/src/quick_actions.rs`)
 * for REMY-454: `Work on <ID> — <title>\n<linear url>`.
 */
const START_PROMPT =
  "Work on REMY-454 — Facturation : contrôle des factures atypiques\n" +
  "https://linear.app/offworld/issue/REMY-454/facturation-controle";

function userMessage(text: string, extra: Partial<MessageInput> = {}): MessageInput {
  return { role: "user", text, tools: [], skills: [], ...extra };
}

describe("the copied start prompt", () => {
  test("the detector reads it as a work start at confidence >= 0.85", () => {
    const markers = detect(userMessage(START_PROMPT), { threshold: 0.6 });

    const marker = markers.find((candidate) => candidate.ticket === "REMY-454");
    expect(marker).toBeDefined();
    expect(marker!.confidence).toBeGreaterThanOrEqual(0.85);
    // The ticket is named once, so the derivation sees one marker, not a list.
    expect(markers).toHaveLength(1);
  });

  test("it names one ticket, so S1 never suppresses it", () => {
    // S1 drops every marker of a message naming more than three tickets: the
    // prompt names its own ticket once, and the URL repeats it (§2).
    const markers = detect(userMessage(START_PROMPT), { threshold: 0.6 });
    expect(markers.map((marker) => marker.ticket)).toEqual(["REMY-454"]);
  });

  test("the prompt is a work start even without the URL (R2 alone)", () => {
    const [firstLine = ""] = START_PROMPT.split("\n");
    const markers = detect(userMessage(firstLine), { threshold: 0.6 });

    expect(markers.map((marker) => marker.ticket)).toEqual(["REMY-454"]);
    expect(markers[0]?.confidence).toBeGreaterThanOrEqual(0.85);
    expect(markers[0]?.source).toBe("user_intent");
  });
});

describe("a manual event written by the application", () => {
  /** The marker `ManualEvent::start` appends (spec 08 §Quick actions). */
  const start: WorkEvent = {
    v: 1,
    id: "3ad223757dc9212e1731e736a88711039edeec9f",
    kind: "marker",
    ts: "2026-10-20T09:12:03.120Z",
    machine: "zbook",
    session_id: "manual",
    parent_session_id: null,
    directory: null,
    message_id: "2026-10-20T09:12:03.120Z",
    ticket: "REMY-454",
    source: "manual",
    confidence: 1,
    evidence: "marked as working from Autosched",
  };

  /** The `end` event `ManualEvent::stop` appends: no ticket, message or role. */
  const stop: WorkEvent = {
    v: 1,
    id: "9f2b0e4f5a5c4d3e2b1a0f9e8d7c6b5a4f3e2d1c",
    kind: "end",
    ts: "2026-10-20T12:30:00.000Z",
    machine: "zbook",
    session_id: "manual",
    parent_session_id: null,
    directory: null,
  };

  test("both satisfy the shared JSONL contract", () => {
    assertValidEvent(start);
    assertValidEvent(stop);
  });
});
