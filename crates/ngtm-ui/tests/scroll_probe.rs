//! Headless verification of the process-list scroll mechanism (owner-reported bug: wheel did
//! nothing over the list).
//!
//! Replicates the exact flex chain of `ProcessesView` (size_full root → flex_1 column →
//! flex_1 min_h(0) content → flex_1 min_h(0) overflow_y_scroll list with fixed-height rows,
//! interactive like the real process rows) and proves, with simulated wheel input:
//!
//! 1. the list is laid out *smaller* than its content (the `min_h(0)` fix — without it,
//!    gpui's default `min_size: auto` keeps the item at content height and `max_offset` is 0);
//! 2. a wheel over an interactive row scrolls the list (event routing reaches the list's
//!    auto-registered scroll listener despite the row hitboxes in front);
//! 3. the offset clamps at the bottom.
//!
//! This is the interactive-behavior verification boundary: code presence (an
//! `overflow_y_scroll` call) is not evidence that scrolling works.

use gpui::prelude::*;
use gpui::{
    div, point, size, Bounds, MouseButton, Pixels, Point, ScrollHandle, Window, WindowBounds,
    WindowOptions, px,
};

const ROWS: usize = 200;
const ROW_H: f32 = 28.0;
const WIN_W: f32 = 900.0;
const WIN_H: f32 = 600.0;
// Chrome heights mirroring ProcessesView: top bar 40, column header 28, status bar 24.
const VIEWPORT_H: f32 = WIN_H - 40.0 - 28.0 - 24.0; // 508

struct ScrollProbe {
    handle: ScrollHandle,
}

impl Render for ScrollProbe {
    fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("list")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&self.handle)
            .flex()
            .flex_col();

        for i in 0..ROWS {
            // Rows are interactive (on_mouse_down) exactly like the real process rows —
            // their hitboxes sit in front of the list's and must not block wheel scrolling.
            let row = div()
                .h(px(ROW_H))
                .flex()
                .items_center()
                .child(format!("row {i}"))
                .on_mouse_down(MouseButton::Left, |_, _, _| {});
            list = list.child(row);
        }

        div()
            .size_full()
            .flex()
            .child(div().w(px(200.0))) // sidebar stand-in
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(div().h(px(40.0))) // top bar
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .flex()
                            .flex_col()
                            .child(div().h(px(28.0))) // column header
                            .child(list),
                    )
                    .child(div().h(px(24.0))), // status bar
            )
    }
}

type ProbeWindow = gpui::TestAppWindow<ScrollProbe>;

fn open_probe() -> (gpui::TestApp, ProbeWindow) {
    let mut app = gpui::TestApp::new();
    let bounds = Bounds {
        origin: point(px(0.0), px(0.0)),
        size: size(px(WIN_W), px(WIN_H)),
    };
    let mut win = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |_, _| ScrollProbe {
            handle: ScrollHandle::new(),
        },
    );
    app.run_until_parked();
    // Force another frame so layout/prepaint have run and the ScrollHandle carries
    // bounds + max_offset. cx.notify() inside the lease schedules the repaint; the
    // executor flush happens after the lease is released (drawing inside the lease
    // would double-lease the view through render).
    win.update(|_v, _window, cx| {
        cx.notify();
    });
    (app, win)
}

fn read_state(win: &ProbeWindow) -> (Point<Pixels>, Point<Pixels>) {
    win.read(|v, _app| (v.handle.offset(), v.handle.max_offset()))
}

#[test]
fn list_is_shrunk_below_content_height() {
    let (_cx, win) = open_probe();
    let (offset, max_offset) = read_state(&win);

    // The min_h(0) fix: the list box must be the viewport height (~508px), not the
    // 200×28 = 5600px content height. Overflow then equals content - viewport.
    let expected_content = ROWS as f32 * ROW_H;
    let expected_max = expected_content - VIEWPORT_H;
    assert!(
        max_offset.y > px(expected_max * 0.9),
        "list not shrunk: max_offset.y={:?}, expected ≈ {:?} (min-height:auto trap?)",
        max_offset.y,
        expected_max
    );
    assert_eq!(offset.y, px(0.0), "fresh list should start at the top");
}

#[test]
fn wheel_over_interactive_row_scrolls() {
    let (_cx, mut win) = open_probe();

    // Wheel down (negative y delta, per gpui's offset convention) over a row at mid-list.
    win.simulate_scroll(point(px(WIN_W / 2.0), px(300.0)), point(px(0.0), px(-120.0)));

    let (offset, _max) = read_state(&win);
    assert!(
        offset.y < px(0.0),
        "wheel did not scroll the list: offset.y={:?} (routing or layout failure)",
        offset.y
    );
    assert!(
        offset.y > px(-1000.0),
        "wheel delta applied unrealistically: offset.y={:?}",
        offset.y
    );
}

#[test]
fn scroll_clamps_at_bottom() {
    let (_cx, mut win) = open_probe();

    // Overshoot far past the bottom.
    win.simulate_scroll(
        point(px(WIN_W / 2.0), px(300.0)),
        point(px(0.0), px(-100_000.0)),
    );

    let (offset, max_offset) = read_state(&win);
    assert_eq!(
        offset.y,
        -max_offset.y,
        "bottom clamp wrong: offset.y={:?} max_offset.y={:?}",
        offset.y,
        max_offset.y
    );
}