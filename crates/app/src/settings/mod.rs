//! The Settings window (`docs/spec/12-application.md` §2).
//!
//! A **separate window** (id root `settings-window`), opened from the main
//! window's title bar (`open-settings`) or from a page's "Connect Linear in
//! Settings" button. Sections are a [`SettingsSection`] left list beside the
//! form of the active one; every save writes the section's JSON to the
//! `setting` table, validates it first, and applies the new values live
//! through [`Services`](crate::services::Services).
//!
//! What lives here:
//!
//! * [`SettingsSection`] — the nine sections of the spec, in their order;
//! * [`Field`] — the editable fields of the stored sections, with the pure
//!   text⇄model conversion the form needs;
//! * [`SettingsWindow`] — the entity: loading, saving, the Test buttons and
//!   the rendering of every section.
//!
//! Secrets never enter this window's state as *stored* values: the form holds
//! what the user typed until Save writes it to the keyring, and it only asks
//! the keyring whether a name is set.

pub mod window;

mod field;
mod handlers;
mod section;
mod sections;

pub use field::Field;
pub use section::{LAST_SECTION_KEY, SettingsSection, section_from_key};
pub use window::{SETTINGS_WINDOW_ID, SettingsWindow, options, options_at};
