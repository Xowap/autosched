//! The resizable panes of a page: their widths, their limits, and the setting
//! they are remembered in (`docs/spec/08-ui.md` §Layout & balance).
//!
//! Every multi-pane page has the same shape: a **primary pane** (the list, the
//! tree, the form) that takes what is left of the window, and one or two
//! **secondary panes** (details, inspector, explanation, the top picks) that
//! open at a comfortable reading width and keep it when the window grows. Each
//! page declares its panes once, with the narrowest and widest width each one
//! may be dragged to; [`Panes`] turns that declaration into the
//! `gpui_kit::component::resizable` panels, reads the widths the user left
//! behind from `setting["ui.panes.<page>"]`, and writes them back when a
//! divider is dragged.
//!
//! The widths are stored in **rem** so they follow the base font, and a width a
//! window can no longer hold is given back down to the pane's minimum
//! (Design Guides §Proportion and layer hierarchy: "clamp restored values
//! against the current window").

use std::collections::BTreeMap;
use std::ops::Range;

use autosched_db::repo;
use gpui_kit::component::resizable::{ResizablePanel, ResizableState, resizable_panel};
use gpui_kit::{AnyWindowHandle, App, AppContext as _, Context, Entity, Pixels, Window, px, rems};
use sea_orm::ConnectionTrait;

use crate::services::Services;

/// The width the shell's sidebar takes: the kit's own `Sidebar` default, which
/// a page subtracts from the window to know how much its panes may use.
///
/// The panes' minima are chosen so that they still fit beside it at the
/// window's minimum size (`crate::window`, 960×600), which is what makes this a
/// constant rather than a measurement.
pub const SIDEBAR_WIDTH: f32 = 255.;

/// The screen a set of panes belongs to: what `setting["ui.panes.<screen>"]`
/// names it (spec 08 §Layout & balance).
///
/// The Settings window is a screen of its own, not a destination of the shell,
/// which is why this is not the shell's `Page`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The Triage page: list | details.
    Triage,
    /// The Work buckets page: tree | inspector.
    Buckets,
    /// The Scheduling page: top picks | list | explanation.
    Schedule,
    /// The Settings window: sections | form.
    Settings,
}

impl Screen {
    /// The name the setting uses.
    pub fn key(self) -> &'static str {
        match self {
            Screen::Triage => "triage",
            Screen::Buckets => "buckets",
            Screen::Schedule => "schedule",
            Screen::Settings => "settings",
        }
    }
}

/// The widths `setting["ui.panes.<page>"]` holds: one entry per pane the user
/// has sized, in rem, by the pane's name.
pub type Widths = BTreeMap<String, f32>;

/// The width a pane opens with when the database remembers nothing for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Opening {
    /// This width, in rem.
    Width(f32),
    /// What is left of the page after the panes that keep a width: the primary
    /// pane.
    Rest,
    /// A pane that collapses to a rail in a narrow window (spec 08: the top
    /// picks are collapsed, not gone, below ~1240 px).
    Collapsible {
        /// The window width the pane opens collapsed below, in physical pixels.
        from: f32,
        /// The width it takes as a rail, in rem.
        collapsed: f32,
        /// The width from which it shows its content instead of its rail, in
        /// rem: narrower than this it is a rail, however it got that narrow.
        cards: f32,
        /// The width it opens with in a window that is wide enough, in rem.
        open: f32,
    },
}

impl Opening {
    /// The width this opening means in a window `window_width` wide, in rem;
    /// `None` for [`Opening::Rest`].
    fn width(self, window_width: Pixels) -> Option<f32> {
        match self {
            Opening::Width(rem) => Some(rem),
            Opening::Rest => None,
            Opening::Collapsible {
                from,
                collapsed,
                open,
                ..
            } => Some(match window_width >= px(from) {
                true => open,
                false => collapsed,
            }),
        }
    }
}

impl From<f32> for Opening {
    fn from(rem: f32) -> Self {
        Opening::Width(rem)
    }
}

/// One pane of a page: the name its width is remembered under, how it opens,
/// and how far it may be dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pane {
    name: &'static str,
    opening: Opening,
    min: f32,
    max: f32,
    keep: bool,
}

