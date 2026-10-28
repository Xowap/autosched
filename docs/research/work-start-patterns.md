# How the user signals "I am starting work on ticket X"

Research note for **spec 05 §2 (marker detection)**. Built from the real OpenCode
history of the project owner (read-only copy of `opencode.db`, 3 288 sessions,
87 901 messages, 2026-03-12 → 2026-10-27), so the detector can be data-driven
instead of "a ticket id appears in the message".

Companion file: [`work-start-cases.jsonl`](./work-start-cases.jsonl) — 147 real
labelled cases (positives, context mentions, tricky negatives) for the `bun test`
table in `plugins/work-report/src/detector.ts`.

---

## 1. Headline findings

1. **A ticket id in the user text is rare and weak.** Only **182 of 4 710**
   top-level user messages (3.9 %) contain a team ticket id at all, and only
   **108 of 644** sessions (17 %) have one in the first prompt.
2. **The dominant signal is a *verb + id* pattern, not a bare id.** There is
   **not one** message in the whole corpus whose entire content is a bare
   `KEY-N`. The shortest are `Implement FAH-84` (16 chars) and `finish REMY-354`
   (15 chars). The imperative `Implement <ID>` family alone covers 43 of the 171
   labelled starts (25 %) at **100 % precision**.
3. **The detector misses half the work sessions if it only reads user text.**
   257 top-level sessions show hard evidence of work on a ticket (Linear tool
   call, branch, commit, agent prompt). The user typed the id somewhere in only
   **119 (46 %)** of them; in **138 (54 %)** the id appears in *neither the user
   text nor the session title* — the agent found it (Sentry link, e-mail,
   Slack paste, "open my Chrome window in Twilio"). Those starts are only
   catchable through the **assistant-side** signals already in the spec
   (`linear_tool` 0.9, `git_branch` 0.85, `commit` 0.7).
4. **Subagent sessions are pure signal.** 750 of 2 644 subagent sessions name
   the ticket in their first prompt; the id is the *task*, not context. Two
   canned shapes cover most of it: `**Linear ID**: X` (model-w-commit/push) and
   `**Ticket identifier**: X` (model-w-feature).
5. **Real negatives exist and are cheap to filter**: status lists
   (`X -> done`), status questions (`What's the status on X?`), reports listing
   >3 tickets, `jfyi I've updated X`, and admin requests
   (`mark X as blocker`, `create a child of X`).
6. The added French/Spanish intent words in spec 05 §2 are **dead weight on this
   data**: 34/4 710 messages contain a French intent verb (mostly pasted Slack
   transcripts), 0 contain a Spanish one. Keep them (cheap) but do not count on
   them.
7. **Ticket *management* is the largest false-positive source of the whole
   detector** (§12): the assistant makes **584** Linear *write* calls (509
   `linear_save_issue`, 101 `linear_save_comment`, …), 509 of them naming a
   ticket, and the old rule (`linear_*issue*`) claimed **311** of those messages
   as work — 24 sessions were attributed a ticket **only** by a write call, and
   119 (session, ticket) pairs came from them. Suppressing writes drops the
   real history from 439.7 h to 419.6 h of "work" (−20.1 h, −4.6 %) and 293
   tickets to 249.
8. **The ticket regex also matches hex fragments** (§13): 52 markers of the real
   history name a run of ≥ 4 hex characters with a ≥ 4 digit number
   (`C00C3222-1775`, `F5F6-4252`) — pieces of Linear user ids, project ids and
   pagination cursors that arrive with pasted tool inputs. The deny list rejects
   them.

---

## 2. Data and method

* **Corpus**: `session_v2` (644 top-level sessions, 2 644 subagent sessions),
  `session_message` (79 172 assistant msgs, 7 414 user msgs). All messages were
  extracted per session (damaged pages skipped), then analysed offline.
* **Ticket regex**: `\b(KEY)-\d+\b` restricted to the 47 known team keys plus
  Linear issue URLs. Everything below is measured per *ticket mention*, i.e. a
  (message, ticket) pair: 272 in top-level messages, 1 000 in subagent messages.
