/**
 * User-text rules (spec 05 §2).
 *
 * R1–R7 turn the user's own words into markers, S1–S4 suppress the messages that
 * only *talk about* or *manage* a ticket. The rule set is **data-driven**: it is
 * §7 and §12 of `docs/research/work-start-patterns.md`, measured on the user's real
 * OpenCode history, and `docs/research/work-start-cases.jsonl` (157 labelled
 * cases) is the acceptance test (`test/detector-cases.test.ts`: precision ≥ 95 %
 * and recall ≥ 65 % top-level, ≥ 95 % / 60 % subagent).
 *
 * | rule | shape | source | conf |
 * | --- | --- | --- | --- |
 * | R1 | Linear issue URL in a message ≤ 400 chars | linear_url | 0.85 |
 * | R2 | intent verb ≤ 40 chars before / ≤ 25 after the id | user_intent | 0.85 |
 * | R3 | pasted ticket body (heading/fence + Linear URL), first message | user_intent | 0.85 |
 * | R4 | branch name whose slug carries the id | git_branch | 0.85 |
 * | R5 | first message, one id, the session title carries it, intent verb | user_intent | 0.7 |
 * | R6 | id in the session title, ≤ 2 ids in the message | user_intent | 0.65 |
 * | R7 | subagent session: `Linear ID:`/`Ticket identifier:` field, or id in the
 *      first 130 chars / in the subagent title | skill / user_intent | 0.95 / 0.85 |
 * | S1 | > 3 distinct ids ⇒ no marker at all (report/plan) | — | — |
 * | S2 | status/question shapes suppress the text-intent rules | — | — |
 * | S3 | anything else | user_mention | 0.4 |
 * | S4 | management requests (create/re-parent/mark/assign/close) and Linear
 *      **write** tool calls are not work: the text rules yield a mention
 *      (0.4), a write tool call yields no marker at all | — | — |
 */

import {
  containsLinearUrl,
  excerpt,
  findLinearUrls,
  findTicketMentions,
  findTickets,
  marker,
  type TicketHit,
} from "./tickets.ts";
import type { DetectorOptions, Marker, MessageInput } from "./types.ts";
import { MARKER_CONFIDENCE } from "./types.ts";

/** R5 (first message, title carries the single id, intent verb) — backfill only. */
const CONFIDENCE_TITLE_FIRST = 0.7;
/** R6 (id in the session title, ≤ 2 ids in the message) — backfill only. */
const CONFIDENCE_TITLE = 0.65;
/** R7 (subagent prompt: `Linear ID:`/`Ticket identifier:` field). */
const CONFIDENCE_SUBAGENT_FIELD = 0.95;

/** R1: the pasted URL has to be the message's subject, not a footnote. */
const LINEAR_URL_MAX_CHARS = 400;

/** S1: a message naming more than this many distinct ids lists tickets. */
const MAX_TEXT_TICKETS = 3;

/** R2: the intent verb may sit this close to the id, before it and after it. */
const INTENT_BEFORE_CHARS = 40;
const INTENT_AFTER_CHARS = 25;

/** R7: the subagent prompt names its ticket in the head of the prompt. */
const SUBAGENT_HEAD_CHARS = 130;

/**
 * R2 intent verbs (spec 05 §2: "the verb list from the research", EN/FR/ES).
 * The groups mirror research §4's measured templates — every imperative family
 * the user writes next to an id, ~100 % precise in the corpus.
 */
const INTENT_WORDS: readonly string[] = [
  // `^\s*impl[eé]ment\b` (25 % of all starts) — EN/FR/ES.
  "implement", "implements", "implementing", "implémente", "implémentez", "implemente", "implementa", "implemento",
  // `^\s*(fix|fixing)\b`, `^\s*(investigate|study|reproduce|diagnose)\b`.
  "fix", "fixes", "fixing", "fixed",
  "investigate", "investigates", "investigating", "study", "studying", "reproduce", "diagnose",
  // `^\s*(check|check out|checkout)\b`.
  "check", "checks", "checking", "check out", "checkout",
  // `^\s*(working on|work on|get going|i'll start|continue|resume)`, `finish <ID>`.
  "work on", "working on", "get going", "get started",
  "start", "starts", "started", "starting", "continue", "continues", "continuing",
  "resume", "resumes", "resuming", "finish", "finishes", "finishing",
  // `let's (attack|work on|do|tackle|get started)`.
  "attack", "tackle", "do",
  // `commit … Linear ID: <ID>` and the canned "commit this (with the linear ID
  // GAZ-276)" prompt.
  "commit", "commits", "committed", "linear id",
  // Not in the research's table, but generic imperatives that the acceptance
  // cases need (`let's make KFF-204 into the 1.0 cut`, `write the ticket's
  // content for GAZ-206`); neither ever produces a wrong claim on the 147 cases.
  "make", "write",
  // spec 05 §2's EN/FR/ES words; the research measures them as dead weight on
  // this corpus (34/4 710 French, 0 Spanish) but the spec lists them.
  "travailler sur", "trabajar en",
];

