/**
 * Assistant-side signals (spec 05 §2): what the agent *does* about a ticket.
 *
 * `linear_tool` (0.9), `git_branch` (0.85) and `commit` (0.7) are read from the
 * assistant tool calls of one message — the only way 54 % of the real work
 * sessions are detectable at all, since the user never types the id there
 * (`docs/research/work-start-patterns.md` §1). Pure: it never runs a command.
 */

import { excerpt, findTickets, marker } from "./tickets.ts";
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
 * True when a tool call is a Linear issue call. Two shapes count (spec 05 §2):
 * a dedicated tool (`linear_get_issue`, `tools.linear.get_issue`) or a code-mode
 * executor whose code text calls into the linear MCP tools.
 */
function isLinearIssueTool(name: string, input: unknown): boolean {
  const lower = name.toLowerCase();
  if (lower.includes("linear") && lower.includes("issue")) return true;
  const isCodeTool = /(execute|code|eval|tools?)/.test(lower);
  if (!isCodeTool) return false;
  const text = toText(input).toLowerCase();
  return text.includes("linear") && /issue/.test(text);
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
  const inputText = toText(tool.input);

  if (isLinearIssueTool(name, tool.input)) {
    const hits = findTickets(inputText, teamKeys);
    // A single call naming more than MAX_TICKETS_PER_TOOL_CALL tickets (a
    // code-mode `execute` batch-reading issues) is a read, not the start of
    // work, and must not attribute the session to dozens of tickets.
    if (hits.length <= MAX_TICKETS_PER_TOOL_CALL) {
      for (const hit of hits) {
        markers.push(marker(hit, "linear_tool", excerpt(inputText, hit.index, hit.index + hit.length)));
      }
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