* **Weak label "work actually started on X after this message"** = at least one
  of, occurring after the message (≤25 following assistant messages, plus the
  session's child sessions):
  * a Linear tool call whose input contains X (`tools.linear.get_issue`,
    `linear_get_issue`, `list_issues [X, …]`, …);
  * a `git checkout/switch/worktree add` containing X;
  * a `git commit` whose command/message contains X;
  * a `task`/`subagent` prompt containing `Linear ID: X` / `Ticket identifier: X`;
  plus three message-local rules used for the case where the session died before
  any evidence could be recorded: (a) the message contains a branch name whose
  slug carries X, (b) the message is a pasted Linear ticket body (markdown +
  `linear.app/.../issue/X`) and is the session's first message, (c) the message
  is the session's first, mentions exactly one ticket, has an intent verb within
  40 chars of it and the session title contains X. Messages listing **>3**
  distinct tickets are always labelled *mention* (they are reports/plans).
* Labels therefore mean **"work on X happens right after this message"**, not
  "the user intended to start X". Borderline cases (~20) are flagged in the
  `note` field of the JSONL; precision/recall numbers below are relative to this
  label, not absolute truth.

Result on the 182 ticket-bearing top-level messages: **171 starts / 101 context
mentions**.

---

## 3. The opening shapes of a work start (top-level, 171 labelled starts)

Priority-attributed (first matching shape wins):

| opening shape | count | share | typical text |
| --- | --- | --- | --- |
| `Implement <ID>` (imperative, id first) | 43 | 25 % | `Implement FAH-84` · `Implement GAZ-206 and sub-issues.` |
| other imperative verb first | 27 | 16 % | `Fix issue GAZ-283. Ignore the feature skill.` · `Investigate GAZ-212` · `Checkout the branch gaz-35 and update it` · `Working on FAH-193.` |
| ticket as data: Linear URL / branch name / pasted ticket body | 33 | 19 % | `Finish https://linear.app/…/REMY-352 …` · `checkout the feature/log-160-… branch` · `# Adjust Global-e ID retrieval … ## Metadata - URL: …/LOG-160/…` |
| `let's <verb> <ID>` | 12 | 7 % | `let's attack FAH-30 on its own branch` |
| `now <verb> <ID>` (mid-session switch) | 6 | 4 % | `now implement KFF-273` · `now rebase FAH-31 on the fixed Android branch` |
| git branch op with the id | 5 | 3 % | `Merge develop into the FAH-147 branch.` |
| **no template at all** | 53 | 31 % | `Finish REMY-354` · `Can you do REMY-427?` · `Prepare a reply to the EMG-770 ticket` · `commit this (with the linear ID GAZ-276)` · `I've updated the GAZ-174 ticket to simplify this` (this bucket also holds most of the label noise) |

And, crucially: **54 % of the sessions that actually worked on a ticket never
have the id in the user text** — e.g. `ssh into root@sentry…, the ingestion
pipeline is stuck` (→ WOW-157), `open my Chrome window that is in Twilio` (→
FAH-193), `Can you review the email from ~/Downloads/Tests charge Lightning.eml`
(→ REMY-340).

---

## 4. Template table (top-level, ticket-level, n = 272 mentions / 171 starts)

`count` = ticket mentions matched; `prec` = share of them labelled *start*;
`recall` = share of all 171 starts this template catches. Examples truncated to
≤ 80 chars, redacted.

| template (regex) | count | prec | recall | examples |
| --- | --- | --- | --- | --- |
| `^\s*impl[eé]ment\b` | 43 | 100 % | 25 % | `Implement FAH-84` · `implement REMY-359 (on the proper branch)` |
| `implement (the\|new) (linear )?ticket` | 2 | 100 % | 1 % | `Implement new ticket GAZ-82 from Linear. Here are some Figma…` |
| `^\s*(fix\|fixing)\b` | 4 | 100 % | 2 % | `Fix issue GAZ-283. Ignore the feature skill.` |
| `^\s*(investigate\|study\|reproduce\|diagnose)\b` | 7 | 100 % | 4 % | `Investigate GAZ-212` · `Study the bug GAZ-161. You can use the CRM logs table.` |
| `^\s*(check\|check out\|checkout)\b` | 9 | 100 % | 5 % | `Checkout the branch gaz-35 and update it…` · `Check CAMC-4208 and tell me what you can do without me.` |
| `^\s*(working on\|work on\|get going\|i'll be working on\|i'll start\|continue\|resume)` | 7 | 100 % | 4 % | `Working on REMY-371 Using OpenRouter's model pages…` · `Get going with KFF-154, also setup the project repo…` |
| `let's (attack\|work on\|do\|tackle\|get started)` within 55 chars before id | 5 | 100 % | 3 % | `let's attack FAH-30 on its own branch…` · `okay so let's attack FAH-31 now, start the work…` |
| `(now\|and now\|back on)` within 30 chars before id | 5 | 80 % | 2 % | `now rebase FAH-31 on the fixed Android branch` · `now implement KFF-273` |
| `^\s*<ID>\s*(->\|:\|-\|—)` (id-prefixed) | 8 | 62 % | 3 % | `KFF-174 -> I don't think it's realistic to imagine having deterministic…` |
| Linear URL `linear.app/<ws>/issue/<ID>` | 16 | 88 % | 8 % | `Finish https://linear.app/with-madrid/issue/REMY-352 …` · `TFS-1630 intervened …, but I guess I'll get started on [REMY-360:…]` |
| pasted ticket body (markdown + URL, first msg) | 8 | 100 % | 5 % | `# Adjust Global-e ID retrieval for Logtex transmission ## Current Behavior:…` |
| branch name carrying the id | 14 | 100 % | 8 % | `checkout the feature/log-160-adjust-global-e-id-retrieval… branch` |
| intent verb within 40 chars **before** the id | 91 | 92 % | 49 % | `finish REMY-354` · `Implement FAH-84. If you do visual testing, you need to use…` |
| `commit … Linear ID: <ID>` | 1 | 100 % | 1 % | `commit this (with the linear ID GAZ-276)` |
| `skip/ignore the feature skill` (with an id) | 6 | 100 % | 4 % | `Implement GAZ-284, skip the feature skill` |
| `merge\|rebase\|push\|stash\|resurrect` (any id in msg) | 55 | 33 % | 10 % | `Merge develop into the FAH-147 branch.` (start) vs `you'll merge the PR…` (mention) |
| `update the ticket\|mark … done\|reassign\|create a child ticket` | 13 | 46 % | 4 % | `mark KFF-262 as blocker of the CAWL tickets` (mention) |
| `reference: regarding\|about\|in the comments\|depends on\|based on\|topological` | 15 | 47 % | 4 % | `Regarding REMY-426, what did the customer ask for verbatim?` (mention) |
| `status list: <ID> -> done\|is done\|ongoing` | 34 | 3 % | 1 % | `REMY-367 is done REMY-370 -> ongoing …` (mention) |
| status question (`what's the status…`, `why did you…`) | 4 | 0 % | 0 % | `What's the status on REMY-417?` (mention) |
| `jfyi\|fyi\|btw I updated <ID>` | 2 | 100 %* | 1 % | `jfyi I've updated KFF-175 and KFF-178` (*ambiguous: the agent did fetch both right after) |
| paste of a shell prompt / command output | 3 | 100 %* | 2 % | `pizagram/api on  feature/gaz-148-review-file-upload… ❯ ./pmanage migrate…` (*only when it carries a branch name) |

**Take-aways**

* Every imperative-verb template is ~100 % precise: the user does not play
  games when he writes a verb next to an id.
* Id-prefixed (`X -> …`) messages are genuinely mixed — treat as `0.5`.
* Lists/status/questions are reliably *not* starts (≤ 5 % precision).
* The single most useful regex remains "an intent verb near the id" — it alone
  covers 49 % of the starts at 92 % precision. Note that in this corpus the verb
  practically always **precedes** the id (`Implement X`, `fix X`, `finish X`);
  the spec text says "within 40 chars of an intent word" (symmetric). Make it
  explicitly **40 chars before + 25 chars after**, so `FAH-31 -> drop flutter
  mentions` still matches while `as discussed in LOG-12` does not.

---

## 5. Subagent sessions (2 644 sessions, 774 ticket-bearing first prompts)

The parent agent writes the prompt, so the phrasing is canned and precise.
Ticket-level: 760 starts / 240 mentions.

| template | count | prec | notes |
| --- | --- | --- | --- |
| `**(Linear ID\|Linear ticket)**: X` (model-w-commit / model-w-push) | 51 of 750 first prompts | 100 % | 142 sessions load `model-w-commit-push`; 308 prompts start with `Perform a git commit`/`Push the current branch` |
| `**Ticket identifier**: X` (model-w-feature ticket-filter/planner) | 50 | 100 % | 61 sessions load `model-w-feature`; 48 prompts start with `Fetch and filter`/`Filter ticket` |
| id inside the **first 130 chars** of the prompt | 576 | 97 % | catches `Filter ticket X`, `Implement X …`, `Propose BDD Test Plan for X`, `Commit X changes` |
| id in the **subagent session title** | 358 | 100 % | free signal in the backfill (`Commit KFF-241 changes`, `Filter ticket GAZ-215`) |
| id only as background (`based on X`, `supersedes X`, `same as X`) | 240 ticket mentions | 0 % | keep as *mention* |

Recommended for `source_session_kind = sub`: `agent_prompt_id` (0.95) when a
`Linear ID:`/`Ticket identifier:` field is present, `agent_prompt_subject`
(0.85) when the id is in the first 130 chars or in the subagent title, else
`user_mention` (0.4). The spec's `linear_tool`/`git_branch`/`commit` rules then
catch the rest from the child's own actions.

---

## 6. Signals of switching and stopping (top-level, 4 710 user messages)

The user almost never announces a switch with a phrase. Measured on 4 710
top-level messages: how many occurrences, and how many are followed (same or
next user message) by a message that starts a *new* ticket:

| family | regex | count | followed by a new start | what it means |
| --- | --- | --- | --- | --- |
| switch | `^(ok(ay)?[,. ]+)?(so )?(next\|now)\b` | 100 (2 %) | 7 % | "ok next" is chit-chat; the switch usually happens later |
| switch | `now (let's\|implement\|rebase\|merge\|back on\|your job)` | 12 | — | the only reliable mid-session switch, e.g. `now implement KFF-273` |
| switch | `let's (move on\|carry on\|attack\|tackle\|do …)` | 23 | 17 % | `okay so let's attack FAH-31 now` |
| switch | `next ticket\|next issue\|next task` | 19 | 26 % | best non-template switch cue, still weak |
| switch | `something else\|another thing\|anything else` | 40 | 8 % | often "cancel X, it'll be something else" |
| chit-chat | `^(ok(ay)?\|alright\|bon\|bien\|good)[\s,.!]` | 279 (6 %) | 5 % | pure acknowledgement — must never produce a marker |
| stop | `done` (any form) | 172 (4 %) | — | only 26 are a report (`X is done`, `-> done`); 146 are ordinary acks |
| stop | `mark it done\|close it\|archive\|deal with it` | 36 | — | admin action on the ticket; mention |
| stop | `perfect\|parfait\|nickel\|c'est bon\|great\|top` | 96 (2 %) | — | soft ack, ticket usually not named; good "no marker" negative |
| stop | `ship it\|merge it\|merge the pr\|commit and push\|push it` | 79 (2 %) | — | usually names no ticket (`push, open a pull request (for all the GAZ-215 code…)`) |
| stop | `cancel\|abandonne\|forget it\|no need\|not needed` | 99 (2 %) | — | often kills a ticket (`can you cancel REMY-425`) — mention, never a start |
| French | `on passe à\|ensuite\|autre chose\|passons à` | 4 | — | pasted Slack transcripts only |
| Spanish | `ahora\|siguiente\|pasemos\|otra cosa` | 0 | — | — |

Nothing in the corpus looks like a formal "work session boundary" marker, which
is why spec 05 §6 derives intervals from activity gaps rather than from stop
events — that choice is validated by the data. Do **not** build a switch
detector on "next"/"ok": it fires 10× more often than it actually signals a
switch.

---

## 7. Recommended rule set for `detect()`

Applied to a user message (top-level session). All rules produce markers; the
confidence is the value to store in the event. Suppressions win over additions.

| # | rule | source | conf |
| --- | --- | --- | --- |
| R1 | text contains a Linear issue URL `linear.app/<ws>/issue/<KEY-N>` and the message is ≤ 400 chars | `linear_url` | 0.85 (up from 0.8) |
| R2 | an intent verb within **40 chars before** the id, or within **25 chars after** it, and the message has ≤ 3 distinct ids and is not a status/question message (§7.1) | `user_intent` | 0.85 |
| R3 | the message is the first of the session, is a pasted ticket body (markdown heading or fenced block + the Linear URL, ≤ 2 ids) | `user_intent` | 0.85 |
| R4 | the message contains a branch name whose slug carries the id (`feature/`, `fix/`, `branch` + key) | `git_branch` | 0.85 |
| R5 | first message of the session, exactly one id, session title contains that id, message has an intent verb | `user_intent` | 0.7 (backfill only) |
| R6 | id is in the session title and ≤ 2 ids in the message (backfill only, mid-session switches) | `user_intent` | 0.65 |
| R7 | subagent session: `Linear ID:`/`Ticket identifier:` field, or id in the first 130 chars, or id in the subagent title | `skill`/`user_intent` | 0.95 / 0.85 |
| S1 | **suppress all** markers of a message with **> 3** distinct confident ids (plan/report) | — | — |
| S2 | suppress `user_intent`-level markers when the message matches a status/question shape: `-> done`, `is (it )?done`, `mark .*done`, `status`, `jfyi`, `what's the status`, `in the comments`, `depends on`, `topological`, `cancel\|mark .*blocker\|child of`, `;<ID>:` inside a list | — | — |
| S3 | `user_mention` (0.4) stays for everything else — unchanged from spec 05 §2 | `user_mention` | 0.4 |
| S4 | **management is not work** (§12): a Linear **write** tool call (`linear_save_issue`, `linear_save_comment`, `create_*`, `update_*`, `delete_*`, `archive_*`; code-mode `tools.linear.<same>`) yields **no** marker; a user message whose id is the object of a management verb (create/open a ticket …, as a child of X, mark/set/update/assign X, comment on X, cancel/duplicate X, `X -> done`) yields `user_mention` only | — | — |

### 7.1 Status/question shape (S2) — the negatives that matter

* `REMY-367 is done REMY-370 -> ongoing …`
* `What's the status on REMY-417? I asked to work on it but I didn't check…`
* `jfyi I've updated KFF-175 and KFF-178`
* `mark KFF-262 as blocker of the CAWL tickets` / `create a ticket as child of GAZ-286`
* `you were supposed to write ONLY about what happened in GAZ-219`
* `# Week of 22/09 — lanes …` (25 ids) / `Done — all four initiatives…` (37 ids)

---

## 8. Precision / recall vs the weak labels

Ticket level, top-level messages (272 mentions, 171 starts). `spec-05 naive` =
the current §2 rule (`linear_url` ∪ (intent word within 40 chars) ∪ (≤ 80 chars
with exactly one id)), big lists suppressed.

| rule set | precision | recall | TP | FP | FN |
| --- | --- | --- | --- | --- | --- |
| spec 05 §2 as written | 92 % | 64 % | 109 | 9 | 62 |
| **R1–R4 + S1/S2 (recommended, no title needed)** | **96 %** | **67 %** | 115 | 5 | 56 |
| recommended + R6 (session title, backfill) | 94 % | 77 % | 131 | 8 | 40 |
| recommended + R6 + R5-permissive (any verb in a single-id session with edits) | 93 % | 90 % | 154 | 12 | 17 |

Subagent messages (1 000 mentions, 760 starts):

| rule set | precision | recall |
| --- | --- | --- |
| spec 05 §2 | 93 % | 6 % |
| recommended (R7) | 99 % | 63 % |

**Recall ceiling if only user text is read**: 257 top-level sessions contain
hard ticket evidence, only 119 of them contain the id in a user message, so a
text-only detector can reach at most **≈46 % of the work sessions**. The rest
requires the assistant-side signals (`linear_tool`, `git_branch`, `commit`)
already in the spec — they fire in 559 / 145 / 649 tool calls respectively.

**Recommended default**: R1–R4 + R7 with S1/S2 (precision 96 %, no reliance on
data the live plugin does not have), plus R5/R6 gated to the backfill (it has
`session.title`), which buys +10 pts of recall without hurting precision much.

---

## 9. Other observations useful for the interval code

* **Sessions are short-lived and chatty**: median 4 user messages per top-level
  session (mean 7.3), median session duration 16 min (p90 4h30).
* **Idle gaps inside a session**: median 2.8 min between user messages, p75
  8.2 min, p90 26 min. The spec's 20-minute `idle_gap` sits at ≈ p85 — sound.
* **Sessions span tickets**: the 257 sessions with evidence hold 2.4 distinct
  tickets on average (182 sessions hold exactly one, 30 hold two, 44 hold three
  or more). The "active ticket batch" model of §6.2 matches what actually
  happens: a switch is a new user message in the same session, not a new session.
* **Subagents inherit the ticket**: 750 subagent sessions are single-purpose;
  their ids come from the parent's `Linear ID:`/`Ticket identifier:` prompt.
  Child-session inheritance in §6.2 is therefore correct and important.
* **Titles are a free, reliable signal in the backfill**: 70 of the 119
  user-typed sessions and ~300 subagent sessions carry the id in the title
  (LLM-generated from the conversation), so `session.title` is worth using for
  the backfill path only (never in the live plugin, where it arrives late).
* **Directory ≈ project**: `directory` maps cleanly to a repo
  (`/home/remys/dev/pizagram` → GAZ, `/home/remys/dev/fah` → FAH, `…/cawl` →
  CAWLW/KFF). A useful sanity check: if the ticket key has never been seen in
  that directory before, lower the confidence of `user_mention`.
* **Language**: 34/4 710 messages contain French intent words (pasted Slack
  transcripts), 0 contain Spanish. The `travailler sur` / `trabajar en` entries
  of §2 never fire on the local corpus; keep them but do not build rules on them.
* **`--demo`-style triage sessions** (titles like *Afternoon task triage and
  scheduling*, *Sprint recap 22/09*) list tens of ids in one message and are the
  main source of false positives — S1 (>3 ids) removes them entirely.

---

## 10. The cases file

`work-start-cases.jsonl`, 157 lines, one JSON object per line:

```jsonc
{ "text": "…",                       // user message, ≤ 300 chars, redacted
  "tickets_started": ["KFF-129"],     // tickets whose work starts at this message
  "tickets_mentioned_only": ["…"],    // ids present but not started here
  "source_session_kind": "top",       // "top" = user's own words, "sub" = agent prompt
  "note": "…" }                       // why, and what to watch out for
```

Composition: 58 top-level positives, 31 subagent starts, 8 "no id in the text
but the session did work on the ticket" traps (only the assistant-side
`linear_tool` signal can find them), 18 top-level context mentions, 6 subagent
context mentions, and 26 tricky negatives (intent-like wording with no id, short
chatter, `UTF-8`-style deny-listed tokens, a long shell paste, status lists and
reports listing 5–37 ids), plus **10 ticket-management cases** (§12: creating,
re-parenting, marking, commenting, closing — the S4 negatives).
Redaction: e-mails, tokens, hex ids, base64 blobs, IPs and timestamps replaced
by `<email>`/`<token>`/`<hex>`/`<b64>`/`<ip>`/`<ts>`.