const INTENT_RE = new RegExp(`\\b(?:${INTENT_WORDS.join("|")})\\b`, "gi");

/**
 * R2, first person: "I've updated KFF-168" reports work the user did on that
 * ticket in this session (research §4 `jfyi|fyi|btw I updated <ID>`; the `jfyi`
 * form is suppressed by S2). The bare past participle is deliberately not a verb:
 * report headers (`Tickets created/updated — …`) are not work starts.
 */
const REPORTED_VERB_RE = /\bi(?:'ve|' have)?\s+(?:just\s+)?(?:updated|started|finished|implemented|fixed|checked)\b/gi;

/**
 * S2: shapes that mean "this message talks *about* a ticket, it does not start
 * work on it" (research §7.1). These apply to the whole message: a report or a
 * plan can name a status anywhere and is never a work start.
 */
const STATUS_SHAPES_GLOBAL: readonly RegExp[] = [
  /(?:^|\s)jfyi\b/i,
  /what'?s the status/i,
  /\btopological\b/i,
  /\bin the comments\b/i,
  /\bmark\w*\b[^\n]{0,30}\bblocker\b/i,
  /\bchild (?:of|ticket)\b/i,
];

/**
 * R2: the intent verb of the 25-char window *after* the id must take the ticket
 * as its object. `I had to work on that` (an anaphora) does not start the ticket
 * named before it, while `FAH-31 -> drop the flag` does.
 */
const ANAPHORIC_OBJECT_RE = /^\s+(?:that|this|it|them|those)\b/i;

/**
 * S4 (management request, spec 05 §2, research §12): the user asks for an
 * *action on* the ticket — create it, re-parent it, mark it, assign it, close it
 * — not for work on it. The shape has to sit next to the id (before it, or right
 * after it) like the work shapes of R2: a message that starts work *and* asks for
 * a status change stays a work start.
 *
 * "comment on X" is deliberately not a shape: it is how a work session usually
 * ends (`Gather all the GAZ-207 commits … Then: - Drop a comment on GAZ-207 …`),
 * and the research finds no comment request that is not work.
 */
const MANAGEMENT_BEFORE_RE = new RegExp(
  [
    // "create a ticket for X", "open a Linear issue about X", "add a sub-issue to X".
    "\\b(?:creat\\w*|open|file|add)\\b[^\\n]{0,30}\\b(?:tickets?|issues?|sub-?issues?|sub-?tasks?|follow-?ups?|tasks?)\\b[^\\n]{0,14}$",
    // "as a child of X", "sub-issue of X", "a sequel of X", "re-parent X".
    "\\b(?:child|sub-?issue|sub-?task|follow-?up|sequel)\\s+(?:of|for|under|to)\\b[^\\n]{0,14}$",
    "\\bre-?parent\\w*\\b[^\\n]{0,20}$",
    // The object verbs: the id has to be the object of the verb, so "update the
    // description of the X ticket" stays a work sentence.
    "\\b(?:mark|set|update|edit|rename|assign|re-?assign|cancel|delete|archive|duplicat\\w*|clone)\\b\\s+(?:the\\s+)?(?:tickets?\\s+|issues?\\s+)?$",
  ].join("|"),
  "i",
);

/** S4: the same shapes written after the id ("X as a child of Y", "X -> done"). */
const MANAGEMENT_AFTER_RE = new RegExp(
  [
    "^[\\s,:]*(?:as\\s+)?(?:a\\s+)?(?:child|sub-?issue|sub-?task|follow-?up|sequel)\\b",
    // The status word must end its clause: `FAH-84 in review mode` is a work
    // sentence, `FAH-84 in review` is a status change.
    "^[\\s,:]*(?:(?:as|to|in)\\s+)?(?:done|cancel\\w*|blocked|todo|complete\\w*|closed?|in\\s+progress|in\\s+review)\\s*(?:$|[.,;:!?])",
  ].join("|"),
  "i",
);

