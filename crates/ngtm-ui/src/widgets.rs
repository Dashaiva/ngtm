//! Reusable window chrome widgets (chunk 2.2b), all routed through [`crate::tokens`].
//!
//! Pure builders: they take theme/state-in and return elements. No data logic lives here —
//! views compose these with their own state. Keep them thin (egui-pivot scaffolding rule).

use gpui::{div, IntoElement, prelude::*, px, rgb};

use crate::icons::IconName;
use crate::tokens::{self, Theme};

/// Sidebar width in px.
pub const SIDEBAR_W: f32 = 200.0;
/// Collapsed nav-rail width in px (owner ask 2026-12-11, TM-style): glyph-only items with
/// breathing room. Every viewport computation goes through `sidebar_w_for`.
pub const SIDEBAR_COLLAPSED_W: f32 = 56.0;
/// The rail's current width for a nav style.
pub fn sidebar_w_for(nav: crate::settings::NavStyle) -> f32 {
    match nav {
        crate::settings::NavStyle::Expanded => SIDEBAR_W,
        crate::settings::NavStyle::Collapsed => SIDEBAR_COLLAPSED_W,
    }
}
/// Status-bar height in px.
pub const STATUS_H: f32 = 26.0;
/// Top-bar height in px.
pub const TOPBAR_H: f32 = 48.0;

/// Navigation sections (Task Manager parity order), each with its sidebar glyph. Only
/// entries flagged `ready` render as active pages for now; the rest show a placeholder until
/// their chunk lands.
pub const NAV_ITEMS: [(&str, IconName, bool); 7] = [
    ("Processes", IconName::Processes, true),
    ("Performance", IconName::Performance, false),
    ("Ports", IconName::Ports, true),
    ("Startup", IconName::Startup, false),
    ("Services", IconName::Services, false),
    ("Details", IconName::Details, false),
    ("Users", IconName::Users, false),
];

/// Top bar with the signature centered pill search and an optional trailing action slot
/// (the persistent toolbar: primary page actions live there — design-language.md §1.2).
/// `query` is the current text; the view owns focus + key capture (the pill is display-only
/// here).
///
/// Layout: the pill centers in the space **left of** the action slot (two flex zones), so
/// search and actions never collide at any window width — the pill stretches down to the
/// zone width and clips (`truncate`) when space runs out.
pub fn top_bar<V: 'static>(
    theme: Theme,
    query: &str,
    has_focus: bool,
    caret: bool,
    clear: Option<impl IntoElement>,
    leading: Option<impl IntoElement>,
    trailing: Option<impl IntoElement>,
    cx: &mut gpui::Context<V>,
    pill_click: Option<
        impl Fn(&mut V, &gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::Context<V>) + 'static,
    >,
) -> impl IntoElement {
    let placeholder = query.is_empty() && !has_focus;
    let mut pill = div()
        .flex_1()
        .max_w(px(360.0))
        .h(px(tokens::heights::CTRL_MD))
        .px(px(tokens::spacing::S16))
        .rounded(px(tokens::radii::FULL))
        .bg(rgb(theme.card))
        .border_1()
        .border_color(rgb(if has_focus { theme.accent } else { theme.line }))
        .flex()
        .items_center()
        .truncate()
        .text_size(px(tokens::type_scale::BODY))
        .text_color(rgb(if placeholder { theme.text_tertiary } else { theme.text }));
    if placeholder {
        pill = pill.child("Process Search".to_string());
    } else {
        pill = pill.child(query.to_string());
        // Round 36 (owner: "put a blinking cursor so the user knows they can type"): the
        // caret bar blinks via the view's caret_on state (~530 ms toggle in the pump).
        if caret {
            pill = pill.child(
                div()
                    .w(px(1.5))
                    .h(px(16.0))
                    .ml(px(1.0))
                    .flex_shrink_0()
                    .bg(rgb(theme.accent)),
            );
        }
        // Owner 2026-12-13: a small clickable X trails the text to clear the search bar.
        if let Some(c) = clear {
            pill = pill.child(c);
        }
    }
    // Owner round 46: the pill itself owns the click that activates the search state
    // (caret/border). stop_propagation shields the top-bar/root handlers so they cannot
    // immediately reset the activation the pill just set.
    if let Some(f) = pill_click {
        pill = pill.on_mouse_down(gpui::MouseButton::Left, cx.listener(
            move |this, ev, window, cx| {
                f(this, ev, window, cx);
                cx.stop_propagation();
            },
        ));
    }
    let mut bar = div()
        .h(px(TOPBAR_H))
        .bg(rgb(theme.window))
        .border_b_1()
        .border_color(rgb(theme.line))
        .flex()
        .items_center();
    if let Some(l) = leading {
        bar = bar.child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .pl(px(tokens::spacing::S8))
                .child(l),
        );
    }
    bar = bar.child(
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .px(px(tokens::spacing::S12))
            .child(pill),
    );
    if let Some(t) = trailing {
        bar = bar.child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .pr(px(tokens::spacing::S12))
                .child(t),
        );
    }
    bar
}

/// Bottom status bar: left-aligned summary text, right-aligned tick info.
pub fn status_bar(theme: Theme, left: &str, right: &str) -> impl IntoElement {
    div()
        .h(px(STATUS_H))
        .bg(rgb(theme.window))
        .border_t_1()
        .border_color(rgb(theme.line))
        .px(px(tokens::spacing::S12))
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(tokens::type_scale::CAPTION))
        .text_color(rgb(theme.text_tertiary))
        .child(div().child(left.to_string()))
        .child(div().child(right.to_string()))
}

/// Placeholder page for nav sections whose chunk hasn't landed yet.
pub fn placeholder_page(theme: Theme, label: &str, when: &str) -> impl IntoElement {
    div()
        .size_full()
        .bg(rgb(theme.sheet))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            div()
                .text_size(px(tokens::type_scale::PAGE_TITLE))
                .text_color(rgb(theme.text))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text_secondary))
                .child(format!("Lands in {when}")),
        )
}
