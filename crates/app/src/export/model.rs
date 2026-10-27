//! What the export preview shows, read from the database
//! and from Everhour (`docs/spec/11-everhour-export.md` §3).
//!
//! One load answers the whole window: the allocations of the range (spec §1,
//! pure), what each account already holds and which tickets it has as tasks
//! (§2), and the plan those two make (§3). Everything is read per load, so a
//! range change or a finished export shows the facts of that moment — a posted
//! date is no longer empty.
//!
//! The clients come from the port the background jobs use
//! ([`JobClients`](crate::jobs::JobClients)): the preview reads what the export
//! job will post to, and a test runs the whole window against
//! [`FakeEverhour`](autosched_everhour::FakeEverhour).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use autosched_core::day::{self, DayBoundary};
use autosched_core::export::{DayAllocation, Segment, allocate};
use autosched_core::worklog::{TicketIntervals, merge_by_ticket};
use autosched_db::Settings;
use autosched_db::repo;
use autosched_db::secrets::Secrets;
use autosched_db::settings::secret;
use autosched_everhour::{Choices, ExportPlan, account_data, plan, tickets_of};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sea_orm::DatabaseConnection;

use crate::jobs::JobClients;

/// What the preview asks for (spec 11 §3, §3b).
#[derive(Clone, Debug, PartialEq)]
pub struct ExportRequest {
    /// First day of the range.
    pub from: NaiveDate,
    /// Last day of the range, included.
    pub to: NaiveDate,
    /// The accounts the user ticked per ticket that several accounts hold
    /// (`docs/spec/13-multi-account.md`).
    pub choices: Choices,
}

/// Everything the preview shows at once.
#[derive(Debug, Clone)]
pub struct ExportData {
    /// The plan of the range: per day, per account, what will be posted.
    pub plan: ExportPlan,
    /// The local time zone the times are shown in.
    pub tz: Tz,
    /// The day boundary the days are cut at (spec 11 §1).
    boundary: DayBoundary,
    /// The allocations the plan was built from: the day timeline draws their
    /// segments (spec 11 §3b).
    allocations: BTreeMap<NaiveDate, DayAllocation>,
}

impl ExportData {
    /// Load the plan of `request` (spec 11 §3).
    ///
    /// `now` is the instant the export is planned at: the current day is never
    /// exported (spec 11 §3 step 2), so the plan needs to know which day that
    /// is.
    pub async fn load(
        db: &DatabaseConnection,
        settings: &Settings,
        clients: &Arc<dyn JobClients>,
        secrets: &Arc<dyn Secrets>,
        now: DateTime<Utc>,
        request: &ExportRequest,
    ) -> Result<Self> {
        if request.to < request.from {
            bail!(
                "the range ends ({}) before it starts ({})",
                request.to,
                request.from
            );
        }
        let tz = settings.timezone()?;
        let boundary = settings.day_boundary()?;
        let (start, end) = day::range_window(request.from, request.to, boundary, tz)
            .with_context(|| format!("the day boundary {} of the range", boundary.time()))?;

        let intervals: TicketIntervals =
            merge_by_ticket(&repo::worklog::intervals_between(db, start, end).await?);
        let allocations = allocate(&intervals, request.from, request.to, boundary, tz)
            .with_context(|| format!("the day boundary {} of the range", boundary.time()))?;
        let tickets = tickets_of(db, &allocations)
            .await
            .context("the tickets of the range")?;

        let accounts = repo::accounts::everhour(db)
            .await
            .context("the Everhour accounts")?;
        let accounts: Vec<_> = accounts
            .into_iter()
            .filter(|account| account.enabled)
            .collect();
        if accounts.is_empty() {
            bail!("no Everhour account is enabled");
        }

        let mut data = Vec::with_capacity(accounts.len());
        for account in &accounts {
            let api_key = secrets
                .get(&secret::everhour(account.id))
                .await
                .with_context(|| format!("reading the API key of {}", account.name))?
                .with_context(|| {
                    format!(
                        "no API key is stored for the Everhour account {}",
                        account.name
                    )
                })?;
            let api = clients
                .everhour(&account.base_url, &api_key)
                .with_context(|| format!("the Everhour client of {}", account.name))?;
            data.push(
                account_data(
                    db,
                    api.as_ref(),
                    account,
                    &tickets,
                    request.from,
                    request.to,
                )
                .await
                .with_context(|| format!("reading what {} holds", account.name))?,
            );
        }

        let issues = repo::issues::list(db).await.context("the issue cache")?;
        let titles: BTreeMap<String, String> = issues
            .into_iter()
            .map(|issue| (issue.identifier, issue.title))
            .collect();
        let today = now.with_timezone(&tz).date_naive();

        let plan = plan(
            request.from,
            request.to,
            &allocations,
            &data,
            &request.choices,
            &titles,
            today,
        );

        Ok(Self {
            plan,
            tz,
            boundary,
            allocations: allocations
                .into_iter()
                .map(|allocation| (allocation.date, allocation))
                .collect(),
        })
    }

    /// The `[start, end)` window of `date` and the day's continuous segments,
    /// as the day timeline draws them (spec 11 §3b).
    ///
    /// `None` for a date whose boundary has no such local time (a
    /// spring-forward gap: see [`autosched_core::day::window`]).
    pub fn timeline(&self, date: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>, &[Segment])> {
        let (start, end) = day::window(date, self.boundary, self.tz)?;
        let segments = self
            .allocations
            .get(&date)
            .map(|allocation| allocation.segments.as_slice())
            .unwrap_or_default();
        Some((start, end, segments))
    }

    /// The tickets of `date` with the minutes allocated to them, heaviest
    /// first.
    ///
    /// This is the day's allocation itself, so what the detail pane says a
    /// ticket cost is the ticket's real time whatever the plan does with it — a
    /// day Everhour already holds still reads its own work. The colours of the
    /// timeline are indexed by this order, so one day's tickets are always told
    /// apart the same way (see [`crate::views::timeline::ticket_color`]).
    pub fn tickets_of_day(&self, date: NaiveDate) -> &[(String, u32)] {
        self.allocations
            .get(&date)
            .map(|allocation| allocation.entries.as_slice())
            .unwrap_or_default()
    }
}
