# Autosched — user guide

Task-oriented notes on the pages, the rules behind the suggestions, the time
attribution and the export. The specs in `docs/spec/` remain the source of
truth; this guide explains what they mean in practice.

## The window

- **Sidebar**: Triage (with its real count), Work buckets, Scheduling, Work log,
  Activity (badge = failures you have not looked at yet). `Ctrl+1` … `Ctrl+5`.
- **Title bar**: *Sync now* (Linear sync + work-report ingestion, now),
  *Export to Everhour…* (only while an Everhour account is configured),
  *Settings…* (`Ctrl+,`).
- **Status panel** (bottom of the sidebar): one row per background job — one per
  Linear account, Work reports, Backup, Estimates, Everhour (when configured).
  A row shows a dot, its label and the time of its last success; clicking it
  opens Activity filtered on that job. A row that says *not configured* is a
  link to the Settings section that would configure it.
- Closing every window quits the app. The database is the only state.

## Triage

Everything of yours that is **not in the system yet**: an open ticket (or the
root of a work sequence) that is created by or assigned to you and is neither in
a bucket nor discarded. Sorted by priority, then due date, then most recent.
New tickets land here after every Linear sync (every 5 minutes).

- **Assign to bucket…** (`a`, or the button): a searchable list of bucket paths
  plus *Root*. The ticket's sequence is inserted into that bucket's queue **by
  priority** (see *Work buckets*) and the row disappears. The picker keeps the
  filter you typed, so assigning several tickets to one bucket is one search.
- **Discard** (`d`): the sequence leaves Triage. A notification offers **Undo**
  for 8 seconds; *Assign to bucket…* offers the same Undo, which takes the
  placement away and puts the ticket back here.
- ↑/↓ move the selection; the details pane shows the ticket, its Linear project,
  the description rendered as markdown, and the flattened sequence (head
  highlighted).
- **Mark done** / **Mark canceled** on the selected ticket — a plain command when
  the team has a single state of that type, a menu of them when it has several
  (Done, In Production, Merged…), in Linear's own order. Undoable; failures are
  shown, never swallowed.
- **Locate in buckets** appears when the ticket is placed: it switches to Work
  buckets and reveals its row. A ticket in no bucket has no row to show, and the
  app says so instead of switching pages.
- **Show discarded** lists the discarded sequences with **Restore**.

## Work buckets

An explorer-like tree. The bucket tree is your structure; the **work sequence**
is the unit that gets placed and scheduled: a root issue plus all its
descendants, flattened. Placing a sub-issue places its whole sequence.

- A bucket has a **weight** (`0`–`1000`, default `10`) and holds buckets and
  sequences. **Weight `0` kills the bucket**: it and everything under it leave
  the schedule (dimmed, with a `killed` tag).
- The tree shows a bucket's weight badge (`×10`), a sequence's identifier and
  title, its **head** (the next actionable leaf — a sequence with no head is
  *idle* and never scheduled), the Linear project, and a `Hard` badge for a hard
  deadline.
- Header **New bucket** creates one inside the selected bucket (or Root), with
  its name ready to edit. Right-click a row: *New sub-bucket* (and *Rename* /
  *Delete…* on a bucket — its children move up to its parent, the sequences in it
  go back to Triage), and *Move to triage* on a sequence.
- The inspector edits the bucket's name and weight (`0 kills this bucket`) and
  shows counts, total remaining estimate and hours worked in the last 14 days;
  for a sequence it shows the ticket, its estimate, per-member worked time and
  its deadline and urgency.

### Queue order

The children of a bucket — sub-buckets and sequences, one shared order — are
listed in the order Scheduling visits them. **This is your queue, independent of
Linear priority.**

- Drag a row **between** two siblings to reorder: dropping on the upper or lower
  quarter of a row inserts before/after it, with an insertion line. `Alt+↑` /
  `Alt+↓` move the selected row one place.
- The new order is saved immediately and Scheduling recomputes.
- Dropping a sequence **on** a bucket row (or "Root") moves it inside, where it
  is inserted **by priority**, not appended: just before the first sibling
  sequence whose priority is lower than its own, after all of them if there is
  none — Urgent near the top of the queue, none-priority at the bottom, equal
  priorities in arrival order. Dropping *between* two rows uses that exact spot.
  Child buckets are ignored for that comparison.
- A bucket cannot be dropped into itself or one of its descendants.

## Scheduling

