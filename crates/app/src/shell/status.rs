//! The status panel at the bottom of the sidebar
//! (`docs/spec/12-application.md` §1).
//!
//! One row per background job, as the [`JobRunner`](crate::jobs::JobRunner)
//! reports it: a coloured dot, the job's name, and when it last succeeded —
//! or why it cannot run at all. Clicking a row opens Activity on that job, or
//! the Settings section that would configure it: "not configured" states a
//! real fact, it is not a disabled control (AGENTS.md, "No fake UI").
//!
//! Colour is never the only signal: the row carries the state in words next to
//! its dot (Design Guides §Accessibility), and the whole row in its accessible
//! name.

use chrono::{DateTime, Utc};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    spinner::Spinner,
};
use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, rems,
};

use crate::jobs::{JobId, JobState, StatusSnapshot};
use crate::shell::space;
use autosched_core::worklog::ManualWork;

/// Element id of the panel.
pub const STATUS_PANEL_ID: &str = "status-panel";

/// Element id of the row that says what this machine is working on
/// (`docs/spec/08-ui.md` §Quick actions).
pub const WORKING_ROW_ID: &str = "status-working";

/// Element id of the row of `job`.
pub fn status_row_id(job: JobId) -> ElementId {
    (ElementId::from("status-row"), job.key()).into()
}

/// What clicking a row asks the shell for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusAction {
    /// Show Activity filtered on the job.
    OpenActivity(JobId),
    /// Open the Settings section that would configure the job.
    OpenSettings(JobId),
}

/// The panel: every row the runner knows, in its order.
///
/// `now` is the shell's clock, so the relative times are the ones of the
/// injected clock and not of the wall.
pub fn status_panel(
    snapshot: &StatusSnapshot,
    working: Option<&ManualWork>,
    now: DateTime<Utc>,
    cx: &App,
    on_click: impl Fn(StatusAction, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let rows: Vec<_> = snapshot
        .rows()
        .iter()
        .map(|status| {
            let job = status.id();
            let action = match status.state() {
                JobState::NotConfigured { .. } => StatusAction::OpenSettings(job),
                _ => StatusAction::OpenActivity(job),
            };
            let on_click = on_click.clone();
            status_row(
                job,
                status.label(),
                status.state(),
                now,
                cx,
                move |window: &mut Window, cx: &mut App| on_click(action, window, cx),
            )
        })
        .collect();

    div()
        .id(STATUS_PANEL_ID)
        .test_support()
        .flex()
        .flex_col()
        // The panel fills the sidebar footer: a row is then as wide as the
        // sidebar, so its label truncates instead of running past it.
        .w_full()
        // The one spacing scale of the app (`crate::shell::space`): the rows of
        // one footer, and the panel's inset from the sidebar's edge.
        .gap(rems(space::step::PARTS))
        .px(rems(space::GROUP_GAP))
        .pb(rems(space::GROUP_GAP))
        // The manual work in progress comes first: it is the one fact of the
        // panel that is about right now (spec 08 §Quick actions).
        .children(working.map(|working| working_row(working, now, cx)))
        .children(rows)
}

/// The row of the work this machine declared it is doing now
/// (`docs/spec/08-ui.md` §Quick actions: "visible status panel").
///
/// It is a status line, not a button: the panel's rows are controls that open
/// something, and there is nothing to open for a work marker. It says which
/// ticket and since when, in words next to its dot, like every other row — a
/// plain dot, because nothing here is running (spec 12 §1: the spinner is the
/// "running" state of a job).
fn working_row(working: &ManualWork, now: DateTime<Utc>, cx: &App) -> AnyElement {
    let since = ago(working.started, now);
    div()
        .id(WORKING_ROW_ID)
        .aria_label(SharedString::from(format!(
            "working on {} since {since}",
            working.ticket
        )))
        .test_support()
        .flex()
        .items_center()
        .gap(rems(space::GROUP_GAP))
        .px(rems(space::GROUP_GAP))
        .w_full()
        .min_w_0()
        .child(dot(false, DotColor::Ok, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(SharedString::from(format!("Working on {}", working.ticket))),
        )
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(since)),
        )
        .into_any_element()
}

/// One row: dot, name, state — a button, so it is reachable with the keyboard
/// and answers Enter and Space the way its click does (spec 12 §1: the row is a
/// control; Design Guides §Accessibility).
fn status_row(
    job: JobId,
    label: &str,
    state: &JobState,
    now: DateTime<Utc>,
    cx: &App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let text = state_text(state, now);

    Button::new(status_row_id(job))
        .ghost()
        .small()
        .w_full()
        .accessibility_label(SharedString::from(format!(
            "{label}: {}",
            state_description(state, now)
        )))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            div()
                .flex()
                .items_center()
                .gap(rems(space::GROUP_GAP))
                .w_full()
                .min_w_0()
                .child(state_dot(state, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(SharedString::from(label.to_owned())),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(text)),
                ),
        )
}