impl Pane {
    /// A pane called `name`, opening with `opening`, draggable from 12 to 34 rem
    /// — the comfortable reading width of spec 08 — and giving its space back
    /// when the window shrinks.
    pub fn new(name: &'static str, opening: impl Into<Opening>) -> Self {
        Self {
            name,
            opening: opening.into(),
            min: 12.,
            max: 34.,
            keep: false,
        }
    }

    /// The narrowest width this pane may be dragged to, in rem: the width at
    /// which its own content still fits.
    pub fn min(mut self, rem: f32) -> Self {
        self.min = rem;
        self
    }

    /// The widest width this pane may be dragged to, in rem.
    pub fn max(mut self, rem: f32) -> Self {
        self.max = rem;
        self
    }

    /// Keep this pane's width when the window is resized (a secondary pane; the
    /// primary takes the surplus instead).
    pub fn keep(mut self) -> Self {
        self.keep = true;
        self
    }

    /// The name the pane's width is remembered under.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether the pane takes what is left of the page.
    pub fn is_primary(&self) -> bool {
        self.opening == Opening::Rest
    }

    /// The narrowest width the pane still works at, in rem: what the pages'
    /// own minima are checked against.
    pub fn narrowest(&self) -> f32 {
        self.min
    }

    /// Whether the pane shows its content at `rem` or its rail, for a pane that
    /// can be collapsed; `None` for a pane that always shows its content.
    pub fn is_collapsed(&self, rem: f32) -> Option<bool> {
        match self.opening {
            Opening::Collapsible { cards, .. } => Some(rem < cards),
            _ => None,
        }
    }

    /// The width the pane's content needs to be itself, in rem; `None` for a
    /// pane that has no collapsed form.
    fn cards_from(&self) -> Option<f32> {
        match self.opening {
            Opening::Collapsible { cards, .. } => Some(cards),
            _ => None,
        }
    }

    /// `rem` inside this pane's own range.
    fn clamp(&self, rem: f32) -> f32 {
        rem.max(self.min).min(self.max)
    }

    /// The panel the page mounts: its initial width, its range and whether it
    /// keeps that width across a window resize.
    fn panel(&self, rem: Pixels, width: Option<f32>) -> ResizablePanel {
        let mut panel = resizable_panel().size_range(self.range(rem));
        if let Some(width) = width {
            panel = panel.size(rems(width) * rem);
        }
        if self.keep {
            panel = panel.fixed();
        }
        panel
    }

    /// The panel's range, in physical pixels.
    fn range(&self, rem: Pixels) -> Range<Pixels> {
        rems(self.min) * rem..rems(self.max) * rem
    }
}

/// The panes of one page, mounted: what the database remembers, the state the
/// widths live in, and the panels built from both.
pub struct Panes {
    screen: Screen,
    panes: Vec<Pane>,
    /// The widths the user has given the panes, in rem; `None` for a pane that
    /// still opens the way it declares.
    remembered: Vec<Option<f32>>,
    state: Entity<ResizableState>,
}