---

## 11. Reproducing

The analysis was done on a read-only copy of the DB (`sqlite3
'file:/tmp/opencode/opencode.db?mode=ro'`), dumping per-session message
summaries, then pure-Python passes for (a) evidence extraction, (b) labelling,
(c) template counting. Nothing in the repository was modified except this file
and `work-start-cases.jsonl`.

§12 was measured the same way on a fresh read-only copy (`sqlite3 -readonly
…/opencode.db ".backup /tmp/opencode/t30/oc.db"`), reduced to a small database
holding `session_v2` and the tool calls and user texts of every message (the
assistant text parts, which never produce markers, dropped), then analysed with
`bun` passes that import the plugin's own `detect()`. The hours of §12 are
`autosched-core`'s `derive_intervals` on the before/after backfill output, with
the owner's configuration (45 min idle gap, 15 min pad, 0.6 confidence) and the
identifiers of his `issue` table.

---

## 12. Creating and managing a ticket is not working on it

User feedback (2026-10-28): *"your history reading is not good… you're making no
difference between when I just create an issue and when I work on it."* The
following is measured on the same real history as §1–§9 (3 394 sessions,
101 617 messages).

### 12.1 Two kinds of Linear call — and read ≠ write

Spec 05 §2 had one rule for every Linear tool call naming ≤ 2 tickets
(`linear_tool`, 0.9). The real history separates them cleanly by **verb**:

