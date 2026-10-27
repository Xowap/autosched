//! The "Assign to bucket…" picker of the Triage tab (spec 08): a searchable
//! list of bucket paths plus `Root`, opened from the button or with `a`.
//!
//! It is a [`Popover`] holding a [`Command`] palette, so the search field,
//! the keyboard navigation, the confirmation and the dismissal are the
//! component's, not a copy of them: the tab only decides which buckets are
//! offered and what choosing one does.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, ThemeStyled as _,
    button::Button,
    command::{Command, CommandItem},
    popover::Popover,
    v_flex,
};
use gpui_kit::{
    Anchor, Context, Focusable as _, IntoElement, ParentElement as _, SharedString, Styled as _,
    div, rems,
};

use super::TriageView;
use super::list::{ASSIGN_BUCKET_ID, bucket_icon};
use super::model::BucketPath;

/// Element id of the picker surface.
pub const PICKER_ID: &str = "assign-bucket-picker";

/// How wide the picker is, in rem: room for `Clients / Food@Home` and the
/// search field without stretching the popover across the window.
const WIDTH_REMS: f32 = 20.;

impl TriageView {
    /// The "Assign to bucket…" button and the picker it opens.
    pub(super) fn assign_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let targets = self
            .data()
            .map(|data| data.buckets.clone())
            .unwrap_or_default();
        let picker = self.picker.clone();
        let weak = cx.weak_entity();
        let open = self.picker_open;

        Popover::new(PICKER_ID)
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .open(open)
            .track_focus(&picker.focus_handle(cx))
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.picker_open = *open;
                // The keyboard belongs to the list again once the picker is
                // gone, whatever closed it (Escape, a click outside, a choice).
                if !*open {
                    this.focus_handle.focus(window, cx);
                }
                cx.notify();
            }))
            .trigger(
                Button::new(ASSIGN_BUCKET_ID)
                    .label("Assign to bucket…")
                    .disabled(self.selected.is_none())
                    .tooltip("Shortcut: a"),
            )
            .content(move |_, _, cx| {
                let targets = targets.clone();
                let weak = weak.clone();
                let command = Command::new(&picker)
                    .bordered(false)
                    .max_h(rems(16.))
                    .placeholder("Find a bucket…")
                    .item(
                        CommandItem::new()
                            .label(BucketPath::ROOT_LABEL)
                            .icon(bucket_icon(&root_target()))
                            .keywords(["root", "top", "none"]),
                    )
                    .separator()
                    .items(targets.iter().skip(1).map(|target| {
                        CommandItem::new()
                            .label(SharedString::from(target.label.clone()))
                            .icon(bucket_icon(target))
                    }))
                    .empty(|_, _, cx| {
                        div()
                            .p_3()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("No bucket with that name.")
                    })
                    .on_confirm(move |index: IndexPath, window, cx| {
                        let Some(target) = targets.get(index.row).cloned() else {
                            return;
                        };
                        let Some(view) = weak.upgrade() else {
                            return;
                        };
                        view.update(cx, |view, cx| view.assign(&target, window, cx));
                    });

                v_flex()
                    .popover_style(cx)
                    .w(rems(WIDTH_REMS))
                    .child(command)
            })
    }
}

/// The implicit root as a picker target (spec 08: the list offers "Root").
fn root_target() -> BucketPath {
    BucketPath {
        id: None,
        label: BucketPath::ROOT_LABEL.to_owned(),
    }
}