impl Panes {
    /// The panes `screen` declares, opening with the widths it declares.
    ///
    /// The widths the database remembers arrive separately
    /// ([`Panes::remember`]), so the page draws its declared layout on the
    /// first frame and settles onto the user's own proportions when they are
    /// read.
    pub fn new<T: 'static>(screen: Screen, panes: Vec<Pane>, cx: &mut Context<T>) -> Self {
        Self {
            screen,
            remembered: vec![None; panes.len()],
            panes,
            state: cx.new(|_| ResizableState::default()),
        }
    }

    /// The state the panel group runs on. The page mounts its group with
    /// `h_resizable(id).with_state(panes.state())`.
    pub fn state(&self) -> &Entity<ResizableState> {
        &self.state
    }

    /// The setting these widths are remembered in (spec 08:
    /// `setting["ui.panes.<screen>"]`).
    pub fn key(&self) -> String {
        setting_key(self.screen)
    }

    /// The panel of pane `ix`, as the page mounts it.
    pub fn panel(&self, ix: usize, window: &Window) -> ResizablePanel {
        self.pane(ix)
            .panel(window.rem_size(), self.width(ix, window))
    }

    /// The width pane `ix` opens with in this window, in rem: what the user last
    /// dragged (or what the pane declares), fitted to the window.
    pub fn width(&self, ix: usize, window: &Window) -> Option<f32> {
        self.fitted(window)[ix]
    }

    /// The width pane `ix` takes when the user opens it, in rem: the open width
    /// of a collapsible pane, the width it declares otherwise.
    pub fn opened(&self, ix: usize) -> Option<f32> {
        match self.pane(ix).opening {
            Opening::Width(rem) => Some(rem),
            Opening::Rest => None,
            Opening::Collapsible { open, .. } => Some(open),
        }
    }

    /// The width a collapsible pane `ix` takes when it is collapsed, in rem;
    /// `None` for a pane that cannot be collapsed.
    pub fn collapsed(&self, ix: usize) -> Option<f32> {
        match self.pane(ix).opening {
            Opening::Collapsible { collapsed, .. } => Some(collapsed),
            _ => None,
        }
    }

    /// Whether pane `ix` shows its content at `rem` or its rail, for a pane that
    /// can be collapsed; `None` for a pane that always shows its content.
    pub fn is_collapsed(&self, ix: usize, rem: f32) -> Option<bool> {
        self.pane(ix).is_collapsed(rem)
    }

    /// Whether this window could hold pane `ix` at the width it opens with: a
    /// collapsible pane whose content does not fit stays its rail, so the
    /// control that opens it would have nothing to do (spec 08 §Layout &
    /// balance).
    pub fn affords(&self, ix: usize, window: &Window) -> bool {
        let Some(open) = self.opened(ix) else {
            return false;
        };
        let mut wanted = self.remembered.clone();
        if let Some(slot) = wanted.get_mut(ix) {
            *slot = Some(self.pane(ix).clamp(open));
        }
        let fitted = fit(
            &self.panes,
            &wanted,
            window.bounds().size.width,
            window.rem_size().as_f32(),
        );
        fitted
            .get(ix)
            .copied()
            .flatten()
            .is_some_and(|rem| self.pane(ix).is_collapsed(rem) == Some(false))
    }

    /// The width pane `ix` has on screen right now, in rem.
    ///
    /// A collapsible pane reads this to know whether it shows its cards or its
    /// rail: what the panel group measured once it has laid out, and what the
    /// pane opens with until then.
    pub fn current(&self, ix: usize, window: &Window, cx: &App) -> f32 {
        let state = self.state.read(cx);
        if state.container_size() > px(0.)
            && let Some(size) = state.sizes().get(ix)
        {
            return size.as_f32() / window.rem_size().as_f32();
        }
        self.width(ix, window).unwrap_or_else(|| self.pane(ix).min)
    }

    /// Give pane `ix` the width `rem` and move its divider to it: what a
    /// collapsible pane's toggle does (spec 08).
    pub fn set<T: 'static>(
        &mut self,
        ix: usize,
        rem: f32,
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        self.remembered[ix] = Some(self.pane(ix).clamp(rem));
        if let Some(width) = self.fitted(window)[ix] {
            self.state.update(cx, |state, cx| {
                state.resize_panel(ix, rems(width) * window.rem_size(), window, cx)
            });
        }
        cx.notify();
    }

    /// Take the widths the database remembers, by pane name, and move the
    /// dividers to them.
    ///
    /// A name this screen has no pane for, and a width that is not a number,
    /// are left out with a warning: a stale preference is not a reason to lay
    /// the page out wrongly.
    pub fn remember<T: 'static>(
        &mut self,
        widths: Widths,
        window: &mut Window,
        cx: &mut Context<T>,
    ) {
        for (name, rem) in widths {
            let Some(ix) = self.panes.iter().position(|pane| pane.name == name) else {
                tracing::warn!(
                    screen = self.screen.key(),
                    %name,
                    "a remembered pane that this screen has no pane for"
                );
                continue;
            };
            if !rem.is_finite() {
                tracing::warn!(
                    screen = self.screen.key(),
                    %name,
                    width = rem,
                    "a remembered pane width that is not a number"
                );
                continue;
            }
            self.remembered[ix] = Some(self.pane(ix).clamp(rem));
        }

        let moved: Vec<(usize, f32)> = self
            .fitted(window)
            .into_iter()
            .enumerate()
            .filter_map(|(ix, width)| {
                let width = width?;
                ((self.current(ix, window, cx) - width).abs() > 0.5).then_some((ix, width))
            })
            .collect();
        for (ix, width) in moved {
            self.state.update(cx, |state, cx| {
                state.resize_panel(ix, rems(width) * window.rem_size(), window, cx)
            });
        }
    }

    /// Re-fit the panes to the window they are in: a pane the window can no
    /// longer hold gives width back, down to its minimum, and a collapsible pane
    /// that no longer has room for its content becomes its rail (spec 08: the
    /// top picks are "collapsed ... instead of disappearing").
    ///
    /// Called while the page draws itself, the way the panel group adjusts its
    /// own sizes: this version of GPUI reports no window-resize event, so the
    /// first frame after the resize is what notices it. It only ever shrinks a
    /// pane, so it never argues with a divider the user just dragged.
    pub fn refit<T: 'static>(&mut self, window: &mut Window, cx: &mut Context<T>) {
        let rem = window.rem_size();
        if self.state.read(cx).container_size() <= px(0.) {
            return;
        }
        let measured: Vec<Option<f32>> = self
            .state
            .read(cx)
            .sizes()
            .iter()
            .map(|size| Some(size.as_f32() / rem.as_f32()))
            .collect();
        let fitted = fit(
            &self.panes,
            &measured,
            window.bounds().size.width,
            rem.as_f32(),
        );
        let shrink: Vec<(usize, f32)> = fitted
            .iter()
            .zip(&measured)
            .enumerate()
            .filter_map(|(ix, (want, current))| {
                let (want, current) = ((*want)?, (*current)?);
                (want + 0.5 < current).then_some((ix, want))
            })
            .collect();
        for (ix, want) in shrink {
            self.state.update(cx, |state, cx| {
                state.resize_panel(ix, rems(want) * rem, window, cx)
            });
        }
    }

    /// The callback that remembers the widths the user drags:
    /// `h_resizable(id).on_resize(panes.on_resize(&services))`.
    pub fn on_resize(
        &self,
        services: &Services,
    ) -> impl Fn(&Entity<ResizableState>, &mut Window, &mut App) + use<> {
        let services = services.clone();
        let key = self.key();
        let names: Vec<&'static str> = self.panes.iter().map(Pane::name).collect();

        move |state: &Entity<ResizableState>, window: &mut Window, cx: &mut App| {
            let rem = window.rem_size().as_f32();
            let widths: Widths = state
                .read(cx)
                .sizes()
                .iter()
                .zip(&names)
                .map(|(size, name)| ((*name).to_owned(), size.as_f32() / rem))
                .collect();

            let database = services.database().clone();
            let key = key.clone();
            // Nothing waits for the write: the layout is already on screen, and
            // a preference that cannot be saved only costs the next start.
            drop(services.spawn(async move {
                if let Err(error) = repo::settings::set(&database, &key, &widths).await {
                    tracing::error!(%error, key, "cannot remember the panes' widths");
                }
            }));
        }
    }

    /// The pane at `ix`.
    fn pane(&self, ix: usize) -> &Pane {
        &self.panes[ix]
    }

    /// The widths of every pane in `window`, in rem: the panes that keep a width
    /// keep it, the primary keeps what is left (`None` when nothing has been
    /// remembered for it), and a window too small for both takes the difference
    /// back from the panes that keep a width, down to their minimum.
    fn fitted(&self, window: &Window) -> Vec<Option<f32>> {
        fit(
            &self.panes,
            &self.remembered,
            window.bounds().size.width,
            window.rem_size().as_f32(),
        )
    }
}

