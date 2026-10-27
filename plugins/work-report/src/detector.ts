/**
 * Marker detection (spec 05 §2).
 *
 * Pure module shared by the live OpenCode plugin and the history backfill: it
 * turns a single message (text + tool calls + activated skills) into the list of
 * Linear tickets that message is evidence for.
 *
 * Rules implemented (spec table):
 *   linear_tool 0.9  tool name mentions linear+issue, ticket in its input
 *   skill       0.9  a feature skill was activated and the user text has a ticket
 *   git_branch  0.85 shell command creates/switches to a branch with a ticket
 *   linear_url  0.8  user text contains linear.app/<ws>/issue/<KEY-N>
 *   user_intent 0.8  ticket within 40 chars of an intent word, or ≤ 80 chars with exactly one ticket
 *   commit      0.7  shell `git commit` whose message contains a ticket
 *   user_mention 0.4 any other ticket in user text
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

/** Default deny list: version-ish and standards-ish words that look like tickets. */
export const DEFAULT_DENY_LIST: readonly string[] = [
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

export const DEFAULT_FEATURE_SKILLS: readonly string[] = ["model-w-feature"];

export const DEFAULT_SHELL_TOOLS: readonly string[] = [
  "bash",
  "shell",
  "sh",
  "zsh",
  "terminal",
  "cmd",
  "powershell",
  "pwsh",
];

/** Confidence per signal source (spec 05 §2 table). */
export const CONFIDENCE: Readonly<Record<MarkerSource, number>> = {
  linear_tool: 0.9,
  skill: 0.9,
  git_branch: 0.85,
  linear_url: 0.8,
  user_intent: 0.8,
  commit: 0.7,
  user_mention: 0.4,
};

/** Intent words that turn a bare ticket mention into a statement of intent. */
export const INTENT_WORDS: readonly string[] = [
  "implement",
  "work on",
  "working on",
  "fix",
  "start",
  "started",
  "continue",
  "let's do",
  "lets do",
  "tackle",
  "linear id",
  "ticket",
  "issue",
  // French / Spanish
  "travailler sur",
  "implémente",
  "implemente",
  "trabajar en",
  "implementa",
];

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

function compileDenyList(list: readonly string[]): DenyRule[] {
  return list.map((raw) => {
    const entry = raw.trim().toUpperCase();
    if (entry.endsWith("-*")) return { key: entry.slice(0, -2), prefix: true };
    return { key: entry, prefix: false };
  });
}

function isDenied(ticket: string, rules: readonly DenyRule[]): boolean {
  const key = ticket.toUpperCase();
  for (const rule of rules) {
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

/** All tickets in `text`, after deny-list filtering. */
export function findTickets(
  text: string,
  options: { denyList?: readonly string[]; teamKeys?: readonly string[] } = {},
): TicketHit[] {
  if (!text) return [];
  const denyRules = compileDenyList(options.denyList ?? DEFAULT_DENY_LIST);
  const teamKeys = (options.teamKeys ?? []).map((k) => k.trim().toUpperCase()).filter(Boolean);
  const allowed = new Set(teamKeys);
  const hits: TicketHit[] = [];
  const seen = new Set<string>();
  TICKET_RE.lastIndex = 0;
  for (const match of text.matchAll(TICKET_RE)) {
    const prefix = match[1] ?? "";
    const digits = match[2] ?? "";
    const ticket = normaliseKey(prefix, digits);
    const index = match.index ?? 0;
    if (isDenied(ticket, denyRules)) continue;
    if (allowed.size > 0 && !allowed.has(ticket.split("-")[0] ?? "")) continue;
    // Keep the first occurrence of each ticket; later ones add no information.
    if (seen.has(ticket)) continue;
    seen.add(ticket);
    hits.push({ ticket, index, length: match[0].length });
  }
  return hits;
}

/** Collapse whitespace and cut a ≤ `max` char window around `[start, end)`. */
export function excerpt(text: string, start: number, end: number, max = 200): string {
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
  try {
    return JSON.stringify(value) ?? "";
  } catch {
    return String(value);
  }
}

/** Shell command carried by a tool input (`command`, `cmd`, `script`, …). */
export function extractCommand(input: unknown): string {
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

/** Distinct tickets one tool call may name before it counts as a batch read. */
export const MAX_TICKETS_PER_TOOL_CALL = 2;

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
export function gitBranchRegions(command: string): string[] {
  const regions: string[] = [];
  GIT_BRANCH_INVOCATION_RE.lastIndex = 0;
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
export function commitMessageRegions(command: string): string[] {
  if (!/\bgit[ \t]+commit\b/.test(command)) return [];
  const regions: string[] = [];
  COMMIT_MESSAGE_FLAG_RE.lastIndex = 0;
  for (const match of command.matchAll(COMMIT_MESSAGE_FLAG_RE)) {
    const value = unquote(match[1] ?? "");
    if (value.length > 0) regions.push(value);
  }
  if (COMMIT_FILE_FLAG_RE.test(command)) {
    HEREDOC_RE.lastIndex = 0;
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

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

const INTENT_RE = new RegExp(`\\b(?:${INTENT_WORDS.map(escapeRegExp).join("|")})\\b`, "gi");

interface WordHit {
  index: number;
  length: number;
}

function intentHits(text: string): WordHit[] {
  const hits: WordHit[] = [];
  INTENT_RE.lastIndex = 0;
  for (const match of text.matchAll(INTENT_RE)) {
    hits.push({ index: match.index ?? 0, length: match[0].length });
  }
  return hits;
}

function gap(aStart: number, aEnd: number, bStart: number, bEnd: number): number {
  if (aEnd <= bStart) return bStart - aEnd;
  if (bEnd <= aStart) return aStart - bEnd;
  return 0;
}

/** User text of the turn a message belongs to (spec: the ticket must be in the user text). */
function ticketTextOf(msg: MessageInput): string {
  if (msg.role === "user") return msg.text ?? "";
  return msg.userText ?? "";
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
  const maxEvidence = options.maxEvidence ?? 200;
  const shellTools = options.shellTools ?? DEFAULT_SHELL_TOOLS;
  const featureSkills = new Set(
    (options.featureSkills ?? DEFAULT_FEATURE_SKILLS).map((s) => s.trim().toLowerCase()).filter(Boolean),
  );
  const filter = { denyList: options.denyList, teamKeys: options.teamKeys };

  const candidates: Candidate[] = [];
  const push = (hit: TicketHit, source: MarkerSource, evidence: string) => {
    candidates.push({
      ticket: hit.ticket,
      source,
      confidence: CONFIDENCE[source],
      evidence: evidence.slice(0, maxEvidence),
    });
  };

  for (const tool of msg.tools ?? []) {
    const name = tool.name ?? "";
    if (!name) continue;
    const inputText = toText(tool.input);

    if (isLinearIssueTool(name, tool.input)) {
      const hits = findTickets(inputText, filter);
      // A single call naming more than MAX_TICKETS_PER_TOOL_CALL tickets (a
      // code-mode `execute` batch-reading issues) is a read, not the start of
      // work, and must not attribute the session to dozens of tickets.
      if (hits.length <= MAX_TICKETS_PER_TOOL_CALL) {
        for (const hit of hits) {
          push(hit, "linear_tool", excerpt(inputText, hit.index, hit.index + hit.length, maxEvidence));
        }
      }
    }

    if (isShellTool(name, shellTools)) {
      const command = extractCommand(tool.input);
      for (const region of gitBranchRegions(command)) {
        for (const hit of findTickets(region, filter)) {
          push(hit, "git_branch", excerpt(region, hit.index, hit.index + hit.length, maxEvidence));
        }
      }
      for (const region of commitMessageRegions(command)) {
        for (const hit of findTickets(region, filter)) {
          push(hit, "commit", excerpt(region, hit.index, hit.index + hit.length, maxEvidence));
        }
      }
    }
  }

  // Skills: a feature skill activated while the user asked for a specific ticket.
  const activated = (msg.skills ?? []).map((s) => s.trim().toLowerCase());
  if (activated.some((skill) => featureSkills.has(skill))) {
    const userText = ticketTextOf(msg);
    const userHits = findTickets(userText, filter);
    if (userHits.length > 0) {
      const evidence = excerpt(userText, 0, Math.min(userText.length, 120), maxEvidence);
      for (const hit of userHits) push(hit, "skill", evidence);
    }
  }

  if (msg.role === "user") {
    const text = msg.text ?? "";
    for (const match of text.matchAll(LINEAR_URL_RE)) {
      // Re-scan the URL with the shared ticket finder so the deny list and
      // teamKeys filter apply to URL markers too.
      const hit = findTickets(match[0] ?? "", filter)[0];
      if (!hit) continue;
      const index = match.index ?? 0;
      push(
        { ticket: hit.ticket, index, length: (match[0] ?? "").length },
        "linear_url",
        excerpt(text, index, index + (match[0] ?? "").length, maxEvidence),
      );
    }

    const userHits = findTickets(text, filter);
    if (userHits.length > 0) {
      const intents = intentHits(text);
      const trimmedLength = text.trim().length;
      for (const hit of userHits) {
        const near = intents.some(
          (at) => gap(at.index, at.index + at.length, hit.index, hit.index + hit.length) <= 40,
        );
        if (near || (trimmedLength <= 80 && userHits.length === 1)) {
          push(hit, "user_intent", excerpt(text, hit.index, hit.index + hit.length, maxEvidence));
        } else {
          push(hit, "user_mention", excerpt(text, hit.index, hit.index + hit.length, maxEvidence));
        }
      }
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
  const ai = SOURCE_PRIORITY.indexOf(a.source);
  const bi = SOURCE_PRIORITY.indexOf(b.source);
  return ai >= 0 && (bi < 0 || ai < bi);
}
