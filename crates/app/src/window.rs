//! The Autosched window: bounds, minimum size and the custom title bar.
//!
//! The window is the frame for the shell; everything inside it comes from
//! [`crate::app_view::AppView`]. The headless screenshots binary opens the same
//! window, so rendered pixels and the live app describe one layout.

use gpui_kit::component::TitleBar;
use gpui_kit::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};

/// Window title, also used for the task-bar entry.
pub const TITLE: &str = "Autosched";

/// Default window size (spec 08, "Shell").
const DEFAULT_SIZE: (f32, f32) = (1280., 800.);

/// Smallest size the shell still works at (spec 08, "Shell").
const MIN_SIZE: (f32, f32) = (960., 600.);

/// The production window options.
pub fn options() -> WindowOptions {
    options_at(DEFAULT_SIZE)
}

/// The window options of a window `width` × `height` logical pixels.
///
/// The screenshot driver renders the same window at the sizes the layout has to
/// survive (spec 08 §Layout & balance: 1280×800 and 1600×1000), so the size is
/// a parameter of the one definition of the window.
///
/// Window bounds are physical window geometry, which the design scale keeps in
/// `px`: the value describes the OS window, not application spacing.
pub fn options_at((width, height): (f32, f32)) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width), px(height)),
        })),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        app_id: Some("autosched".to_owned()),
        titlebar: Some(TitlebarOptions {
            title: Some(TITLE.into()),
            ..TitleBar::title_bar_options()
        }),
        // The shell draws its own TitleBar and owns window dragging itself.
        ..TitleBar::window_options()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_keeps_the_specified_sizes() {
        let options = options();

        assert_eq!(
            options.window_bounds,
            Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1280.), px(800.)),
            }))
        );
        assert_eq!(options.window_min_size, Some(size(px(960.), px(600.))));
    }

    #[test]
    fn the_window_is_titled_and_uses_the_custom_title_bar() {
        let options = options();

        assert_eq!(options.app_id.as_deref(), Some("autosched"));
        let titlebar = options.titlebar.expect("a title bar is configured");
        assert_eq!(titlebar.title.as_deref(), Some(TITLE));
        assert!(titlebar.appears_transparent);
    }
}
