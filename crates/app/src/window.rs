//! The Autosched window: bounds, minimum size and the custom title bar.
//!
//! The window is the frame for the shell; everything inside it comes from
//! [`crate::app_view::AppView`].

use gpui_kit::component::TitleBar;
use gpui_kit::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};

/// Window title, also used for the task-bar entry.
pub const TITLE: &str = "Autosched";

/// Default window size (spec 08, "Shell").
pub const DEFAULT_WIDTH: f32 = 1280.;
/// Default window size (spec 08, "Shell").
pub const DEFAULT_HEIGHT: f32 = 800.;

/// Smallest size the shell still works at (spec 08, "Shell").
pub const MIN_WIDTH: f32 = 960.;
/// Smallest size the shell still works at (spec 08, "Shell").
pub const MIN_HEIGHT: f32 = 600.;

/// The production window options.
pub fn options() -> WindowOptions {
    options_with_size(DEFAULT_WIDTH, DEFAULT_HEIGHT)
}

/// The production window options at an explicit size.
///
/// The headless screenshots binary opens the same window at the same size, so
/// rendered pixels and the live app describe one layout.
///
/// Window bounds are physical window geometry, which the design scale keeps in
/// `px`: the value describes the OS window, not application spacing.
pub fn options_with_size(width: f32, height: f32) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width), px(height)),
        })),
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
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
