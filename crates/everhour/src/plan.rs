//! The export plan (`docs/spec/11-everhour-export.md` §3, §3b) and the posting
//! of it (§2, §3).
//!
//! One [`ExportPlan`] answers the whole preview: per date, per Everhour
//! account, whether the date will be exported and what will be posted on it,
//! the tickets nothing can post (with the reason), and the totals per ISO week.
//! It is built by one pure function, [`plan`], from
//!
//! * the allocations of the range ([`autosched_core::export::allocate`] §1),
//! * what each account knows: the dates that already carry time (a date that is
//!   not empty is never posted to) and the tickets it holds as tasks
//!   ([`AccountData`], resolved by [`account_data`]),
//! * the accounts the user ticked for a ticket that several accounts hold
//!   (`docs/spec/13-multi-account.md`: the default is *not* to export it, and to
//!   say so),
//!
//! so the plan is a value the tests drive without a database or a network.
//! [`apply`] posts it date by date.

use std::collections::{BTreeMap, BTreeSet};

use autosched_core::day;
use autosched_core::export::DayAllocation;
use autosched_db::repo::issues;
use autosched_db::row::EverhourAccountRow;
use chrono::NaiveDate;
use sea_orm::DatabaseConnection;

use crate::api::ExportApi;
use crate::error::{Error, Result};
use crate::task_map::{remember, task_id_of, task_map};

/// The accounts the user ticked for a ticket that several accounts hold
/// (`docs/spec/13-multi-account.md`).
///
/// A ticket missing from the map is exported to no account of its several
/// ones: "default: not exported, flagged 'in several Everhour accounts'".
pub type Choices = BTreeMap<String, BTreeSet<i32>>;

/// What one Everhour account knows when a plan is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountData {
    /// `everhour_account.id`.
    pub account_id: i32,
    /// The account's name, as the preview groups the days by it.
    pub account: String,
    /// The user id the export posts for (`everhour_account.user_id`, or what
    /// `users/me` answered when the row had none).
    pub user_id: String,
    /// The dates of the range that already carry time in this account.
    pub filled: BTreeSet<NaiveDate>,
    /// The tickets this account holds, as `identifier → Everhour task id`.
    pub tasks: BTreeMap<String, String>,
}

/// What one account does with one date (spec 11 §3b, spec 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DayStatus {
    /// The date is empty in this account and there is something to post.
    WillExport,
    /// The account already has time on the date: never overwritten or added
    /// to (spec 11 §3 step 2).
    AlreadyFilled,
    /// The date's window has not ended — the current day is never exported
    /// (spec 11 §3 step 2).
    Today,
    /// The account is empty on that date but there is nothing to post: no work
    /// was detected, or none of it is a task of this account.
    NothingHere,
}

/// One entry to post: a ticket, on a date, in one account (spec 11 §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Ticket identifier.
    pub ticket: String,
    /// The ticket's title, when the cache knows it.
    pub title: Option<String>,
    /// Whole minutes to post.
    pub minutes: u32,
    /// The Everhour task to post them on.
    pub task_id: String,
}

/// Why a ticket of a date is posted nowhere (spec 11 §3 step 3, spec 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// No configured account holds a task for it: "not in Everhour".
    NotInEverhour,
    /// Several accounts hold it and the user ticked none of them: exported to
    /// no account, flagged (spec 13).
    SeveralAccounts,
}

/// One ticket of a date that nothing posts, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    /// Ticket identifier.
    pub ticket: String,
    /// The ticket's title, when the cache knows it.
    pub title: Option<String>,
    /// Whole minutes that are not posted — and are *not* given to anyone else
    /// (spec 11 §3 step 3).
    pub minutes: u32,
    /// Why nothing posts it.
    pub reason: DropReason,
    /// The accounts that hold it, `(id, name)`, in account order: what the
    /// preview ticks to export it after all (spec 13).
    pub accounts: Vec<(i32, String)>,
}

