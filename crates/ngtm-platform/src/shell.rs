//! Global hotkey + tray shell (chunk 2.7b): a self-contained Win32 message window on a
//! dedicated thread ("ngtm-shell") that owns the global hotkey (Ctrl+Alt+T), the tray icon,
//! and the tray menu.
//!
//! Why its own thread/window: gpui owns the main window's message loop and gpui 0.3 exposes
//! no raw message hook on Windows — hotkey/tray messages cannot be routed through the view.
//! Instead this module creates a hidden window, pumps its own messages, and does the
//! show/raise work right there (the shell thread is the thread that received the summoning
//! input, so Windows foreground rules are satisfied without tricks). Only two kinds of events
//! cross into the UI: informational "was summoned" notes and the tray menu's Exit.
//!
//! The tray icon is drawn in code (charcoal rounded tile + accent pulse line — the app's own
//! brand colors from the design tokens), so no icon resource file is needed.
//!
//! R6 everywhere: hotkey already taken → tray-only shell; icon creation fails → no tray icon;
//! window creation fails → no shell (the app is unaffected). Nothing here can crash the app.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WAIT_FAILED, GlobalFree};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateDIBSection, DeleteObject, EndPaint, GetDC, InvalidateRect,
    ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, PAINTSTRUCT, DIB_RGB_COLORS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Threading::INFINITE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_T,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, ShellExecuteW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows,
    MsgWaitForMultipleObjectsEx, PeekMessageW, PM_REMOVE, QS_ALLINPUT,
    GetCursorPos, GetWindowTextLengthW, GetWindowTextW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    LoadImageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW,
    SendMessageW, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TrackPopupMenu, TranslateMessage, GWL_EXSTYLE, GWLP_USERDATA,
    HICON, HTCAPTION, ICONINFO, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
    LWA_ALPHA, MF_CHECKED, MF_POPUP, MF_STRING, MSG, SW_HIDE,
    SW_RESTORE, SW_SHOW, TPM_RIGHTBUTTON, WM_APP,
    WM_COMMAND,
    WM_DESTROY, WM_EXITSIZEMOVE, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_NCHITTEST, WM_PAINT,
    WM_RBUTTONUP, WM_SETICON, WM_QUIT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};

use crate::mini::{self, MiniRing, MINI_H, MINI_W};
use crate::tray_metrics;
use crate::tray_metrics::{metric_icon_mask, metric_icon_rgba, metric_uid, MetricKind, TrayMetricValues};

/// Hotkey id (arbitrary; process-unique). "NG" in ASCII.
const HOTKEY_ID: i32 = 0x4E47;
/// Tray callback message (app-private range starts at WM_APP).
const WM_TRAY: u32 = WM_APP + 1;
/// Private shutdown message: UI → shell thread ("retire cleanly").
const WM_SHELL_SHUTDOWN: u32 = WM_APP + 2;
/// 8.4a: metric snapshot message: UI → shell thread. wParam = packed low 32 bits,
/// lParam = packed net Mbps (see [`tray_metrics::pack`]).
const WM_METRICS: u32 = WM_APP + 3;
/// 8.4b: mini-graph sample message: UI → shell thread → forwarded to the mini window.
/// wParam = CPU percent in hundredths (0..10000).
const WM_MINI_DATA: u32 = WM_APP + 4;
/// Tray menu item ids.
const MENU_SHOW: usize = 101;
const MENU_EXIT: usize = 102;
/// 8.4a: "Tray metrics" submenu parent + the five toggle items (base + slot index).
const MENU_TRAY_METRICS: usize = 103;
const MENU_METRIC_BASE: usize = 110;
/// 8.4b: mini-graph toggles.
const MENU_MINI: usize = 104;
const MENU_CLICKTHRU: usize = 105;
/// Mini-window class (registered once per shell thread).
const MINI_CLASS: &str = "NGTMMini";
/// Tray icon size (px). The notification area scales it; 32 is the safe standard.
const ICON_SIZE: usize = 32;

/// Window title (title bar, taskbar, Alt-Tab). gpui's WindowOptions has no title field
/// (verified), so 2.7c sets it via SetWindowTextW from the window init. One constant —
/// change here.
pub const WINDOW_TITLE: &str = "NGTM";

/// Brand colors for the tray icon — the app's own design tokens (window charcoal +
/// default warm orange). Kept as plain bytes so the pure pixel functions stay token-free.
const ICON_BG: [u8; 4] = [0x18, 0x18, 0x1C, 0xFF];
const ICON_ACCENT: [u8; 4] = [0xE0, 0x8A, 0x3C, 0xFF];

/// Events that cross from the shell thread into the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellEvent {
    /// Ctrl+Alt+T was pressed. The window was already shown/raised by the shell thread.
    Hotkey,
    /// The tray icon was double-clicked. The window was already shown/raised.
    TrayActivate,
    /// The user chose Exit in the tray menu — the UI must quit the app.
    Quit,
    /// 8.4a: the user toggled a tray-metric icon; carries the new enabled mask so the
    /// UI can persist it to settings.ini.
    TrayMetrics(u8),
    /// 8.4b: the user toggled the mini graph / click-through; bit0 = mini open,
    /// bit1 = click-through. Persist both from the new flags.
    MiniToggled(u8),
    /// 8.4b: the mini window was dragged; persist its new position.
    MiniConfig(i32, i32),
}

/// 8.4b: mini-window boot configuration (from settings.ini at spawn).
#[derive(Debug, Clone, Copy)]
pub struct MiniBoot {
    pub open: bool,
    /// Layered opacity percent (clamped 10..=100 at use).
    pub opacity: u8,
    pub x: i32,
    pub y: i32,
    pub clickthrough: bool,
}

impl Default for MiniBoot {
    fn default() -> Self {
        Self { open: false, opacity: 85, x: 100, y: 100, clickthrough: false }
    }
}

/// Handle to the running shell. Stored in the view; polled by the frame pump.
/// Fully Send (the HWND travels as isize) — gpui view entities must stay Send.
pub struct ShellHandle {
    events: Receiver<ShellEvent>,
    shell_hwnd: isize,
    thread: thread::JoinHandle<()>,
}

impl ShellHandle {
    /// Non-blocking event poll (same pattern as the sampler/svc channels).
    pub fn try_recv(&self) -> Result<ShellEvent, TryRecvError> {
        self.events.try_recv()
    }

    /// The shell window's raw HWND (isize) — for the app-quit hook that must outlive
    /// the handle itself.
    pub fn shell_hwnd(&self) -> isize {
        self.shell_hwnd
    }

    /// Retire the shell politely: tray icon out, hotkey unregistered, window destroyed,
    /// thread exits. Bounded-blocking (see [`shutdown_shell_blocking`]) so the tray icon
    /// is removed BEFORE the process exits — no ghost icon.
    pub fn shutdown(&self) {
        shutdown_shell_blocking(self.shell_hwnd);
    }

    /// Block until the shell thread retires (tests/lifecycle only).
    pub fn wait(self) {
        let _ = self.thread.join();
    }
}

/// Set once the shell thread has finished its cleanup (NIM_DELETE, UnregisterHotKey,
/// DestroyIcon) or exited for any reason.
static SHELL_CLEANUP_DONE: AtomicBool = AtomicBool::new(false);

/// Round 47: the "Minimize to tray" option, mirrored from the UI so the shell thread's
/// poll sees changes without a channel round-trip. Default off.
/// Audit M3: while OFF the message loop waits INFINITE (zero idle wakeups); flipping the
/// flag posts WM_NULL to the shell window so the loop re-evaluates immediately.
static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(false);
/// The shell window's HWND (set by the shell thread; 0 until then). Used only to wake
/// the message loop when [`set_minimize_to_tray`] flips.
static SHELL_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn set_minimize_to_tray(on: bool) {
    MINIMIZE_TO_TRAY.store(on, Ordering::Relaxed);
    // Wake the shell loop so it switches between INFINITE and the 250 ms poll now.
    let hwnd = SHELL_HWND.load(Ordering::Relaxed) as HWND;
    if !hwnd.is_null() {
        // SAFETY: PostMessageW to our own shell window; a dead window just fails the post.
        unsafe {
            PostMessageW(hwnd, 0, 0, 0); // WM_NULL
        }
    }
}