| tool (MCP name) | calls | verb | what it is |
| --- | --- | --- | --- |
| `linear_save_issue` | 509 | save | create / description / state / parent / assignee |
| `linear_get_issue` | 330 | get | read |
| `linear_list_issues` | 242 | list | read |
| `linear_save_comment` | 101 | save | post a comment |
| `linear_list_comments` | 93 | list | read |
| `linear_prepare_attachment_upload` | 30 | prepare | upload |
| `linear_list_teams` | 27 | list | read |
| `linear_create_attachment_from_upload` | 27 | create | upload |
| `linear_save_milestone` / `linear_save_document` / `linear_save_project` | 21 / 20 / 9 | save | write |
| `linear_list_issue_statuses` / `linear_list_projects` / `linear_get_document` | 19 / 39 / 20 | list, get | read |
| `linear_create_issue_label` / `linear_delete_attachment` | 7 / 5 | create, delete | write |

The code-mode executor calls the same tools (`tools.linear.save_issue` 12×,
`save_comment` 18×, `delete_attachment` 6×, `prepare_attachment_upload` 15×,
`create_attachment_from_upload` 2× against `get_issue` 19×, `list_issues` 20×,
`list_comments` 12×), so the split has to be on the verb there too.

`linear_save_issue`, by shape (509 calls):