The list answers *what next*, and why.

| Strategy | Emphasises |
| --- | --- |
| **Balanced** (default) | priority, urgency and history equally |
| **Deadline first** | deadlines (urgency squared), strong propagation from sub-buckets |
| **Overlooked first** | history (what you have not touched in 14 days), 60 days lookback |
| **Priority first** | Linear priority squared |
| **Quick wins** | small heads (1.5 h slices) |
| **Custom** | your own copy: editing any value in *Tune* switches to it |

Each row shows its rank, the ticket, its bucket path, its slice (the hours this
suggestion would take, at most the strategy's max slice), the cumulative start
(`+4h` into the simulated work), reason tags (*Hard deadline*, *Deadline*,
*Overlooked*, *Urgent*, *Quick win*) and the weight. A ticket the simulation
comes back to shows `(cont.)`.

**Deadlines.** Every due date counts as a soft deadline (the closer it gets, the
higher the urgency). A ticket carrying the **hard deadline label** (Settings ›
Scheduling, default `Hard Deadline`) has a *strict* constraint, and that
constraint covers **only that ticket and its sub-issues** — not its siblings,
even in the same work sequence. Its due date is treated as nearly infeasible as
the remaining work approaches the focus hours left, and its urgency climbs to
the maximum when it no longer fits. Anything that *blocks* a hard-deadlined
ticket — directly or through another blocker — is hard with the same date and
is lined up **before** what it blocks (a ticket that only blocks a promise is
tagged `Blocks hard`, not `Hard deadline`). When the normal plan would miss the
date, the whole promise (carrier, its sub-issues and its blockers) is served
**first**, ahead of everything else, so the date is kept; a ticket that is
merely in front of it in the queue does not dilute it. The label shows as
`Hard deadline` on the row and `Hard` on ticket rows elsewhere. The hours a
deadline leaves you come from Settings › **Work hours** (working days, start,
end, and the fraction lost to meetings), so a weekend or a short week raises
urgency instead of hiding it.

**How the pick is made.** A nested *surplus round robin* walks the tree: every
round visits a bucket's active children **in queue order**, each gets a quantum
proportional to its weight (a bucket's weight is inflated by the urgency of what
is under it), and a child that has been over-served against its fair share starts
with a positive surplus, so it emits less — or nothing — until the others catch
up. That is the *overlooked* signal from your history. A sequence emits its
current head; when the head's slice is consumed the simulation advances to the
sequence's next head, and a sequence with nothing left leaves the rotation.
Suggestions stop at 25 packets or 40 simulated hours. Weights therefore decide
**how much** each child gets, not the order in which it is visited.

**Top pick per strategy** (the pane left of the list) shows the ticket each
strategy would put first, with the strategies that agree grouped in one card
(`Balanced · Deadline first · Priority first → …`). Your current strategy's card
is highlighted; clicking a card selects that ticket's row (switching strategy
only when the ticket is not in the current list). Below ≈1240 px of window width
it opens as a slim rail instead; the button in its header collapses and reopens
it either way.

The **explanation panel** of the selected row gives the weight breakdown
(`P^α`, `U^β`, `S`, the bucket weights along the path, the initial surplus), the
deadline math (available focus hours vs remaining), and **Open in Linear** /
**Locate in buckets**. A **Working now** banner appears when an interval for a
ticket ended less than 10 minutes ago. When nothing is schedulable the page says
which reason applies: nothing is placed, everything placed is idle, everything
sits in a killed bucket, or every ticket is snoozed until the next morning.

## Snoozing a ticket

**Snooze** (`z`, the moon item in the context menu, or the button in the
details/inspector/explanation panel) defers the selected ticket until the next
working morning of your **Work hours** — during the day that is tomorrow's
start, before it it is today's, and from Friday night it is Monday's. While the
snooze is in force the ticket is not suggested by Scheduling and is not counted
as remaining work (nor inside a hard-deadline promise); its rows and details
carry a `snoozed until <Day HH:MM>` tag. It is **not** closed: it stays in
Triage (or its bucket), it still blocks what it blocks, and Linear is not
touched. The same control says **Unsnooze** while it is in force, and both
directions offer **Undo**. When the morning comes the ticket returns on its own
with the next refresh of the page.

## Marking tickets done or canceled