/// One Everhour account of the plan: what the preview groups its days by and
/// what posting needs (spec 11 §2, `docs/spec/13-multi-account.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanAccount {
    /// `everhour_account.id`.
    pub account_id: i32,
    /// The account's name.
    pub account: String,
    /// The user the account's time is posted for (`POST /time` sends it).
    pub user_id: String,
}

/// What one account does with one date, and what it posts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDay {
    /// The account this day belongs to, as [`ExportPlan::accounts`] names it.
    pub account_id: i32,
    /// What this account does with the date.
    pub status: DayStatus,
    /// What will be posted, heaviest first.
    pub entries: Vec<Entry>,
}

/// One date of the plan (spec 11 §3b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDay {
    /// The date, as the day boundary names it (spec 11 §1).
    pub date: NaiveDate,
    /// Wall-clock minutes the date's segments cover: the clock of the day.
    pub wall_minutes: u32,
    /// What every account does with the date, in account order.
    pub accounts: Vec<AccountDay>,
    /// The tickets of the date that nothing posts, heaviest first.
    pub dropped: Vec<Dropped>,
}

impl PlanDay {
    /// Whether at least one account will export the date.
    pub fn will_export(&self) -> bool {
        self.accounts
            .iter()
            .any(|day| day.status == DayStatus::WillExport)
    }
}

/// One ISO week of the range, as the summary strip shows it (spec 11 §3b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeekTotals {
    /// ISO year and week (`W43`).
    pub week: (i32, u32),
    /// Wall-clock minutes of the week's days.
    pub minutes: u32,
    /// Days of the week that carry work.
    pub days: usize,
}

/// The whole plan of a range (spec 11 §3b: "one planning function (one
/// `ExportPlan` type …): per-day status, entries, dropped tickets, weekly
/// totals").
///
/// [`Default`] is the empty plan: the state a run has before the preview hands
/// it one (there is nothing to post, and posting nothing is not an error).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportPlan {
    /// First date of the plan.
    pub from: NaiveDate,
    /// Last date of the plan, included.
    pub to: NaiveDate,
    /// The accounts of the plan, in account order.
    pub accounts: Vec<PlanAccount>,
    /// The dates of the range that have started, oldest first.
    pub days: Vec<PlanDay>,
    /// The weeks the dates belong to, oldest first.
    pub weeks: Vec<WeekTotals>,
}

impl ExportPlan {
    /// Wall-clock minutes of the whole range.
    pub fn total_minutes(&self) -> u32 {
        self.days.iter().map(|day| day.wall_minutes).sum()
    }

    /// The dates that carry work.
    pub fn worked_days(&self) -> usize {
        self.days.iter().filter(|day| day.wall_minutes > 0).count()
    }

    /// The dates at least one account will export.
    pub fn to_export(&self) -> usize {
        self.days.iter().filter(|day| day.will_export()).count()
    }

    /// The dates nothing will export — filled already, today, or nothing to
    /// post.
    pub fn skipped(&self) -> usize {
        self.days.len() - self.to_export()
    }

    /// Every entry the plan will post, `(date, account id, entry)`, oldest
    /// first — what [`apply`] posts.
    pub fn entries(&self) -> Vec<(NaiveDate, i32, &Entry)> {
        self.days
            .iter()
            .flat_map(|day| {
                day.accounts
                    .iter()
                    .filter(|account| account.status == DayStatus::WillExport)
                    .flat_map(move |account| {
                        account
                            .entries
                            .iter()
                            .map(move |entry| (day.date, account.account_id, entry))
                    })
            })
            .collect()
    }
}