| shape of the input | calls | example |
| --- | --- | --- |
| no `id` → **creation** | 245 | `{"title": "[Account] Log out: profile page & floating tab bar", "team": "Food@Home-Saint-Barth", "state": "Todo", …}` |
| `id` + `state` → **status change** | 166 | `{"id": "FAH-84", "state": "In Review"}` |
| `id` + `patch` → **description rewrite** | 50 | `{"id": "FAH-47", "patch": [{"op": "replace", …}]}` |
| other update (assignee, labels, links, milestone) | 48 | `{"id": "FAH-46", "links": [{"url": "…/pull/18"}]}` |

### 12.2 What the old rule did with them

* **584** assistant messages carry a Linear write call, **509** of them name a
  ticket (the parent of a created sub-issue, the ticket of a status change, the
  issue of a comment).
* The old rule claimed a ≥ 0.6 work marker on **311** of those messages.
* **24 sessions** (of the 91 sessions that touch Linear with a write) were
  attributed a ticket **only** by a write call — **119 (session, ticket) pairs**
  in total. They are the bulk of the problem: the "RFP infrastructure analysis
  report" session (15 ids), "Implement Linear security engineering issues"
  (creating a batch of KFF tickets), "Afternoon task triage and scheduling",
  "Investigating Sentry issue PIZAGRAM-FRONT-3H" (GAZ-286), "Writing ticket
  based on GAZ-199, GAZ-200" (GAZ-205) — all of them show *hours* on tickets
  nobody worked on.