/// The width of every pane of a window `window_width` wide with a `rem`-pixel
/// font, in rem: the panes that keep a width keep it, the primary keeps what is
/// left (`None` when nothing has been remembered for it), and a window too small
/// for the panes takes the difference back from the panes that keep a width,
/// down to their minimum.
///
/// Pure, so the whole layout rule is testable without a window: the pages'
/// declared minima are what decide whether the panes still fit
/// (`every_page_fits_at_the_window_minimum`).
fn fit(
    panes: &[Pane],
    remembered: &[Option<f32>],
    window_width: Pixels,
    rem: f32,
) -> Vec<Option<f32>> {
    let available = ((window_width.as_f32() - SIDEBAR_WIDTH) / rem).max(0.);
    let primary = panes.iter().position(Pane::is_primary);
    let primary_min = primary.map_or(0., |ix| panes[ix].min);

    let mut widths: Vec<Option<f32>> = panes
        .iter()
        .enumerate()
        .map(|(ix, pane)| {
            let wanted = remembered
                .get(ix)
                .copied()
                .flatten()
                .or(pane.opening.width(window_width));
            wanted.map(|rem| pane.clamp(rem))
        })
        .collect();

    let beside: f32 = widths
        .iter()
        .enumerate()
        .filter(|(ix, _)| Some(*ix) != primary)
        .map(|(_, width)| width.unwrap_or(0.))
        .sum();
    let room = available - primary_min;
    if beside <= room || beside <= 0. {
        return widths;
    }

    // The window cannot hold them all: every pane that keeps a width gives back
    // the same share of what it holds above its own minimum, so the proportions
    // the user chose survive (Design Guides §Proportion and layer hierarchy).
    //
    // A collapsible pane squeezed below the width its content needs becomes its
    // rail instead — a column of cards that cannot show a ticket is worse than
    // none — and the width it gives up goes back to the panes that keep a
    // width. Which panes are rails changes how much room the others have, so
    // the distribution is redone until no pane turns into one.
    let wanted = widths.clone();
    let mut rails = vec![false; panes.len()];
    loop {
        // What the panes beside the primary need: a pane in its rail needs the
        // rail's own width, which is why it is counted even while it is railed.
        let beside: f32 = wanted
            .iter()
            .enumerate()
            .filter(|(ix, _)| Some(*ix) != primary)
            .map(|(ix, width)| match rails[ix] {
                true => collapsed_width(&panes[ix]).unwrap_or(0.),
                false => width.unwrap_or(0.),
            })
            .sum();
        let over: f32 = wanted
            .iter()
            .enumerate()
            .filter(|(ix, _)| Some(*ix) != primary && !rails[*ix])
            .map(|(ix, width)| width.unwrap_or(0.) - panes[ix].min)
            .sum();
        let give_back = (beside - room).max(0.);
        let mut turned = Vec::new();

        for (ix, width) in widths.iter_mut().enumerate() {
            let pane = &panes[ix];
            let Some(wants) = wanted[ix] else {
                *width = None;
                continue;
            };
            if rails[ix] {
                *width = Some(pane.clamp(collapsed_width(pane).unwrap_or(pane.min)));
                continue;
            }
            if Some(ix) == primary {
                *width = Some(wants);
                continue;
            }
            let share = match over > 0. {
                true => give_back * (wants - pane.min) / over,
                false => match beside > 0. {
                    true => give_back * wants / beside,
                    false => 0.,
                },
            };
            let fitted = pane.clamp(wants - share).max(pane.min);
            if pane.cards_from().is_some_and(|cards| fitted < cards) {
                rails[ix] = true;
                turned.push(ix);
                *width = Some(pane.clamp(collapsed_width(pane).unwrap_or(pane.min)));
                continue;
            }
            *width = Some(fitted);
        }

        if turned.is_empty() {
            return widths;
        }
    }
}

