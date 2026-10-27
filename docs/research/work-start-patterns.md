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

`work-start-cases.jsonl`, 147 lines, one JSON object per line:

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
reports listing 5–37 ids).
Redaction: e-mails, tokens, hex ids, base64 blobs, IPs and timestamps replaced
by `<email>`/`<token>`/`<hex>`/`<b64>`/`<ip>`/`<ts>`.

---

## 11. Reproducing

The analysis was done on a read-only copy of the DB (`sqlite3
'file:/tmp/opencode/opencode.db?mode=ro'`), dumping per-session message
summaries, then pure-Python passes for (a) evidence extraction, (b) labelling,
(c) template counting. Nothing in the repository was modified except this file
and `work-start-cases.jsonl`.
