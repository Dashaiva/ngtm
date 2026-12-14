//! ngtm-ui — design tokens, widgets, and the NGTM window (Phase 2).
//!
//! Chunk 2.1: GPUI window bootstrap. Chunk 2.2a: [`tokens`] — the toolkit-agnostic design-token
//! module (also the egui-fallback scaffolding the owner asked for). Chunk 2.2b/2.3: [`widgets`] +
//! [`processes`] — the chrome kit and the Processes page fed by the background sampler.
//!
//! Layering rule: only `ngtm-ui` and `ngtm-app` touch GPUI. `ngtm-core`/`ngtm-platform` stay
//! UI-free.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Round 51: `--startup-timing` / `NGTM_STARTUP_TIMING=1` instrumentation. ngtm-app's
/// main() sets the anchor + flag before run(); the view/first-render probes print once
/// to stderr (CLI modes inherit a real console; GUI launches drop it — R6).
pub static T_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
pub static TIMING_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// First-render guard (the probe prints exactly once per process).
pub static FIRST_RENDER_DONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// True when startup timing was requested (flag or env var).
pub fn startup_timing() -> bool {
    TIMING_ON.load(std::sync::atomic::Ordering::Relaxed)
}

pub mod cols;
pub mod icons;
pub mod lock_finder;
pub mod performance;
pub mod ports;
pub mod processes;
pub mod details;
pub mod run_dialog;
pub mod services;
pub mod settings;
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
                // Round 51: --startup-timing probe (a): ProcessesView::new() done.
                if startup_timing() {
                    eprintln!(
                        "startup: view_new_ms={:.1}",
                        T_START.get().unwrap().elapsed().as_secs_f64() * 1000.0
                    );
                }
                let weak = view.downgrade();
                // Round 35 (owner: "Search processes doesn't allow you to type"): focus the
                // root view at startup so type-anywhere search works from the first
                // keystroke, before any click.
                view.update(cx, |v, cx| v.focus_root(window, cx));
                processes::schedule_frame_pump(window, weak.clone());
                // 2.7b: global hotkey + tray shell. gpui owns the main window's message
                // loop and gpui 0.3 has no raw message hook, so the shell runs as its own
                // hidden Win32 window on its own thread (ngtm_platform::shell). The HWND
                // comes from gpui's HasWindowHandle impl; failures degrade silently (R6 —
                // eprintln lands in the smoke log, nowhere in production).
                {
                    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                    match window.window_handle() {
                        Ok(handle) => match handle.as_raw() {
                            RawWindowHandle::Win32(wh) => {
                                let hwnd = wh.hwnd.get();
                                // 2.7c: gpui's WindowOptions has no title field — set the
                                // title right here so the title bar/taskbar/Alt-Tab are
                                // labeled from the first frame.
                                ngtm_platform::shell::set_main_window_title(
                                    hwnd,
                                    ngtm_platform::shell::WINDOW_TITLE,
                                );
                                // 2.9: X-close hides to the tray instead of quitting — the app
                                // is tray-resident, so Ctrl+Alt+T / tray must always be able to
                                // bring it back. Veto the close, hide the window, and slow the
                                // sampler tick. gpui's shutdown destroys the window directly
                                // (windows.clear -> Drop -> DestroyWindow, no WM_CLOSE), so the
                                // tray-Exit quit path is unaffected by this veto.
                                window.on_window_should_close(cx, move |_window, cx| {
                                    ngtm_platform::shell::hide_main_window(hwnd);
                                    let _ = weak.update(cx, |v, _| v.set_ui_visible(false));
                                    false
                                });
                                let (tray_mask, mini) =
                                    view.update(cx, |v, _| (v.tray_metrics_mask(), v.mini_boot()));
                                if let Some(shell) = ngtm_platform::shell::spawn_shell(hwnd, tray_mask, mini) {
                                    let shell_hwnd = shell.shell_hwnd();
                                    view.update(cx, |v, _| v.install_shell(shell));
                                    // 2.7c: X-close must retire the tray icon cleanly —
                                    // gpui runs on_app_quit handlers before the process
                                    // exits (verified: last-window-close -> cx.quit() ->
                                    // quit observers), and our shutdown is bounded-
                                    // blocking, so NIM_DELETE lands first (no ghost icon).
                                    // The Subscription must stay alive (dropping it
                                    // deregisters) — the view holds it.
                                    let sub = cx.on_app_quit(move |_cx| {
                                        ngtm_platform::shell::shutdown_shell_blocking(shell_hwnd);
                                        std::future::ready(())
                                    });
                                    view.update(cx, |v, _| v.keep_quit_subscription(sub));
                                }
                            }
                            _ => eprintln!("shell: non-Windows window handle; hotkey/tray disabled"),
                        },
                        Err(_) => eprintln!("shell: window handle unavailable; hotkey/tray disabled"),
                    }
                }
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
