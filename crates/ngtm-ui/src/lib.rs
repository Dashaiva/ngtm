//! ngtm-ui — design tokens, widgets, and the NGTM window (Phase 2).
//!
//! Chunk 2.1: GPUI window bootstrap. Chunk 2.2a: [`tokens`] — the toolkit-agnostic design-token
//! module (also the egui-fallback scaffolding the owner asked for). Chunk 2.2b/2.3: [`widgets`] +
//! [`processes`] — the chrome kit and the Processes page fed by the background sampler.
//!
//! Layering rule: only `ngtm-ui` and `ngtm-app` touch GPUI. `ngtm-core`/`ngtm-platform` stay
//! UI-free.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod icons;
pub mod performance;
pub mod processes;
pub mod details;
pub mod run_dialog;
pub mod services;
pub mod startup;
pub mod users;
pub mod tokens;
pub mod widgets;

/// Open the NGTM main window (Processes page) and run the GPUI event loop until it closes.
pub fn run() {
    use gpui::{prelude::*, App, Bounds, WindowBounds, WindowOptions, px, size};
    use gpui_platform::application;

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(
            None,
            size(px(tokens::window::DEFAULT_W), px(tokens::window::DEFAULT_H)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // OS-enforced minimum (WM_GETMINMAXINFO): the window can't be dragged below a
                // usable size. Render geometry is additionally panic-safe at any size
                // (owner crash report 2026-12-11: tiny-window resize killed the app).
                window_min_size: Some(size(
                    px(tokens::window::MIN_W),
                    px(tokens::window::MIN_H),
                )),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| processes::ProcessesView::new(cx));
                let weak = view.downgrade();
                processes::schedule_frame_pump(window, weak);
                view
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
