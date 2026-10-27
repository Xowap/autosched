//! The Everhour task map cache and the per-account attribution
//! (`docs/spec/11-everhour-export.md` §2, `docs/spec/13-multi-account.md`).
//!
//! Everhour's Linear integration names a task `li:<linear issue uuid>`
//! (spec 11 §2), so the mapping between a ticket and its Everhour task is
//! cached **per Everhour account**: the same ticket can be a task in one
//! account, several, or none, and time may only be posted to the account whose
//! task it is (spec 13).
//!
//! [`task_map`] and [`remember`] are the cache itself and [`attribution`]
//! answers the question the export starts from — *where can this ticket go?* —
//! without ever guessing: a ticket several accounts hold is reported as such,
//! and which of them receives the time is the user's decision in the preview
//! of spec 11 §3b.

use std::collections::BTreeMap;

use autosched_db::repo::{accounts, issues, settings};
use sea_orm::DatabaseConnection;

use crate::error::Result;

/// The prefix Everhour's Linear integration puts in front of a Linear issue id
/// (spec 11 §2).
const LINEAR_TASK_PREFIX: &str = "li:";

/// The Everhour task id of the Linear issue `issue_id` (spec 11 §2).
///
/// The **one** place the scheme lives. Everhour does not document how its
/// Linear integration names the tasks it imports, so the scheme is a single
/// function to change: nothing else in the workspace spells `li:`.
///
/// T18's manual check against a real account — the orchestrator holds the key —
/// is:
///
/// ```text
/// # the Linear issue uuid of a ticket that exists in Everhour, from the app's
/// # own database (`select id, identifier from issue where identifier = 'KFF-129'`)
/// curl -s -H "X-Api-Key: $EVERHOUR_KEY" https://api.everhour.com/tasks/li:<uuid>
/// # 200 → the scheme holds; 404 → list what the account really holds:
/// curl -s -H "X-Api-Key: $EVERHOUR_KEY" \
///   'https://api.everhour.com/tasks/search?query=KFF-129&searchInClosed=true'
/// # the `id` of the task that answers the ticket is what this function must
/// # return, prefix included.
/// ```
pub fn task_id_of(issue_id: &str) -> String {
    format!("{LINEAR_TASK_PREFIX}{issue_id}")
}

/// The `setting` key holding one Everhour account's task map (spec 13).
///
/// Per account: two Everhour users share neither task ids nor their own
/// account's permissions, so one global map would resolve a ticket to a task
/// the second account cannot post to.
pub fn task_map_key(account_id: i32) -> String {
    format!("everhour.{account_id}.task_map")
}

/// The cached `linear issue id → Everhour task id` of one account (spec 11 §2).
pub async fn task_map(
    db: &DatabaseConnection,
    account_id: i32,
) -> Result<BTreeMap<String, String>> {
    Ok(settings::get(db, &task_map_key(account_id))
        .await?
        .unwrap_or_default())
}

/// Remember which task one Linear issue is, in one account.
pub async fn remember(
    db: &DatabaseConnection,
    account_id: i32,
    issue_id: &str,
    task_id: &str,
) -> Result<()> {
    let mut map = task_map(db, account_id).await?;
    map.insert(issue_id.to_owned(), task_id.to_owned());
    settings::set(db, &task_map_key(account_id), &map).await?;
    Ok(())
}

/// One Everhour account that holds a task for a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketTarget {
    /// `everhour_account.id`.
    pub account_id: i32,
    /// The account's name, as the preview groups its days by it (spec 11 §3b).
    pub account: String,
    /// The Everhour task id to post the time to.
    pub task_id: String,
}

/// Which Everhour accounts hold a task for every cached ticket (spec 13).
///
/// The map holds one entry per ticket that exists in **at least one** account,
/// with one [`TicketTarget`] per account, in account order. A ticket in no
/// account is absent: it is not exportable anywhere, and spec 11 §3 asks for it
/// to be reported as such rather than dropped quietly. A ticket in several
/// accounts is exactly a ticket with several targets — the default of spec 13
/// is then "not exported", flagged to the user.
///
/// Only the identifiers that name **exactly one** cached issue get an entry:
/// spec 13 resolves an identifier to one issue or to nothing, and an ambiguous
/// one derives no interval, so no time of it ever reaches an export. Attributing
/// it anyway would post the time of one workspace's ticket to another
/// workspace's task.
///
/// Disabled accounts are reported like the others: whether an export may run
/// against an account is the export's decision (`docs/spec/12-application.md`
/// §2, "enabled"), not a fact of the cache.
pub async fn attribution(db: &DatabaseConnection) -> Result<BTreeMap<String, Vec<TicketTarget>>> {
    let index = issues::IdentifierIndex::load(db).await?;
    let accounts = accounts::everhour(db).await?;

    let mut attribution: BTreeMap<String, Vec<TicketTarget>> = BTreeMap::new();
    for account in &accounts {
        let tasks = task_map(db, account.id).await?;
        for (identifier, issue) in index.resolved() {
            let Some(task_id) = tasks.get(&issue.id) else {
                continue;
            };
            attribution
                .entry(identifier.to_owned())
                .or_default()
                .push(TicketTarget {
                    account_id: account.id,
                    account: account.name.clone(),
                    task_id: task_id.clone(),
                });
        }
    }

    Ok(attribution)
}
