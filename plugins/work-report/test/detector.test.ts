/**
 * Table-driven tests for `detect()` (spec 05 §2).
 *
 * Every row is a realistic message; `expect` lists the markers that must come
 * out, as `ticket:source`. Rows whose expectation is `[]` assert that no marker
 * is produced (deny list, team-key filter, assistant text, …).
 */

import { describe, expect, test } from "bun:test";
import { detect, findTickets } from "../src/detector.ts";
import type { DetectorOptions, Marker, MessageInput } from "../src/types.ts";

const TEAM_KEYS = [
  "FAH", "ARC", "HOR", "MAZ", "LOG", "GAZ", "DSP", "IMA", "CARPT", "POW", "KFF", "BON", "LEF",
  "CAWLW", "HRS", "REMY", "CHAW", "JMJ", "KIN", "LANK", "ART", "EMG", "WAL", "BOK", "PKP", "CHATF",
  "MW", "FIL", "TFS", "TWC", "WOW", "TECNA", "JEU", "CHA", "RODA", "AGP", "LAN", "CAMC", "WIT", "AS",
  "LOR", "JCD", "TEC", "WLR", "DOPE",
];

function user(text: string, skills: string[] = []): MessageInput {
  return { role: "user", text, tools: [], skills };
}

function assistant(
  text: string,
  tools: MessageInput["tools"] = [],
  skills: string[] = [],
  userText = "",
): MessageInput {
  return { role: "assistant", text, tools, skills, userText };
}

function shell(command: string): MessageInput["tools"] {
  return [{ name: "bash", input: { command } }];
}

interface Row {
  name: string;
  msg: MessageInput;
  opts?: DetectorOptions;
  /** `"TICKET:source"` strings, sorted. */
  expect: string[];
}