/// The dot of a row: a spinner while it runs, a coloured dot otherwise.
///
/// Colour is never the only signal — every caller puts the state in words next
/// to it (Design Guides §Accessibility).
pub fn dot(working: bool, colour: DotColor, cx: &App) -> impl IntoElement {
    match working {
        true => div()
            .flex_none()
            .child(Spinner::new().xsmall().color(cx.theme().primary))
            .into_any_element(),
        false => div()
            .flex_none()
            .size_2()
            .rounded_full()
            .bg(match colour {
                DotColor::Ok => cx.theme().success,
                DotColor::Error => cx.theme().danger,
                DotColor::Neutral => cx.theme().muted_foreground,
            })
            .into_any_element(),
    }
}

/// What the colour of a [`dot`] means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotColor {
    /// Succeeded.
    Ok,
    /// Failed.
    Error,
    /// Nothing to report yet (`not configured`, never run).
    Neutral,
}

/// The dot of a status-panel row.
fn state_dot(state: &JobState, cx: &App) -> impl IntoElement {
    dot(
        state.is_running(),
        match state {
            JobState::Failing { .. } => DotColor::Error,
            JobState::NotConfigured { .. } => DotColor::Neutral,
            _ => DotColor::Ok,
        },
        cx,
    )
}

/// The trailing text of a row: when it last succeeded, what it is doing, or
/// the state it is in (spec 12 §1: "ok / running / failing / not configured").
///
/// The *reason* a job is failing is not a status: it belongs to the run, in
/// Activity, which the row opens (and it is the notification's message when
/// the run fails). The row keeps it in its accessible name, so the state is
/// available in words as well as in colour.
pub fn state_text(state: &JobState, now: DateTime<Utc>) -> String {
    match state {
        JobState::NotConfigured { .. } => "not configured".to_owned(),
        JobState::Idle { last_ok_at } => match last_ok_at {
            Some(at) => ago(*at, now),
            None => "not run yet".to_owned(),
        },
        JobState::Running { .. } => "running…".to_owned(),
        JobState::Failing { .. } => "failing".to_owned(),
    }
}

/// The whole state, in words, for the row's accessible name: the panel's
/// trailing text is short, and a screen reader deserves the reason.
pub fn state_description(state: &JobState, now: DateTime<Utc>) -> String {
    match state {
        JobState::Failing { message, .. } => format!("failing: {message}"),
        JobState::NotConfigured { section } => {
            format!("not configured: open Settings › {}", section.label())
        }
        other => state_text(other, now),
    }
}

/// `just now` / `4 min ago` / `3 h ago` / `2 d ago` (spec 12 §1: the relative
/// time of the last success).
pub fn ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - then).num_seconds().max(0);
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 9, 0, 0)
            .single()
            .expect("a valid instant")
            + chrono::TimeDelta::minutes(minutes)
    }

    #[test]
    fn the_relative_time_reads_well_in_a_narrow_panel() {
        assert_eq!(ago(at(0), at(0)), "just now");
        // Under a minute is "just now": the seconds do not add information.
        assert_eq!(
            ago(at(0) - chrono::TimeDelta::seconds(42), at(0)),
            "just now"
        );
        assert_eq!(ago(at(-2), at(0)), "2 min ago");
        assert_eq!(ago(at(-59), at(0)), "59 min ago");
        assert_eq!(ago(at(-60), at(0)), "1 h ago");
        assert_eq!(ago(at(-60 * 24), at(0)), "1 d ago");
        // A clock that went backwards is not "a negative age".
        assert_eq!(ago(at(5), at(0)), "just now");
    }

    #[test]
    fn a_row_says_what_it_is_doing_in_words() {
        let now = at(0);
        assert_eq!(
            state_text(&JobState::Idle { last_ok_at: None }, now),
            "not run yet"
        );
        assert_eq!(
            state_text(
                &JobState::Idle {
                    last_ok_at: Some(at(-2))
                },
                now
            ),
            "2 min ago"
        );
        assert_eq!(
            state_text(&JobState::Running { since: now }, now),
            "running…"
        );
        let failing = JobState::Failing {
            since: now,
            message: "linear api http 401".to_owned(),
        };
        assert_eq!(
            state_text(&failing, now),
            "failing",
            "the word, not the log"
        );
        assert_eq!(
            state_description(&failing, now),
            "failing: linear api http 401",
            "the reason is still available"
        );
        assert_eq!(
            state_text(
                &JobState::NotConfigured {
                    section: crate::settings::SettingsSection::Linear
                },
                now
            ),
            "not configured"
        );
    }
}
