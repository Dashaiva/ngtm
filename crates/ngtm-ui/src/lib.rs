//! ngtm-ui — design tokens and GPUI widgets (Phase 2).
//!
//! Chunk 2.1: GPUI window bootstrap. Chunk 2.2a: [`tokens`] — the toolkit-agnostic design-token
//! module (also the egui-fallback scaffolding the owner asked for). Widget kit lands in 2.2b.
//!
//! Layering rule: only `ngtm-ui` and `ngtm-app` touch GPUI. `ngtm-core`/`ngtm-platform` stay
//! UI-free.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod tokens;

/// Window bootstrap (chunk 2.1): opens the NGTM main window and runs the GPUI event loop until
/// the window closes. Intentionally minimal — pages/tokens/widgets land in 2.2+.
pub fn run() {
    use gpui::{
        App, Bounds, Context, SharedString, Window, WindowBounds, WindowOptions, div, prelude::*,
        px, rgb, size,
    };
    use gpui_platform::application;

    let theme = tokens::Theme::dark();

    struct Bootstrap {
        version: SharedString,
        theme: tokens::Theme,
    }

    impl Render for Bootstrap {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let t = self.theme;
            div()
                .size_full()
                .bg(rgb(t.window))
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .text_size(px(tokens::type_scale::HERO_WORDMARK))
                        .text_color(rgb(t.text))
                        .child("NGTM"),
                )
                .child(
                    div()
                        .text_size(px(tokens::type_scale::BODY))
                        .text_color(rgb(t.text_secondary))
                        .child("Next Gen Task Manager — window bootstrap OK"),
                )
                .child(
                    div()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(t.text_tertiary))
                        .child(format!("v{}", self.version)),
                )
        }
    }

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(
            None,
            size(px(tokens::window::DEFAULT_W), px(tokens::window::DEFAULT_H)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| cx.new(move |_| Bootstrap { version: VERSION.into(), theme }),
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