/// Build the plan of `from …= to` (spec 11 §3).
///
/// `allocations` is what [`autosched_core::export::allocate`] returned for the
/// range; the dates it does not name carry no work and are planned as empty.
/// Dates that have not started (`today` and later are not, `today + 1` and
/// after are) are not part of the plan: the current day is never exported
/// (spec 11 §3 step 2), and a day that has not begun cannot be posted to at
/// all.
pub fn plan(
    from: NaiveDate,
    to: NaiveDate,
    allocations: &[DayAllocation],
    accounts: &[AccountData],
    choices: &Choices,
    titles: &BTreeMap<String, String>,
    today: NaiveDate,
) -> ExportPlan {
    let last = to.min(today);
    let allocations: BTreeMap<NaiveDate, &DayAllocation> = allocations
        .iter()
        .map(|allocation| (allocation.date, allocation))
        .collect();

    let mut days = Vec::new();
    for date in day::days_between(from, last) {
        let allocation = allocations.get(&date);
        let entries = allocation
            .map(|allocation| allocation.entries.as_slice())
            .unwrap_or_default();
        let wall_minutes = allocation
            .map(|allocation| allocation.wall_minutes)
            .unwrap_or(0);

        // Who holds each ticket of the date, in account order.
        let mut holders: BTreeMap<&str, Vec<&AccountData>> = BTreeMap::new();
        for account in accounts {
            for (ticket, _) in entries {
                if account.tasks.contains_key(ticket) {
                    holders.entry(ticket.as_str()).or_default().push(account);
                }
            }
        }

        let mut account_days: Vec<AccountDay> = accounts
            .iter()
            .map(|account| AccountDay {
                account_id: account.account_id,
                status: DayStatus::NothingHere,
                entries: Vec::new(),
            })
            .collect();
        let mut dropped: Vec<Dropped> = Vec::new();

        for (ticket, minutes) in entries {
            // Who holds the ticket, and which accounts the user ticked for it
            // when several do (spec 13).
            let holders = holders
                .get(ticket.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let ticked = choices.get(ticket);
            let mut posted = false;
            for account in holders {
                // One account holding the ticket needs no decision; several need
                // the user's ticks (spec 13).
                if holders.len() > 1
                    && !ticked.is_some_and(|ticked| ticked.contains(&account.account_id))
                {
                    continue;
                }
                let task_id = account
                    .tasks
                    .get(ticket)
                    .expect("the ticket is a task of an account that holds it")
                    .clone();
                let day = account_days
                    .iter_mut()
                    .find(|day| day.account_id == account.account_id)
                    .expect("every account of the plan has a day");
                day.entries.push(Entry {
                    ticket: ticket.clone(),
                    title: titles.get(ticket).cloned(),
                    minutes: *minutes,
                    task_id,
                });
                posted = true;
            }
            if !posted {
                dropped.push(Dropped {
                    ticket: ticket.clone(),
                    title: titles.get(ticket).cloned(),
                    minutes: *minutes,
                    reason: match holders.is_empty() {
                        true => DropReason::NotInEverhour,
                        false => DropReason::SeveralAccounts,
                    },
                    accounts: holders
                        .iter()
                        .map(|account| (account.account_id, account.account.clone()))
                        .collect(),
                });
            }
        }

        // The status of every account, once its entries are known. A date
        // whose window has not ended is today's, whatever the account holds.
        for day in &mut account_days {
            let account = accounts
                .iter()
                .find(|account| account.account_id == day.account_id)
                .expect("every account day belongs to an account");
            day.status = match (date >= today, account.filled.contains(&date)) {
                (true, _) => DayStatus::Today,
                (false, true) => DayStatus::AlreadyFilled,
                (false, false) if day.entries.is_empty() => DayStatus::NothingHere,
                (false, false) => DayStatus::WillExport,
            };
            // A day that will not be exported has nothing to export: the
            // entries of a filled or current date are not shown as if they
            // were going to be posted.
            if day.status != DayStatus::WillExport {
                day.entries.clear();
            }
            day.entries.sort_by(|left, right| {
                right
                    .minutes
                    .cmp(&left.minutes)
                    .then_with(|| left.ticket.cmp(&right.ticket))
            });
        }
        dropped.sort_by(|left, right| {
            right
                .minutes
                .cmp(&left.minutes)
                .then_with(|| left.ticket.cmp(&right.ticket))
        });

        days.push(PlanDay {
            date,
            wall_minutes,
            accounts: account_days,
            dropped,
        });
    }

    let mut weekly: BTreeMap<(i32, u32), WeekTotals> = BTreeMap::new();
    for day in days.iter().filter(|day| day.wall_minutes > 0) {
        let week = day::iso_week(day.date);
        let entry = weekly.entry(week).or_insert(WeekTotals {
            week,
            minutes: 0,
            days: 0,
        });
        entry.minutes += day.wall_minutes;
        entry.days += 1;
    }

    ExportPlan {
        from,
        to: last,
        accounts: accounts
            .iter()
            .map(|account| PlanAccount {
                account_id: account.account_id,
                account: account.account.clone(),
                user_id: account.user_id.clone(),
            })
            .collect(),
        days,
        weeks: weekly.into_values().collect(),
    }
}

/// Read what one account knows about the range: its dates that already carry
/// time, and its task per ticket (spec 11 §2).
///
/// `account` is the Everhour account row the export runs against
/// (`docs/spec/13-multi-account.md`): its name groups the preview's days, its
/// `user_id` is who the time is posted for, and its cache is per account.
///
/// `tickets` is `identifier → Linear issue id` for every ticket the range's
/// allocations name. A ticket whose task is not in the cache is resolved
/// against the account — `GET /tasks/li:<issue id>`, then the identifier search
/// (spec 11 §2) — and the answer is remembered in
/// `setting["everhour.<id>.task_map"]`; a ticket the account does not have is
/// left out of [`AccountData::tasks`], which is what makes the plan drop it.
pub async fn account_data(
    db: &DatabaseConnection,
    api: &dyn ExportApi,
    account: &EverhourAccountRow,
    tickets: &BTreeMap<String, String>,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<AccountData> {
    // The user the export posts for: the id the account's Test connection
    // detected, or what the account answers now (a row that never ran one).
    let user_id = match account.user_id.as_deref() {
        Some(user_id) if !user_id.trim().is_empty() => user_id.to_owned(),
        _ => api.user().await?.id,
    };

    let filled: BTreeSet<NaiveDate> = api
        .time_records(&user_id, from, to)
        .await?
        .into_iter()
        // Everhour clears a record by leaving it at zero seconds: a date with
        // nothing but those is empty (`docs/spec/11-everhour-export.md` §3
        // step 2: "a date is empty iff it has no record").
        .filter(|record| record.time > 0)
        .map(|record| record.date)
        .collect();

    let cached = task_map(db, account.id).await?;
    let mut tasks = BTreeMap::new();
    for (identifier, issue_id) in tickets {
        match cached.get(issue_id) {
            Some(task_id) => {
                tasks.insert(identifier.clone(), task_id.clone());
            }
            None => {
                if let Some(task_id) = resolve(api, identifier, issue_id).await? {
                    remember(db, account.id, issue_id, &task_id).await?;
                    tasks.insert(identifier.clone(), task_id);
                }
            }
        }
    }

    Ok(AccountData {
        account_id: account.id,
        account: account.name.clone(),
        user_id,
        filled,
        tasks,
    })
}

/// The task id of `identifier` in one account, or `None` when the account does
/// not hold it (spec 11 §2).
///
/// Everhour's Linear tasks are named `li:<issue id>` ([`task_id_of`]), and the
/// answer to that id is taken only when it really is this ticket: the task's
/// `number` must be the identifier. A task that carries no number at all is
/// taken on its id — the id is then the only fact there is (Everhour reports
/// the Linear identifier as the task's `number`, verified against the real
/// account: spec 11 §2).
///
/// A task missing under that id is looked up by the ticket's identifier, and
/// only an exact, single match on it counts — a search that answers several
/// tasks says nothing about which of them the work belongs to, and the export
/// never guesses.
async fn resolve(api: &dyn ExportApi, identifier: &str, issue_id: &str) -> Result<Option<String>> {
    if let Some(task) = api.task(&task_id_of(issue_id)).await?
        && task
            .number
            .as_deref()
            .is_none_or(|number| number == identifier)
    {
        return Ok(Some(task.id));
    }
    let matches: Vec<String> = api
        .search_tasks(identifier)
        .await?
        .into_iter()
        .filter(|task| task.number.as_deref() == Some(identifier))
        .map(|task| task.id)
        .collect();
    match matches.as_slice() {
        [task_id] => Ok(Some(task_id.clone())),
        _ => Ok(None),
    }
}

/// One account the export posts through: its client (spec 11 §2).
///
/// Who the time is posted for comes from the plan
/// ([`PlanAccount::user_id`]): the plan was made against the account, the
/// poster only says how to reach it.
pub struct Poster {
    /// `everhour_account.id`.
    pub account_id: i32,
    /// The account's client.
    pub api: std::sync::Arc<dyn ExportApi>,
}

/// What posting a plan did, as Activity's summary line says it (spec 11 §3
/// step 4: "Apply posts the entries date by date and shows what was posted").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// Dates that were posted to.
    pub days: usize,
    /// Entries (ticket on a date in an account) that were posted.
    pub entries: usize,
    /// Seconds posted in total.
    pub seconds: u64,
    /// Accounts that received time.
    pub accounts: usize,
}

/// Post every "will export" date of `plan`, date by date, oldest first
/// (spec 11 §3 step 4).
///
/// Re-running is safe: a posted date is no longer empty, so the next plan skips
/// it. A failure stops the run where it is — what was posted stays posted, and
/// the dates that were not are still empty.
pub async fn apply(plan: &ExportPlan, posters: &[Poster]) -> Result<Applied> {
    let mut applied = Applied {
        days: 0,
        entries: 0,
        seconds: 0,
        accounts: 0,
    };
    let mut accounts: BTreeSet<i32> = BTreeSet::new();
    let mut dates: BTreeSet<NaiveDate> = BTreeSet::new();

    for date in &plan.days {
        for account in &date.accounts {
            if account.status != DayStatus::WillExport {
                continue;
            }
            let plan_account = plan
                .accounts
                .iter()
                .find(|plan_account| plan_account.account_id == account.account_id)
                .ok_or_else(|| {
                    Error::NotConfigured(format!(
                        "the plan holds a day of an account it does not describe: {}",
                        account.account_id
                    ))
                })?;
            let poster = posters
                .iter()
                .find(|poster| poster.account_id == account.account_id)
                .ok_or_else(|| {
                    Error::NotConfigured(format!(
                        "no client for the Everhour account {}",
                        plan_account.account
                    ))
                })?;
            for entry in &account.entries {
                let seconds = entry.minutes * 60;
                poster
                    .api
                    .add_time(
                        &plan_account.user_id,
                        &entry.task_id,
                        date.date,
                        seconds,
                        &format!("autosched: {}", entry.ticket),
                    )
                    .await?;
                applied.entries += 1;
                applied.seconds += u64::from(seconds);
                dates.insert(date.date);
                accounts.insert(account.account_id);
            }
        }
    }

    applied.days = dates.len();
    applied.accounts = accounts.len();
    Ok(applied)
}

/// The identifiers of the tickets of `allocations`, with the Linear issue id
/// each one names, as [`account_data`] resolves them.
///
/// Only the identifiers that name **exactly one** cached issue are returned:
/// spec 13 resolves an identifier to one issue or to nothing, and an ambiguous
/// one derives no interval, so no time of it ever reaches an export. An
/// identifier no cached issue names has no Linear issue id either, and the
/// task id is derived from that id ([`task_id_of`]).
pub async fn tickets_of(
    db: &DatabaseConnection,
    allocations: &[DayAllocation],
) -> Result<BTreeMap<String, String>> {
    let index = issues::IdentifierIndex::load(db).await?;
    let mut tickets = BTreeMap::new();
    for (ticket, _) in allocations.iter().flat_map(|day| day.entries.iter()) {
        if tickets.contains_key(ticket) {
            continue;
        }
        if let Some(issue) = index.unique(ticket) {
            tickets.insert(ticket.clone(), issue.id.clone());
        }
    }
    Ok(tickets)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use autosched_core::export::DayAllocation;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).expect("a valid date")
    }

    /// The allocation of one date with `entries` and `wall` minutes.
    fn allocation(day: u32, entries: &[(&str, u32)], wall: u32) -> DayAllocation {
        DayAllocation {
            date: date(day),
            entries: entries
                .iter()
                .map(|(ticket, minutes)| ((*ticket).to_owned(), *minutes))
                .collect(),
            wall_minutes: wall,
            segments: Vec::new(),
        }
    }

    /// One account that knows `tasks` (`identifier → task id`).
    fn account(id: i32, name: &str, tasks: &[(&str, &str)]) -> AccountData {
        AccountData {
            account_id: id,
            account: name.to_owned(),
            user_id: format!("user-{id}"),
            filled: BTreeSet::new(),
            tasks: tasks
                .iter()
                .map(|(identifier, task)| ((*identifier).to_owned(), (*task).to_owned()))
                .collect(),
        }
    }

    /// The titles of `identifiers`, as the issue cache answers them.
    fn titles(identifiers: &[&str]) -> BTreeMap<String, String> {
        identifiers
            .iter()
            .map(|identifier| ((*identifier).to_owned(), format!("Title of {identifier}")))
            .collect()
    }

    /// `KFF-129` a task of account 1, `GAZ-207` a task of nobody.
    fn demo_accounts() -> Vec<AccountData> {
        vec![account(1, "Offworld", &[("KFF-129", "li:kff")])]
    }

    #[test]
    fn a_day_that_is_empty_and_has_entries_will_be_exported() {
        let plan = plan(
            date(19),
            date(21),
            &[allocation(20, &[("KFF-129", 105)], 105)],
            &demo_accounts(),
            &Choices::new(),
            &titles(&["KFF-129"]),
            date(27),
        );

        assert_eq!(plan.days.len(), 3, "every started date of the range");
        assert_eq!(plan.to_export(), 1);
        assert_eq!(plan.skipped(), 2, "the 19th and the 21st have no work");
        assert_eq!(plan.worked_days(), 1);
        assert_eq!(plan.total_minutes(), 105);

        let day = &plan.days[1];
        assert_eq!(day.accounts[0].status, DayStatus::WillExport);
        assert_eq!(
            day.accounts[0].entries,
            vec![Entry {
                ticket: "KFF-129".to_owned(),
                title: Some("Title of KFF-129".to_owned()),
                minutes: 105,
                task_id: "li:kff".to_owned(),
            }]
        );
        assert!(plan.days[0].dropped.is_empty());
        assert_eq!(
            plan.entries()
                .iter()
                .map(|(date, account, entry)| (*date, *account, entry.minutes))
                .collect::<Vec<_>>(),
            vec![(date(20), 1, 105)]
        );
    }

    #[test]
    fn a_date_that_already_has_time_is_never_touched() {
        let mut account = account(1, "Offworld", &[("KFF-129", "li:kff")]);
        account.filled.insert(date(20));
        let plan = plan(
            date(20),
            date(20),
            &[allocation(20, &[("KFF-129", 105)], 105)],
            &[account],
            &Choices::new(),
            &titles(&["KFF-129"]),
            date(27),
        );

        let day = &plan.days[0];
        assert_eq!(day.accounts[0].status, DayStatus::AlreadyFilled);
        assert!(day.accounts[0].entries.is_empty());
        assert!(
            day.dropped.is_empty(),
            "the time is not reported as dropped"
        );
        assert_eq!(plan.to_export(), 0);
    }

    #[test]
    fn the_current_day_is_never_exported() {
        let plan = plan(
            date(26),
            date(28),
            &[allocation(27, &[("KFF-129", 60)], 60)],
            &demo_accounts(),
            &Choices::new(),
            &titles(&["KFF-129"]),
            date(27),
        );

        assert_eq!(
            plan.days.len(),
            2,
            "a date that has not started is not planned"
        );
        assert_eq!(plan.to, date(27));
        assert_eq!(plan.days[0].accounts[0].status, DayStatus::NothingHere);
        assert_eq!(plan.days[1].accounts[0].status, DayStatus::Today);
        assert!(plan.days[1].accounts[0].entries.is_empty());
        assert_eq!(plan.to_export(), 0);
    }

    #[test]
    fn a_ticket_no_account_holds_is_dropped_and_reported() {
        let plan = plan(
            date(20),
            date(20),
            &[allocation(20, &[("GAZ-207", 30)], 30)],
            &demo_accounts(),
            &Choices::new(),
            &titles(&["GAZ-207"]),
            date(27),
        );

        let day = &plan.days[0];
        assert_eq!(day.accounts[0].status, DayStatus::NothingHere);
        assert_eq!(
            day.dropped,
            vec![Dropped {
                ticket: "GAZ-207".to_owned(),
                title: Some("Title of GAZ-207".to_owned()),
                minutes: 30,
                reason: DropReason::NotInEverhour,
                accounts: Vec::new(),
            }],
            "time that is posted nowhere is said so, never given to another ticket"
        );
        assert_eq!(plan.to_export(), 0);
    }

    #[test]
    fn a_ticket_of_several_accounts_is_exported_only_where_it_was_ticked() {
        let accounts = vec![
            account(1, "Offworld", &[("KFF-129", "li:kff")]),
            account(2, "Freelance", &[("KFF-129", "li:other")]),
        ];
        let default_plan = plan(
            date(20),
            date(20),
            &[allocation(20, &[("KFF-129", 60)], 60)],
            &accounts,
            &Choices::new(),
            &titles(&["KFF-129"]),
            date(27),
        );

        let day = &default_plan.days[0];
        assert!(
            day.accounts
                .iter()
                .all(|account| account.status == DayStatus::NothingHere),
            "a ticket in several accounts is exported to none by default"
        );
        assert_eq!(
            day.dropped[0].reason,
            DropReason::SeveralAccounts,
            "spec 13: not exported, flagged"
        );
        assert_eq!(
            day.dropped[0].accounts,
            vec![(1, "Offworld".to_owned()), (2, "Freelance".to_owned())],
            "the preview shows what can be ticked"
        );

        // Ticked: exported to exactly the account the user chose.
        let choices: Choices = [("KFF-129".to_owned(), BTreeSet::from([2]))]
            .into_iter()
            .collect();
        let ticked = plan(
            date(20),
            date(20),
            &[allocation(20, &[("KFF-129", 60)], 60)],
            &accounts,
            &choices,
            &titles(&["KFF-129"]),
            date(27),
        );
        let day = &ticked.days[0];
        assert!(day.dropped.is_empty());
        assert_eq!(day.accounts[0].status, DayStatus::NothingHere);
        assert_eq!(day.accounts[1].status, DayStatus::WillExport);
        assert_eq!(day.accounts[1].entries[0].task_id, "li:other");
    }

    #[test]
    fn the_plan_reports_the_totals_of_each_iso_week() {
        // 2026-10-19 is the Monday of ISO week 43, 2026-10-26 of week 44.
        let plan = plan(
            date(19),
            date(27),
            &[
                allocation(20, &[("KFF-129", 200)], 200),
                allocation(21, &[("KFF-129", 100)], 100),
                allocation(27, &[("KFF-129", 60)], 60),
            ],
            &demo_accounts(),
            &Choices::new(),
            &titles(&["KFF-129"]),
            date(27),
        );

        assert_eq!(
            plan.weeks,
            vec![
                WeekTotals {
                    week: (2026, 43),
                    minutes: 300,
                    days: 2,
                },
                WeekTotals {
                    week: (2026, 44),
                    minutes: 60,
                    days: 1,
                },
            ]
        );
        assert_eq!(plan.total_minutes(), 360);
        assert_eq!(plan.worked_days(), 3);
    }

    #[test]
    fn the_entries_of_a_day_are_heaviest_first() {
        let plan = plan(
            date(20),
            date(20),
            &[allocation(20, &[("A-1", 30), ("B-2", 90)], 120)],
            &[account(1, "Offworld", &[("A-1", "li:a"), ("B-2", "li:b")])],
            &Choices::new(),
            &titles(&["A-1", "B-2"]),
            date(27),
        );

        let entries: Vec<&str> = plan.days[0].accounts[0]
            .entries
            .iter()
            .map(|entry| entry.ticket.as_str())
            .collect();
        assert_eq!(entries, ["B-2", "A-1"]);
    }
}
