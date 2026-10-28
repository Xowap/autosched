//! The **Undo** offer of every command that takes a ticket away from where it
//! was (spec 08): a notification naming what happened, an **Undo** button, and
//! eight seconds to take it.
//!
//! What an undo runs belongs to the command — a discard, a placement, a Linear
//! state change — and the offer itself is the same, so the shell builds it once
//! (Command pattern: each command knows its own undo, the window chrome that
//! offers it is shared). The marker type `M` is what keeps two offers apart: it
//! is the id of the notification, and the key a failed write withdraws.

use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, ElementId, Window};

/// How long an **Undo** is offered (spec 08: "Undo for 8 s").
pub const UNDO_WINDOW: Duration = Duration::from_secs(8);

/// Offer `undo` for [`UNDO_WINDOW`].
///
/// `key` identifies the offer in the notification stack, and is what a failed
/// write withdraws with `Window::remove_notification1::<M>`.
pub fn offer_undo<T: 'static, M: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
    key: ElementId,
    message: String,
    button: ElementId,
    undo: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
) {
    let weak = cx.weak_entity();

    window.push_notification(
        Notification::new()
            .id1::<M>(key.clone())
            .message(message)
            .action({
                let weak = weak.clone();
                let key = key.clone();
                move |_: &mut Notification, _: &mut Window, _| {
                    let weak = weak.clone();
                    let key = key.clone();
                    let undo = undo.clone();
                    let button = button.clone();
                    Button::new(button)
                        .label("Undo")
                        .on_click(move |_, window, cx| {
                            window.remove_notification1::<M>(key.clone(), cx);
                            let undo = undo.clone();
                            let _ = weak.update(cx, |view, cx| undo(view, window, cx));
                        })
                }
            }),
        cx,
    );

    // The offer is a window of opportunity, not a standing action: after eight
    // seconds the change simply stands (spec 08).
    cx.spawn_in(window, async move |_, cx| {
        cx.background_executor().timer(UNDO_WINDOW).await;
        let _ = cx.update(|window, cx| {
            window.remove_notification1::<M>(key, cx);
        });
    })
    .detach();
}