Both quick actions send Linear an `issueUpdate` with the target state of the
issue's team, and the cache is updated from Linear's own answer — so the ticket
leaves Triage, or its sequence's head advances, as soon as the write lands. It
is the only write Autosched ever makes to Linear. *Undo* restores the previous
state.

## Work log

The time the pipeline detected, so you can trust it or question it.

- **Header**: date range (default this week; presets *This week*, *Last week*,
  *This month*, *Last month*, or pick your own), a machine filter, and a ticket
  search.
- **Totals** are **wall clock**: the time that actually passed. When two tickets
  ran in parallel the day's attributed sum (each ticket credited its own time) is
  larger, and it is shown muted *beside* the wall clock — it is never the page's
  first number. Each ISO week gets a strip row, one cell per day (Mon…Sun) with
  that day's wall clock, and the week's own total at the trailing edge.
- **Day list**: one card per day (its 04:00–04:00 window, the boundary of
  Settings › Everhour), its wall clock as the headline, a timeline of the day
  (one bar per ticket), then the tickets of the day with their intervals
  (`14:10–14:19, +2 more`) and the time attributed to each.
- **Ticket detail**: the intervals and the sessions they come from (machine,
  directory, session title), the **markers** that started the work (source,
  confidence, evidence, timestamp), and the report line as ranges a person reads
  (`14:10–14:14`, `23:40 – 28 Oct 00:30`).
- **Ignored signals** are collapsed under a header with the count; open it to see
  one line per signal and why it was not work. That is where a mis-detection is
  explained.
- **Copy Markdown report** (page header, when the range has work) puts the page on
  the clipboard as Markdown: the range totals, then one section per day, oldest
  first, with a table of its tickets — identifier, title, full team name, project,
  labels and the time attributed to each. A fact the cache does not hold shows as
  `—`.

### How work is detected

Every machine running OpenCode with the work-report plugin (Settings › Work
reports › *Install plugin*) captures one event per user prompt and per assistant
message, plus a **marker** whenever a message starts work on a ticket. The
plugin is public (`github.com/Xowap/autosched`): *Install plugin* only enables
it in the machine's `~/.config/opencode/opencode.json`, and OpenCode fetches and
updates it from GitHub itself — no package install, no network wait in
Autosched. The live events are uploaded to the **backup bucket**
(Settings › Backup) as one object per minute of activity — so a machine that
reaches no ssh still reports — while *Import history* keeps its rebuilt files on
the machine's own disk. The plugin also writes a small heartbeat (`plugin.json`
in that machine's reports directory) when OpenCode loads it, and refreshes it
while events flow: the *Plugin* row of Settings › Work reports reads it, so the
row says *loaded 2 min ago · v0.1.0* only when the machine really captures,
*OpenCode is not running — loaded 3 d ago · v0.1.0* when nothing is capturing
right now, and *configured, not loaded by OpenCode yet — restart OpenCode on
that machine* when it does not; it also appends *· uploaded 20 s ago* or
*· uploads failing: 403 Forbidden (3 waiting)* from the heartbeat, so the row
says whether the uploads are working.
**OpenCode discovers plugins when it starts**: enabling the plugin under a
long-running `opencode serve` changes nothing until that OpenCode is restarted.
Markers come from:

- a Linear **read** tool call (`get`/`list`/`search`) naming at most two tickets;
- a skill like `model-w-feature` with a ticket in your text;
- `git checkout`/`switch`/`worktree add` on a branch whose name carries the
  ticket, or a `git commit` whose message does;
