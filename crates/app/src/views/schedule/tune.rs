//! The Tune panel of the Scheduling tab (spec 08, "Scheduling tab").
//!
//! Every tunable parameter of `docs/spec/04` §Strategies gets one row: its
//! label, a slider for coarse changes and a number input for exact ones. Both
//! controls write through [`ScheduleView::set_parameter`], so the two can never
//! disagree about a value.

use autosched_core::schedule::StrategyParams;
use gpui_kit::component::{
    ActiveTheme as _, StyledExt as _, h_flex,
    input::{InputState, NumberInput},
    slider::{Slider, SliderState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Window, base::TestSupportExt as _, div,
    prelude::FluentBuilder as _, rems,
};

use super::ScheduleView;
use crate::shell::space;

/// A parameter of the Tune panel, in panel order.
///
/// A parameter's position in [`Param::ALL`] is stable: it is the key of the
/// element ids of its two controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Param {
    /// `α`: exponent of the priority factor `P`.
    Alpha,
    /// `β`: exponent of the urgency `U`.
    Beta,
    /// `γ`: scaling of the history-based initial surplus.
    Gamma,
    /// `ρ`: urgency propagation from descendants to buckets.
    Rho,
    /// `δ`: exponent of the size factor `S` (quick wins).
    Delta,
    /// Maximum length of one suggested slice, in hours.
    MaxSlice,
    /// Half-life of the served-hours decay, in days.
    HalfLife,
    /// Fraction of the focus hours left before a hard deadline a sequence may
    /// take to finish (spec 04 §Hard deadlines are guarantees).
    Safety,
    /// A hard deadline within this many working days floors the urgency.
    HardFloorDays,
    /// The urgency floor of a hard deadline in its last working days.
    HardFloorUrgency,
}

impl Param {
    /// Every parameter, in the order the panel shows them.
    pub const ALL: [Param; 10] = [
        Param::Alpha,
        Param::Beta,
        Param::Gamma,
        Param::Rho,
        Param::Delta,
        Param::MaxSlice,
        Param::HalfLife,
        Param::Safety,
        Param::HardFloorDays,
        Param::HardFloorUrgency,
    ];

    /// Position of the parameter in [`Param::ALL`].
    pub fn index(self) -> usize {
        Param::ALL
            .iter()
            .position(|param| *param == self)
            .expect("Param::ALL lists every parameter")
    }

