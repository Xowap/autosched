# Work log page (id `worklog-view`)

Full visibility on what the work-report pipeline detected, so the user can
trust (or question) the time attributed to tickets.

- **Header**: date range picker (default: this week), machine filter, ticket
  search. Totals for the range and for each ISO week, in **wall clock** time —
  the time that actually passed (spec 11 §1): the range total ("3h12m of wall
  clock over 2 days") and one strip row per ISO week with one cell per day of
  the range in it (Mon…Sun, `1h20m` or `·` when nothing was worked on that
  day) and the week's own wall clock at its trailing edge. The
  Full-attribution sum — every ticket credited its own time — is the page's
  *second* number: muted, beside every wall clock (range, week, day), always shown so both
  read at once (user, 2026-10-28). It is never the page's first number.
- **Day list** (scrollable, `("worklog-day", date)`): per day (04:00–04:00
  window, spec 11), the day's **wall clock** as its headline ("Tue 27 Oct ·
  3h12m", the attributed sum muted beside it), a **timeline**
  of the day (horizontal bars per ticket, colour per ticket, same component as
  the Everhour preview — one shared timeline view, not two), then the tickets
  of the day as rows with fixed trailing columns: identifier and title
  (ellipsized), the intervals it was worked in (`14:10–14:19, +2 more`, one
  interval inline and the rest counted, the whole list on hover) and the time
  **attributed** to the ticket in a labelled column, under a column header that
  says which number is which.
- **Ticket detail** (selecting a ticket of a day): its intervals with the
  sessions they come from (machine, directory, session title), and the
  **markers** that started the work (source, confidence, evidence excerpt,
  timestamp). The report line of spec 05 §6 for the range is shown as the
  ranges a person reads (`14:10–14:14`, `23:40 – 28 Oct 00:30` across a day
  boundary), not as the raw `[2026-10-27 14:10, …]` text the report file
  carries. Ambiguous markers (spec 13) and markers ignored by the rules (low
  confidence, unknown ticket, too many tickets in the message, excluded
  directory) are listed under "Ignored signals" with the reason, so
  mis-detections are explainable.
- **Ignored signals of a day** are **collapsed** by default: one header line
  with the count and a chevron in front of it, and one line per signal when
  opened (the reason and the excerpt, ellipsized, the whole text on hover).
  They explain the work, they are not it.
- **Copy Markdown report** (id `worklog-copy-markdown`, in the page header,
  drawn only when the range lists a day with work): puts the page on the
  clipboard as Markdown. It carries the range and its totals (the wall clock
  over N days, then the attributed sum), then one `## <weekday> <d> <Month>
  <year> — <time>` section per day that carries work, oldest first, with a
  table of that day's tickets: identifier, title, the **full team name** (from
  the workflow states the sync cached; the `issue` row holds only `team_key`),
  the Linear project, the labels, and the time attributed to the ticket. The
  day heading is the sum of its rows; when tickets ran in parallel the day's
  wall clock is named beside it. A fact the cache does not hold (no team, no
  project, no labels, a ticket Linear never cached) is `—`, never invented. A
  toast confirms the copy.
- **Layout**: every line of the page is one line. The day list and the detail
  pane are separate `h_resizable` panes, each an `overflow_hidden` scroll area
  of its own, with `min_w_0` on the flex children that hold long text: a report
  excerpt — a long path, a URL, a two-hundred-character prompt — is ellipsized
  at its pane, never painted over the neighbouring pane or past the window
  (spec 08 §Layout & balance). What is ellipsized carries its whole text in a
  tooltip and in its accessible name.
- Data comes from `work_interval`, `work_event` and `issue`; reloads on
  `DataChanged::Work`. Read-only page.