pub fn minimize_to_tray_enabled() -> bool {
    MINIMIZE_TO_TRAY.load(Ordering::Relaxed)
}

/// Retire the shell by raw HWND (for app-quit hooks that only carry the HWND): post the
/// shutdown message, then wait — bounded — for the shell thread to finish cleanup.
/// The wait is what removes the ghost-icon race: gpui runs `on_app_quit` handlers before
/// the process exits, so blocking here (briefly) guarantees NIM_DELETE lands first.
/// Idempotent: an already-destroyed shell window short-circuits (IsWindow == 0).
pub fn shutdown_shell_blocking(shell_hwnd: isize) {
    if shell_hwnd == 0 {
        return;
    }
    // SAFETY: IsWindow on a (possibly stale) HWND is safe — invalid handles return 0.
    if unsafe { IsWindow(shell_hwnd as HWND) } == 0 {
        return; // shell window already gone: cleanup ran, or there was nothing to clean
    }
    SHELL_CLEANUP_DONE.store(false, Ordering::SeqCst);
    // SAFETY: PostMessageW to the shell thread's own window; if it was destroyed between
    // the IsWindow check and here, the post simply fails (harmless).
    unsafe {
        PostMessageW(shell_hwnd as HWND, WM_SHELL_SHUTDOWN, 0, 0);
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    while !SHELL_CLEANUP_DONE.load(Ordering::SeqCst) && Instant::now() < deadline {
        // Audit M3: the old yield_now() spin burned a core for up to 250 ms.
        thread::sleep(Duration::from_millis(5));
    }
}

/// Set the window's title (2.7c — gpui's WindowOptions has no title field). Harmless
/// no-op on failure (R6).
pub fn set_main_window_title(hwnd: isize, title: &str) {
    let text = wide(title);
    // SAFETY: SetWindowTextW on a valid HWND; the text buffer outlives the call.
    unsafe {
        SetWindowTextW(hwnd as HWND, text.as_ptr());
    }
}

/// Open Explorer at `path` (with `select=true`, selects the file rather than just
/// revealing the folder). Used by the Startup/Process "Open file location" actions.
/// Best-effort: returns Err when the shell refuses (missing path, no handler).
pub fn open_in_explorer(path: &str, select: bool) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("no path".to_string());
    }
    let verb = wide("open");
    let file = wide("explorer.exe");
    let params = if select {
        wide(&format!("/select,\"{path}\""))
    } else {
        wide(&format!("\"{path}\""))
    };
    // SAFETY: all buffers are NUL-terminated and outlive the call; NULL hwnd/token.
    let ret = unsafe {
        ShellExecuteW(
            ptr::null_mut::<c_void>() as HWND,
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if (ret as isize) > 32 {
        Ok(())
    } else {
        Err(format!("explorer refused (code {})", ret as isize))
    }
}

/// 6.6: open a folder in a terminal — Windows Terminal when present, classic cmd
/// otherwise (menu "Open Folder in Terminal"). Best-effort: Err only when the shell
/// refuses both.
pub fn open_in_terminal(dir: &str) -> Result<(), String> {
    if dir.trim().is_empty() {
        return Err("no path".to_string());
    }
    // SAFETY: buffers are NUL-terminated and outlive the call; NULL hwnd.
    let wt = unsafe {
        ShellExecuteW(
            ptr::null_mut::<c_void>() as HWND,
            wide("open").as_ptr(),
            wide("wt.exe").as_ptr(),
            wide(&format!("-d \"{dir}\"")).as_ptr(),
            ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if (wt as isize) > 32 {
        return Ok(());
    }
    // Audit M3: the classic-cmd fallback passes the directory through lpDirectory —
    // the old `/k cd /d "{dir}"` interpolation let shell metacharacters in `dir`
    // (`&`, `|`, ...) execute unintended commands.
    let cmd = unsafe {
        ShellExecuteW(
            ptr::null_mut::<c_void>() as HWND,
            wide("open").as_ptr(),
            wide("cmd.exe").as_ptr(),
            wide("/k").as_ptr(),
            wide(dir).as_ptr(),
            1,
        )
    };
    if (cmd as isize) > 32 {
        Ok(())
    } else {
        Err(format!("terminal refused (wt={}, cmd={})", wt as isize, cmd as isize))
    }
}

/// 6.6: copy text to the Windows clipboard (CF_UNICODETEXT). Direct Win32 because
/// gpui 0.3's clipboard is reachable only from `App`, not from entity listeners.
/// The HGLOBAL is handed to the clipboard on success (system-owned, never freed);
/// every failure path frees it (audit M3: no more leaked allocations).
/// Err only when the clipboard is locked by another app.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;
    let wstr: Vec<u16> = wide(text);
    let bytes = wstr.len() * 2;
    // SAFETY: GlobalAlloc/GMEM_MOVEABLE per clipboard contract; buffers NUL-terminated.
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
    if hmem.is_null() {
        return Err("GlobalAlloc failed".to_string());
    }
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        // SAFETY: GlobalFree on our own allocation.
        unsafe { GlobalFree(hmem) };
        return Err("GlobalLock failed".to_string());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wstr.as_ptr() as *const u8, ptr as *mut u8, bytes);
        GlobalUnlock(hmem);
    }
    // SAFETY: NULL = open the clipboard for this operation; close before returning.
    if unsafe { OpenClipboard(ptr::null_mut::<c_void>() as HWND) } == 0 {
        // SAFETY: GlobalFree on our own allocation (never handed to the clipboard).
        unsafe { GlobalFree(hmem) };
        return Err("clipboard busy".to_string());
    }
    let ok = unsafe {
        EmptyClipboard();
        let r = SetClipboardData(CF_UNICODETEXT, hmem);
        CloseClipboard();
        !r.is_null()
    };
    if ok {
        Ok(())
    } else {
        // SAFETY: SetClipboardData failed — the handle is still ours to free.
        unsafe { GlobalFree(hmem) };
        Err("SetClipboardData failed".to_string())
    }
}