    /// The row's label.
    pub fn label(self) -> &'static str {
        match self {
            Param::Alpha => "Priority α",
            Param::Beta => "Urgency β",
            Param::Gamma => "History γ",
            Param::Rho => "Propagation ρ",
            Param::Delta => "Size δ",
            Param::MaxSlice => "Max slice (h)",
            Param::HalfLife => "Half-life (d)",
            Param::Safety => "Deadline safety",
            Param::HardFloorDays => "Hard floor (days)",
            Param::HardFloorUrgency => "Hard floor U",
        }
    }

    /// The slider's range `(min, max, step)`.
    ///
    /// Every preset of `docs/spec/04` §Strategies sits inside its parameter's
    /// range, so picking a preset never fights the control.
    pub fn range(self) -> (f64, f64, f64) {
        match self {
            Param::Alpha | Param::Beta | Param::Delta => (0.0, 3.0, 0.1),
            Param::Gamma => (0.0, 5.0, 0.1),
            Param::Rho => (0.0, 1.0, 0.05),
            Param::MaxSlice => (0.5, 8.0, 0.5),
            Param::HalfLife => (1.0, 60.0, 1.0),
            // The guarantee of spec 04 §Hard deadlines are guarantees: how much
            // of the focus hours a deadline leaves the work may take, and the
            // calendar floor that lifts a deadline about to arrive.
            Param::Safety => (0.1, 1.0, 0.05),
            Param::HardFloorDays => (0.0, 10.0, 1.0),
            Param::HardFloorUrgency => (1.0, 100.0, 1.0),
        }
    }

    /// The parameter's value in `params`.
    pub fn get(self, params: &StrategyParams) -> f64 {
        match self {
            Param::Alpha => params.alpha,
            Param::Beta => params.beta,
            Param::Gamma => params.gamma,
            Param::Rho => params.rho,
            Param::Delta => params.delta,
            Param::MaxSlice => params.max_slice_hours,
            Param::HalfLife => params.half_life_days,
            Param::Safety => params.safety,
            Param::HardFloorDays => f64::from(params.hard_floor_days),
            Param::HardFloorUrgency => params.hard_floor_urgency,
        }
    }

    /// Write `value` into `params`.
    pub fn set(self, params: &mut StrategyParams, value: f64) {
        match self {
            Param::Alpha => params.alpha = value,
            Param::Beta => params.beta = value,
            Param::Gamma => params.gamma = value,
            Param::Rho => params.rho = value,
            Param::Delta => params.delta = value,
            Param::MaxSlice => params.max_slice_hours = value,
            Param::HalfLife => params.half_life_days = value,
            Param::Safety => params.safety = value,
            Param::HardFloorDays => params.hard_floor_days = days_from_number(value),
            Param::HardFloorUrgency => params.hard_floor_urgency = value,
        }
    }

    /// The value a control should show: inside the slider's range and rounded
    /// to the step's precision, so a dragged value lands on the exact figure a
    /// preset is made of.
    pub fn clamp(self, value: f64) -> f64 {
        let (min, max, _) = self.range();
        let value = value.clamp(min, max);
        (value * 1000.0).round() / 1000.0
    }

    /// The number input's text for `value`: no trailing zeros, so `1.0` reads
    /// `1` and `1.5` reads `1.5`.
    pub fn format(self, value: f64) -> String {
        let text = format!("{value:.3}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }

    /// Element id of the parameter's slider.
    pub fn slider_id(self) -> ElementId {
        ElementId::from(("tune-slider", self.index()))
    }

    /// Element id of the parameter's number input.
    pub fn number_id(self) -> ElementId {
        ElementId::from(("tune-value", self.index()))
    }
}

/// A day count from a number input.
///
/// A value the field cannot mean (negative, `NaN`) is no working day at all, so
/// the calendar floor of spec 04 never gets an impossible calendar.
fn days_from_number(value: f64) -> u32 {
    match value.is_finite() && value > 0.0 {
        true => value.round() as u32,
        false => 0,
    }
}

/// One row of the Tune panel: a parameter and the two controls that edit it.
pub(super) struct TuneRow {
    /// The parameter this row edits.
    pub(super) param: Param,
    /// The coarse control.
    pub(super) slider: Entity<SliderState>,
    /// The exact control.
    pub(super) number: Entity<InputState>,
}

impl TuneRow {
    /// Build the row's controls for `value`.
    pub(super) fn new(param: Param, value: f64, window: &mut Window, cx: &mut App) -> Self {
        let (min, max, step) = param.range();
        // A value outside the slider's range (a hand-edited setting) widens the
        // range for this session instead of being hidden by a clamped thumb.
        let (min, max) = (min.min(value), max.max(value));

        let slider = cx.new(|_| {
            SliderState::new()
                .min(min as f32)
                .max(max as f32)
                .step(step as f32)
                .default_value(value as f32)
        });
        let number = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(param.format(value))
                .min(min)
                .max(max)
                .step(step)
        });

        Self {
            param,
            slider,
            number,
        }
    }

    /// Show `value` in the number input, unless the user's text already means
    /// it (which would move the caret while they type).
    pub(super) fn sync_input(&self, value: f64, window: &mut Window, cx: &mut App) {
        self.number.update(cx, |input, cx| {
            if input.value().as_ref().parse::<f64>() != Ok(value) {
                input.set_value(self.param.format(value), window, cx);
            }
        });
    }

    /// Show `value` on the slider, unless it is already there.
    pub(super) fn sync_slider(&self, value: f64, window: &mut Window, cx: &mut App) {
        self.slider.update(cx, |slider, cx| {
            if f64::from(slider.value().start()) != value {
                slider.set_value(value as f32, window, cx);
            }
        });
    }
}

