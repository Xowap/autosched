# Multiple Linear and Everhour accounts

The user can connect **several Linear workspaces** and **several Everhour
accounts**. From the app's point of view it is all the same: triage, buckets,
scheduling and the work log merge everything; accounts only matter where data
comes from and where time is exported.

## Linear accounts

- Table `linear_account`: `id` int PK, `name`, `enabled` bool, `workspace_id`,
  `workspace_url_key`, `viewer_id`, `viewer_name`, `created_at`. The API key
  is in the keyring under `linear/<id>`.
- `issue` gains `account_id` (FK → `linear_account`, cascade on account
  removal after a confirm dialog). Uniqueness becomes `(account_id,
  identifier)`; Linear UUIDs stay globally unique. `issue_relation` relations
  never cross accounts.
- "Mine" is per account: `is_mine` = creator or assignee is **that
  account's** viewer. `GraphConfig.me` becomes the set of viewer ids.
- Sync (spec 02) runs per enabled account with its own client, cursor
  (`setting["linear.<id>.last_sync"]`) and unknown-identifier list; one job
  run per account in Activity, one status row per account.
- Work-report markers carry only an identifier. Resolution: the identifier
  matches issues of exactly one account → that issue; several accounts →
  **ambiguous**: the marker is ignored for intervals and shown in the Work log
  as ambiguous (with the candidate accounts), never guessed. `known_tickets`
  is the set of identifiers that resolve to exactly one issue.
- UI: issue rows show the account name as a small tag when more than one
  account is configured.

## Everhour accounts

- Table `everhour_account`: `id`, `name`, `enabled`, `user_id`, `user_name`,
  `created_at`; key in the keyring under `everhour/<id>`. Task mappings are
  cached per account (`setting["everhour.<id>.task_map"]`).
- Export (spec 11) runs **per Everhour account** over the same allocations:
  for each account, a ticket is exported only if its task **exists in that
  account**; the "day is empty" check is per account. A ticket that exists in
  no account is not reported anywhere; a ticket that exists in several
  accounts is exported to each of them only if the user ticked those accounts
  for that ticket in the preview (default: not exported, flagged
  "in several Everhour accounts").
- The preview window (spec 11 §3b) groups each day by account: per account,
  its status for the day (`Will export` / `Already filled` / `Nothing here`)
  and its entries; the Apply button exports every account's "Will export"
  days.
