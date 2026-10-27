/**
 * Marker detection (spec 05 §2).
 *
 * Pure module shared by the live OpenCode plugin and the history backfill: it
 * turns a single message (text + tool calls + activated skills + the session
 * context) into the list of Linear tickets that message is evidence for.
 *
 * The user-text rules are **data-driven**: they are the rule set R1–R7 of
 * `docs/research/work-start-patterns.md` §7, derived from the user's real
 * OpenCode history. `docs/research/work-start-cases.jsonl` (147 labelled cases)
 * is the acceptance test (`test/detector-cases.test.ts`).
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
 *
 * Assistant-side signals (unchanged): `linear_tool` 0.9, `git_branch` 0.85,
 * `commit` 0.7, `skill` 0.9.
 */

import type { DetectorOptions, Marker, MarkerSource, MessageInput } from "./types.ts";
import { SOURCE_PRIORITY } from "./types.ts";

/**
 * Ticket pattern from spec 05 §2. Applied case-insensitively so branch names
 * (`feature/kff-129-seminal`) are recognised; the key is canonicalised to upper
 * case and the number has leading zeros stripped.
 */
const TICKET_RE = /\b([A-Za-z][A-Za-z0-9]{1,9})-(\d{1,6})\b/g;

/**
 * `linear.app/<workspace>/issue/<KEY-N>` — the issue URL form. The leading
 * boundary keeps look-alike hosts (`evil-linear.app`) from matching.
 */
const LINEAR_URL_RE =
  /(?:^|[^A-Za-z0-9.-])linear\.app\/[^\s/]+\/issue\/([A-Za-z][A-Za-z0-9]{1,9})-(\d{1,6})/gi;

/** Same URL shape without the `g` flag, for `test()` (a `g` regex is stateful). */
const LINEAR_URL_TEST_RE = /(?:^|[^A-Za-z0-9.-])linear\.app\/[^\s/]+\/issue\/[A-Za-z][A-Za-z0-9]{1,9}-\d{1,6}/i;

/** Evidence excerpt length cap (spec 05 §1: ≤ 200 chars). */
const MAX_EVIDENCE = 200;

/** Default deny list: version-ish and standards-ish words that look like tickets. */
const DENY_LIST: readonly string[] = [
  "UTF-8",
  "UTF-16",
  "UTF-32",
  "SHA-1",
  "SHA-256",
  "SHA-384",
  "SHA-512",
  "MD-5",
  "ISO-8601",
  "ISO-27001",
  "RFC-*",
  "CVE-*",
  "HTTP-1",
  "HTTP-2",
  "HTTP-3",
  "HTTP-4",
  "TLS-1",
  "TLS-2",
  "SSL-3",
  "AES-128",
  "AES-256",
  "BASE-64",
  "BASE-32",
  "IP-4",
  "IP-6",
  "X-10",
  "X-11",
  "X-509",
  "UTF-*",
  "SHA-*",
];

const FEATURE_SKILLS: readonly string[] = ["model-w-feature"];

/** Shell tool names (`bash`, `tools.bash`, `terminal_shell`, …). */
const SHELL_TOOLS: readonly string[] = [
  "bash",
  "shell",
  "sh",
  "zsh",
  "terminal",
  "cmd",
  "powershell",
  "pwsh",
];

/** Confidence per signal source (spec 05 §2 table), when the rule has no own value. */
const CONFIDENCE: Readonly<Record<MarkerSource, number>> = {
  linear_tool: 0.9,
  skill: 0.9,
  git_branch: 0.85,
  linear_url: 0.85,
  user_intent: 0.85,
  commit: 0.7,
  user_mention: 0.4,
};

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
  /\bas blocker\b/i,
  /\bblocker of\b/i,
  /\bchild (?:of|ticket)\b/i,
];

/**
 * R2: the intent verb of the 25-char window *after* the id must take the ticket
 * as its object. `I had to work on that` (an anaphora) does not start the ticket
 * named before it, while `FAH-31 -> drop the flag` does.
 */
const ANAPHORIC_OBJECT_RE = /^\s+(?:that|this|it|them|those)\b/i;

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
  /\bcancel(?:led|le|led|ed)?\b/i,
  /\bdepends on\b/i,
];

/**
 * S2: a question about a ticket. The user asks *about* REMY-417; he does not
 * start it (research §4: status questions are 0 % precise).
 */
