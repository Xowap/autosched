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
//! to (spec 13); T18 (spec 11 §3) adds the time records and the export plan on
//! top of [`EverhourClient`]. What exists here is what the Settings window's
//! **Test connection** button runs (`docs/spec/12-application.md` §2) plus that
//! cache.

mod client;
mod error;
mod task_map;

pub use client::{DEFAULT_BASE_URL, EverhourClient, User};
pub use error::{Error, Result};
pub use task_map::{TicketTarget, attribution, remember, task_map, task_map_key};