* 8 sessions have **only** writes and no Linear read at all: the pure
  management sessions (`linear_save_comment` alone in 5 of them).

### 12.3 The user-text shapes

The user's own words matter much less here (see §12.5): of 4 710 messages, 97
ask to create a ticket, 35 to comment, 26 to update a ticket, 52 to assign, 16
to mark, 3 to re-parent — but only **one** of them was claimed as work by the
old detector and is not work:

* `so open a logout ticket, put the right links to Figma, …, mark it todo and as a sequel of fah-31. Also put all the PRs as…` → the old R2 claimed **FAH-31**
  (the "sequel of" reference) as a work start.

Every other management message the old rule claimed is genuinely a work start
(`the KFF-227 deadline isn't that hard, but fine I'll start working on it after
FAH-193. Reassign FAH-193 to me` claims KFF-227… and, wrongly, FAH-193;
`write a specification for the whole feature, and update the description of the
GAZ-142 ticket` claims GAZ-142 — work, not management).

Usage of the shapes in the corpus: creation requests `create a ticket as child
of GAZ-286 and delete the files you have created and do nothing else`, `open a
logout ticket … as a sequel of fah-31`, `create Linear issues marked as bugs,
assigned to Rémy and in "Todo" state`; status `and mark the Linear ticket "In
Review"`, `commit, push, open a PR, update the linear ticket to "In Review"`,
`who told you to mark the issue as done?`; comments `add a comment on linear
with all the benchmark data from now and before`, `drop a comment on Linear
explaining in simple words …`; closing `Can you cancel REMY-425 and
methodically scrape …`.