const QUESTION_LEAD_RE = /^\s*(?:why|what|what'?s|how|when|where|which|who)\b/i;

/**
 * R2 intent verbs: the imperative families the research measured at ~100 %
 * precision (§4) plus the EN/FR/ES words of spec 05 §2. `linear id` covers the
 * canned "commit this (with the linear ID GAZ-276)" prompt.
 */
const INTENT_RE = new RegExp(
  `\\b(?:${[
    "implement",
    "implements",
    "implementing",
    "implémente",
    "implémentez",
    "implemente",
    "implementa",
    "implemento",
    "fix",
    "fixes",
    "fixing",
    "fixed",
    "investigate",
    "investigates",
    "investigating",
    "study",
    "studying",
    "reproduce",
    "diagnose",
    "check",
    "checks",
    "checking",
    "check out",
    "checkout",
    "work on",
    "working on",
    "get going",
    "attack",
    "tackle",
    "get started",
    "start",
    "starts",
    "started",
    "starting",
    "continue",
    "continues",
    "continuing",
    "resume",
    "resumes",
    "resuming",
    "finish",
    "finishes",
    "finishing",
    "do",
    "make",
    "write",
    "write up",
    "commit",
    "commits",
    "committed",
    "linear id",
    "travailler sur",
    "trabajar en",
  ].join("|")})\\b`,
  "gi",
);

/**
 * R2, first person: "I've updated KFF-168" reports work the user did on that
 * ticket in this session (research §4 `jfyi|fyi|btw I updated <ID>`; the `jfyi`
 * form is suppressed by S2). The bare past participle is deliberately not a verb:
 * report headers (`Tickets created/updated — …`) are not work starts.
 */
const REPORTED_VERB_RE =
  /\bi(?:'ve|'d| have| had)?\s+(?:just\s+)?(?:updated|started|finished|implemented|fixed|checked)\b/gi;

interface TicketHit {
  ticket: string;
  /** Start index of the match in the scanned string. */
  index: number;
  length: number;
}

interface DenyRule {
  key: string;
  prefix: boolean;
}

/** `RFC-*` becomes a prefix rule; everything else matches the whole key. */
const DENY_RULES: readonly DenyRule[] = DENY_LIST.map((raw) => {
  const entry = raw.trim().toUpperCase();
  if (entry.endsWith("-*")) return { key: entry.slice(0, -2), prefix: true };
  return { key: entry, prefix: false };
});

function isDenied(ticket: string): boolean {
  const key = ticket.toUpperCase();
  for (const rule of DENY_RULES) {
    if (rule.prefix) {
      if (key === rule.key || key.startsWith(`${rule.key}-`)) return true;
    } else if (key === rule.key) {
      return true;
    }
  }
  return false;
}

function normaliseKey(prefix: string, digits: string): string {
  // `kff-0129` and `KFF-129` are the same Linear ticket.
  return `${prefix.toUpperCase()}-${String(Number(digits))}`;
}

/** All tickets in `text`, after deny-list and team-key filtering. */
export function findTickets(text: string, teamKeys?: readonly string[]): TicketHit[] {
  const allowed = new Set((teamKeys ?? []).map((key) => key.trim().toUpperCase()).filter(Boolean));
  const hits: TicketHit[] = [];
  const seen = new Set<string>();
  for (const match of text.matchAll(TICKET_RE)) {
    const prefix = match[1] ?? "";
    const digits = match[2] ?? "";
    const ticket = normaliseKey(prefix, digits);
    const index = match.index ?? 0;
    if (isDenied(ticket)) continue;
    if (allowed.size > 0 && !allowed.has(ticket.split("-")[0] ?? "")) continue;
    // Keep the first occurrence of each ticket; later ones add no information.
    if (seen.has(ticket)) continue;
    seen.add(ticket);
    hits.push({ ticket, index, length: match[0].length });
  }
  return hits;
}

/** Collapse whitespace and cut a ≤ `max` char window around `[start, end)`. */
function excerpt(text: string, start: number, end: number, max = MAX_EVIDENCE): string {
  const flat = text.replace(/\s+/g, " ").trim();
  // Recompute positions on the flattened string so the window is meaningful.
  const needle = text.slice(start, end).replace(/\s+/g, " ").trim();
  const at = needle ? flat.indexOf(needle) : -1;
  if (at < 0) return flat.slice(0, max);
  const from = Math.max(0, at - 60);
  const to = Math.min(flat.length, at + needle.length + 60);
  let out = flat.slice(from, to).trim();
  if (from > 0) out = `…${out}`;
  if (to < flat.length) out = `${out}…`;
  return out.slice(0, max);
}

function toText(value: unknown): string {
  if (value === undefined || value === null) return "";
  if (typeof value === "string") return value;
  return JSON.stringify(value) ?? "";
}

/** Shell command carried by a tool input (`command`, `cmd`, `script`, …). */
function extractCommand(input: unknown): string {
  if (input && typeof input === "object") {
    const record = input as Record<string, unknown>;
    for (const key of ["command", "cmd", "script", "shell", "terminal_command"]) {
      const value = record[key];
      if (typeof value === "string" && value.length > 0) return value;
    }
  }
  if (typeof input === "string") return input;
  // Shell tools with an exotic input shape: fall back to the JSON text so a
  // `git switch -c feature/kff-129` handed over as a structured argv is seen.
  return toText(input);
}

function isShellTool(name: string, shellTools: readonly string[]): boolean {
  const lower = name.toLowerCase();
  return shellTools.some((tool) => lower === tool || lower.endsWith(`.${tool}`) || lower.endsWith(`_${tool}`));
}

/**
 * True when a tool call is a Linear issue call. Two shapes count (spec 05 §2):
 * a dedicated tool (`linear_get_issue`, `tools.linear.get_issue`) or a code-mode
 * executor whose code text calls into the linear MCP tools.
 */
export function isLinearIssueTool(name: string, input: unknown): boolean {
  const lower = name.toLowerCase();
  if (lower.includes("linear") && lower.includes("issue")) return true;
  const isCodeTool = /(execute|code|eval|tools?)/.test(lower);
  if (!isCodeTool) return false;
  const text = toText(input).toLowerCase();
  return text.includes("linear") && /issue/.test(text);
}

/**
 * Branch argument of `git checkout|switch` or `git worktree add`, up to the
 * next shell separator — the ticket must be *in the branch argument*
 * (spec 05 §2), not merely somewhere in the same shell command.
 */
const GIT_BRANCH_INVOCATION_RE =
  /\bgit[ \t]+(?:(?:checkout|switch)[ \t]+([^;&|\n]*)|worktree[ \t]+add[ \t]+([^;&|\n]*))/g;

/** `-m`/`--message` (also combined short flags like `-am`) and `-F`/`--file`. */
const COMMIT_MESSAGE_FLAG_RE = /(?:^|[ \t])(?:-[A-Za-z]*m|--message)(?:=|[ \t]+)("(?:[^"\\]|\\.)*"|'[^']*'|[^ \t;&|\n]+)/g;
const COMMIT_FILE_FLAG_RE = /(?:^|[ \t])(?:-F|--file)(?:=|[ \t]+|$)/;
const HEREDOC_RE = /<<-?[ \t]*(["']?)([A-Za-z_][A-Za-z0-9_]*)\1[ \t]*\r?\n([\s\S]*?)(?:^|\n)[ \t]*\2[ \t]*(?:\r?\n|$)/g;

/** Distinct tickets one tool call may name before it counts as a batch read (R4). */
const MAX_TICKETS_PER_TOOL_CALL = 2;

function unquote(value: string): string {
  const trimmed = value.trim();
  if (trimmed.length >= 2 && (trimmed.startsWith('"') || trimmed.startsWith("'"))) {
    const quote = trimmed.slice(0, 1);
    if (trimmed.endsWith(quote)) return trimmed.slice(1, -1);
  }
  return trimmed;
}

/**
 * Branch arguments of every `git checkout|switch` / `git worktree add` in a
 * shell command. Only these regions are scanned for tickets: `git checkout main
 * && grep -rn FAH-84 src/` is a read of FAH-84, not work on it.
 */
function gitBranchRegions(command: string): string[] {
  const regions: string[] = [];
  for (const match of command.matchAll(GIT_BRANCH_INVOCATION_RE)) {
    const args = (match[1] ?? match[2] ?? "").trim();
    if (args.length > 0) regions.push(args);
  }
  return regions;
}

/**
 * Commit-message text of a `git commit`: the `-m`/`--message` values plus a
 * `-F -` heredoc. `git commit -F <file>` reads a file we do not open, so it
 * contributes nothing — a trailing `&& echo FAH-84 >> CHANGELOG` must not turn
 * into a commit marker.
 */
function commitMessageRegions(command: string): string[] {
  if (!/\bgit[ \t]+commit\b/.test(command)) return [];
  const regions: string[] = [];
  for (const match of command.matchAll(COMMIT_MESSAGE_FLAG_RE)) {
    const value = unquote(match[1] ?? "");
    if (value.length > 0) regions.push(value);
  }
  if (COMMIT_FILE_FLAG_RE.test(command)) {
    for (const match of command.matchAll(HEREDOC_RE)) {
      const body = (match[3] ?? "").trim();
      if (body.length > 0) regions.push(body);
    }
  }
  return regions;
}

interface Candidate {
  ticket: string;
  source: MarkerSource;
  confidence: number;
  evidence: string;
}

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

/**
 * Sentence-like segment containing `[start, end)`. Boundaries are a sentence
 * terminator followed by whitespace, or a newline — a `.` inside a URL
 * (`linear.app`) or a slug is not a boundary.
 */
function segmentAround(text: string, start: number, end: number): string {
  const boundary = /[.!?]\s|\n/g;
  let from = 0;
  let to = text.length;
  for (const match of text.matchAll(boundary)) {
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

/** R4: is the id part of a branch name in this text? */
function inBranchName(text: string, hit: TicketHit): boolean {
  const before = text.slice(Math.max(0, hit.index - BRANCH_BEFORE_CHARS), hit.index);
  return BRANCH_SLUG_BEFORE_RE.test(before) || BRANCH_WORD_BEFORE_RE.test(before);
}

/** R2: is an intent verb close enough to the id (≤ 40 chars before / ≤ 25 after)? */
function hasIntentVerb(text: string, hit: TicketHit, verbs: WordHit[]): boolean {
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
  if (!PASTED_BODY_RE.test(text)) return false;
  return LINEAR_URL_TEST_RE.test(text);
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
 * Detect the tickets a message is evidence for.
 *
 * At most one marker per ticket is returned: when several rules match the same
 * ticket the highest-confidence one wins (ties resolved by `SOURCE_PRIORITY`),
 * because the on-disk id does not include the source and one message must not
 * produce two events with the same id.
 */
export function detect(msg: MessageInput, options: DetectorOptions = {}): Marker[] {
  const threshold = options.threshold ?? 0.6;
  const featureSkills = new Set(
    (options.featureSkills ?? FEATURE_SKILLS).map((skill) => skill.trim().toLowerCase()).filter(Boolean),
  );

  const candidates: Candidate[] = [];
  const push = (hit: TicketHit, source: MarkerSource, evidence: string, confidence = CONFIDENCE[source]) => {
    candidates.push({
      ticket: hit.ticket,
      source,
      confidence,
      evidence: evidence.slice(0, MAX_EVIDENCE),
    });
  };

  for (const tool of msg.tools) {
    const name = tool.name;
    if (!name) continue;
    const inputText = toText(tool.input);

    if (isLinearIssueTool(name, tool.input)) {
      const hits = findTickets(inputText, options.teamKeys);
      // A single call naming more than MAX_TICKETS_PER_TOOL_CALL tickets (a
      // code-mode `execute` batch-reading issues) is a read, not the start of
      // work, and must not attribute the session to dozens of tickets.
      if (hits.length <= MAX_TICKETS_PER_TOOL_CALL) {
        for (const hit of hits) {
          push(hit, "linear_tool", excerpt(inputText, hit.index, hit.index + hit.length));
        }
      }
    }

    if (isShellTool(name, SHELL_TOOLS)) {
      const command = extractCommand(tool.input);
      for (const region of gitBranchRegions(command)) {
        for (const hit of findTickets(region, options.teamKeys)) {
          push(hit, "git_branch", excerpt(region, hit.index, hit.index + hit.length));
        }
      }
      for (const region of commitMessageRegions(command)) {
        for (const hit of findTickets(region, options.teamKeys)) {
          push(hit, "commit", excerpt(region, hit.index, hit.index + hit.length));
        }
      }
    }
  }

  // Skills: a feature skill activated while the user asked for a specific ticket.
  const activated = msg.skills.map((skill) => skill.trim().toLowerCase());
  const isFeatureTurn = activated.some((skill) => featureSkills.has(skill));

  if (msg.role === "user") {
    const text = msg.text;
    const hits = findTickets(text, options.teamKeys);
    // S1: a message naming more than MAX_TEXT_TICKETS distinct ids is a report
    // or a plan — it lists tickets, it does not start work on them.
    if (hits.length <= MAX_TEXT_TICKETS) {
      const intents = [...matches(text, INTENT_RE), ...matches(text, REPORTED_VERB_RE)];
      const titles = titleHits(msg.sessionTitle, options.teamKeys);
      const fields = msg.subagent ? fieldTickets(text, options.teamKeys) : [];
      const pastedBody = Boolean(msg.firstInSession) && isPastedTicketBody(text);
      const hasUrl = LINEAR_URL_TEST_RE.test(text);

      // R1 (linear_url): the ticket is carried by a Linear issue URL and the
      // message is short enough for the URL to be its subject.
      if (hasUrl && text.trim().length <= LINEAR_URL_MAX_CHARS) {
        for (const match of text.matchAll(LINEAR_URL_RE)) {
          const url = match[0] ?? "";
          const hit = findTickets(url, options.teamKeys)[0];
          if (!hit) continue;
          const index = match.index ?? 0;
          const region: TicketHit = { ticket: hit.ticket, index, length: url.length };
          if (isStatusShape(text, region)) continue;
          push(region, "linear_url", excerpt(text, index, index + url.length));
        }
      }

      // R4 (git_branch): a branch name whose slug carries the id.
      for (const hit of hits) {
        if (inBranchName(text, hit)) push(hit, "git_branch", excerpt(text, hit.index, hit.index + hit.length));
      }

      // R7 (subagent): the canned `Linear ID:` / `Ticket identifier:` field.
      for (const hit of fields) {
        push(hit, "skill", excerpt(text, hit.index, hit.index + hit.length), CONFIDENCE_SUBAGENT_FIELD);
      }

      for (const hit of hits) {
        const status = isStatusShape(text, hit);
        const evidence = () => excerpt(text, hit.index, hit.index + hit.length);

        // R3: a pasted ticket body (heading/fence + Linear URL) as the first
        // message of the session, naming at most two ids.
        if (pastedBody && hits.length <= 2 && !status) {
          push(hit, "user_intent", evidence());
          continue;
        }
        // R2: an intent verb ≤ 40 chars before / ≤ 25 chars after the id.
        if (!status && hasIntentVerb(text, hit, intents)) {
          push(hit, "user_intent", evidence());
          continue;
        }
        // R5/R6/R7-title: the session title carries the id.
        if (titles.has(hit.ticket) && (msg.subagent || hits.length <= 2)) {
          const confidence = msg.subagent
            ? CONFIDENCE.user_intent
            : hits.length === 1 && intents.length > 0 && msg.firstInSession === true
              ? CONFIDENCE_TITLE_FIRST
              : CONFIDENCE_TITLE;
          push(hit, "user_intent", evidence(), confidence);
          continue;
        }
        // R7: the subagent prompt names its ticket in the head of the prompt.
        if (msg.subagent && hit.index < SUBAGENT_HEAD_CHARS && !status) {
          push(hit, "user_intent", evidence());
          continue;
        }
        // S3: everything else stays a mention (cheap, re-thresholdable later).
        const claimed = candidates.some(
          (candidate) => candidate.ticket === hit.ticket && candidate.source !== "user_mention",
        );
        if (!claimed) push(hit, "user_mention", evidence());
      }

      if (isFeatureTurn) {
        for (const hit of hits) push(hit, "skill", excerpt(text, 0, Math.min(text.length, 120)));
      }
    }
  } else if (isFeatureTurn) {
    const userText = msg.userText ?? "";
    const userHits = findTickets(userText, options.teamKeys);
    if (userHits.length > 0) {
      const evidence = excerpt(userText, 0, Math.min(userText.length, 120));
      for (const hit of userHits) push(hit, "skill", evidence);
    }
  }

  // One marker per ticket: best confidence, then source priority.
  const best = new Map<string, Candidate>();
  for (const candidate of candidates) {
    const current = best.get(candidate.ticket);
    if (!current || better(candidate, current)) best.set(candidate.ticket, candidate);
  }

  const markers: Marker[] = [];
  for (const candidate of best.values()) {
    const isMention = candidate.source === "user_mention";
    // Mentions are always emitted (cheap, allow re-thresholding later); every
    // other marker honours the threshold.
    if (!isMention && candidate.confidence < threshold) continue;
    markers.push({
      ticket: candidate.ticket,
      source: candidate.source,
      confidence: candidate.confidence,
      evidence: candidate.evidence,
    });
  }
  markers.sort((a, b) => a.ticket.localeCompare(b.ticket));
  return markers;
}

function better(a: Candidate, b: Candidate): boolean {
  if (a.confidence !== b.confidence) return a.confidence > b.confidence;
  return SOURCE_PRIORITY.indexOf(a.source) < SOURCE_PRIORITY.indexOf(b.source);
}
