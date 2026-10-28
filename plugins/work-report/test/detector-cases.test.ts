/**
 * Acceptance test for the marker rules: the user's real labelled history.
 *
 * `docs/research/work-start-cases.jsonl` holds 157 real cases (58 top-level
 * starts, 31 subagent starts, 8 "the id is nowhere in the text" traps, 18 + 6
 * context mentions, 26 tricky negatives and 10 ticket-management negatives of
 * research §12) labelled by the offline analysis of
 * `docs/research/work-start-patterns.md`. Spec 05 §2 makes it the detector's
 * acceptance test: **precision ≥ 95 % and recall ≥ 65 % on the top-level cases,
 * ≥ 95 % / 60 % on the subagent cases**.
 *
 * Configuration: each case is fed as a user message of a session whose first
 * message it is, with **no session title** — the live plugin's worst case (the
 * title of a live session arrives late, if at all). Titles are exercised by the
 * table tests in `detector.test.ts`. A "start" is a marker at or above the
 * default confidence threshold (0.6); `user_mention` (0.4) does not count, which
 * is exactly what interval derivation ignores.
 */

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { detect } from "../src/detector.ts";
import type { MessageInput } from "../src/types.ts";
import { TEAM_KEYS } from "./helpers.ts";

const casesUrl = new URL("../../../docs/research/work-start-cases.jsonl", import.meta.url);

interface Case {
  text: string;
  tickets_started: string[];
  tickets_mentioned_only: string[];
  source_session_kind: "top" | "sub";
  note: string;
}

const cases: Case[] = readFileSync(casesUrl, "utf8")
  .split("\n")
  .filter((line) => line.trim().length > 0)
  .map((line) => JSON.parse(line) as Case);

interface Score {
  truePositives: number;
  falsePositives: number;
  falseNegatives: number;
}

function emptyScore(): Score {
  return { truePositives: 0, falsePositives: 0, falseNegatives: 0 };
}

function precision(score: Score): number {
  const claimed = score.truePositives + score.falsePositives;
  return claimed === 0 ? 0 : score.truePositives / claimed;
}

function recall(score: Score): number {
  const expected = score.truePositives + score.falseNegatives;
  return expected === 0 ? 0 : score.truePositives / expected;
}

function messageOf(row: Case): MessageInput {
  return {
    role: "user",
    text: row.text,
    tools: [],
    skills: [],
    firstInSession: true,
    subagent: row.source_session_kind === "sub",
  };
}

interface Evaluation {
  top: Score;
  sub: Score;
  /** `caseIndex kind ticket :: text` for every wrong claim or miss. */
  falsePositives: string[];
  falseNegatives: string[];
  /** Markers per source, over every case. */
  bySource: Record<string, number>;
}

function evaluate(): Evaluation {
  const evaluation: Evaluation = {
    top: emptyScore(),
    sub: emptyScore(),
    falsePositives: [],
    falseNegatives: [],
    bySource: {},
  };

  for (const [index, row] of cases.entries()) {
    const markers = detect(messageOf(row), { teamKeys: TEAM_KEYS });
    const claimed = new Set(markers.filter((marker) => marker.confidence >= 0.6).map((marker) => marker.ticket));
    const started = new Set(row.tickets_started);
    const score = evaluation[row.source_session_kind];
    for (const ticket of claimed) {
      if (started.has(ticket)) {
        score.truePositives += 1;
      } else {
        score.falsePositives += 1;
        evaluation.falsePositives.push(`${index} ${row.source_session_kind} ${ticket} :: ${row.text.slice(0, 80)}`);
      }
    }
    for (const ticket of started) {
      if (!claimed.has(ticket)) {
        score.falseNegatives += 1;
        evaluation.falseNegatives.push(`${index} ${row.source_session_kind} ${ticket} :: ${row.text.slice(0, 80)}`);
      }
    }
    for (const marker of markers) {
      evaluation.bySource[marker.source] = (evaluation.bySource[marker.source] ?? 0) + 1;
    }
  }
  return evaluation;
}

const format = (value: number): string => `${(100 * value).toFixed(1)}%`;

function report(kind: "top" | "sub", score: Score): string {
  return (
    `${kind === "top" ? "top-level" : "subagent"}: ` +
    `precision ${format(precision(score))} (${score.truePositives}/${score.truePositives + score.falsePositives})  ` +
    `recall ${format(recall(score))} (${score.truePositives}/${score.truePositives + score.falseNegatives})  ` +
    `tp=${score.truePositives} fp=${score.falsePositives} fn=${score.falseNegatives}`
  );
}

const evaluation = evaluate();

describe("marker rules on the labelled real cases (spec 05 §2)", () => {
  test("the case file is the research's 157 cases", () => {
    expect(cases.length).toBe(157);
    expect(cases.filter((row) => row.source_session_kind === "sub").length).toBe(37);
  });

  test("precision and recall meet the spec thresholds", () => {
    const bySource = Object.entries(evaluation.bySource)
      .sort((a, b) => b[1] - a[1])
      .map(([source, count]) => `${source}=${count}`)
      .join(" ");
    const unreachable = cases.flatMap((row) =>
      row.tickets_started.filter((ticket) => !row.text.toUpperCase().includes(ticket)),
    ).length;
    console.log(
      `\n${report("top", evaluation.top)}\n${report("sub", evaluation.sub)}\n` +
        `markers by source: ${bySource}\n` +
        `starts with no id in the message text (assistant-side signals only): ${unreachable}`,
    );
    if (evaluation.falseNegatives.length > 0) {
      console.log(`\nmissed starts (${evaluation.falseNegatives.length}):`);
      for (const line of evaluation.falseNegatives) console.log(`  ${line}`);
    }
    if (evaluation.falsePositives.length > 0) {
      console.log(`\nwrong claims (${evaluation.falsePositives.length}):`);
      for (const line of evaluation.falsePositives) console.log(`  ${line}`);
    }

    expect(precision(evaluation.top)).toBeGreaterThanOrEqual(0.95);
    expect(recall(evaluation.top)).toBeGreaterThanOrEqual(0.65);
    expect(precision(evaluation.sub)).toBeGreaterThanOrEqual(0.95);
    expect(recall(evaluation.sub)).toBeGreaterThanOrEqual(0.6);
  });
});
