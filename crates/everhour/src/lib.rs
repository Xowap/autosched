//! `autosched-everhour` — the Everhour REST client (Adapter).
//!
//! `docs/spec/11-everhour-export.md` §2: REST at `https://api.everhour.com`
//! (`base_url` is a parameter, so tests point it at a local mock server),
//! `X-Api-Key` authentication, JSON, and the rate-limit rule (on HTTP 429 wait
//! `Retry-After` seconds and retry).
//!
//! This crate never reads the environment: the composition root builds it with
//! the endpoint and the API key of one Everhour account
//! (`docs/spec/13-multi-account.md` — the key comes from the keyring). Nothing
//! logs the key.
//!
//! The [`task_map`] module holds the per-account cache of the Linear ↔ Everhour
//! task mapping and [`attribution`] says which accounts a ticket can be exported
//! to (spec 13); [`plan`] holds the export itself — what to post per date and
//! account, the dropped tickets and the weekly totals — and [`api`] the port the
//! export reaches an account through ([`FakeEverhour`] answers without a
//! network). What else exists here is what the Settings window's **Test
//! connection** button runs (`docs/spec/12-application.md` §2).

mod api;
mod client;
mod error;
mod fake;
mod plan;
mod task_map;

pub use api::ExportApi;
pub use client::{DEFAULT_BASE_URL, EverhourClient, Task, TimeRecord, User};
pub use error::{Error, Result};
pub use fake::{FakeEverhour, Posted};
pub use plan::{
    AccountData, AccountDay, Applied, Choices, DayStatus, DropReason, Dropped, Entry, ExportPlan,
    PlanAccount, PlanDay, Poster, WeekTotals, account_data, apply, plan, tickets_of,
};
pub use task_map::{TicketTarget, attribution, remember, task_id_of, task_map, task_map_key};