/// Open the Services console ("Open services", TM parity): the shell resolves
/// `services.msc` via the MMC file handler, no COM needed.
/// Best-effort: returns Err when the shell refuses (policy-blocked snap-in, etc.).
pub fn open_services_msc() -> Result<(), String> {
    let verb = wide("open");
    let file = wide("services.msc");
    // SAFETY: both buffers are NUL-terminated and outlive the call; NULL hwnd/token.
    let ret = unsafe {
        ShellExecuteW(
            ptr::null_mut::<c_void>() as HWND,
            verb.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if (ret as isize) > 32 {
        Ok(())
    } else {
        Err(format!("services.msc refused (code {})", ret as isize))
    }
}

/// Spawn the shell thread: hidden message window + global hotkey + tray icon, watching
/// `main_hwnd` (the gpui window, as a raw HWND value) for show/raise targets.
/// 8.4a: `tray_mask` enables secondary metric tray icons (bit i = [`MetricKind::ALL`][i]).
/// Returns None when anything fails (R6 — the app runs fine without a shell).
pub fn spawn_shell(main_hwnd: isize, tray_mask: u8, mini: MiniBoot) -> Option<ShellHandle> {
    let (tx, rx) = mpsc::channel::<ShellEvent>();
    let (hwnd_tx, hwnd_rx) = mpsc::channel::<isize>();
    let thread = thread::Builder::new()
        .name("ngtm-shell".to_string())
        .spawn(move || shell_thread(main_hwnd as HWND, tx, hwnd_tx, tray_mask, mini))
        .ok()?;
    // The thread creates its window synchronously before handing the HWND back, so this
    // blocking recv is bounded by window creation (~ms). R6: any failure = no shell.
    let shell_hwnd = hwnd_rx.recv().ok()?;
    Some(ShellHandle {
        events: rx,
        shell_hwnd,
        thread,
    })
}

// ---------------------------------------------------------------------------
// Thread body
// ---------------------------------------------------------------------------

/// State parked in GWLP_USERDATA (owned by the shell thread; freed on WM_DESTROY).
struct ShellState {
    tx: Sender<ShellEvent>,
    main_hwnd: HWND,
    /// 8.4a: enabled metric mask (bit i = MetricKind::ALL[i]); 0 = no metric icons.
    tray_mask: u8,
    /// 8.4a: latest packed metric values (all n/a until the first WM_METRICS).
    values: TrayMetricValues,
    /// 8.4a: last tooltip painted per slot (skip tray ops when nothing changed).
    last_tips: [String; tray_metrics::METRIC_COUNT],
    /// 8.4a: per-slot icon handles (null = not built/failed) + tray-added flags.
    metric_icons: [HICON; tray_metrics::METRIC_COUNT],
    metric_added: [bool; tray_metrics::METRIC_COUNT],
    /// 8.4a (audit m1): last quantized bar-fill height per slot (-1 = none/n-a). When a
    /// value change leaves the bar pixel-identical, only the tooltip needs NIM_MODIFY.
    last_bar: [i32; tray_metrics::METRIC_COUNT],
    /// 8.4a: the brand icon handle (owned by the thread body's cleanup; read here for the
    /// TaskbarCreated re-add) + whether it made it into the tray.
    brand_icon: HICON,
    tray_added: bool,
    /// 8.4a: the registered "TaskbarCreated" atom message (0 = registration failed).
    taskbar_msg: u32,
    /// 8.4b: mini-graph state — boot config + live flags + window handle (null = closed).
    mini_boot: MiniBoot,
    mini_open: bool,
    mini_clickthrough: bool,
    mini_hwnd: HWND,
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wp: usize,
    lp: isize,
) -> isize {
    if msg == WM_DESTROY {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if raw != 0 {
            // SAFETY: the pointer came from our own Box::into_raw in the thread body and is
            // written exactly once; WM_DESTROY fires exactly once per window.
            // 8.4a: metric icons must leave the tray BEFORE the state (and its icon
            // handles) die — NIM_DELETE here, while the handles are still live.
            let st = &mut *(raw as *mut ShellState);
            for slot in 0..tray_metrics::METRIC_COUNT {
                if st.metric_added[slot] {
                    let mut nid: NOTIFYICONDATAW = zeroed();
                    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                    nid.hWnd = hwnd;
                    nid.uID = metric_uid(MetricKind::ALL[slot]);
                    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
                }
                if !st.metric_icons[slot].is_null() {
                    unsafe { DestroyIcon(st.metric_icons[slot]) };
                    st.metric_icons[slot] = ptr::null_mut();
                }
            }
            drop(unsafe { Box::from_raw(raw as *mut ShellState) });
        }
        PostQuitMessage(0);
        return 0;
    }
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if raw == 0 {
        // Before USERDATA is set (creation-time messages) or after teardown: default.
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    // SAFETY: the pointer is a live ShellState for the window's working life (freed only on
    // WM_DESTROY, handled above before any other message can observe a stale pointer).
    // &mut is safe: only this (shell) thread dispatches this window's messages.
    let state = &mut *(raw as *mut ShellState);
    // 8.4a: explorer restarted the notification area — re-add brand + metric icons.
    // (Checked before the match: atom messages are process-unique and can't collide
    // with the WM_APP-range constants.)
    if state.taskbar_msg != 0 && msg == state.taskbar_msg {
        if !state.brand_icon.is_null() && state.tray_added {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = state.brand_icon;
            let tip = wide("NGTM \u{2014} press Ctrl+Alt+T to open");
            for (i, &ch) in tip.iter().enumerate().take(128) {
                nid.szTip[i] = ch;
            }
            Shell_NotifyIconW(NIM_ADD, &nid);
        }
        for slot in 0..tray_metrics::METRIC_COUNT {
            if state.tray_mask & (1 << slot) != 0 && !state.metric_added[slot] {
                add_metric_icon(state, hwnd, slot);
            }
        }
        return 0;
    }
    match msg {
        WM_HOTKEY => {
            if (wp as u32) == HOTKEY_ID as u32 {
                show_and_raise(state.main_hwnd);
                let _ = state.tx.send(ShellEvent::Hotkey);
            }
            0
        }
        WM_TRAY => {
            // The tray callback carries the mouse message in the low word of lParam.
            match (lp as u32) & 0xFFFF {
                WM_LBUTTONDBLCLK => {
                    show_and_raise(state.main_hwnd);
                    let _ = state.tx.send(ShellEvent::TrayActivate);
                }
                WM_RBUTTONUP => show_tray_menu(hwnd, state),
                _ => {}
            }
            0
        }
        WM_METRICS => {
            // 8.4a: packed snapshot from the UI thread (wParam = low 32 bits, lParam = net).
            state.values = tray_metrics::unpack(wp as u32, lp as u16);
            refresh_metric_icons(state, hwnd);
            0
        }
        WM_MINI_DATA => {
            // 8.4b: forward the sample to the mini window (it owns the ring + repaint).
            if !state.mini_hwnd.is_null() {
                PostMessageW(state.mini_hwnd, WM_MINI_DATA, wp, lp);
            }
            0
        }
        WM_COMMAND => {
            let id = (wp as u32 & 0xFFFF) as usize;
            match id {
                MENU_SHOW => show_and_raise(state.main_hwnd),
                MENU_EXIT => {
                    // X now hides to tray instead of quitting, so the main window may be
                    // hidden and gpui's frame pump idle. Re-show it so the quit event is
                    // processed (show_and_raise wakes the event loop). Already visible =
                    // the pump is running; no-op (no flash).
                    let main = state.main_hwnd;
                    if !main.is_null() && IsWindow(main) != 0 && IsWindowVisible(main) == 0 {
                        show_and_raise(main);
                    }
                    let _ = state.tx.send(ShellEvent::Quit);
                }
                // 8.4a: metric toggle items (base + slot index).
                id if (MENU_METRIC_BASE..MENU_METRIC_BASE + tray_metrics::METRIC_COUNT).contains(&id) => {
                    let slot = id - MENU_METRIC_BASE;
                    let bit = 1u8 << slot;
                    state.tray_mask ^= bit;
                    if state.tray_mask & bit != 0 {
                        add_metric_icon(state, hwnd, slot);
                    } else {
                        remove_metric_icon(state, hwnd, slot);
                    }
                    let _ = state.tx.send(ShellEvent::TrayMetrics(state.tray_mask));
                }
                // 8.4b: mini graph open/close + click-through toggle.
                MENU_MINI => {
                    state.mini_open = !state.mini_open;
                    if state.mini_open {
                        if state.mini_hwnd.is_null() {
                            state.mini_hwnd =
                                create_mini_window(&state.tx, state.mini_boot, state.mini_clickthrough);
                        }
                    } else if !state.mini_hwnd.is_null() {
                        DestroyWindow(state.mini_hwnd);
                        state.mini_hwnd = ptr::null_mut();
                    }
                    let _ = state.tx.send(ShellEvent::MiniToggled(mini_flags(state)));
                }
                MENU_CLICKTHRU => {
                    state.mini_clickthrough = !state.mini_clickthrough;
                    if !state.mini_hwnd.is_null() {
                        apply_clickthrough(state.mini_hwnd, state.mini_clickthrough);
                    }
                    let _ = state.tx.send(ShellEvent::MiniToggled(mini_flags(state)));
                }
                _ => {}
            }
            0
        }
        WM_SHELL_SHUTDOWN => {
            // 8.4b: the mini window dies first (its WM_DESTROY frees the mini state),
            // then DestroyWindow → WM_DESTROY → PostQuitMessage → the message loop exits →
            // the thread body runs its cleanup (NIM_DELETE etc.).
            if !state.mini_hwnd.is_null() {
                DestroyWindow(state.mini_hwnd);
                state.mini_hwnd = ptr::null_mut();
            }
            DestroyWindow(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Show the main window (restoring it if minimized) and bring it to the foreground.
/// Called on the shell thread — the thread that received the summoning input — so the
/// Windows foreground lock is satisfied without tricks. Null target = harmless no-ops.
fn show_and_raise(hwnd: HWND) {
    // SAFETY: documented Win32 calls; a null/invalid hwnd fails the calls and returns.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }
}

/// Hide the main window without closing it (X = hide to tray, chunk 2.9). The app keeps
/// running; Ctrl+Alt+T / tray double-click re-summon it via [`show_and_raise`]. Null/invalid
/// hwnd = harmless no-op (R6).
pub fn hide_main_window(hwnd: isize) {
    // SAFETY: documented Win32 calls; a null/invalid hwnd fails the calls and returns.
    unsafe {
        let h = hwnd as HWND;
        if !h.is_null() && IsWindow(h) != 0 {
            ShowWindow(h, SW_HIDE);
        }
    }
}

/// Right-click menu at the cursor: Show NGTM / Tray metrics ▸ / Exit.
/// 8.4a: the submenu lists the five metric slots with checkmarks from the live mask;
/// clicking one toggles it (WM_COMMAND handles the flip + persistence event).
fn show_tray_menu(shell_hwnd: HWND, state: &mut ShellState) {
    // SAFETY: all calls documented; failures (null menu, etc.) degrade to "no menu".
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let show_text = wide("Show NGTM");
        let exit_text = wide("Exit");
        AppendMenuW(menu, MF_STRING, MENU_SHOW, show_text.as_ptr());
        // 8.4a: metric toggles in a submenu (popup parent = the submenu's HMENU).
        let mut sub = CreatePopupMenu();
        if !sub.is_null() {
            for (slot, kind) in MetricKind::ALL.iter().enumerate() {
                let checked = state.tray_mask & (1 << slot) != 0;
                let label = wide(kind.label());
                AppendMenuW(
                    sub,
                    MF_STRING | u32::from(checked) * MF_CHECKED,
                    MENU_METRIC_BASE + slot,
                    label.as_ptr(),
                );
            }
            let metrics_text = wide("Tray metrics");
            // Audit C5: a successful MF_POPUP attach transfers ownership of `sub` to
            // `menu` — DestroyMenu(menu) destroys the submenu recursively, so the old
            // unconditional DestroyMenu(sub) below double-destroyed a freed HMENU. Only
            // free `sub` when the attach failed (then it is still ours).
            let attached = AppendMenuW(menu, MF_POPUP, sub as usize, metrics_text.as_ptr()) != 0;
            if !attached {
                DestroyMenu(sub);
                sub = ptr::null_mut();
            }
        }
        // 8.4b: mini graph + click-through toggles (checkable), then Exit last.
        let mini_text = wide("Mini graph");
        AppendMenuW(
            menu,
            MF_STRING | u32::from(state.mini_open) * MF_CHECKED,
            MENU_MINI,
            mini_text.as_ptr(),
        );
        let ct_text = wide("Mini click-through");
        AppendMenuW(
            menu,
            MF_STRING | u32::from(state.mini_clickthrough) * MF_CHECKED,
            MENU_CLICKTHRU,
            ct_text.as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, MENU_EXIT, exit_text.as_ptr());
        let mut pt = zeroed::<POINT>();
        GetCursorPos(&mut pt);
        // The tray window must be foreground or the menu can stay stuck until the next click.
        SetForegroundWindow(shell_hwnd);
        TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, shell_hwnd, ptr::null());
        DestroyMenu(menu);
    }
}

fn shell_thread(
    main_hwnd: HWND,
    tx: Sender<ShellEvent>,
    hwnd_tx: Sender<isize>,
    tray_mask: u8,
    mini_boot: MiniBoot,
) {
    // SAFETY: every call below is documented Win32; each failure path degrades (R6) and
    // the thread simply retires without a shell. Pointers handed to the API are live
    // locals (wide-string buffers, zeroed structs) or thread-owned state.
    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let class_name = wide("NGTMShell");
        let mut wc: WNDCLASSEXW = zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class_name.as_ptr();
        if RegisterClassExW(&wc) == 0 {
            return; // R6: no class -> no shell, app unaffected
        }

        // Hidden WS_POPUP window (never shown; not in taskbar/alt-tab because it has no
        // WS_VISIBLE and is a popup).
        let shell_hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if shell_hwnd.is_null() {
            return; // R6: no window -> no shell
        }
        // Audit M3: publish the HWND so set_minimize_to_tray can wake the loop.
        SHELL_HWND.store(shell_hwnd as isize, Ordering::Relaxed);
        let state = Box::new(ShellState {
            tx,
            main_hwnd,
            tray_mask: tray_mask & 0x1F,
            values: TrayMetricValues::default(),
            last_tips: Default::default(),
            metric_icons: [ptr::null_mut(); tray_metrics::METRIC_COUNT],
            metric_added: [false; tray_metrics::METRIC_COUNT],
            last_bar: [-1; tray_metrics::METRIC_COUNT],
            brand_icon: ptr::null_mut(),
            tray_added: false,
            // 8.4a: explorer posts this atom message when the notification area restarts;
            // we re-add every tray icon on receipt. Registration failure = no re-add (R6).
            taskbar_msg: RegisterWindowMessageW("TaskbarCreated\0".encode_utf16().collect::<Vec<u16>>().as_ptr()),
            mini_boot,
            mini_open: mini_boot.open,
            mini_clickthrough: mini_boot.clickthrough,
            mini_hwnd: ptr::null_mut(),
        });
        SetWindowLongPtrW(shell_hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        // Hand the HWND back so spawn_shell can build the handle.
        let _ = hwnd_tx.send(shell_hwnd as isize);

        // Hotkey (R6: taken hotkey -> tray-only shell).
        let hotkey_registered =
            RegisterHotKey(shell_hwnd, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_T as u32)
                != 0;

        // Tray icon (R6: icon/window failures -> no tray icon, hotkey still works).
        // Owner 2026-12-13: branded icon from the exe's resource section (compiled by
        // ngtm-app's build.rs); the code-drawn tile stays as the fallback for contexts
        // without the resource (headless tests run outside the app exe).
        // Audit M3: a LoadImageW(LR_SHARED) handle is borrowed, never DestroyIcon'd.
        let (hicon, hicon_shared) = match load_resource_icon(TRAY_ICON_RES_ID) {
            Some(h) => (h, true),
            None => (build_tray_icon(ICON_SIZE), false),
        };
        let mut tray_added = false;
        if !hicon.is_null() {
            let tip = wide("NGTM — press Ctrl+Alt+T to open");
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = shell_hwnd;
            nid.uID = 1;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY;
            nid.hIcon = hicon;
            for (i, &ch) in tip.iter().enumerate().take(128) {
                nid.szTip[i] = ch;
            }
            tray_added = Shell_NotifyIconW(NIM_ADD, &nid) != 0;
        }
        // 8.4a: record the brand icon in the state (TaskbarCreated re-add reads it) and
        // add the enabled metric icons (R6: any failure just skips that slot).
        let raw0 = GetWindowLongPtrW(shell_hwnd, GWLP_USERDATA);
        if raw0 != 0 {
            let st = &mut *(raw0 as *mut ShellState);
            st.brand_icon = hicon;
            st.tray_added = tray_added;
            for slot in 0..tray_metrics::METRIC_COUNT {
                if st.tray_mask & (1 << slot) != 0 {
                    add_metric_icon(st, shell_hwnd, slot);
                }
            }
        }

        // 8.4b: register the mini-window class (R6: failure = no mini graph, shell fine).
        let mini_ready = {
            let class_mini = wide(MINI_CLASS);
            let mut wc2: WNDCLASSEXW = zeroed();
            wc2.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc2.lpfnWndProc = Some(mini_wndproc);
            wc2.hInstance = hinst;
            wc2.lpszClassName = class_mini.as_ptr();
            RegisterClassExW(&wc2) != 0
        };
        // 8.4b: open the mini window when configured.
        if mini_ready {
            let raw0 = GetWindowLongPtrW(shell_hwnd, GWLP_USERDATA);
            if raw0 != 0 {
                let st = &mut *(raw0 as *mut ShellState);
                if st.mini_open {
                    st.mini_hwnd = create_mini_window(&st.tx, st.mini_boot, st.mini_clickthrough);
                }
            }
        }

        // Message loop. Round 47: the tick replaced the blocking GetMessage so
        // minimize-to-tray can poll IsIconic. Audit M3: while the option is OFF the wait
        // is INFINITE (zero idle wakeups); set_minimize_to_tray posts WM_NULL to re-evaluate.
        let mut msg = zeroed::<MSG>();
        let mut quit = false;
        while !quit {
            let timeout = if MINIMIZE_TO_TRAY.load(Ordering::Relaxed) { 250 } else { INFINITE };
            let w = MsgWaitForMultipleObjectsEx(0, ptr::null(), timeout, QS_ALLINPUT, 0);
            if w == WAIT_FAILED {
                break;
            }
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) > 0 {
                if msg.message == WM_QUIT {
                    quit = true;
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            // Minimize-to-tray (owner round 47): while the option is on, a window that
            // goes iconic disappears to the tray instead of the taskbar; the tray/hotkey
            // show path (SW_RESTORE + foreground) brings it back.
            if MINIMIZE_TO_TRAY.load(Ordering::Relaxed)
                && IsIconic(main_hwnd) != 0
                && IsWindowVisible(main_hwnd) != 0
            {
                ShowWindow(main_hwnd, SW_HIDE);
                // Round 51: trim the working set while hidden (pages back in on restore —
                // the bench measures the tray WS delta).
                use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
                use windows_sys::Win32::System::Threading::GetCurrentProcess;
                unsafe {
                    SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
                }
            }
        }

        // Cleanup (reverse order of setup).
        if tray_added {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = shell_hwnd;
            nid.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        // 8.4a: metric icons are removed in WM_DESTROY (while the state is still live).
        if hotkey_registered {
            UnregisterHotKey(shell_hwnd, HOTKEY_ID);
        }
        if !hicon.is_null() && !hicon_shared {
            // SAFETY: the code-drawn icon is ours (CreateIconIndirect copy); the shared
            // resource handle is the system's and must not be destroyed.
            unsafe { DestroyIcon(hicon) };
        }
        SHELL_HWND.store(0, Ordering::Relaxed);
        // Signal any shutdown_shell_blocking waiter: cleanup is complete.
        SHELL_CLEANUP_DONE.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Tray icon: pure pixel math + GDI assembly
// ---------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Rounded-rectangle containment (SDF test): inside except beyond the corner quarter-circles.
fn in_tile(x: f64, y: f64, s: f64, r: f64) -> bool {
    let nx = x.clamp(r, s - r);
    let ny = y.clamp(r, s - r);
    let dx = x - nx;
    let dy = y - ny;
    dx * dx + dy * dy <= r * r
}

/// Pulse line center-y at column x: flat baseline, one spike (rise to peak, fall back).
fn pulse_y(x: f64, baseline: f64, peak: f64, x1: f64, x2: f64, x3: f64) -> f64 {
    if x < x1 || x > x3 {
        baseline
    } else if x < x2 {
        baseline + (peak - baseline) * (x - x1) / (x2 - x1)
    } else {
        peak + (baseline - peak) * (x - x2) / (x3 - x2)
    }
}

/// Top-down RGBA pixel buffer for the tray icon: charcoal rounded tile + accent pulse
/// line (flat → spike → flat). Pure + unit-tested — no GDI needed for the math.
pub fn tray_icon_rgba(size: usize) -> Vec<u8> {
    let s = size as f64;
    let r = (size / 5).max(2) as f64;
    let baseline = 0.62 * s;
    let peak = 0.30 * s;
    let x1 = 0.28 * s;
    let x2 = 0.46 * s;
    let x3 = 0.64 * s;
    let mut px = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let xf = x as f64 + 0.5;
            let yf = y as f64 + 0.5;
            if !in_tile(xf, yf, s, r) {
                continue; // stays (0,0,0,0) — transparent corner
            }
            let yc = pulse_y(xf, baseline, peak, x1, x2, x3);
            let color = if (yf - yc).abs() <= 1.5 {
                ICON_ACCENT
            } else {
                ICON_BG
            };
            let i = (y * size + x) * 4;
            px[i..i + 4].copy_from_slice(&color);
        }
    }
    px
}

/// 1-bit AND mask (rows DWORD-padded, MSB first): 1 = transparent. Matches the RGBA
/// corners exactly (both derive from `in_tile`).
pub fn tray_icon_mask(size: usize) -> Vec<u8> {
    let s = size as f64;
    let r = (size / 5).max(2) as f64;
    let stride = (size + 31) / 32 * 4;
    let mut mask = vec![0u8; stride * size];
    for y in 0..size {
        for x in 0..size {
            if !in_tile(x as f64 + 0.5, y as f64 + 0.5, s, r) {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    mask
}

/// Assemble the HICON: 32bpp top-down DIB (pixels from the pure functions) + 1bpp mask
/// Tray icon resource id - must match ngtm.rc in ngtm-app.
const TRAY_ICON_RES_ID: u16 = 102;

/// Desktop icon resource id - must match ngtm.rc (101). Distinct from TRAY_ICON_RES_ID.
const DESKTOP_ICON_RES_ID: u16 = 101;

/// Round 46: give the main window an explicit taskbar icon (WM_SETICON, big + small).
/// The taskbar was falling back to the exe's group icon, which the shell's icon cache
/// rendered tiny for the owner; a freshly-loaded resource icon bypasses that fallback.
/// The gpui window appears a moment after the app starts, so callers retry until true.
/// R6: false on any failure (no icon, no window) - the fallback still applies.
pub fn set_main_window_icon() -> bool {
    let Some(hicon) = load_resource_icon(DESKTOP_ICON_RES_ID) else {
        return false;
    };
    thread_local! {
        static FOUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static HICON_SLOT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    }
    HICON_SLOT.with(|s| s.set(hicon as isize));
    unsafe extern "system" fn cb(hwnd: HWND, _l: LPARAM) -> i32 {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        // Audit C5: only ever touch OUR windows — a browser/editor/terminal whose title
        // happens to contain "NGTM" must not get its taskbar icon hijacked.
        let mut owner_pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut owner_pid);
        if owner_pid != std::process::id() {
            return 1;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len == 0 {
            return 1;
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        // SAFETY: buffer sized len+1; GetWindowTextW null-terminates within it.
        GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title.contains("NGTM") {
            // SAFETY: WM_SETICON on a live hwnd from our own EnumWindows pass; the icon
            // handle comes from HICON_SLOT (fn items cannot capture the environment).
            unsafe {
                let h: LPARAM = HICON_SLOT.with(|s| s.get());
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, h);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, h);
            }
            FOUND.with(|f| f.set(true));
        }
        1
    }
    FOUND.with(|f| f.set(false));
    // SAFETY: EnumWindows invokes cb synchronously on this thread; FOUND is read after.
    unsafe { EnumWindows(Some(cb), 0) };
    FOUND.with(|f| f.get())
}

/// Load an icon from the exe's resource section (MAKEINTRESOURCEW by numeric id);
/// None when absent - callers fall back to the code-drawn icon.
fn load_resource_icon(id: u16) -> Option<HICON> {
    // MAKEINTRESOURCEW(id): the id IS the pointer value - Win32 treats pointer-
    // sized names (< 256) as numeric resource ids, NOT wide-string buffers.
    let name = (id as usize) as windows_sys::core::PCWSTR;
    // SAFETY: LoadImageW with LR_SHARED borrows the cached icon;
    // GetModuleHandleW(null) is the exe module (always loaded).
    let h = unsafe {
        LoadImageW(
            GetModuleHandleW(ptr::null()),
            name,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    };
    if h.is_null() { None } else { Some(h as HICON) }
}

/// → CreateIconIndirect. Source bitmaps are deleted (the icon owns copies). None on any
/// GDI failure (R6 — the shell just runs without a tray icon).
fn build_tray_icon(size: usize) -> HICON {
    build_icon(size, &tray_icon_rgba(size), &tray_icon_mask(size))
}

/// 8.4a: metric-slot icon from the pure pixel functions (same GDI assembly as the brand).
fn build_metric_icon(_slot: usize, frac: Option<f64>) -> HICON {
    build_icon(ICON_SIZE, &metric_icon_rgba(ICON_SIZE, frac), metric_mask_cached())
}

/// Shared GDI assembly: 32bpp top-down DIB (pixels) + 1bpp mask → CreateIconIndirect.
/// Source bitmaps are deleted (the icon owns copies). Null on any GDI failure (R6).
/// Audit C5: a 32bpp BI_RGB DIB is BGRA in memory — the pure painters emit RGBA, so
/// swap R/B on the copy (otherwise the warm-orange brand renders blue).
fn build_icon(size: usize, rgba: &[u8], mask_bits: &[u8]) -> HICON {
    let bgra = rgba_to_bgra(rgba);
    // SAFETY: GDI calls documented; every handle checked before use; the DIB bits pointer
    // is written exactly `bgra.len()` bytes into an allocation of that exact size.
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size as i32;
        bmi.bmiHeader.biHeight = -(size as i32); // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        // biCompression = 0 (BI_RGB) from zeroed.
        let hdc = GetDC(ptr::null_mut());
        let mut bits: *mut c_void = ptr::null_mut();
        let hbm_color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        ReleaseDC(ptr::null_mut(), hdc);
        if hbm_color.is_null() || bits.is_null() {
            return ptr::null_mut();
        }
        ptr::copy_nonoverlapping(bgra.as_ptr() as *const u8, bits as *mut u8, bgra.len());
        let hbm_mask = CreateBitmap(size as i32, size as i32, 1, 1, mask_bits.as_ptr() as *const c_void);
        if hbm_mask.is_null() {
            DeleteObject(hbm_color);
            return ptr::null_mut();
        }
        let mut ii = zeroed::<ICONINFO>();
        ii.fIcon = 1;
        ii.hbmMask = hbm_mask;
        ii.hbmColor = hbm_color;
        let hicon = CreateIconIndirect(&ii);
        // The icon owns copies; release the sources.
        DeleteObject(hbm_mask);
        DeleteObject(hbm_color);
        if hicon.is_null() {
            return ptr::null_mut();
        }
        hicon
    }
}

/// Pure RGBA → BGRA byte swap for the DIB copy (audit C5). Unit-tested.
fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for px in out.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    out
}

// ---------------------------------------------------------------------------
// 8.4a: metric icon lifecycle (shell thread only)
// ---------------------------------------------------------------------------

/// Audit m1: the 32px metric AND mask is identical on every 1 Hz rebuild — compute it
/// once (the painters are pure; the geometry never changes at runtime).
static METRIC_MASK_CACHE: OnceLock<Vec<u8>> = OnceLock::new();

fn metric_mask_cached() -> &'static [u8] {
    METRIC_MASK_CACHE.get_or_init(|| metric_icon_mask(ICON_SIZE))
}

/// Add the tray icon for one metric slot (no-op when already added). Builds the icon
/// from the current values; R6: GDI/tray failure just leaves the slot absent.
fn add_metric_icon(st: &mut ShellState, shell_hwnd: HWND, slot: usize) {
    if st.metric_added[slot] {
        return;
    }
    let kind = MetricKind::ALL[slot];
    let frac = tray_metrics::fraction(kind, &st.values);
    let hicon = build_metric_icon(slot, frac);
    if hicon.is_null() {
        return;
    }
    let tip = kind.tip(&st.values);
    // SAFETY: documented tray call; nid is fully initialized; buffers outlive the call.
    let ok = unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = shell_hwnd;
        nid.uID = metric_uid(kind);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = hicon;
        let tipw = wide(&tip);
        for (i, &ch) in tipw.iter().enumerate().take(128) {
            nid.szTip[i] = ch;
        }
        Shell_NotifyIconW(NIM_ADD, &nid) != 0
    };
    if ok {
        st.metric_icons[slot] = hicon;
        st.metric_added[slot] = true;
        st.last_tips[slot] = tip;
        st.last_bar[slot] = bar_height(frac);
    } else {
        // SAFETY: hicon came from our own build_metric_icon; the tray refused it.
        unsafe { DestroyIcon(hicon) };
    }
}

/// Remove one metric slot's tray icon + icon handle (idempotent).
fn remove_metric_icon(st: &mut ShellState, shell_hwnd: HWND, slot: usize) {
    if st.metric_added[slot] {
        // SAFETY: documented tray call; stale uIDs are ignored by the shell.
        unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = shell_hwnd;
            nid.uID = metric_uid(MetricKind::ALL[slot]);
            Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        st.metric_added[slot] = false;
    }
    if !st.metric_icons[slot].is_null() {
        unsafe { DestroyIcon(st.metric_icons[slot]) };
        st.metric_icons[slot] = ptr::null_mut();
    }
    st.last_tips[slot].clear();
}

/// Quantized bar-fill height in px for a fraction (-1 = n/a). Two fracs with the same
/// height render pixel-identical bars (audit m1).
fn bar_height(frac: Option<f64>) -> i32 {
    match frac {
        None => -1,
        Some(f) => {
            let (_bx0, by0, _bx1, by1) = tray_metrics::bar_rect(ICON_SIZE);
            ((by1 - by0) * f.clamp(0.0, 1.0)).round() as i32
        }
    }
}

/// Repaint enabled metric slots whose tooltip (hence value) changed since last paint.
/// Called on WM_METRICS; tray ops are skipped when nothing moved (1 Hz cadence).
/// Audit m1: when only the tooltip text moved but the bar fill is pixel-identical, a
/// NIF_TIP-only NIM_MODIFY replaces the full icon rebuild.
fn refresh_metric_icons(st: &mut ShellState, shell_hwnd: HWND) {
    for slot in 0..tray_metrics::METRIC_COUNT {
        if st.tray_mask & (1 << slot) == 0 {
            continue;
        }
        let kind = MetricKind::ALL[slot];
        let tip = kind.tip(&st.values);
        if tip == st.last_tips[slot] {
            continue;
        }
        if !st.metric_added[slot] {
            add_metric_icon(st, shell_hwnd, slot);
            continue;
        }
        let frac = tray_metrics::fraction(kind, &st.values);
        let bar = bar_height(frac);
        if bar == st.last_bar[slot] {
            // Bar unchanged: swap the tooltip only (no GDI rebuild).
            // SAFETY: documented tray call (NIM_MODIFY with NIF_TIP updates the tooltip).
            let ok = unsafe {
                let mut nid: NOTIFYICONDATAW = zeroed();
                nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = shell_hwnd;
                nid.uID = metric_uid(kind);
                nid.uFlags = NIF_TIP;
                let tipw = wide(&tip);
                for (i, &ch) in tipw.iter().enumerate().take(128) {
                    nid.szTip[i] = ch;
                }
                Shell_NotifyIconW(NIM_MODIFY, &nid) != 0
            };
            if ok {
                st.last_tips[slot] = tip;
            }
            continue;
        }
        let hicon = build_metric_icon(slot, frac);
        if hicon.is_null() {
            st.last_tips[slot] = tip;
            continue;
        }
        // SAFETY: documented tray call (NIM_MODIFY swaps icon + tip in place).
        let ok = unsafe {
            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = shell_hwnd;
            nid.uID = metric_uid(kind);
            nid.uFlags = NIF_ICON | NIF_TIP;
            nid.hIcon = hicon;
            let tipw = wide(&tip);
            for (i, &ch) in tipw.iter().enumerate().take(128) {
                nid.szTip[i] = ch;
            }
            Shell_NotifyIconW(NIM_MODIFY, &nid) != 0
        };
        if ok {
            // SAFETY: the old slot icon is replaced; hicon came from our own builder.
            unsafe {
                if !st.metric_icons[slot].is_null() {
                    DestroyIcon(st.metric_icons[slot]);
                }
            }
            st.metric_icons[slot] = hicon;
            st.last_tips[slot] = tip;
            st.last_bar[slot] = bar;
        } else {
            // SAFETY: hicon came from our own build_metric_icon; the tray refused the swap.
            unsafe { DestroyIcon(hicon) };
        }
    }
}

/// 8.4a: post a metric snapshot to the shell thread (UI thread, 1 Hz). `wParam` carries
/// the packed low 32 bits, `lParam` the net Mbps (see [`tray_metrics::pack`]). False when
/// the shell is gone (harmless no-op, R6).
pub fn post_tray_metrics(shell_hwnd: isize, v: &TrayMetricValues) -> bool {
    if shell_hwnd == 0 {
        return false;
    }
    let (low, high) = tray_metrics::pack(v);
    // SAFETY: PostMessageW to the shell thread's window; a dead window just fails the post.
    unsafe { PostMessageW(shell_hwnd as HWND, WM_METRICS, low as usize, high as isize) != 0 }
}

// ---------------------------------------------------------------------------
// 8.4b: detached mini-graph window (shell thread)
// ---------------------------------------------------------------------------

/// State parked in the mini window's GWLP_USERDATA (freed on its WM_DESTROY).
struct MiniState {
    tx: Sender<ShellEvent>,
    ring: MiniRing,
    clickthrough: bool,
}

/// Mini-window flags for [`ShellEvent::MiniToggled`]: bit0 = open, bit1 = click-through.
fn mini_flags(st: &ShellState) -> u8 {
    (u8::from(st.mini_open)) | (u8::from(st.mini_clickthrough) << 1)
}

/// Apply/clear the click-through extended style (WS_EX_TRANSPARENT; the window is always
/// WS_EX_LAYERED for opacity). No-op on a null handle (R6). Audit M3: the mini window's
/// WM_NCHITTEST reads MiniState.clickthrough from GWLP_USERDATA — sync it here too, or
/// toggling click-through off leaves the window undraggable (HTCLIENT forever).
fn apply_clickthrough(hwnd: HWND, on: bool) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: documented Get/SetWindowLongPtr on a window we own on this thread.
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        ex = (ex & !WS_EX_TRANSPARENT) | if on { WS_EX_TRANSPARENT } else { 0 };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if raw != 0 {
            // SAFETY: live MiniState for the window's working life (this thread owns both).
            (&mut *(raw as *mut MiniState)).clickthrough = on;
        }
    }
}

/// Create + show the borderless always-on-top mini window (null on failure, R6).
fn create_mini_window(tx: &Sender<ShellEvent>, boot: MiniBoot, clickthrough: bool) -> HWND {
    // SAFETY: documented Win32 calls; the class was registered by the thread body before
    // this runs; buffers outlive the calls.
    unsafe {
        let class = wide(MINI_CLASS);
        let ex = WS_EX_TOPMOST
            | WS_EX_LAYERED
            | if clickthrough { WS_EX_TRANSPARENT } else { 0 };
        let hwnd = CreateWindowExW(
            ex,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            boot.x,
            boot.y,
            MINI_W as i32,
            MINI_H as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            GetModuleHandleW(ptr::null()),
            ptr::null(),
        );
        if hwnd.is_null() {
            return ptr::null_mut();
        }
        // Layered opacity (always layered so the toggle can flip transparency freely).
        // Audit C5: LWA_ALPHA takes 0..=255, not a percentage — the old clamp(10,100)
        // rendered the default 85% at ~33%.
        let alpha = ((boot.opacity.clamp(10, 100) as u16 * 255) / 100) as u8;
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        let st = Box::new(MiniState { tx: tx.clone(), ring: MiniRing::default(), clickthrough });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(st) as isize);
        ShowWindow(hwnd, SW_SHOW);
        hwnd
    }
}

/// 8.4b: post one CPU% sample (hundredths, 0..=10000) to the shell thread; it forwards to
/// the mini window when open. False when the shell is gone (harmless no-op, R6).
pub fn post_mini_sample(shell_hwnd: isize, pct_hundredths: u16) -> bool {
    if shell_hwnd == 0 {
        return false;
    }
    // SAFETY: PostMessageW to the shell window; a dead window just fails the post.
    unsafe { PostMessageW(shell_hwnd as HWND, WM_MINI_DATA, pct_hundredths as usize, 0) != 0 }
}

unsafe extern "system" fn mini_wndproc(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if msg == WM_DESTROY {
        if raw != 0 {
            // SAFETY: our own Box::into_raw, freed exactly once here.
            drop(unsafe { Box::from_raw(raw as *mut MiniState) });
        }
        return 0;
    }
    if raw == 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    // SAFETY: live MiniState for the window's working life (this thread owns both).
    let st = &mut *(raw as *mut MiniState);
    match msg {
        WM_MINI_DATA => {
            st.ring.push(wp as f32 / 100.0);
            // Audit m1: WM_PAINT blits the full client area — no background erase needed
            // (bErase TRUE caused a redundant flicker frame every sample).
            InvalidateRect(hwnd, ptr::null(), 0);
            0
        }
        WM_PAINT => {
            let rgba = mini::mini_graph_rgba(&st.ring);
            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = MINI_W as i32;
            bmi.bmiHeader.biHeight = -(MINI_H as i32); // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            let mut ps = zeroed::<PAINTSTRUCT>();
            let hdc = BeginPaint(hwnd, &mut ps);
            // SAFETY: documented blit; rgba is MINI_W*MINI_H*4 matching the DIB header.
            unsafe {
                SetDIBitsToDevice(
                    hdc,
                    0,
                    0,
                    MINI_W as u32,
                    MINI_H as u32,
                    0,
                    0,
                    0,
                    MINI_H as u32,
                    rgba.as_ptr() as *const std::ffi::c_void,
                    &bmi,
                    DIB_RGB_COLORS,
                );
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_NCHITTEST => {
            if st.clickthrough {
                DefWindowProcW(hwnd, msg, wp, lp)
            } else {
                // Drag anywhere moves the window (position persists via WM_EXITSIZEMOVE).
                HTCAPTION as isize
            }
        }
        WM_EXITSIZEMOVE => {
            let mut r = zeroed::<RECT>();
            GetWindowRect(hwnd, &mut r);
            let _ = st.tx.send(ShellEvent::MiniConfig(r.left, r.top));
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Round 35 (owner ask 6.2): native "Open file" picker for the lock finder — makes
/// targeting a file easier than typing the full path. Returns the chosen absolute path,
/// or `None` when the user cancels. Blocks the calling (UI) thread while the dialog is up
/// (standard modal file-picker behavior). comdlg32 is a core Windows DLL, so the static
/// import is fine (cf. the dbghelp dynamic-import RAM note). Degrades to `None` on any
/// failure (R6) — the type-in path stays the primary route.
pub fn pick_file(initial_dir: Option<&str>) -> Option<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    };

    const BUF: usize = 1024;
    let mut file_buf = [0u16; BUF];
    // Filter: "All files\0*.*\0\0" (double-NUL-terminated wide string).
    let filter: Vec<u16> = "All files\0*.*\0\0".encode_utf16().collect();
    // Initial directory (optional; must outlive the call).
    let initial: Option<Vec<u16>> = initial_dir.map(|d| {
        let mut v: Vec<u16> = d.encode_utf16().collect();
        if v.last() != Some(&0) {
            v.push(0);
        }
        v
    });

    let mut ofn = OPENFILENAMEW::default();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = BUF as u32;
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST;
    if let Some(dir) = initial.as_ref() {
        ofn.lpstrInitialDir = dir.as_ptr();
    }

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(BUF);
    let path = String::from_utf16_lossy(&file_buf[..len]);
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    // Test-only bindings (clipboard read-back); kept out of the non-test import list.
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::GlobalSize;
    use super::*;

    /// Round 47: the minimize-to-tray mirror round-trips (process-global, but no test
    /// spawns the shell thread, so there is no racing reader).
    #[test]
    fn minimize_to_tray_mirror_round_trips() {
        set_minimize_to_tray(true);
        assert!(minimize_to_tray_enabled());
        set_minimize_to_tray(false);
        assert!(!minimize_to_tray_enabled());
    }

    #[test]
    fn icon_rgba_shape_and_colors() {
        let px = tray_icon_rgba(32);
        assert_eq!(px.len(), 32 * 32 * 4);
        // Corner (0,0): outside the rounded tile -> fully transparent.
        assert_eq!(px[3], 0, "corner pixel must be transparent");
        // Interior below the pulse (y=25, x=16): opaque charcoal.
        let bi = (25 * 32 + 16) * 4;
        assert_eq!(px[bi + 3], 255, "interior pixel must be opaque");
        assert_eq!(&px[bi..bi + 3], &ICON_BG[..3], "interior is the charcoal tile");
        // The pulse paints dozens of accent pixels (spike + flats).
        let accents = px
            .chunks(4)
            .filter(|p| p[0] == ICON_ACCENT[0] && p[1] == ICON_ACCENT[1] && p[2] == ICON_ACCENT[2])
            .count();
        assert!(accents > 20, "pulse line too thin: {accents} accent pixels");
        // Spike region: above the baseline near the peak column there must be accent.
        let mut spike_found = false;
        for y in 0..16 {
            let i = (y * 32 + 14) * 4; // x=14 ~ peak column (0.46*32 ≈ 14.7)
            if px[i] == ICON_ACCENT[0] && px[i + 3] == 255 {
                spike_found = true;
                break;
            }
        }
        assert!(spike_found, "no accent pixels in the spike region");
    }

    #[test]
    fn icon_mask_corners_transparent_interior_opaque() {
        let mask = tray_icon_mask(32);
        assert_eq!(mask.len(), 4 * 32, "32px rows are 4 bytes (DWORD-padded)");
        // (0,0): MSB of byte 0 must be SET (transparent corner).
        assert_ne!(mask[0] & 0x80, 0, "corner must be transparent in the mask");
        // (16,16): interior — byte row 16*4, x/8 = 2, MSB must be CLEAR (opaque).
        assert_eq!(mask[16 * 4 + 2] & 0x80, 0, "interior must be opaque in the mask");
        // Mask and RGBA agree on the corner: both derive from in_tile.
        let rgba = tray_icon_rgba(32);
        assert_eq!(rgba[3], 0);
    }

    #[test]
    fn pulse_geometry_sanity() {
        let s = 32.0;
        let (baseline, peak) = (0.62 * s, 0.30 * s);
        let (x1, x2, x3) = (0.28 * s, 0.46 * s, 0.64 * s);
        // Flat outside the spike span.
        assert_eq!(pulse_y(2.0, baseline, peak, x1, x2, x3), baseline);
        assert_eq!(pulse_y(30.0, baseline, peak, x1, x2, x3), baseline);
        // Endpoints hit baseline; the peak column hits the peak.
        assert!((pulse_y(x1, baseline, peak, x1, x2, x3) - baseline).abs() < 1e-9);
        assert!((pulse_y(x2, baseline, peak, x1, x2, x3) - peak).abs() < 1e-9);
        assert!((pulse_y(x3, baseline, peak, x1, x2, x3) - baseline).abs() < 1e-9);
        // Mid-rise is between peak and baseline.
        let mid = pulse_y((x1 + x2) / 2.0, baseline, peak, x1, x2, x3);
        assert!(mid > peak && mid < baseline);
    }

    /// Live probe (ignored, run once manually — same convention as the other live probes):
    /// the full shell lifecycle — spawn (hidden window + tray + hotkey), shutdown message,
    /// thread retires. `main_hwnd = 0`: show/raise targets are null (harmless no-ops, R6);
    /// the lifecycle is what's under test. If another NGTM instance holds Ctrl+Alt+T the
    /// hotkey degrades to tray-only (still a valid shell).
    #[test]
    #[ignore = "live probe: spawns a real tray/hotkey shell; verified once manually at 2.7b"]
    fn shell_live_spawns_and_shuts_down() {
        let handle = spawn_shell(0, 0, MiniBoot::default()).expect("shell thread should spawn");
        // Give the thread a moment to finish tray/hotkey registration (it happens right
        // after the HWND handoff that spawn_shell blocks on).
        std::thread::sleep(std::time::Duration::from_millis(500));
        let hwnd = handle.shell_hwnd();
        handle.shutdown();
        // Idempotent second call (the app-quit hook fires right after the tray Exit path
        // in production): the window is gone, so it must return without waiting.
        let t0 = std::time::Instant::now();
        shutdown_shell_blocking(hwnd);
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(100),
            "second shutdown should not wait on a destroyed shell window"
        );
        handle.wait(); // must return: the thread retires on WM_DESTROY
    }

    /// 8.4a live probe: the full shell lifecycle WITH all five metric icons enabled —
    /// icons build, post a metric snapshot (no visible change required; the point is the
    /// code path runs), then retire cleanly (NIM_DELETE per slot + DestroyIcon).
    #[test]
    #[ignore = "live probe: spawns real tray icons; verified once manually at 8.4a"]
    fn shell_live_spawns_with_metric_icons_and_shuts_down() {
        let handle = spawn_shell(0, 0b10101, MiniBoot::default()).expect("shell thread should spawn");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let hwnd = handle.shell_hwnd();
        assert_ne!(hwnd, 0);
        // Drive the metric path: post a snapshot (shell hwnd is live; post succeeds).
        let v = crate::tray_metrics::TrayMetricValues {
            cpu_pct: 42,
            ram_pct: 61,
            gpu_temp: 45,
            cpu_temp: crate::tray_metrics::N_A_U8,
            net_mbps: 12,
        };
        assert!(post_tray_metrics(hwnd, &v));
        std::thread::sleep(std::time::Duration::from_millis(200));
        handle.shutdown();
        handle.wait();
    }

    /// 8.4b live probe: mini window opens at boot, samples flow, clean retire.
    #[test]
    #[ignore = "live probe: spawns a real mini window; verified once manually at 8.4b"]
    fn shell_live_mini_window_opens_and_retires() {
        let boot = MiniBoot { open: true, opacity: 70, x: 50, y: 50, clickthrough: true };
        let handle = spawn_shell(0, 0, boot).expect("shell thread should spawn");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let hwnd = handle.shell_hwnd();
        // Push a few samples through the shell -> mini forward path.
        for pct in [10, 45, 80, 55, 30] {
            assert!(post_mini_sample(hwnd, pct * 100));
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        handle.shutdown();
        handle.wait();
    }

    /// Live probe (ignored, run once manually against the RUNNING app, from this foreign
    /// test process): registering Ctrl+Alt+T must fail with ERROR_HOTKEY_ALREADY_REGISTERED
    /// (1409) while the app's shell holds it. This is the hotkey verification when no input
    /// simulation is available: "the key is taken" == "we have it". Requires a window to
    /// receive messages, so a message-only window (HWND_MESSAGE) is created for the probe.
    #[test]
    #[ignore = "live probe: verifies the running app holds Ctrl+Alt+T; verified once manually at 2.7b"]
    fn hotkey_probe_running_app_holds_ctrl_alt_t() {
        use windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
        // SAFETY: documented Win32 calls; the probe degrades to an assertion failure (never
        // a crash) on any unexpected state.
        let ok = unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            let class_name = wide("NGTMHotkeyProbe");
            let mut wc: WNDCLASSEXW = zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hInstance = hinst;
            wc.lpszClassName = class_name.as_ptr();
            assert_ne!(RegisterClassExW(&wc), 0, "probe class registration failed");
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                hinst,
                ptr::null(),
            );
            assert!(!hwnd.is_null(), "probe message-only window failed");
            RegisterHotKey(hwnd, 0x1234, MOD_CONTROL | MOD_ALT, VK_T as u32)
        };
        if ok != 0 {
            panic!("Ctrl+Alt+T registered from the probe: the running app does NOT hold it");
        }
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        assert_eq!(
            err,
            1409, // ERROR_HOTKEY_ALREADY_REGISTERED
            "hotkey registration failed for an unexpected reason ( GetLastError()=={err} )"
        );
    }

    #[test]
    fn set_clipboard_text_roundtrips() {
        // 6.6: hermetic-ish — write a unique marker and read it straight back. The
        // clipboard is shared desktop state; the marker keeps this test from colliding.
        const CF_UNICODETEXT: u32 = 13;
        let marker = format!("ngtm_clip_probe_{}", std::process::id());
        assert!(set_clipboard_text(&marker).is_ok(), "set clipboard failed");
        // SAFETY: open the clipboard, lock the CF_UNICODETEXT block, compare, close.
        let read_back = unsafe {
            if OpenClipboard(ptr::null_mut::<c_void>() as HWND) == 0 {
                panic!("clipboard locked by another app during test");
            }
            let hmem = GetClipboardData(CF_UNICODETEXT);
            let mut text = String::new();
            if !hmem.is_null() {
                let p = GlobalLock(hmem);
                if !p.is_null() {
                    let bytes = GlobalSize(hmem);
                    let w = std::slice::from_raw_parts(p as *const u16, bytes / 2);
                    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                    text = String::from_utf16_lossy(&w[..end]);
                    GlobalUnlock(hmem);
                }
            }
            CloseClipboard();
            text
        };
        assert_eq!(read_back, marker);
    }

    #[test]
    fn open_in_terminal_rejects_empty() {
        // 6.6: the guard path is hermetic (no window spawned for an empty dir).
        assert!(open_in_terminal("").is_err());
        assert!(open_in_terminal("   ").is_err());
    }

    /// Audit C5: the DIB copy swaps R/B (32bpp BI_RGB is BGRA in memory).
    #[test]
    fn rgba_to_bgra_swaps_red_and_blue() {
        let rgba = [0xE0u8, 0x8A, 0x3C, 0xFF];
        assert_eq!(rgba_to_bgra(&rgba), vec![0x3C, 0x8A, 0xE0, 0xFF]);
        // Alpha is untouched; multi-pixel buffers swap per pixel.
        let two = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(rgba_to_bgra(&two), vec![3, 2, 1, 4, 7, 6, 5, 8]);
    }
}