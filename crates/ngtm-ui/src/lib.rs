//! ngtm-ui — design tokens and GPUI widgets (Phase 2).
//!
//! Chunk 2.1: the GPUI window bootstrap. The full token module + widget kit land in 2.2; the
//! single charcoal literal below is a placeholder until then (docs/design-tokens.md).
//!
//! Layering rule: only `ngtm-ui` and `ngtm-app` touch GPUI. `ngtm-core`/`ngtm-platform` stay
//! UI-free.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// Placeholder palette (one literal each) until the 2.2 token module replaces them.
const BG: u32 = 0x1b1b1f; // charcoal window surface
const FG: u32 = 0xe8e8ea; // body text
const MUTED: u32 = 0x9a9aa2; // secondary text

/// Window bootstrap (chunk 2.1): opens the NGTM main window and runs the GPUI event loop until
/// the window closes. Intentionally minimal — pages/tokens/widgets land in 2.2+.
pub fn run() {
    use gpui::{
        App, Bounds, Context, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*,
        px, rgb, size,
    };
    use gpui_platform::application;

    struct Bootstrap {
        version: SharedString,
    }

    impl Render for Bootstrap {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(rgb(BG))
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .text_size(px(44.0))
                        .text_color(rgb(FG))
                        .child("NGTM"),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(rgb(MUTED))
                        .child("Next Gen Task Manager — window bootstrap OK"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(MUTED))
                        .child(format!("v{}", self.version)),
                )
        }
    }

    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(620.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Bootstrap { version: VERSION.into() }),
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
