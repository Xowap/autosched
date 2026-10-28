/**
 * Linear ticket identity in text (spec 05 §2).
 *
 * The lowest layer shared by every marker rule: the ticket pattern, the deny
 * list (look-alike words and UUID fragments), the team-key filter, the
 * `linear.app/<ws>/issue/<KEY-N>` URL form, the evidence excerpt and the
 * `Marker` factory. Pure and IO-free.
 */

import type { Marker, MarkerSource } from "./types.ts";
import { MARKER_CONFIDENCE } from "./types.ts";

/**
 * Ticket pattern from spec 05 §2. Applied case-insensitively so branch names
 * (`feature/kff-129-seminal`) are recognised; the key is canonicalised to upper
 * case and the number has leading zeros stripped. Global: always iterated with
 * `matchAll`, which clones the regex, so `lastIndex` never leaks between calls.
 */
const TICKET_RE = /\b([A-Za-z][A-Za-z0-9]{1,9})-(\d{1,6})\b/g;

/** `linear.app/<workspace>/issue/<KEY-N>`, shared by the two URL regexes below. */
const LINEAR_URL_SOURCE =
  "(?:^|[^A-Za-z0-9.-])linear\\.app/[^\\s/]+/issue/([A-Za-z][A-Za-z0-9]{1,9})-(\\d{1,6})";

/** Iteration form. The leading boundary keeps look-alike hosts (`evil-linear.app`) out. */
const LINEAR_URL_RE = new RegExp(LINEAR_URL_SOURCE, "gi");

/** `test()` form: a global regex is stateful (`lastIndex`), so `test()` uses its own. */
const LINEAR_URL_TEST_RE = new RegExp(LINEAR_URL_SOURCE, "i");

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

export interface TicketHit {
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

/**
 * A hex run of ≥ 4 characters with a ≥ 4 digit number — the shape of a piece of
 * a Linear user id or UUID: `F5F6-4252`, `C00C3222-1775`, `FBEFA8D6-6591`
 * (owner, project, milestone and attachment ids, pagination cursors). They
 * arrive with the tool inputs and download names pasted into a conversation, and
 * 52 of them were work markers on the real history (research §13). No team key
 * is written that way; the deny list wins over `opts.teamKeys`, like every other
 * entry of it.
 */
const HEX_FRAGMENT_KEY_RE = /^[0-9a-f]{4,}$/i;

function isHexFragment(key: string, digits: string): boolean {
  return digits.length >= 4 && HEX_FRAGMENT_KEY_RE.test(key);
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
    if (isDenied(ticket) || isHexFragment(prefix, digits)) continue;
    if (allowed.size > 0 && !allowed.has(ticket.split("-")[0] ?? "")) continue;
    // Keep the first occurrence of each ticket; later ones add no information.
    if (seen.has(ticket)) continue;
    seen.add(ticket);
    hits.push({ ticket, index, length: match[0].length });
  }
  return hits;
}

/**
 * Every occurrence of `ticket` in `text`, case-insensitive and tolerant of
 * leading zeros (`fah-0193` is `FAH-193`).
 *
 * [`findTickets`] keeps only the first occurrence of each ticket; the rule that
 * decides whether the ticket is *managed* needs them all, because the verb may
 * sit next to a later mention (`Reassign FAH-193 to me. FAH-193 is in progress`).
 */
export function findTicketMentions(text: string, ticket: string): TicketHit[] {
  const [key, digits] = ticket.split("-");
  if (!key || !digits) return [];
  const re = new RegExp(`\\b${key}-0*${Number(digits)}\\b`, "gi");
  const hits: TicketHit[] = [];
  for (const match of text.matchAll(re)) {
    hits.push({
      ticket,
      index: match.index ?? 0,
      length: match[0].length,
    });
  }
  return hits;
}

/**
 * Tickets carried by a Linear issue URL, the match spanning the whole URL (R1).
 * The URL is re-scanned with `findTickets` so the deny list and the team-key
 * filter apply to it like everywhere else.
 */
export function findLinearUrls(text: string, teamKeys?: readonly string[]): TicketHit[] {
  const hits: TicketHit[] = [];
  for (const match of text.matchAll(LINEAR_URL_RE)) {
    const url = match[0] ?? "";
    const ticket = findTickets(url, teamKeys)[0];
    if (!ticket) continue;
    hits.push({ ticket: ticket.ticket, index: match.index ?? 0, length: url.length });
  }
  return hits;
}

/** True when the text contains the Linear issue URL *shape*, team key aside (R3). */
export function containsLinearUrl(text: string): boolean {
  return LINEAR_URL_TEST_RE.test(text);
}

/** Collapse whitespace and cut a ≤ `max` char window around `[start, end)`. */
export function excerpt(text: string, start: number, end: number, max = MAX_EVIDENCE): string {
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

/** A `Marker` for a hit; `confidence` defaults to the spec 05 §2 table. */
export function marker(
  hit: TicketHit,
  source: MarkerSource,
  evidence: string,
  confidence: number = MARKER_CONFIDENCE[source],
): Marker {
  return {
    ticket: hit.ticket,
    source,
    confidence,
    evidence: evidence.slice(0, MAX_EVIDENCE),
  };
}