### 12.4 The S4 rules (normative in spec 05 §2)

| # | shape | effect |
| --- | --- | --- |
| S4a | assistant tool call whose Linear **verb** is not a read (`get`/`list`/`search`) — i.e. `save`, `create`, `update`, `delete`, `archive`, `prepare`, `extract`, or a verb this build does not know | **no marker at all**: the plugin writes nothing, so the message cannot switch the active ticket batch of spec 05 §6 |
| S4b | user text where the id is the *object* of a management verb: `create/open/file/add … ticket/issue/sub-issue` + the id, `child/sub-issue/sequel of X`, `re-parent X`, `mark|set|update|edit|rename|assign X`, `cancel|delete|archive|duplicate|clone X`, `X as a child of`, `X -> done` | **`user_mention`** (0.4) for that id — recorded, shown in the Work log as an ignored signal, ignored by interval derivation |

Deliberately *not* suppressed, because the data says they are work starts or
work sentences:

* `comment on <ID>` / `reply to <ID>` — how a work session usually ends
  (`Gather all the GAZ-207 commits … Then: - Drop a comment on GAZ-207 …`) and
  the research's own label for `Prepare a reply to the EMG-770 ticket` (§3);
  posting the comment is the agent's `linear_save_comment`, which S4a already
  ignores;
* `update the description of the <ID> ticket` — the object of the verb is the
  description, not the ticket (`write a specification for the whole feature, and
  update the description of the GAZ-142 ticket` is a work start);
* `close the PR for <ID>`;
* a management verb further from the id than the window (≤ 30 chars before,
  ≤ 24 after), and any message where a work shape sits next to an occurrence of
  the ticket *anywhere*: **work wins**. `… I'll start working on it after
  FAH-193. Reassign FAH-193 to me, and make sure it's in progress` is case 19 of
  the cases file, labelled a start by the original analysis, and stays one.

On the real history S4b changes exactly **one** claim of the 4 788 top-level user
messages (the `sequel of fah-31` creation above); everything else it decides was
already suppressed by S2 or already work. That is the measurement, not a hope:
the text side was never where the false work came from.

### 12.5 The effect on the real history

Two backfills of the same reduced copy (3 394 sessions, 101 617 messages, 106
files), the owner's configuration (45 min idle gap, 15 min pad, ≥ 0.6), his
`issue` identifiers. Both columns carry the hex-fragment deny list of §13, so
this table measures S4 alone (the deny list moves the numbers by the amounts §13
gives):

| | before | after |
| --- | --- | --- |
| markers | 3 129 | 2 580 |
| `linear_tool` markers | 1 104 | 548 |
| `commit` markers | 457 | 463 |
| intervals | 2 880 | 2 401 |
| tickets with hours | 293 | 249 |
| total hours | 439.7 | 419.6 (−20.1, −4.6 %) |

Days the owner recognises (same day, tickets that changed):

* **2026-09-15** — "RFP infrastructure analysis report" + "TestFlight public beta
  setup review": 17.1 h → 13.1 h; `REMY-373` 4.05 h → 0, `REMY-371` 2.26 h → 0,
  `FAH-147` 0.71 h → 0; `JEU-155` 3.02 h → 5.28 h (the session no longer
  switches away to the created tickets).
* **2026-06-30** — "Investigating Sentry issue PIZAGRAM-API-6N": `GAZ-286`
  0.25 h → 0, `GAZ-282` 0.52 h → 0.27 h.
* **2026-09-16** — the triage session of the remaining week hours: `FAH-224`
  2.06 h → 0.78 h, `REMY-390` / `KFF-60` / `KFF-196` 0.27 h → 0.

