//! The short pieces of text the pages and the job summaries share
//! (`docs/spec/11-everhour-export.md` §3b, `docs/spec/14-work-log.md`).
//!
//! One spelling per fact: a day count reads `1 day` / `3 days` in the Work
//! log's totals, in the Everhour preview's summary **and** in the line
//! Activity shows for an export; a local time reads `09:12` and a day
//! `Tue 27 Oct` wherever they appear. Two pages can then never disagree about
//! what they say, and a screenshot review sees the same words twice.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, IntoElement, ParentElement as _, SharedString, Styled as _, div};

/// The muted small text a page uses for a note, a section's placeholder or the
/// label in front of a control.
pub fn muted(text: &str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(text.to_owned()))
}

/// `Tue 27 Oct`: the day a row or a detail pane names.
pub fn day_label(date: NaiveDate) -> String {
    date.format("%a %d %b").to_string()
}

/// `09:12` in `tz`: the local time of an instant.
pub fn clock(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz).format("%H:%M").to_string()
}

/// `1 day`, `3 days`: how many days something covers.
pub fn days_text(days: usize) -> String {
    match days {
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono_tz::Europe::Madrid;

    #[test]
    fn a_day_count_reads_as_a_word() {
        assert_eq!(days_text(0), "0 days");
        assert_eq!(days_text(1), "1 day");
        assert_eq!(days_text(5), "5 days");
    }

    #[test]
    fn a_day_and_a_clock_are_written_in_the_apps_own_shape() {
        let date = NaiveDate::from_ymd_opt(2026, 10, 27).unwrap();
        assert_eq!(day_label(date), "Tue 27 Oct");

        // 09:30 UTC is 11:30 in Madrid on 20 October (CEST, +02:00) and 10:30
        // on the 27th, after the clock went back (CET, +01:00).
        let at = |iso: &str| {
            DateTime::parse_from_rfc3339(iso)
                .unwrap()
                .with_timezone(&Utc)
        };
        assert_eq!(clock(at("2026-10-20T09:30:00Z"), Madrid), "11:30");
        assert_eq!(clock(at("2026-10-27T09:30:00Z"), Madrid), "10:30");
    }
}
