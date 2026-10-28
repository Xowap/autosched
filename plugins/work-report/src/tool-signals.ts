/**
 * Assistant-side signals (spec 05 §2): what the agent *does* about a ticket.
 *
 * `linear_tool` (0.9), `git_branch` (0.85) and `commit` (0.7) are read from the
 * assistant tool calls of one message — the only way 54 % of the real work
 * sessions are detectable at all, since the user never types the id there
 * (`docs/research/work-start-patterns.md` §1). Pure: it never runs a command.
 *
 * **Reading a ticket is work evidence, writing to it is not** (S4 of spec 05
 * §2, research §12): `linear_get_issue` / `linear_list_issues` mean the agent
 * is working on the ticket, while `linear_save_issue` (create, description,
 * `stateId`, `parentId`), `linear_save_comment` or any other mutation mean it
 * is *managing* it — the user's own words: "you're making no difference between
 * when I just create an issue and when I work on it". On the real history 584
 * assistant messages carry a Linear write and 311 of them were claimed as work
 * before this rule existed.
 */

import { excerpt, findTickets, marker, type TicketHit } from "./tickets.ts";
import type { Marker, ToolCall } from "./types.ts";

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

/** Distinct tickets one tool call may name before it counts as a batch read. */
const MAX_TICKETS_PER_TOOL_CALL = 2;

/**
 * Linear call names: `linear_get_issue` (MCP tool name), `tools.linear.get_issue`
 * (a namespaced one) and the bracket form `tools["linear"].get_issue` (the same
 * call written in a code-mode executor). The namespaced forms are matched whole,
 * so that a region starts right after the call name. The verb decides between
 * work evidence and management (S4).
 */
const LINEAR_CALL_RE =
  /\b(?:tools\s*\[\s*["']linear["']\s*\]|tools\.linear|linear)[._]([a-z]+)_([a-z][a-z0-9_]*)/g;

/**
 * Linear verbs that **read** Linear: the agent is looking at a ticket, which is
 * the evidence that it works on it (spec 05 §2, `linear_tool`).
 *
 * Every other verb is management, so it yields no marker: `save`/`create`
 * (issue, comment, document, milestone, project, label, attachment) change
 * Linear, and a verb this build does not know is a mutation it cannot read —
 * guessing "read" there is exactly what made the user say the history reading
 * "is not good".
 */
const LINEAR_READ_VERBS: ReadonlySet<string> = new Set(["get", "list", "search"]);

/** Code-mode tools whose input is code that may call `tools.linear.*`. */
const CODE_TOOL_RE = /(execute|code|eval|tools?)/;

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

function isShellTool(name: string): boolean {
  const lower = name.toLowerCase();
  return SHELL_TOOLS.some((tool) => lower === tool || lower.endsWith(`.${tool}`) || lower.endsWith(`_${tool}`));
}

/**
 * The Linear calls of one tool call, as `{ verb, text }` regions: the text of
 * a call is what follows its name, up to the name of the next one — a region
 * owns the arguments of exactly one call, so a code-mode `execute` that reads
 * one ticket and then comments on another keeps the read and drops the write.
 *
 * Two shapes reach here: the tool *is* a Linear call (`linear_get_issue`, a
 * `tools.linear.get_issue` tool), or it is a code-mode executor whose code text
 * calls into Linear. The code arrives JSON-encoded (`tools[\"linear\"]`), so the
 * escaped quotes are undone before scanning; a region is then sliced from that
 * same text, which keeps the two consistent.
 */
function linearRegions(name: string, input: unknown): { verb: string; text: string }[] {
  const lower = name.toLowerCase();
  // The tool *is* the Linear call (`linear_get_issue`, a namespaced
  // `tools.linear.get_issue`, …): its whole input is the arguments of that one
  // call, whatever prefix the tool name carries.
  const direct = [...lower.matchAll(LINEAR_CALL_RE)][0];
  if (direct && lower.endsWith(direct[0])) {
    return [{ verb: direct[1] ?? "", text: toText(input) }];
  }
  if (!CODE_TOOL_RE.test(lower)) return [];
  const text = toText(input).replaceAll('\\"', '"').replaceAll("\\'", "'");
  const calls = [...text.matchAll(LINEAR_CALL_RE)];
  return calls.map((call, index) => ({
    verb: call[1] ?? "",
    text: text.slice((call.index ?? 0) + call[0].length, calls[index + 1]?.index ?? text.length),
  }));
}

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

/** Every assistant-side marker of one tool call (spec 05 §2). */
export function toolMarkers(tool: ToolCall, teamKeys?: readonly string[]): Marker[] {
  const name = tool.name;
  if (!name) return [];
  const markers: Marker[] = [];

  const reads: { hit: TicketHit; region: string }[] = [];
  const seen = new Set<string>();
  for (const region of linearRegions(name, tool.input)) {
    // S4: only a read is evidence of work. A write (`save`, `create`, …) manages
    // the ticket, and an unknown verb is not evidence either.
    if (!LINEAR_READ_VERBS.has(region.verb)) continue;
    for (const hit of findTickets(region.text, teamKeys)) {
      if (seen.has(hit.ticket)) continue;
      seen.add(hit.ticket);
      reads.push({ hit, region: region.text });
    }
  }
  // One call naming more than MAX_TICKETS_PER_TOOL_CALL tickets (a code-mode
  // `execute` batch-reading issues) is a read, not the start of work, and must
  // not attribute the session to dozens of tickets.
  if (reads.length <= MAX_TICKETS_PER_TOOL_CALL) {
    for (const { hit, region } of reads) {
      markers.push(marker(hit, "linear_tool", excerpt(region, hit.index, hit.index + hit.length)));
    }
  }

  if (isShellTool(name)) {
    const command = extractCommand(tool.input);
    for (const region of gitBranchRegions(command)) {
      for (const hit of findTickets(region, teamKeys)) {
        markers.push(marker(hit, "git_branch", excerpt(region, hit.index, hit.index + hit.length)));
      }
    }
    for (const region of commitMessageRegions(command)) {
      for (const hit of findTickets(region, teamKeys)) {
        markers.push(marker(hit, "commit", excerpt(region, hit.index, hit.index + hit.length)));
      }
    }
  }

  return markers;
}