const rows: Row[] = [
  // ---------------------------------------------------------------- user intent
  {
    name: "user: explicit implement intent",
    msg: user("Implement FAH-84"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "user: implement intent, case-insensitive ticket",
    msg: user("implement fah-84 please"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "user: work on intent",
    msg: user("Let's work on KFF-129 for a bit"),
    expect: ["KFF-129:user_intent"],
  },
  {
    name: "user: git commit prompt with Linear ID line",
    msg: user("Perform a git commit. - **Linear ID**: FAH-84"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "user: let's do intent",
    msg: user("let's do MAZ-7 now"),
    expect: ["MAZ-7:user_intent"],
  },
  {
    name: "user: French intent",
    msg: user("implémente ARC-3 s'il te plaît"),
    expect: ["ARC-3:user_intent"],
  },
  {
    name: "user: Spanish intent",
    msg: user("trabajar en HOR-22"),
    expect: ["HOR-22:user_intent"],
  },
  {
    name: "user: short message with a single ticket",
    msg: user("LOG-12"),
    expect: ["LOG-12:user_intent"],
  },
  {
    name: "user: two tickets near one intent word — both emitted",
    msg: user("tackle GAZ-1 and DSP-2"),
    expect: ["DSP-2:user_intent", "GAZ-1:user_intent"],
  },
  {
    name: "user: ticket far from the intent word in a long text",
    msg: user("we were talking about something else for a while and then GAZ-5 came up in passing mention"),
    expect: ["GAZ-5:user_mention"],
  },
  {
    name: "user: plain mention in a long message",
    msg: user("as discussed in LOG-12 we should… maybe later, not sure yet, let me think about it again"),
    expect: ["LOG-12:user_mention"],
  },
  {
    name: "user: short message with exactly one ticket but empty text length qualifies",
    msg: user("CARPT-15   "),
    expect: ["CARPT-15:user_intent"],
  },

  // ------------------------------------------------------------------ deny list
  { name: "user: UTF-8 is not a ticket", msg: user("see UTF-8 encoding"), expect: [] },
  { name: "user: SHA/ISO words are not tickets", msg: user("SHA-256 and ISO-8601 are fine"), expect: [] },
  { name: "user: CVE-* denied", msg: user("fix the CVE-2024 thing"), expect: [] },
  { name: "user: RFC-* denied", msg: user("RFC-7231 defines it"), expect: [] },
  { name: "user: HTTP-2 denied", msg: user("HTTP-2 is required"), expect: [] },
  { name: "user: X-11 denied", msg: user("X-11 forwarding"), expect: [] },

  // ------------------------------------------------------------------ team keys
  {
    name: "user: team key filter accepts a known key",
    msg: user("Implement FAH-84"),
    opts: { teamKeys: TEAM_KEYS },
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "user: team key filter rejects an unknown key",
    msg: user("Implement ZZZ-84"),
    opts: { teamKeys: TEAM_KEYS },
    expect: [],
  },
  {
    name: "user: team key filter is case-insensitive on input",
    msg: user("Implement fah-84"),
    opts: { teamKeys: ["fah"] },
    expect: ["FAH-84:user_intent"],
  },

  // ----------------------------------------------------------------- linear url
  {
    name: "user: linear issue url",
    msg: user("https://linear.app/with-madrid/issue/KFF-129/seminal"),
    expect: ["KFF-129:linear_url"],
  },
  {
    name: "user: linear url wins over the intent rule",
    msg: user("continue https://linear.app/with-madrid/issue/ARC-9/spec please"),
    expect: ["ARC-9:linear_url"],
  },
  {
    name: "user: linear url with an unknown team key is filtered out",
    msg: user("https://linear.app/with-madrid/issue/ZZZ-129/seminal"),
    opts: { teamKeys: TEAM_KEYS },
    expect: [],
  },

  // ------------------------------------------------------------------ tool calls
  {
    name: "assistant: linear_mcp_get_issue tool",
    msg: assistant("", [{ name: "linear_get_issue", input: { issueId: "FAH-84" } }]),
    expect: ["FAH-84:linear_tool"],
  },
  {
    name: "assistant: namespaced linear tool",
    msg: assistant("", [{ name: "tools.linear.get_issue", input: { id: "LOG-12" } }]),
    expect: ["LOG-12:linear_tool"],
  },
  {
    name: "assistant: code-mode execute calling linear issues",
    msg: assistant("", [
      { name: "execute", input: { code: 'const issue = await tools["linear"].get_issue({ id: "KFF-129" })' } },
    ]),
    expect: ["KFF-129:linear_tool"],
  },
  {
    name: "assistant: linear tool without a ticket in the input",
    msg: assistant("", [{ name: "linear_list_issues", input: { team: "FAH" } }]),
    expect: [],
  },
  {
    name: "assistant: git switch -c with a branch ticket",
    msg: assistant("", shell("git switch -c feature/kff-129-seminal")),
    expect: ["KFF-129:git_branch"],
  },
  {
    name: "assistant: git checkout -b with a branch ticket",
    msg: assistant("", shell("git checkout -b feature/fah-84-cta && npm i")),
    expect: ["FAH-84:git_branch"],
  },
  {
    name: "assistant: git worktree add with a ticket",
    msg: assistant("", shell("git worktree add ../T06 FAH-84")),
    expect: ["FAH-84:git_branch"],
  },
  {
    name: "assistant: git switch to an existing branch with a ticket",
    msg: assistant("", shell("git switch feature/fah-84-cta")),
    expect: ["FAH-84:git_branch"],
  },
  {
    name: "assistant: plain git checkout without a ticket",
    msg: assistant("", shell("git checkout main && git pull")),
    expect: [],
  },
  {
    name: "assistant: git commit with a ticket in the message",
    msg: assistant("", shell('git commit -m "FAH-84: fix the CTA"')),
    expect: ["FAH-84:commit"],
  },
  {
    name: "assistant: git commit with a bracketed ticket",
    msg: assistant("", shell('git commit -m "[LOG-12] add tests"')),
    expect: ["LOG-12:commit"],
  },
  {
    name: "assistant: git commit with a Linear ID trailer",
    msg: assistant("", shell('git commit -m "Linear ID: ARC-3"')),
    expect: ["ARC-3:commit"],
  },
  {
    name: "assistant: higher-confidence rule wins for the same ticket",
    msg: assistant("", [
      { name: "linear_get_issue", input: { id: "FAH-84" } },
      ...shell('git commit -m "FAH-84: fix"'),
    ]),
    expect: ["FAH-84:linear_tool"],
  },
  {
    name: "assistant: several tools yield several tickets",
    msg: assistant("", [...shell("git switch -c feature/fah-84-cta"), ...shell('git commit -m "[LOG-12] x"')]),
    expect: ["FAH-84:git_branch", "LOG-12:commit"],
  },

  // ---------------------------------------------------------------------- skills
  {
    name: "assistant: feature skill with a ticket in the user text",
    msg: assistant("", [], ["model-w-feature"], "Implement FAH-84"),
    expect: ["FAH-84:skill"],
  },
  {
    name: "assistant: feature skill but no ticket in the user text",
    msg: assistant("", [], ["model-w-feature"], "carry on"),
    expect: [],
  },
  {
    name: "assistant: non-feature skill is ignored",
    msg: assistant("", [], ["autosched-workflow"], "Implement FAH-84"),
    expect: [],
  },
  {
    name: "assistant: custom feature skill list",
    msg: assistant("", [], ["acme-feature"], "Implement KFF-129"),
    opts: { featureSkills: ["acme-feature"] },
    expect: ["KFF-129:skill"],
  },

  // ------------------------------------------------------------ assistant text
  {
    name: "assistant: text never creates markers",
    msg: assistant("Implement FAH-84"),
    expect: [],
  },
  {
    name: "assistant: text with a linear url never creates markers",
    msg: assistant("see https://linear.app/with-madrid/issue/KFF-129/seminal"),
    expect: [],
  },

  // ----------------------------------------------------------------- threshold
  {
    name: "threshold: commit markers drop below a raised threshold",
    msg: assistant("", shell('git commit -m "FAH-84: fix"')),
    opts: { threshold: 0.8 },
    expect: [],
  },
  {
    name: "threshold: git branch survives a 0.85 threshold",
    msg: assistant("", shell("git switch -c feature/fah-84-cta")),
    opts: { threshold: 0.85 },
    expect: ["FAH-84:git_branch"],
  },
  {
    name: "threshold: user_mention is emitted regardless",
    msg: user("as discussed in LOG-12 we should… maybe later, not sure yet, let me think about it again"),
    opts: { threshold: 0.95 },
    expect: ["LOG-12:user_mention"],
  },
  {
    name: "threshold: deny a user_intent by raising the bar",
    msg: user("Implement FAH-84"),
    opts: { threshold: 0.9 },
    expect: [],
  },

  // -------------------------------------------------- shell command scoping (R3)
  {
    name: "git_branch: a ticket elsewhere in the command is not a branch",
    msg: assistant("", shell("git checkout main && grep -rn FAH-84 src/")),
    expect: [],
  },
  {
    name: "git_branch: only the branch argument counts",
    msg: assistant("", shell("git checkout feature/fah-84 && grep -rn KFF-129 src/")),
    expect: ["FAH-84:git_branch"],
  },
  {
    name: "commit: a ticket after the commit command is not a commit message",
    msg: assistant("", shell('git commit -m "cleanup" && echo FAH-84 >> CHANGELOG')),
    expect: [],
  },
  {
    name: "commit: combined short flags (-am)",
    msg: assistant("", shell('git commit -am "FAH-84: fix"')),
    expect: ["FAH-84:commit"],
  },
  {
    name: "commit: --message=value",
    msg: assistant("", shell('git commit --message="FAH-84: fix"')),
    expect: ["FAH-84:commit"],
  },
  {
    name: "commit: several -m flags are all message text",
    msg: assistant("", shell('git commit -m "wip" -m "FAH-84: fix"')),
    expect: ["FAH-84:commit"],
  },
  {
    name: "commit: -F - heredoc message",
    msg: assistant("", shell("git commit -F - <<'EOF'\nLinear ID: FAH-84\nSome body\nEOF")),
    expect: ["FAH-84:commit"],
  },
  {
    name: "commit: -F <file> is not readable, so no marker",
    msg: assistant("", shell("git commit -F msg.txt")),
    expect: [],
  },

  // --------------------------------------------- batch reads are not work (R4)
  {
    name: "linear_tool: a batch read of three issues yields no marker",
    msg: assistant("", [
      {
        name: "execute",
        input: {
          code: 'const a = await tools["linear"].get_issue({ id: "FAH-84" }); const b = await tools["linear"].get_issue({ id: "LOG-12" }); const c = await tools["linear"].get_issue({ id: "KFF-129" });',
        },
      },
    ]),
    expect: [],
  },
  {
    name: "linear_tool: exactly two tickets is still work",
    msg: assistant("", [{ name: "linear_get_issue", input: { ids: ["FAH-84", "LOG-12"] } }]),
    expect: ["FAH-84:linear_tool", "LOG-12:linear_tool"],
  },
  {
    name: "linear_tool: a batch read does not hide a single-issue call",
    msg: assistant("", [
      {
        name: "execute",
        input: { code: 'tools["linear"].list_issues({ team: "FAH-84 LOG-12 KFF-129 GAZ-1" })' },
      },
      { name: "linear_get_issue", input: { id: "KFF-129" } },
    ]),
    expect: ["KFF-129:linear_tool"],
  },

  // ------------------------------------------------------------- linear url (N1)
  {
    name: "linear_url: a look-alike host does not match (text rule only)",
    msg: user("https://evil-linear.app/with-madrid/issue/FAH-84/seminal"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "linear_url: a prefixed host does not match (text rule only)",
    msg: user("https://notlinear.app/with-madrid/issue/FAH-84/x"),
    expect: ["FAH-84:user_intent"],
  },
];

const asExpectation = (markers: Marker[]) => markers.map((marker) => `${marker.ticket}:${marker.source}`).sort();

describe("detect()", () => {
  test(`table has at least 25 cases (${rows.length})`, () => {
    expect(rows.length).toBeGreaterThanOrEqual(25);
  });

  for (const row of rows) {
    test(row.name, () => {
      const markers = detect(row.msg, row.opts);
      expect(asExpectation(markers)).toEqual([...row.expect].sort());
      for (const marker of markers) {
        expect(marker.evidence.length).toBeGreaterThan(0);
        expect(marker.evidence.length).toBeLessThanOrEqual(200);
        expect(marker.confidence).toBeGreaterThan(0);
        expect(marker.confidence).toBeLessThanOrEqual(1);
      }
    });
  }

  test("a message can yield several tickets", () => {
    const markers = detect(user("Implement FAH-84 and continue KFF-129"));
    expect(markers.map((marker) => marker.ticket)).toEqual(["FAH-84", "KFF-129"]);
  });

  test("findTickets canonicalises the key and strips leading zeros", () => {
    expect(findTickets("feature/kff-0129-x").map((hit) => hit.ticket)).toEqual(["KFF-129"]);
  });

  test("findTickets reports the match position", () => {
    const hits = findTickets("see FAH-84 now");
    expect(hits[0]?.index).toBe(4);
    expect(hits[0]?.length).toBe(6);
  });

  test("the list of markers is stable for repeated calls", () => {
    const msg = user("Implement FAH-84");
    expect(detect(msg)).toEqual(detect(msg));
  });

  test("the input message is not mutated", () => {
    const msg = user("Implement FAH-84", ["model-w-feature"]);
    const before = JSON.stringify(msg);
    detect(msg);
    expect(JSON.stringify(msg)).toBe(before);
  });
});
