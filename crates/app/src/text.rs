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

/// `27 Oct 14:10` in `tz`: the local stamp of an instant, day included.
///
/// A row that names a *moment* rather than a time of day needs the day: a
/// backup generation written at 14:10 yesterday and one written at 14:10 today
/// are different generations.
pub fn stamp(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz).format("%d %b %H:%M").to_string()
}

/// `0 B`, `12 KB`, `3.4 MB`: the size of a file or an object.
pub fn file_size(size: u64) -> String {
    match size {
        0..1024 => format!("{size} B"),
        1024..1_048_576 => format!("{:.0} KB", size as f64 / 1024.0),
        _ => format!("{:.1} MB", size as f64 / 1_048_576.0),
    }
}

/// `a, b, +4 more`: the first `inline` of `items`, with the rest counted.
///
/// The two pages that list what a day holds — the Everhour preview's day
/// (spec 11 §3b) and the Work log's ticket rows (spec 14 §Day list) — keep the
/// numbers of their columns still by naming what fits and counting the rest,
/// so they count it the same way.
pub fn inline_then_count(items: Vec<String>, inline: usize) -> String {
    let rest = items.len().saturating_sub(inline);
    let shown = items
        .into_iter()
        .take(inline)
        .collect::<Vec<_>>()
        .join(", ");
    match rest {
        0 => shown,
        rest if shown.is_empty() => format!("+{rest} more"),
        rest => format!("{shown}, +{rest} more"),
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
    fn a_counted_list_names_what_fits_and_counts_the_rest() {
        let items = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<String>>()
        };
        assert_eq!(
            inline_then_count(items(&["a", "b", "c", "d"]), 2),
            "a, b, +2 more"
        );
        assert_eq!(inline_then_count(items(&["a"]), 2), "a");
        assert_eq!(inline_then_count(items(&["a", "b", "c"]), 1), "a, +2 more");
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

        // A stamp names the day as well: two generations at 14:10 on different
        // days are two different generations.
        assert_eq!(stamp(at("2026-10-20T14:10:00Z"), Madrid), "20 Oct 16:10");
        assert_eq!(stamp(at("2026-10-27T14:10:00Z"), Madrid), "27 Oct 15:10");
    }

    #[test]
    fn a_size_reads_as_a_size() {
        assert_eq!(file_size(0), "0 B");
        assert_eq!(file_size(512), "512 B");
        assert_eq!(file_size(12 * 1024), "12 KB");
        assert_eq!(file_size(3_600_000), "3.4 MB");
    }
}