impl ScheduleView {
    /// The elements of the Tune panel: one label, slider and number input per
    /// parameter, revealed by a collapsible section.
    pub(super) fn render_tune(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = self.tune.iter().map(|row| {
            let label = row.param.label();
            v_flex()
                .w_full()
                .gap(rems(space::LABEL_GAP))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap(rems(space::BLOCK_GAP))
                        .text_sm()
                        .child(div().text_color(cx.theme().foreground).child(label))
                        .child(
                            div().id(row.param.number_id()).test_support().child(
                                NumberInput::new(&row.number)
                                    .accessibility_label(label)
                                    .w_32(),
                            ),
                        ),
                )
                .child(
                    div()
                        .id(row.param.slider_id())
                        .test_support()
                        .w_full()
                        .child(Slider::new(&row.slider).accessibility_label(label)),
                )
                .into_any_element()
        });

        div()
            .id(super::TUNE_PANEL_ID)
            .test_support()
            .h_flex()
            .flex_wrap()
            .gap_x(rems(space::SECTION_GAP))
            .gap_y(rems(space::BLOCK_GAP))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::PANE_PAD))
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .children(rows.map(|row| {
                // A flexible column: the panel fits as many as the page holds and
                // they share the line, instead of a fixed width that leaves a
                // ragged edge on a wide window and overflows a narrow one. The
                // maximum keeps one control from stretching across the page when
                // it is the only one on its line.
                div()
                    .flex_1()
                    .min_w(rems(14.))
                    .max_w(rems(24.))
                    .child(row)
                    .into_any_element()
            }))
            // Last: `hidden` must win over the `h_flex` display above.
            .when(!self.tune_open, |this| this.hidden())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use autosched_core::schedule::StrategyPreset;

    #[test]
    fn every_preset_value_sits_inside_its_range() {
        for preset in StrategyPreset::ALL {
            let params = preset.params();
            for param in Param::ALL {
                let (min, max, _) = param.range();
                let value = param.get(&params);
                assert!(
                    (min..=max).contains(&value),
                    "{} of {} is {value}, outside {min}..={max}",
                    param.label(),
                    preset.label()
                );
                assert_eq!(param.clamp(value), value, "a preset value is exact");
            }
        }
    }

    #[test]
    fn get_and_set_round_trip() {
        for param in Param::ALL {
            let mut params = StrategyParams::default();
            param.set(&mut params, 2.0);
            assert_eq!(param.get(&params), 2.0, "{}", param.label());
        }
    }

    /// The floor's day count is a count: the field rounds it, and a value it
    /// cannot mean is no working day at all.
    #[test]
    fn the_floor_day_count_is_rounded_and_never_impossible() {
        let mut params = StrategyParams::default();
        Param::HardFloorDays.set(&mut params, 3.4);
        assert_eq!(params.hard_floor_days, 3);
        Param::HardFloorDays.set(&mut params, -2.0);
        assert_eq!(params.hard_floor_days, 0);
        Param::HardFloorDays.set(&mut params, f64::NAN);
        assert_eq!(params.hard_floor_days, 0);
        assert_eq!(Param::HardFloorDays.get(&params), 0.0);
    }

    #[test]
    fn clamp_keeps_the_value_inside_the_range_and_rounds_it() {
        assert_eq!(Param::Alpha.clamp(9.0), 3.0);
        assert_eq!(Param::Alpha.clamp(-1.0), 0.0);
        assert_eq!(Param::Alpha.clamp(1.4000001), 1.4);
        assert_eq!(Param::Rho.clamp(0.30000001), 0.3);
        assert_eq!(Param::HalfLife.clamp(7.4), 7.4);
        assert_eq!(Param::MaxSlice.clamp(0.1), 0.5);
    }
    #[test]
    fn format_drops_trailing_zeros() {
        assert_eq!(Param::Alpha.format(1.0), "1");
        assert_eq!(Param::Alpha.format(1.5), "1.5");
        assert_eq!(Param::Rho.format(0.05), "0.05");
        assert_eq!(Param::HalfLife.format(14.0), "14");
    }

    #[test]
    fn a_parameter_keeps_its_position_in_the_panel() {
        assert_eq!(Param::Alpha.index(), 0);
        assert_eq!(Param::HalfLife.index(), 6);
        assert_eq!(Param::Safety.index(), 7);
        assert_eq!(Param::HardFloorUrgency.index(), 9);
        assert_eq!(Param::Alpha.number_id().to_string(), "tune-value-0");
        assert_eq!(Param::HalfLife.slider_id().to_string(), "tune-slider-6");
        assert_eq!(Param::Safety.number_id().to_string(), "tune-value-7");
    }
}
