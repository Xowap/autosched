//! Strategy parameters and presets (spec 04 §Strategies).
//!
//! The presets are a *Strategy* (GoF): [`StrategyPreset::params`] is the single
//! place a policy is defined, [`StrategyPreset::detect`] maps a parameter set
//! back to its preset (or "Custom" when it matches none).

use serde::{Deserialize, Serialize};

use crate::sequence::DEFAULT_ESTIMATE_HOURS;

/// Tunable parameters of the hierarchical surplus round robin scheduler.
///
/// [`Default`] is the "Balanced" preset. Presets are produced by
/// [`StrategyPreset::params`]; the UI edits a copy and detects when it no
/// longer matches a preset ("Custom").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrategyParams {
    /// `α`: exponent applied to the priority factor `P`.
    pub alpha: f64,
    /// `β`: exponent applied to the urgency `U`.
    pub beta: f64,
    /// `γ`: scaling of the initial surplus derived from history.
    pub gamma: f64,
    /// `ρ`: urgency propagation from descendants to buckets, in `[0, 1]`.
    pub rho: f64,
    /// `δ`: exponent of the size factor `S` (quick wins); `0` disables it.
    pub delta: f64,
    /// Maximum length of a single suggested slice, in hours.
    pub max_slice_hours: f64,
    /// Half-life of the served-hours decay, in days.
    pub half_life_days: f64,
    /// Intervals older than this are ignored by the history signal, in days.
    pub lookback_days: f64,
    /// `k_soft`: slope of the soft-deadline urgency curve.
    pub k_soft: f64,
    /// `k_hard`: slope of the hard-deadline urgency curve.
    pub k_hard: f64,
    /// Fraction of the focus hours left before a hard deadline a sequence may
    /// take to finish (`safety`, spec 04 §Hard deadlines are guarantees):
    /// `0.7` leaves a 30 % margin.
    pub safety: f64,
    /// A hard deadline within this many working days floors the urgency at
    /// `hard_floor_urgency` (spec 04 §Node weights).
    pub hard_floor_days: u32,
    /// The urgency floor of a hard deadline in its last `hard_floor_days`
    /// working days (spec 04 §Node weights).
    pub hard_floor_urgency: f64,
    /// Base quantum of the surplus round robin, in hours.
    pub quantum_hours: f64,
    /// Maximum number of suggested packets.
    pub max_suggestions: usize,
    /// Stop once simulated hours reach this horizon.
    pub horizon_hours: f64,
    /// Fallback estimate for a leaf without one (spec 03).
    pub default_estimate_hours: f64,
}

impl Default for StrategyParams {
    fn default() -> Self {
        StrategyPreset::Balanced.params()
    }
}

/// The selectable strategies of the Scheduling tab (spec 04 §Strategies).
///
/// "Custom" is not a variant: the UI keeps a [`StrategyParams`] copy and shows
/// "Custom" when [`StrategyPreset::detect`] returns [`None`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyPreset {
    /// Balanced (default).
    Balanced,
    /// Deadline first.
    DeadlineFirst,
    /// Overlooked first.
    OverlookedFirst,
    /// Priority first.
    PriorityFirst,
    /// Quick wins.
    QuickWins,
}

impl StrategyPreset {
    /// All presets, in display order.
    pub const ALL: [StrategyPreset; 5] = [
        StrategyPreset::Balanced,
        StrategyPreset::DeadlineFirst,
        StrategyPreset::OverlookedFirst,
        StrategyPreset::PriorityFirst,
        StrategyPreset::QuickWins,
    ];

    /// Human label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            StrategyPreset::Balanced => "Balanced",
            StrategyPreset::DeadlineFirst => "Deadline first",
            StrategyPreset::OverlookedFirst => "Overlooked first",
            StrategyPreset::PriorityFirst => "Priority first",
            StrategyPreset::QuickWins => "Quick wins",
        }
    }

    /// The parameters of this preset.
    pub fn params(self) -> StrategyParams {
        let common = StrategyParams {
            alpha: 1.0,
            beta: 1.0,
            gamma: 1.0,
            rho: 0.5,
            delta: 0.0,
            max_slice_hours: 3.0,
            half_life_days: 7.0,
            lookback_days: 28.0,
            k_soft: 2.0,
            k_hard: 3.0,
            // The guarantee of spec 04 §Hard deadlines are guarantees is the
            // same under every preset: a safety margin, a calendar floor and
            // the urgency it lifts, none of them a matter of taste.
            safety: 0.7,
            hard_floor_days: 2,
            hard_floor_urgency: 10.0,
            quantum_hours: 2.0,
            max_suggestions: 25,
            horizon_hours: 40.0,
            default_estimate_hours: DEFAULT_ESTIMATE_HOURS,
        };
        match self {
            StrategyPreset::Balanced => common,
            StrategyPreset::DeadlineFirst => StrategyParams {
                alpha: 0.5,
                beta: 2.0,
                gamma: 0.3,
                rho: 1.0,
                ..common
            },
            StrategyPreset::OverlookedFirst => StrategyParams {
                alpha: 0.7,
                beta: 0.7,
                gamma: 3.0,
                rho: 0.3,
                max_slice_hours: 2.0,
                half_life_days: 14.0,
                lookback_days: 60.0,
                ..common
            },
            StrategyPreset::PriorityFirst => StrategyParams {
                alpha: 2.0,
                beta: 0.7,
                gamma: 0.5,
                rho: 0.5,
                ..common
            },
            StrategyPreset::QuickWins => StrategyParams {
                alpha: 0.8,
                beta: 1.0,
                gamma: 0.5,
                rho: 0.5,
                delta: 1.0,
                max_slice_hours: 1.5,
                ..common
            },
        }
    }

    /// Identify the preset `params` matches, if any (`None` ⇒ "Custom").
    pub fn detect(params: &StrategyParams) -> Option<StrategyPreset> {
        StrategyPreset::ALL
            .into_iter()
            .find(|preset| &preset.params() == params)
    }
}