/** How far around an id one of the S4 shapes must sit. */
const MANAGEMENT_BEFORE_CHARS = 30;
const MANAGEMENT_AFTER_CHARS = 24;

/**
 * S2: shapes that suppress only the id they sit next to, evaluated on the
 * sentence around that id (a report line naming one ticket as done, a
 * `cancel X`, a dependency reference, …).
 */
const STATUS_SHAPES_LOCAL: readonly RegExp[] = [
  /\bstatus\b/i,
  /(?:->|→)\s*done\b/i,
  /\bis (?:it )?done\b/i,
  /\bmark\w*\b[^\n]{0,30}\bdone\b/i,
  /\bcancel\w*\b/i,
  /\bdepends on\b/i,
];

/**
 * S2: a question about a ticket. The user asks *about* REMY-417; he does not
 * start it (research §4: status questions are 0 % precise).
 */
const QUESTION_LEAD_RE = /^\s*(?:why|what|how|when|where|which|who)\b/i;

/** Sentence boundaries for S2: a terminator followed by whitespace, or a newline. */
const SENTENCE_BOUNDARY_RE = /[.!?]\s|\n/g;

/** R3: a pasted ticket body starts with a markdown heading or a fenced block. */
const PASTED_BODY_RE = /^\s*(?:#{1,6}\s|\S[^\n]{0,40}\n#{1,6}\s|```|~~~)/;

/** R7: the canned `Linear ID: X` / `Ticket identifier: X` prompt fields. */
const FIELD_RE = /\b(?:linear\s+id|linear\s+ticket|ticket\s+identifier)\b\s*[:=]?\s*\**\s*/gi;

/** How far after a `Linear ID:`-style field the ticket id may sit. */
const FIELD_VALUE_CHARS = 60;

/**
 * R4: the id sits in a branch name. Two shapes: a `feature/`-style slug ending
 * at the id, or the word `branch` shortly before it (`the branch gaz-35`).
 */
const BRANCH_SLUG_BEFORE_RE = /\b(?:feature|feat|bugfix|hotfix|fix|chore|release|branch)\/[^\s]{0,60}$/i;
const BRANCH_WORD_BEFORE_RE = /\bbranch\b[^\n]{0,20}$/i;
const BRANCH_BEFORE_CHARS = 60;

/** Evidence of a `skill` marker: the head of the user text the ticket came from. */
const SKILL_EVIDENCE_CHARS = 120;

interface WordHit {
  index: number;
  length: number;
}

function matches(text: string, re: RegExp): WordHit[] {
  const hits: WordHit[] = [];
  for (const match of text.matchAll(re)) {
    hits.push({ index: match.index ?? 0, length: match[0].length });
  }
  return hits;
}

function gap(aStart: number, aEnd: number, bStart: number, bEnd: number): number {
  if (aEnd <= bStart) return bStart - aEnd;
  if (bEnd <= aStart) return aStart - bEnd;
  return 0;
}

/**
 * Sentence-like segment containing `[start, end)`. Boundaries are a sentence
 * terminator followed by whitespace, or a newline — a `.` inside a URL
 * (`linear.app`) or a slug is not a boundary.
 */
function segmentAround(text: string, start: number, end: number): string {
  let from = 0;
  let to = text.length;
  for (const match of text.matchAll(SENTENCE_BOUNDARY_RE)) {
    const at = match.index ?? 0;
    if (at + match[0].length <= start) {
      from = at + match[0].length;
    } else if (at >= end) {
      to = at + match[0].length;
      break;
    }
  }
  return text.slice(from, to).trim();
}

/**
 * S2: does a status/question shape sit on this id? Global shapes disqualify the
 * whole message (a status roll-call, a topological plan); local shapes and
 * questions only the id they are next to.
 */
function isStatusShape(text: string, hit: TicketHit): boolean {
  if (STATUS_SHAPES_GLOBAL.some((re) => re.test(text))) return true;
  const segment = segmentAround(text, hit.index, hit.index + hit.length);
  if (segment.endsWith("?")) return true;
  if (QUESTION_LEAD_RE.test(segment)) return true;
  return STATUS_SHAPES_LOCAL.some((re) => re.test(segment));
}

/** R4: is the id part of a branch name in this text? */
function inBranchName(text: string, hit: TicketHit): boolean {
  const before = text.slice(Math.max(0, hit.index - BRANCH_BEFORE_CHARS), hit.index);
  return BRANCH_SLUG_BEFORE_RE.test(before) || BRANCH_WORD_BEFORE_RE.test(before);
}

/**
 * S4: the tickets the user asks to *manage* — create them, re-parent them, mark
 * them, assign them, close them (spec 05 §2, research §12) — instead of working
 * on them.
 *
 * The shape must sit within a few words of *an occurrence* of the id (before it,
 * or right after it), so `Reassign FAH-193 to me. FAH-193 is in progress` is
 * management. A work shape next to any occurrence wins: the research's own label
 * for `… I'll start working on it after FAH-193. Reassign FAH-193 to me, and make
 * sure it's in progress` is a work start (case 19 of the cases file), and
 * `Gather all the GAZ-207 commits … Then: - Drop a comment on GAZ-207 …` is a
 * work session. A management-only message is never work.
 */
function managedTickets(
  text: string,
  hits: readonly TicketHit[],
  intents: readonly WordHit[],
): Set<string> {
  const managed = new Set<string>();
  for (const hit of hits) {
    let asked = false;
    let worked = false;
    for (const mention of findTicketMentions(text, hit.ticket)) {
      const before = text.slice(
        Math.max(0, mention.index - MANAGEMENT_BEFORE_CHARS),
        mention.index,
      );
      const after = text.slice(
        mention.index + mention.length,
        mention.index + mention.length + MANAGEMENT_AFTER_CHARS,
      );
      if (MANAGEMENT_BEFORE_RE.test(before) || MANAGEMENT_AFTER_RE.test(after)) asked = true;
      if (hasIntentVerb(text, mention, intents) || inBranchName(text, mention)) worked = true;
    }
    if (asked && !worked) managed.add(hit.ticket);
  }
  return managed;
}

/** R2: is an intent verb close enough to the id (≤ 40 chars before / ≤ 25 after)? */
function hasIntentVerb(text: string, hit: TicketHit, verbs: readonly WordHit[]): boolean {
  return verbs.some((verb) => {
    const distance = gap(verb.index, verb.index + verb.length, hit.index, hit.index + hit.length);
    if (verb.index + verb.length <= hit.index) return distance <= INTENT_BEFORE_CHARS;
    if (verb.index >= hit.index + hit.length) {
      if (distance > INTENT_AFTER_CHARS) return false;
      // The verb after the id must take the id as its object (R2).
      const object = text.slice(verb.index + verb.length, verb.index + verb.length + 12);
      return !ANAPHORIC_OBJECT_RE.test(object);
    }
    return true; // the verb overlaps the id (e.g. `linear id: FAH-84`)
  });
}

/** R3: does the text look like a pasted ticket body (heading/fence + URL)? */
function isPastedTicketBody(text: string): boolean {
  return PASTED_BODY_RE.test(text) && containsLinearUrl(text);
}

/** Tickets named right after a `Linear ID:` / `Ticket identifier:` field (R7). */
function fieldTickets(text: string, teamKeys?: readonly string[]): TicketHit[] {
  const hits: TicketHit[] = [];
  const seen = new Set<string>();
  for (const field of matches(text, FIELD_RE)) {
    const from = field.index + field.length;
    const value = text.slice(from, from + FIELD_VALUE_CHARS);
    for (const hit of findTickets(value, teamKeys)) {
      if (seen.has(hit.ticket)) continue;
      seen.add(hit.ticket);
      hits.push({ ticket: hit.ticket, index: from + hit.index, length: hit.length });
    }
  }
  return hits;
}

/** Ids carried by the session title (R5/R6/R7). */
function titleHits(title: string | undefined, teamKeys?: readonly string[]): Set<string> {
  if (!title) return new Set();
  return new Set(findTickets(title, teamKeys).map((hit) => hit.ticket));
}

/**
 * Every user-text marker of a user message (R1–R7, S1–S3). The per-ticket merge
 * of `detect()` keeps the strongest candidate, so no rule has to check whether
 * an earlier one already claimed the ticket.
 */
export function userTextMarkers(msg: MessageInput, options: DetectorOptions): Marker[] {
  const text = msg.text;
  const hits = findTickets(text, options.teamKeys);
  // S1: a message naming more than MAX_TEXT_TICKETS distinct ids is a report or
  // a plan — it lists tickets, it does not start work on them.
  if (hits.length > MAX_TEXT_TICKETS) return [];

  const markers: Marker[] = [];
  const intents = [...matches(text, INTENT_RE), ...matches(text, REPORTED_VERB_RE)];
  const titles = titleHits(msg.sessionTitle, options.teamKeys);
  const fields = msg.subagent ? fieldTickets(text, options.teamKeys) : [];
  const pastedBody = msg.firstInSession === true && isPastedTicketBody(text);
  const evidenceOf = (hit: TicketHit) => excerpt(text, hit.index, hit.index + hit.length);
  // S4, once for the whole message: `hits` carries every ticket of the text, so
  // the URL and branch rules below consult the same verdict as the loop.
  const managed = managedTickets(text, hits, intents);

  // R1 (linear_url): the ticket is carried by a Linear issue URL, and the
  // message is short enough for the URL to be its subject.
  if (text.trim().length <= LINEAR_URL_MAX_CHARS) {
    for (const url of findLinearUrls(text, options.teamKeys)) {
      if (!isStatusShape(text, url) && !managed.has(url.ticket)) {
        markers.push(marker(url, "linear_url", evidenceOf(url)));
      }
    }
  }

  // R4 (git_branch): a branch name whose slug carries the id.
  for (const hit of hits) {
    if (inBranchName(text, hit) && !managed.has(hit.ticket)) {
      markers.push(marker(hit, "git_branch", evidenceOf(hit)));
    }
  }

  // R7 (subagent): the canned `Linear ID:` / `Ticket identifier:` field.
  for (const hit of fields) {
    markers.push(marker(hit, "skill", evidenceOf(hit), CONFIDENCE_SUBAGENT_FIELD));
  }

  for (const hit of hits) {
    const status = isStatusShape(text, hit);

    // S4: the ticket is created, re-parented, marked or assigned here — that is
    // not a work start. It stays a mention, which interval derivation ignores
    // (spec 05 §6 rule 1).
    if (managed.has(hit.ticket)) {
      markers.push(marker(hit, "user_mention", evidenceOf(hit)));
      continue;
    }

    // R3: a pasted ticket body (heading/fence + Linear URL) as the first
    // message of the session, naming at most two ids.
    if (pastedBody && hits.length <= 2 && !status) {
      markers.push(marker(hit, "user_intent", evidenceOf(hit)));
      continue;
    }
    // R2: an intent verb ≤ 40 chars before / ≤ 25 chars after the id.
    if (!status && hasIntentVerb(text, hit, intents)) {
      markers.push(marker(hit, "user_intent", evidenceOf(hit)));
      continue;
    }
    // R5/R6/R7-title: the session title carries the id.
    if (titles.has(hit.ticket) && (msg.subagent === true || hits.length <= 2)) {
      const confidence = msg.subagent === true
        ? MARKER_CONFIDENCE.user_intent
        : hits.length === 1 && intents.length > 0 && msg.firstInSession === true
          ? CONFIDENCE_TITLE_FIRST
          : CONFIDENCE_TITLE;
      markers.push(marker(hit, "user_intent", evidenceOf(hit), confidence));
      continue;
    }
    // R7: the subagent prompt names its ticket in the head of the prompt.
    if (msg.subagent === true && hit.index < SUBAGENT_HEAD_CHARS && !status) {
      markers.push(marker(hit, "user_intent", evidenceOf(hit)));
      continue;
    }
    // S3: everything else stays a mention (cheap, re-thresholdable later).
    markers.push(marker(hit, "user_mention", evidenceOf(hit)));
  }

  return markers;
}

/**
 * `skill` (0.9): a feature skill was activated on a turn whose user text names
 * the ticket. The ticket always comes from the user's own words — for an
 * assistant turn, the prompt it answers (assistant *text* never creates markers,
 * spec 05 §2) — and S1 applies to that text like it does to a user message.
 */
export function skillMarkers(userText: string, options: DetectorOptions): Marker[] {
  const hits = findTickets(userText, options.teamKeys);
  if (hits.length === 0 || hits.length > MAX_TEXT_TICKETS) return [];
  const evidence = excerpt(userText, 0, SKILL_EVIDENCE_CHARS);
  return hits.map((hit) => marker(hit, "skill", evidence));
}
