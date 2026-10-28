/**
 * Table-driven tests for `detect()` (spec 05 §2).
 *
 * Every row is a realistic message; `expect` lists the markers that must come
 * out, as `ticket:source`. Rows whose expectation is `[]` assert that no marker
 * is produced (deny list, team-key filter, assistant text, …).
 *
 * The labelled real-history acceptance test lives in
 * `detector-cases.test.ts`; here each rule R1–R7 and each suppression S1–S3 is
 * exercised on its own, including the examples spec 05 §2 names.
 */

import { describe, expect, test } from "bun:test";
import { detect } from "../src/detector.ts";
import { findTickets } from "../src/tickets.ts";
import type { DetectorOptions, Marker, MessageInput } from "../src/types.ts";
import { TEAM_KEYS } from "./helpers.ts";

function user(text: string, skills: string[] = []): MessageInput {
  return { role: "user", text, tools: [], skills };
}

/** First user message of a session, optionally of a subagent session with a title. */
function firstMessage(text: string, context: { title?: string; subagent?: boolean } = {}): MessageInput {
  return {
    role: "user",
    text,
    tools: [],
    skills: [],
    firstInSession: true,
    sessionTitle: context.title,
    subagent: context.subagent,
  };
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
  // ------------------------------------------------------- R1 linear issue URL
  {
    name: "R1: linear issue url",
    msg: user("https://linear.app/with-madrid/issue/KFF-129/seminal"),
    expect: ["KFF-129:linear_url"],
  },
  {
    name: "R1: linear url wins over the intent rule (same confidence, higher priority)",
    msg: user("continue https://linear.app/with-madrid/issue/ARC-9/spec please"),
    expect: ["ARC-9:linear_url"],
  },
  {
    name: "R1: a message longer than 400 chars is not driven by its url",
    msg: user(`here is a long brain dump ${"bla ".repeat(100)}https://linear.app/with-madrid/issue/ARC-9/spec`),
    expect: ["ARC-9:user_mention"],
  },
  {
    name: "R1: a linear url with an unknown team key is filtered out",
    msg: user("https://linear.app/with-madrid/issue/ZZZ-129/seminal"),
    opts: { teamKeys: TEAM_KEYS },
    expect: [],
  },
  {
    name: "R1: a look-alike host does not match the url rule",
    msg: user("https://evil-linear.app/with-madrid/issue/FAH-84/seminal"),
    expect: ["FAH-84:user_mention"],
  },
  {
    name: "R1: a prefixed host does not match the url rule",
    msg: user("https://notlinear.app/with-madrid/issue/FAH-84/x"),
    expect: ["FAH-84:user_mention"],
  },

  // ------------------------------------------------ R2 intent verb near the id
  {
    name: "R2: explicit implement intent",
    msg: user("Implement FAH-84"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "R2: implement intent, case-insensitive ticket",
    msg: user("implement fah-84 please"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "R2: git commit prompt with a Linear ID line",
    msg: user("Perform a git commit. - **Linear ID**: FAH-84"),
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "R2: let's work on intent",
    msg: user("Let's work on KFF-129 for a bit"),
    expect: ["KFF-129:user_intent"],
  },
  {
    name: "R2: let's attack intent",
    msg: user("let's attack FAH-30 on its own branch, based on the latest version of everything"),
    expect: ["FAH-30:user_intent"],
  },
  {
    name: "R2: French intent",
    msg: user("implémente ARC-3 s'il te plaît"),
    expect: ["ARC-3:user_intent"],
  },
  {
    name: "R2: Spanish intent",
    msg: user("trabajar en HOR-22"),
    expect: ["HOR-22:user_intent"],
  },
  {
    name: "R2: two tickets near one intent word — both emitted",
    msg: user("tackle GAZ-1 and DSP-2"),
    expect: ["DSP-2:user_intent", "GAZ-1:user_intent"],
  },
  {
    name: "R2: first-person report of work ('I have updated X')",
    msg: user("also I've updated KFF-168/169/170, and KFF-171 might also depend on this"),
    expect: ["KFF-168:user_intent", "KFF-171:user_intent"],
  },
  {
    name: "R2: a ticket far from the intent word in a long text is a mention",
    msg: user("we were talking about something else for a while and then GAZ-5 came up in passing mention"),
    expect: ["GAZ-5:user_mention"],
  },
  {
    name: "R2: a plain mention in a long message is a mention",
    msg: user("as discussed in LOG-12 we should… maybe later, not sure yet, let me think about it again"),
    expect: ["LOG-12:user_mention"],
  },
  {
    name: "R2: a bare ticket id is only a mention (no intent verb in the corpus)",
    msg: user("LOG-12"),
    expect: ["LOG-12:user_mention"],
  },
  {
    name: "R2: the verb after the id must take the id as its object",
    msg: user("TFS-1630 intervened so I had to work on that, but I guess I'll get started on it tomorrow"),
    expect: ["TFS-1630:user_mention"],
  },
  {
    name: "R2: an id-prefixed message keeps its after-id verb (`FAH-31 -> drop …`)",
    msg: user("FAH-31 -> finish the migration then we can ship it"),
    expect: ["FAH-31:user_intent"],
  },

  // ------------------------------------------------------ R3 pasted ticket body
  {
    name: "R3: pasted ticket body as the first message",
    msg: firstMessage(
      "# Adjust Global-e ID retrieval for Logtex transmission\n## Current Behavior: it reads `code`.\nMetadata: https://linear.app/with-madrid/issue/LOG-160/adjust",
    ),
    expect: ["LOG-160:linear_url"],
  },
  {
    name: "R3: the same pasted body mid-session keeps the url rule only",
    msg: user("# Adjust Global-e ID retrieval\nMetadata: https://linear.app/with-madrid/issue/LOG-160/adjust"),
    expect: ["LOG-160:linear_url"],
  },

  // ------------------------------------------------------------- R4 branch name
  {
    name: "R4: checkout of a branch whose slug carries the id",
    msg: user("checkout the feature/log-160-adjust-global-e-id-retrieval-for-logtex-transmission branch"),
    expect: ["LOG-160:git_branch"],
  },
  {
    name: "R4: 'the branch <id>' shape",
    msg: user("Checkout the branch gaz-35 and update it (if there are any pending changes, stash them)"),
    expect: ["GAZ-35:git_branch"],
  },
  {
    name: "R4: a diff against a ticket branch is a work start",
    msg: user("you're making the diff between `feature/gaz-226-post-refactor-schema-bridging` and `production`"),
    expect: ["GAZ-226:git_branch"],
  },
  {
    name: "R4: a ticket mentioned without a branch stays a mention",
    msg: user("is that me or is performance significantly worse than on cawlw-1113?"),
    expect: ["CAWLW-1113:user_mention"],
  },

  // ------------------------------------------------- R5/R6 session title signal
  {
    name: "R5: first message, single id, the title carries it, intent verb",
    msg: firstMessage("Regarding JEU-155, I'm out of time to do all the interviews.", { title: "JEU-155 interviews" }),
    expect: ["JEU-155:user_intent"],
  },
  {
    name: "R6: the id of the session title in a mid-session message",
    msg: {
      role: "user",
      text: "yes go ahead and finish LOG-170",
      tools: [],
      skills: [],
      firstInSession: false,
      sessionTitle: "Fix the LOG-170 return error",
    },
    expect: ["LOG-170:user_intent"],
  },
  {
    name: "R6: a title that names another ticket does not add markers",
    msg: {
      role: "user",
      text: "yes carry on here",
      tools: [],
      skills: [],
      sessionTitle: "KFF-174 deterministic re-staging",
    },
    expect: [],
  },
  {
    name: "R6: a message listing three ids is not a title match",
    msg: {
      role: "user",
      text: "GAZ-207 GAZ-93 GAZ-81 are all part of the refactor",
      tools: [],
      skills: [],
      sessionTitle: "GAZ-207 refactor",
    },
    expect: ["GAZ-207:user_mention", "GAZ-81:user_mention", "GAZ-93:user_mention"],
  },

  // ------------------------------------------------------------- R7 subagents
  {
    name: "R7: `**Linear ID**: X` field of a commit subagent prompt",
    msg: firstMessage("Perform a git commit. - **Linear ID**: KFF-198 - **Justification**: the user asked", {
      subagent: true,
    }),
    expect: ["KFF-198:skill"],
  },
  {
    name: "R7: `Ticket identifier: X` field of a ticket-filter subagent prompt",
    msg: firstMessage("Fetch and filter the following ticket. **Ticket identifier**: GAZ-202 **Project context**: …", {
      subagent: true,
    }),
    expect: ["GAZ-202:skill"],
  },
  {
    name: "R7: an id in the head of a subagent prompt",
    msg: firstMessage("Fetch and filter TWO tickets together, since 189 consumes 188: KFF-188 and KFF-189", {
      subagent: true,
    }),
    expect: ["KFF-188:user_intent", "KFF-189:user_intent"],
  },
  {
    name: "R7: an id past the head of a subagent prompt is not claimed",
    msg: firstMessage(
      `${"You are a subagent spawned by another session. ".repeat(3)}Fetch and filter the ticket KFF-241 now.`,
      { subagent: true },
    ),
    expect: ["KFF-241:user_mention"],
  },
  {
    name: "R7: an id past the head but in the subagent session title",
    msg: firstMessage(
      `${"You are a subagent spawned by another session. ".repeat(3)}Fetch and filter this ticket now.`,
      { subagent: true, title: "Filter ticket KFF-241" },
    ),
    expect: [],
  },
  {
    name: "R7: an id in the body and in the subagent session title",
    msg: firstMessage(
      `${"You are a subagent spawned by another session. ".repeat(3)}Fetch and filter KFF-241 now.`,
      { subagent: true, title: "Filter ticket KFF-241" },
    ),
    expect: ["KFF-241:user_intent"],
  },
  {
    name: "R7: a top-level session does not get the subagent head rule",
    msg: firstMessage("Fetch and filter TWO tickets together, since 189 consumes 188: KFF-188 and KFF-189"),
    expect: ["KFF-188:user_mention", "KFF-189:user_mention"],
  },

  // ---------------------------------------------------------------- S1 reports
  {
    name: "S1: a four-id report yields no marker at all",
    msg: user("REMY-367 is done REMY-370 -> ongoing REMY-369 -> done AS-2170 blocked KFF-93 next"),
    expect: [],
  },
  {
    name: "S1: a long lanes report yields no marker at all",
    msg: user(
      "# Week of 22/09 — lanes\n## Lane 0 — Emergencies\n- FAH-147 / FAH-193 — SMS verification\n- CAMC · Hadrian resumption\n- REMY-390 costing\n- KFF-241 next",
    ),
    expect: [],
  },
  {
    name: "S1: three ids are still a work start (the limit is 3)",
    msg: user("let's do KFF-204, then KFF-216 and FAH-190"),
    expect: ["FAH-190:user_intent", "KFF-204:user_intent", "KFF-216:user_intent"],
  },

  // ------------------------------------------------------- S2 status/question
  {
    name: "S2: a status question about a ticket",
    msg: user("What's the status on REMY-417? I asked to work on it but I didn't check what you did?"),
    expect: ["REMY-417:user_mention"],
  },
  {
    name: "S2: an interrogative about the ticket suppresses the verb before it",
    msg: user("Is it worth investigating REMY-417 now, or should we wait for the customer?"),
    expect: ["REMY-417:user_mention"],
  },
  {
    name: "S2: a status roll-call is a mention",
    msg: user("REMY-370 -> ongoing, discussing whether to put it on 25th or 29th"),
    expect: ["REMY-370:user_mention"],
  },
  {
    name: "S2: `mark X as blocker` is admin, not work",
    msg: user("mark KFF-262 as blocker of the CAWL tickets"),
    expect: ["KFF-262:user_mention"],
  },
  {
    name: "S2: `cancel X` is not work",
    msg: user("REMY-416 cancel then, it'll be something else"),
    expect: ["REMY-416:user_mention"],
  },
  {
    name: "S2: `jfyi I've updated X` is suppressed",
    msg: user("jfyi I've updated KFF-175 and KFF-178"),
    expect: ["KFF-175:user_mention", "KFF-178:user_mention"],
  },
  {
    name: "S2: a topological plan is not work",
    msg: user("Give me the topological order of tickets to implement in order to reach KFF-227"),
    expect: ["KFF-227:user_mention"],
  },
  {
    name: "S2: a dependency reference is not work",
    msg: user("I think that https://linear.app/with-madrid/issue/CAWLW-1243/define-access-log-fields depends on some KFF tickets?"),
    expect: ["CAWLW-1243:user_mention"],
  },
  {
    name: "S2: `check before marking done` is not a start",
    msg: user("JEU-160: check before marking done"),
    expect: ["JEU-160:user_mention"],
  },

  // ------------------------------------------------------------------ deny list
  { name: "deny: UTF-8 is not a ticket", msg: user("see UTF-8 encoding"), expect: [] },
  { name: "deny: SHA / ISO words are not tickets", msg: user("SHA-256 and ISO-8601 are fine"), expect: [] },
  { name: "deny: CVE-* denied", msg: user("fix the CVE-2024 thing"), expect: [] },
  { name: "deny: RFC-* denied", msg: user("RFC-7231 defines it"), expect: [] },
  { name: "deny: HTTP-2 denied", msg: user("HTTP-2 is required"), expect: [] },
  { name: "deny: X-11 denied", msg: user("X-11 forwarding"), expect: [] },
  {
    name: "deny: a fragment of a Linear user id is not a ticket",
    msg: user("the owner <hex> is c00c3222-1775, do not touch it"),
    expect: [],
  },
  {
    name: "deny: a UUID segment pasted with a tool input is not a ticket",
    msg: assistant("", [{ name: "linear_list_issues", input: { team: "9a4786c1-d5f8-4442-b3d0-bf5a01f24ffe" } }]),
    expect: [],
  },
  {
    name: "deny: a hex key with fewer than 4 digits is left to the other rules",
    msg: user("Implement F5F6-12"),
    expect: ["F5F6-12:user_intent"],
  },

  // ------------------------------------------------------------------ team keys
  {
    name: "teamKeys: a known key passes",
    msg: user("Implement FAH-84"),
    opts: { teamKeys: TEAM_KEYS },
    expect: ["FAH-84:user_intent"],
  },
  {
    name: "teamKeys: an unknown key is rejected",
    msg: user("Implement ZZZ-84"),
    opts: { teamKeys: TEAM_KEYS },
    expect: [],
  },
  {
    name: "teamKeys: the filter is case-insensitive on input",
    msg: user("Implement fah-84"),
    opts: { teamKeys: ["fah"] },
    expect: ["FAH-84:user_intent"],
  },

  // ---------------------------------------------------------- assistant tools
  {
    name: "assistant: linear issue tool",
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
    name: "assistant: git worktree add with a ticket",
    msg: assistant("", shell("git worktree add ../T06 FAH-84")),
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
    name: "skill: feature skill with a ticket in the user text",
    msg: assistant("", [], ["model-w-feature"], "Implement FAH-84"),
    expect: ["FAH-84:skill"],
  },
  {
    name: "skill: feature skill but no ticket in the user text",
    msg: assistant("", [], ["model-w-feature"], "carry on"),
    expect: [],
  },
  {
    name: "skill: non-feature skill is ignored",
    msg: assistant("", [], ["autosched-workflow"], "Implement FAH-84"),
    expect: [],
  },
  {
    name: "skill: custom feature skill list",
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
    name: "threshold: a raised bar drops a user_intent",
    msg: user("Implement FAH-84"),
    opts: { threshold: 0.9 },
    expect: [],
  },
  {
    name: "threshold: the R6 title rule sits below a 0.7 bar",
    msg: {
      role: "user",
      text: "yes carry on here",
      tools: [],
      skills: [],
      sessionTitle: "KFF-174 deterministic re-staging",
    },
    opts: { threshold: 0.7 },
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

  // ------------------------------- S4: a Linear write is not work (research §12)
  {
    name: "S4: a status change on a ticket is no marker",
    msg: assistant("", [{ name: "linear_save_issue", input: { id: "FAH-84", state: "In Review" } }]),
    expect: [],
  },
  {
    name: "S4: creating a child ticket does not claim its parent",
    msg: assistant("", [
      {
        name: "linear_save_issue",
        input: { title: "[Client] Log out", team: "Food@Home-Saint-Barth", parentId: "GAZ-286" },
      },
    ]),
    expect: [],
  },
  {
    name: "S4: posting a comment is no marker",
    msg: assistant("", [
      { name: "linear_save_comment", input: { issueId: "FAH-50", body: "Implemented and pushed." } },
    ]),
    expect: [],
  },
  {
    name: "S4: a write does not hide the read of the same message",
    msg: assistant("", [
      { name: "linear_get_issue", input: { id: "FAH-84" } },
      { name: "linear_save_issue", input: { id: "KFF-129", state: "Done" } },
    ]),
    expect: ["FAH-84:linear_tool"],
  },
  {
    name: "S4: every write tool of the Linear MCP is management",
    msg: assistant("", [
      { name: "linear_save_comment", input: { issueId: "FAH-50" } },
      { name: "linear_save_milestone", input: { id: "FAH-51" } },
      { name: "linear_save_document", input: { id: "FAH-52" } },
      { name: "linear_create_issue_label", input: { name: "FAH-53" } },
      { name: "linear_delete_attachment", input: { id: "FAH-54" } },
      { name: "linear_create_attachment_from_upload", input: { id: "FAH-55" } },
    ]),
    expect: [],
  },
  {
    name: "S4: a code-mode Linear write is management too",
    msg: assistant("", [
      {
        name: "execute",
        input: {
          code: 'await tools.linear.save_issue({ title: "Log out", parentId: "GAZ-286" }); await tools["linear"].save_comment({ issueId: "GAZ-287", body: "…" });',
        },
      },
    ]),
    expect: [],
  },
  {
    name: "S4: a code-mode read keeps its ticket while the write next to it is dropped",
    msg: assistant("", [
      {
        name: "execute",
        input: {
          code: 'const issue = await tools.linear.get_issue({ id: "FAH-84" }); await tools["linear"].save_issue({ id: "KFF-129", state: "In Review" });',
        },
      },
    ]),
    expect: ["FAH-84:linear_tool"],
  },
  {
    name: "S4: an unknown Linear verb is not evidence of work",
    msg: assistant("", [{ name: "linear_approve_issue", input: { id: "FAH-84" } }]),
    expect: [],
  },
  {
    name: "S4: reading a ticket is still work",
    msg: assistant("", [{ name: "linear_get_issue", input: { id: "FAH-84" } }]),
    expect: ["FAH-84:linear_tool"],
  },
  {
    name: "S4: a management request claims nothing (the id is a mention)",
    msg: user("create a ticket as child of GAZ-286 and delete the files you have created and do nothing else"),
    expect: ["GAZ-286:user_mention"],
  },
  {
    name: "S4: a creation request with the id as its sequel",
    msg: {
      role: "user",
      text: "so open a logout ticket, put the right links to Figma, mark it todo and as a sequel of fah-31",
      tools: [],
      skills: [],
      sessionTitle: "FAH-31 app logout UI (Profile & floating menu)",
    },
    expect: ["FAH-31:user_mention"],
  },
  {
    name: "S4: reassigning a ticket is not work on it",
    msg: {
      role: "user",
      text: "Reassign FAH-193 to me, and keep it in progress",
      tools: [],
      skills: [],
      sessionTitle: "FAH-193 verification",
    },
    expect: ["FAH-193:user_mention"],
  },
  {
    name: "S4: work wins over a management tail on a later mention",
    msg: user(
      "Gather all the GAZ-207 commits as one single commit, using the skill to describe what was done. Then: - Drop a comment on GAZ-207 explaining in a way that my project manager will understand",
    ),
    expect: ["GAZ-207:user_intent"],
  },
  {
    name: "S4: updating the description of a ticket stays a work sentence",
    msg: {
      role: "user",
      text: "write a specification for the whole feature, and update the description of the GAZ-142 ticket",
      tools: [],
      skills: [],
      sessionTitle: "Testing GAZ-142 with CRM API mocks",
    },
    expect: ["GAZ-142:user_intent"],
  },
  {
    name: "S4: cancelling a ticket is not work on it",
    msg: user("Can you cancel REMY-425 and methodically scrape all the documents produced today?"),
    expect: ["REMY-425:user_mention"],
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
