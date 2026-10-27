//! The one spacing scale of the application (`docs/spec/08-ui.md` §Layout &
//! balance: "one spacing scale for the whole app ... from the design guides").
//!
//! The scale is the ecosystem's own (GPUI Kit Design Guides §Radius, spacing,
//! and density): 2, 4, 8, 12, 16, 24 and 32 px at the default rem. It is
//! *relative*, so it zooms with the base font: every value here is in rem and
//! call sites resolve it with `rems(...)`.
//!
//! What this module adds to the raw numbers is the naming. A view asks for the
//! *relationship* it needs — "these are two parts of one control", "this is a
//! separate section" — instead of picking a number, which is how four pages
//! ended up with four different insets for the same job. The GPUI helpers
//! (`gap_1`, `gap_2`, `gap_3`, …) are these same steps; the constants below are
//! for the layout (page, pane, row, section) that the scale is *for*.

use gpui_kit::Rems;
use gpui_kit::rems;

/// The steps of the scale, named by the relationship the design guides give
/// each one (`2, 4, 8, 12, 16, 24, 32` px at the default 16 px rem).
pub mod step {
    /// 2 px: an optical correction (icon baseline, a compact separator).
    pub const OPTICAL: f32 = 0.125;
    /// 4 px: parts of one control (icon/label, title/description).
    pub const PARTS: f32 = 0.25;
    /// 8 px: closely related controls (the items of one row).
    pub const CONTROLS: f32 = 0.5;
    /// 12 px: one content group (compact form rows, list row insets).
    pub const GROUP: f32 = 0.75;
    /// 16 px: separate groups in one section; panel padding.
    pub const PANE: f32 = 1.;
    /// 24 px: separate sections in a page or an inspector.
    pub const SECTION: f32 = 1.5;
    /// 32 px: a major region boundary (page bands, empty-state breathing).
    pub const REGION: f32 = 2.;
}

/// The inset of a page's content from the pane that holds it.
pub const PAGE_PAD: f32 = step::PANE;

/// The inset of a pane's own content from the pane's edges.
pub const PANE_PAD: f32 = step::PANE;

/// The gap between a label and the value or control it names.
pub const LABEL_GAP: f32 = step::PARTS;

/// The gap between the items of one row or one group.
pub const GROUP_GAP: f32 = step::CONTROLS;

/// The gap between a titled block and the rows under it.
pub const BLOCK_GAP: f32 = step::GROUP;

/// The gap between two sections of a page or an inspector.
pub const SECTION_GAP: f32 = step::SECTION;

/// The horizontal inset of one row of a list or a tree.
pub const ROW_PAD_X: f32 = step::GROUP;

/// The vertical inset of one row of a list or a tree.
pub const ROW_PAD_Y: f32 = step::CONTROLS;

/// The height of one tree row: a dense, single-line row (Design Guides
/// §Density tiers: compact for repeated professional data).
pub const TREE_ROW: f32 = step::REGION;

/// [`PAGE_PAD`] as a length.
pub fn page_pad() -> Rems {
    rems(PAGE_PAD)
}

/// [`PANE_PAD`] as a length.
pub fn pane_pad() -> Rems {
    rems(PANE_PAD)
}

/// [`LABEL_GAP`] as a length.
pub fn label_gap() -> Rems {
    rems(LABEL_GAP)
}

/// [`GROUP_GAP`] as a length.
pub fn group_gap() -> Rems {
    rems(GROUP_GAP)
}

/// [`BLOCK_GAP`] as a length.
pub fn block_gap() -> Rems {
    rems(BLOCK_GAP)
}

/// [`SECTION_GAP`] as a length.
pub fn section_gap() -> Rems {
    rems(SECTION_GAP)
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The scale is the ecosystem's own: every step is one of the design
    /// guides' values at a 16 px rem, in increasing order.
    #[test]
    fn the_steps_are_the_designed_scale() {
        let steps = [
            step::OPTICAL,
            step::PARTS,
            step::CONTROLS,
            step::GROUP,
            step::PANE,
            step::SECTION,
            step::REGION,
        ];
        let pxs: Vec<f32> = steps.iter().map(|step| step * 16.).collect();
        assert_eq!(pxs, [2., 4., 8., 12., 16., 24., 32.]);
        assert!(steps.windows(2).all(|pair| pair[0] < pair[1]));
    }

    /// Related things are closer than separate things: the relationships a view
    /// asks for keep the guides' ordering (Design Guides §Spatial grammar).
    #[test]
    fn closer_relationships_take_smaller_steps() {
        let relationships = [
            ("label and its value", LABEL_GAP),
            ("items of one group", GROUP_GAP),
            ("a block and its rows", BLOCK_GAP),
            ("two sections", SECTION_GAP),
            ("two regions", step::REGION),
        ];
        assert!(
            relationships.windows(2).all(|pair| pair[0].1 < pair[1].1),
            "the relationships are out of order: {relationships:?}"
        );
    }

    /// The row insets stay in the guides' band for repeated data, and a tree
    /// row is one of the documented dense row heights.
    #[test]
    fn rows_stay_compact() {
        assert!((8. ..=12.).contains(&(ROW_PAD_X * 16.)));
        assert!((4. ..=8.).contains(&(ROW_PAD_Y * 16.)));
        assert_eq!(TREE_ROW * 16., 32.);
    }
}
