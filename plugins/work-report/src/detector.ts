/**
 * Marker detection (spec 05 §2).
 *
 * Pure module shared by the live OpenCode plugin and the history backfill: it
 * turns a single message (text + tool calls + activated skills + the session
 * context) into the list of Linear tickets that message is evidence for.
 *
 * It only orchestrates three rule modules:
 *  - `tool-signals.ts` — assistant-side `linear_tool` (0.9), `git_branch` (0.85)
 *    and `commit` (0.7) signals, with the read/write split of S4;
 *  - `user-text.ts` — the data-driven user-text rules R1–R7 and the suppressions
 *    S1–S4 of `docs/research/work-start-patterns.md` §7 and §12, plus the `skill`
 *    rule (0.9), whose ticket always comes from the user's own words.
 *
 * Assistant *text* never creates markers (spec 05 §2). One marker per ticket is
 * returned: the strongest candidate wins (ties by `SOURCE_PRIORITY`), because
 * the on-disk id does not include the source and one message must not produce
 * two events with the same id.
 */

import { toolMarkers } from "./tool-signals.ts";
import { skillMarkers, userTextMarkers } from "./user-text.ts";
import type { DetectorOptions, Marker, MessageInput } from "./types.ts";
import { SOURCE_PRIORITY } from "./types.ts";

/** Markers below this confidence are not emitted (spec 05 §2), except mentions. */
const DEFAULT_THRESHOLD = 0.6;

/** Skills that mean "the user asked for a feature implementation" (spec 05 §2). */
const FEATURE_SKILLS: readonly string[] = ["model-w-feature"];

function isFeatureTurn(skills: readonly string[], options: DetectorOptions): boolean {
  const featureSkills = new Set(
    (options.featureSkills ?? FEATURE_SKILLS).map((skill) => skill.trim().toLowerCase()).filter(Boolean),
  );
  return skills.some((skill) => featureSkills.has(skill.trim().toLowerCase()));
}

/** Detect the tickets a message is evidence for (spec 05 §2). */
export function detect(msg: MessageInput, options: DetectorOptions = {}): Marker[] {
  const candidates: Marker[] = [];
  for (const tool of msg.tools) candidates.push(...toolMarkers(tool, options.teamKeys));

  if (msg.role === "user") {
    candidates.push(...userTextMarkers(msg, options));
    if (isFeatureTurn(msg.skills, options)) candidates.push(...skillMarkers(msg.text, options));
  } else if (isFeatureTurn(msg.skills, options)) {
    // Assistant turn: the ticket must come from the user prompt it answers.
    candidates.push(...skillMarkers(msg.userText ?? "", options));
  }

  // One marker per ticket: the strongest candidate, ties by `SOURCE_PRIORITY`.
  const best = new Map<string, Marker>();
  for (const candidate of candidates) {
    const current = best.get(candidate.ticket);
    if (!current || better(candidate, current)) best.set(candidate.ticket, candidate);
  }

  // `user_mention` (0.4) is emitted whatever the threshold — it is cheap and
  // allows later re-thresholding; every other marker honours it.
  const threshold = options.threshold ?? DEFAULT_THRESHOLD;
  return [...best.values()]
    .filter((candidate) => candidate.source === "user_mention" || candidate.confidence >= threshold)
    .sort((a, b) => a.ticket.localeCompare(b.ticket));
}

function better(a: Marker, b: Marker): boolean {
  if (a.confidence !== b.confidence) return a.confidence > b.confidence;
  return SOURCE_PRIORITY.indexOf(a.source) < SOURCE_PRIORITY.indexOf(b.source);
}