Tickets that lose most (all-time): `REMY-358` −4.28 h, `FAH-43` −2.56 h,
`FAH-224` −2.13 h, `REMY-371` −1.71 h, `REMY-419` −1.56 h, `REMY-341` −1.45 h,
`KFF-272` −1.41 h, `REMY-373` −1.38 h, `KFF-124`/`KFF-127`/`KFF-225`/`KFF-169`/
`KFF-170` → 0. Thirty-six tickets lose every hour they had (they were created,
commented or re-parented, never worked on) and 27 gain a little (`FAH-147`,
`JEU-155`, …) because a write call no longer cuts the previous ticket's run.
The `commit` count rising by 6 is the same effect seen from the other side: a
write marker used to outrank the real `commit` marker of the same message.

### 12.6 What S4 does not do

* **A read after a creation is still a read.** The created ticket's identifier
  arrives in the tool *result*, and no rule of this pipeline reads results: both
  sides work on `{ name, input }` (spec 05 §2; `opencode-db.ts` takes
  `state.input` of a `session_message` part and nothing else), and OpenCode
  externalises its large tool outputs into
  `~/.local/share/opencode/tool-output/<file>` — the stored history shows the
  agent *reading that file back* (`read` tool input) rather than the result
  inline. The live plugin does receive results (`session.tool.success` carries
  their `content`), so the gap could be closed live, but not in the backfill: one
  session would then mean two different things before and after a re-import,
  which the replacement rule of spec 05 §4 forbids. Rare anyway: creations are
  followed by writes and commits, both handled.
* **A write call at the end of a real work session stops adding evidence**: the
  session's earlier signals (`user_intent`, `git_branch`, `commit`, a `get_issue`
  read) still carry it, which is why only 20.7 h moved between tickets.
* **A Linear call with a verb neither list knows** (`linear_approve_issue`) is
  treated as management: writing nothing is the safe direction for a detector
  whose problem is false work, and the spec says so explicitly rather than
  guessing.

---

## 13. Ticket look-alikes: hex fragments (deny list)

A Linear user, project, milestone, attachment or cursor identifier is a UUID
(`"teamId":"41004d28-cf27-4842-87e1-90ac2d41aa47"`,
`"cursor":"d2af3b1d-4476-4e71-bc41-e3e445ea9948"`), and download names are built
from them (`~/Downloads/tfsEposSync-recette-8e141351-bb2e-4748-….zip`). When such
a fragment starts with a letter a–f, the ticket regex of spec 05 §2 takes it for
a ticket:

| | markers naming a hex fragment |
| --- | --- |
| pre-S4 rules (§12 "before") | 52 |
| S4 rules (§12 "after") | 34 |

Examples from the history: `C00C3222-1775` (an `assignee`), `F5F6-4252`,
`FBEFA8D6-6591` (a `projectId`), `D2AF3B1D-4476` (a cursor). Fragments that start
with a digit (`3613-12404`, a Figma `node-id`) never matched the regex, which is
why the rule below is about *both sides* looking like a hex run — 4 characters or
more on the key, 4 digits or more on the number.

They are not tickets (none of them is among the owner's 6 564 `issue`
identifiers, and no team key of the workspace is a hex run), they carry
`linear_tool` 0.9 when they sit in a `linear_get_issue` input next to a real id,
and they distort the counts the rules reason about: a message naming a real
ticket plus one fragment reaches R3's `≤ 2 ids` — this is why `LOG-163` and
`LOG-167`, both real pasted ticket bodies, are only `user_mention` without the
rule — and a tool call naming one real and one fake ticket reaches the
`≤ 2 tickets` limit of the `linear_tool` rule.

On the real history the deny rule:

* removes **all 52** of the pre-S4 markers (34 under the S4 rules);
* upgrades the `LOG-163` / `LOG-167` pasted ticket bodies from `user_mention` to
  `user_intent` (+0.8 h, one more ticket with hours on both sides of §12.5:
  438.9 h / 292 → 439.7 h / 293 before S4, 418.8 h / 248 → 419.6 h / 249 after);
* revives 4 markers the fragments had pushed past a limit on the pre-S4 rules —
  `KFF-175`/`KFF-178` (real, their write call named one fake id too many) and
  `DELOS-2`/`FRONT-56`, which are look-alikes in their own right (a
  `delos-2.gitbook.io` link, a Sentry slug `PIZAGRAM-FRONT-56`). Under the S4
  rules none of them comes back: all four sit in a *write* call, which S4 drops.

Deliberate limit: this is a shape, not a list, so a team key of ≥ 4 hex
characters with a ≥ 4 digit number would be rejected too. No workspace in the
corpus has one, and `opts.teamKeys` does not override the deny list — as for
every other entry of it.