/// The width a collapsible pane takes as a rail, in rem.
fn collapsed_width(pane: &Pane) -> Option<f32> {
    match pane.opening {
        Opening::Collapsible { collapsed, .. } => Some(collapsed),
        _ => None,
    }
}

/// Element id of the divider between pane `ix` and pane `ix + 1`, as the panel
/// group registers it for the UI tests and the screenshot driver.
pub fn handle_id(ix: usize) -> gpui_kit::ElementId {
    ("resizable-handle", ix).into()
}

/// The setting a screen's pane widths are remembered in (spec 08 §Layout &
/// balance: `setting["ui.panes.<page>"]`).
pub fn setting_key(screen: Screen) -> String {
    format!("ui.panes.{}", screen.key())
}

/// Read the widths `screen` remembers and give them to the view that owns them.
///
/// The view draws its declared layout until the answer arrives and settles onto
/// the remembered widths then: the panes are a preference, not data the page
/// cannot be shown without. `panes` names the [`Panes`] field of the view,
/// which is what lets this stay one function instead of four.
pub fn load<T: 'static>(
    services: &Services,
    screen: Screen,
    window: AnyWindowHandle,
    cx: &mut Context<T>,
    panes: impl Fn(&mut T) -> &mut Panes + 'static,
) {
    let database = services.database().clone();
    let key = setting_key(screen);
    let receiver = {
        let key = key.clone();
        services.spawn(async move { remembered(&database, &key).await })
    };

    cx.spawn(async move |this, cx| {
        let widths = match receiver.await {
            Ok(Ok(widths)) => widths,
            Ok(Err(error)) => {
                tracing::error!(%error, key, "cannot read the panes' widths");
                return;
            }
            Err(_) => {
                tracing::error!(key, "the task that reads the panes' widths stopped");
                return;
            }
        };
        let _ = cx.update_window(window, |_, window, cx| {
            this.update(cx, |view, cx| panes(view).remember(widths, window, cx))
        });
    })
    .detach();
}