- your own text: a Linear URL, an intent verb near the ticket ("implement
  KFF-129", "continue fixing GAZ-207"), a branch slug, or the ticket in the
  session title.

An interval starts at the marker, stays alive while the session is active, and
ends after a **20-minute idle gap** (plus a 5-minute trailing pad); a ticket
switch ends the previous run at the switch instant, and a session that is
archived or deleted closes its runs. Intervals from several sessions and machines
are unioned. The knobs (*idle gap*, *trailing pad*, *excluded directories*) are
in Settings › Work reports. History is filled in by *Import history*, which
rebuilds the reports from OpenCode's own database and re-reads them — so a
re-import replaces what an older version of the detector recorded for those
sessions. The ingestion job runs every 2 minutes and reads new report lines
incrementally.

### Uploading: the backup bucket and the backup key

The plugin does not write its live events on the machine: it uploads one object
per minute of activity to the **backup bucket** (Settings › Backup), under
`<prefix>/work-reports/<machine>/live/` (one folder per UTC hour). The app reads
them from there — no ssh entry is needed for a machine's live events. One
configuration is needed:

- **Settings › Backup** — endpoint, region and bucket (the same bucket the
  database is backed up to), and the **access key / secret key**. The plugin
  uploads with that same key: there is no separate upload key. *Install plugin*
  writes it to each machine as `~/.config/autosched/work-report-upload.json`
  (`0600` in a `0700` directory) and refuses to install — naming what is missing
  in Settings › Backup — when the endpoint, the bucket or the key is absent.

On a DigitalOcean Space, create a **limited-access Spaces key** scoped to that
bucket (Spaces cannot scope a key to a prefix) and paste it into Settings ›
Backup › *Access key* / *Secret key* — not a Full Access key. **Turn on bucket
versioning** (Spaces: bucket *Settings* ▸ *Versioning*): since the key cannot be
scoped to the `work-reports/` prefix, a key leaked from a machine where AI
agents run shell commands as your user could write over backups, and versioning
is what keeps the old versions recoverable.

A machine reachable only through **Incus** is an ordinary remote entry: its
*ssh args* are POSIX shell words, so quote the `ProxyCommand` as one word —
`-o 'ProxyCommand=incus exec chulak:opencode --project opencode -- nc
127.0.0.1 22' -o HostKeyAlias=opencode.chulak -o
StrictHostKeyChecking=accept-new` — with `ssh` set to `remy@opencode`.

### What does not count

- **Creating or managing a ticket is not working on it.** Sessions that create,
  re-parent, rename, comment on or change the status of a ticket (Linear write
  tools, or text like "create a ticket …", "make it a child of …", "mark …
  done") produce no work interval on the tickets they name.
- Sessions whose **directory is excluded** (Settings › Work reports; by default
  the Autosched repository itself, where agents mention tickets without working
  on them).
- Markers below the confidence threshold (a bare mention is 0.4), tickets that
  do not exist in Linear, and messages naming more than three distinct tickets —
  such a message lists tickets, it does not start work on them.
- An identifier two connected workspaces both claim is **ambiguous** and never
  guessed: it is listed as ignored, with the candidate accounts.

All of these are listed per ticket under *Ignored signals* with their reason.

## Estimates

An estimate (`~4h` on a ticket's row, and in the inspectors) is a prediction of
total effort, and *remaining* = `max(estimate − worked, floor)` feeds the
scheduler's urgency.

- **What is paid for**: an OpenRouter chat call per issue whose content changed
  (to extract normalised aspects) and embeddings for those aspect texts, batched
  64 at a time. Only **open** issues (to predict) and **completed** issues with
  reported work (the training labels) are ever sent — a closed issue nobody
  worked on is never sent.
- Everything is **cached** by content hash + model + prompt version, so a run
  costs nothing unless a ticket or a model changed. The section shows the cache
  stats and the model metrics of the last training.
- **Max calls per run** (default `500`, Settings › Estimation) caps the paid
  calls of one run; exceeding it stops the run with a clear message. The
  Estimation section shows the plan of the next run (`Plan: N paid calls …`);
  over budget it is flagged, not silently trimmed.
- The model is chosen automatically: with fewer than 10 labelled tickets a
  size-based **prior**, from 10 a k-nearest-neighbour model on the aspect
  embeddings, from 40 gradient-boosted trees. 5-fold CV picks the best of the
  eligible ones (n, MAE and median APE are reported in Activity).
- **Train on history** (Settings › Estimation) is the full backfill: it fetches
  the tickets named by confident markers from Linear by identifier (even ones
  that are not yours), estimates them and trains. Run *Import history* first.

## Export to Everhour

The title bar's *Export to Everhour…* opens a **preview**; nothing is posted
until you press *Export N days to Everhour*. The range (default: last week;
*This month*, *Last month* or your own) can be changed freely — the plan is
recomputed in the background.

- **Days are 04:00–04:00 local.** Work between 00:00 and 04:00 belongs to the
  previous date, so late-night work stays on the day it started. The boundary is
  Settings › Everhour (`04:00` by default).
- **Only empty days are exported**: a date with no time record in that Everhour
  account is skipped (`Already in Everhour`). The current day is never exported
  (`Today — not exported`), and a date with nothing to post shows `Nothing in
  Everhour`.
- **Time is pro-rata to the wall clock.** Inside one continuous segment (a
  maximal chain of overlapping or touching intervals, any tickets), each ticket
  gets `segment length × its own time / the sum of all tickets' time` — A
  13:00–14:00 and B 13:30–14:30 is one 1h30 segment, so 45 minutes each. Minutes
  are rounded with the largest remainder so the day still totals its wall clock;
  entries that round to 0 are dropped.
- **Only tasks that exist in Everhour** are reported. Autosched posts to the task
  Everhour's Linear integration created for the issue (`li:<linear issue id>`),
  or to a single exact match on the identifier. A ticket that is not in Everhour
  is **dropped, not redistributed**: it appears as
  `not in Everhour: KFF-272 1h0m, …`, and a date left with no entries is not
  exported.
- **Several Everhour accounts**: emptiness and task existence are checked per
  account. A ticket that several accounts hold is exported to an account only
  when you tick it next to the dropped line (default: nowhere, flagged `in
  several Everhour accounts`).
- Re-running is safe: a day that was posted is no longer empty. Every posted
  entry names itself in its comment (`autosched: <identifier>`).

![The export preview](images/everhour-preview.png)

## Troubleshooting

**Start with Activity.** It has one health card per service (last Linear sync,
machines seen and invalid lines, current backup generation, model metrics),
the list of job runs (job, trigger, duration, status, one-line summary) with
filters per job and status, and the log. Selecting a run shows its full summary
and, for a failure, the **error chain**, an actionable hint and the log lines it
emitted. The Activity badge counts failures you have not acknowledged yet;
opening the page clears it. Background failures also raise a notification with a
**Details** action that opens the run.

Common cases:

- **A status row says *not configured*** — the job has no key or setting to run
  with. Click the row: it opens the Settings section that configures it (Linear
  key, OpenRouter key, machine name, bucket credentials, Everhour key).
- **Linear sync fails with "Query too complex"** — Linear rejects a GraphQL
  query above 10 000 complexity points. The sync pages 25 issues (and 50 per
  nested connection) per request to stay well under that limit, which is how the
  error seen on a real workspace was fixed. If you meet it again after a Linear
  API change, the failed run in Activity holds Linear's own error message.
- **Estimation fails on embeddings with a provider error** — the OpenRouter
  provider for the embedding model refuses the request (a "no allowed providers"
  / policy error in the response body). Set the embedding model back to
  `openai/text-embedding-3-small` (the default, widely allowed) in Settings ›
  Estimation. The chat model can be changed the same way.
- **The keyring** — API keys are stored in the OS keyring (Secret Service) as
  items labelled `Autosched: <name>` (`linear/1`, `everhour/1`,
  `openrouter/api_key`, `backup/access_key`, `backup/secret_key`); the
  Settings
  window shows a warning band with the cause when the Secret Service is not
  reachable or locked, and no key can be read or written until it answers again.
  Keys never reach the database, the logs or a backup.
- **The Work log is empty** — install and import: Settings › Work reports ›
  *Install plugin*, then *Import history* (this machine and every remote
  machine), and check that the directories you work in are not in the excluded
  list. **Then restart OpenCode on that machine** (and check the *Plugin* row
  there): a running `opencode serve` keeps running without the plugin until it
  is restarted, and the row says *configured, not loaded by OpenCode yet* while
  that is the case — the plugin also writes a heartbeat the moment it is loaded,
  so *loaded 2 min ago · v0.1.0* is the row's proof that capture is working,
  *OpenCode is not running — loaded 3 d ago · v0.1.0* says the process that
  loaded it is gone (nothing captures until an OpenCode runs there again), and
  *installed the old way (v0.2.0) — press Install plugin to switch it to the
  GitHub package* is the state of a machine that still has the copy an older
  Autosched wrote. The status panel's *Work reports* row and Activity name what
  failed (`ssh: exit status 255` → check the ssh destination).
- **Time is attributed to the wrong ticket, or to nothing** — the ticket's detail
  pane lists the markers that produced its intervals and, under *Ignored
  signals*, the ones the rules refused with the reason (low confidence, unknown
  ticket, too many tickets in one message, excluded directory, ambiguous
  account). A rule change is applied to old history by *Import history*, which
  re-reads the sessions the reports cover.
- **Restore** — Settings › Backup › *Restore…*, then pick a generation. The
  database in use is kept as `<db>.bak-<UTC stamp>` and the app restarts on the
  restored one; *Back up now* ships what is pending immediately.
