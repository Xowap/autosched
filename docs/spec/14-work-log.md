# Work log page (id `worklog-view`)

Full visibility on what the work-report pipeline detected, so the user can
trust (or question) the time attributed to tickets.

- **Header**: date range picker (default: this week), machine filter, ticket
  search. Totals for the range: worked hours, per ISO week, per day.
- **Day list** (scrollable, `("worklog-day", date)`): per day (04:00–04:00
  window, spec 11), the total and a **timeline** of the day (horizontal bars
  per ticket, colour per ticket, same component as the Everhour preview —
  one shared timeline view, not two), then the tickets of the day with their
  time (Full attribution) and intervals.
- **Ticket detail** (selecting a ticket of a day): its intervals with the
  sessions they come from (machine, directory, session title), and the
  **markers** that started the work (source, confidence, evidence excerpt,
  timestamp). Ambiguous markers (spec 13) and markers ignored by the rules
  (low confidence, unknown ticket, too many tickets in the message, excluded
  directory) are listed under "Ignored signals" with the reason, so
  mis-detections are explainable.
- Data comes from `work_interval`, `work_event` and `issue`; reloads on
  `DataChanged::Work`. Read-only page.