/// The widths `setting["ui.panes.<screen>"]` remembers, by pane name.
///
/// A screen reads this on its own load task and hands it to
/// [`Panes::remember`].
pub async fn remembered(
    db: &impl ConnectionTrait,
    key: &str,
) -> autosched_db::error::Result<Widths> {
    Ok(repo::settings::get::<Widths>(db, key)
        .await?
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A window of `width` logical pixels at the default 16 px rem.
    fn window_of(width: f32) -> Pixels {
        px(width)
    }

    fn triage() -> Vec<Pane> {
        vec![
            Pane::new("list", Opening::Rest).min(16.).max(60.),
            Pane::new("details", 26.).min(20.).max(34.).keep(),
        ]
    }

    /// The panes of a layout, fitted to a window: the rule is pure.
    fn fitted(panes: &[Pane], remembered: &[Option<f32>], width: f32) -> Vec<Option<f32>> {
        fit(panes, remembered, window_of(width), 16.)
    }

    fn schedule() -> Vec<Pane> {
        vec![
            Pane::new(
                "picks",
                Opening::Collapsible {
                    from: 1240.,
                    collapsed: 2.5,
                    cards: 10.,
                    open: 12.5,
                },
            )
            .min(2.5)
            .max(20.)
            .keep(),
            Pane::new("list", Opening::Rest).min(21.).max(70.),
            Pane::new("explain", 22.).min(15.).max(34.).keep(),
        ]
    }

    fn buckets() -> Vec<Pane> {
        vec![
            Pane::new("tree", Opening::Rest).min(17.).max(50.),
            Pane::new("inspector", 30.).min(20.).max(34.).keep(),
        ]
    }

    fn settings() -> Vec<Pane> {
        vec![
            Pane::new("sections", 12.).min(10.).max(18.).keep(),
            Pane::new("form", Opening::Rest).min(26.).max(70.),
        ]
    }

    #[test]
    fn the_secondary_pane_opens_at_its_declared_width_and_the_primary_takes_the_rest() {
        let widths = fitted(&triage(), &[None, None], 1280.);
        assert_eq!(widths, [None, Some(26.)]);
    }

    #[test]
    fn a_remembered_width_wins_over_the_declared_one() {
        let widths = fitted(&triage(), &[Some(27.), Some(24.)], 1280.);
        assert_eq!(widths, [Some(27.), Some(24.)]);
    }

    #[test]
    fn a_remembered_width_outside_its_range_is_clamped() {
        let widths = fitted(&triage(), &[Some(4.), Some(80.)], 1280.);
        assert_eq!(widths, [Some(16.), Some(34.)]);
    }

    /// A window that cannot hold both panes gives the difference back to the
    /// pane that keeps a width, down to its minimum.
    #[test]
    fn a_narrow_window_takes_space_back_from_the_secondary_pane() {
        let widths = fitted(&triage(), &[None, Some(34.)], 900.);
        let details = widths[1].expect("the details pane keeps a width");
        assert!(details < 34., "the details pane gave nothing back");
        assert!(details >= 20., "the details pane went below its minimum");

        // At the window's own minimum the declared panes fit the page.
        assert_eq!(fitted(&triage(), &[None, None], 960.), [None, Some(26.)]);
    }

    /// The collapsible pane opens as a rail in a narrow window and as a column
    /// in a wide one (spec 08: the top picks are collapsed below ~1240 px).
    #[test]
    fn the_collapsible_pane_opens_as_a_rail_below_its_threshold() {
        let panes = schedule();

        let wide = fitted(&panes, &[None, None, None], 1600.);
        assert_eq!(wide[0], Some(12.5));
        let narrow = fitted(&panes, &[None, None, None], 1000.);
        assert_eq!(narrow[0], Some(2.5));
        // Neither window changes what the other panes open with.
        assert_eq!(narrow[2], Some(22.));
    }

    /// A collapsible pane squeezed by the window becomes its rail, and the
    /// width it gives up keeps the other panes where they were rather than
    /// squeezing them below their own minima.
    #[test]
    fn a_squeezed_collapsible_pane_becomes_its_rail() {
        let panes = schedule();
        // The user opened the picks in a wide window, then made it narrow.
        let widths = fitted(&panes, &[Some(12.5), None, Some(22.)], 1000.);
        assert_eq!(widths[0], Some(2.5), "the top picks are not a rail");
        assert_eq!(
            widths[2],
            Some(22.),
            "the explanation gave room to a rail it did not need"
        );

        // A window that cannot hold the rail beside the others either takes the
        // difference back from them — never past their minimum, and never so
        // much that the panes no longer tile the window.
        for window in [1000., 960.] {
            let widths = fitted(&panes, &[Some(12.5), None, Some(22.)], window);
            let beside: f32 = widths[0].unwrap() + widths[2].unwrap();
            assert_eq!(widths[0], Some(2.5));
            assert!(widths[2].unwrap() >= 18., "{widths:?}");
            assert!(
                beside + 21. <= (window - SIDEBAR_WIDTH) / 16. + 0.01,
                "the panes overflow the {window} px window: {widths:?}"
            );
        }
    }

    /// A pane the window can no longer hold at the width it opens with is not
    /// something a control should offer to open.
    #[test]
    fn a_rail_that_cannot_be_opened_is_reported() {
        let panes = schedule();
        let wants_open = |window| {
            let fitted = fit(&panes, &[Some(12.5), None, None], window_of(window), 16.);
            fitted[0].is_some_and(|rem| panes[0].is_collapsed(rem) == Some(false))
        };
        assert!(wants_open(1280.), "the picks do not open in a wide window");
        assert!(
            !wants_open(960.),
            "the picks claim to open in a window that cannot hold them"
        );
    }

    /// The panes of every screen fit beside the sidebar at the smallest window
    /// the shell allows: nothing is clipped at the minimum (spec 08 §Layout &
    /// balance).
    #[test]
    fn every_page_fits_at_the_window_minimum() {
        const MIN_WIDTH: f32 = 960.;
        let room = (MIN_WIDTH - SIDEBAR_WIDTH) / 16.;

        for (screen, panes) in [
            (Screen::Triage, triage()),
            (Screen::Buckets, buckets()),
            (Screen::Schedule, schedule()),
            (Screen::Settings, settings()),
        ] {
            let floor: f32 = panes.iter().map(Pane::narrowest).sum();
            assert!(
                floor <= room,
                "the {} panes need {floor} rem at their minimum, {room} are there",
                screen.key()
            );
        }
    }

    #[test]
    fn the_setting_names_the_screen() {
        assert_eq!(setting_key(Screen::Buckets), "ui.panes.buckets");
        assert_eq!(setting_key(Screen::Triage), "ui.panes.triage");
        assert_eq!(setting_key(Screen::Settings), "ui.panes.settings");
    }
}
