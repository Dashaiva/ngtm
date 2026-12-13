//! 5.5 Window-picker crosshair: resolve a screen point to the owning process (with UWP
//! `ApplicationFrameHost` child unwrap) and paint a layered, click-through highlight border
//! around the hover target. Pure decision logic is factored out for unit tests; the Win32
//! surface degrades to `None`/no-op on any failure (never panics — R6).

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, DIB_RGB_COLORS, HDC, HBITMAP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumChildWindows, EnumWindows, GetCursorPos,
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, RegisterClassExW, SetWindowPos,
    ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, SWP_NOZORDER, SW_SHOWNOACTIVATE,
    ULW_ALPHA, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

/// The UWP shell host whose child windows must be unwrapped to the real app pid.
pub const UWP_FRAME_EXE: &str = "applicationframehost.exe";

/// True when an exe basename is the UWP shell host (case-insensitive).
pub fn is_application_frame_host(basename: &str) -> bool {
    basename.eq_ignore_ascii_case(UWP_FRAME_EXE)
}

/// Pick the real pid behind a UWP frame window: the first visible child whose pid differs
/// from the frame's. `None` when no child resolves (older shells, frameless hosts).
pub fn pick_child_pid(frame_pid: u32, children: &[(u32, bool)]) -> Option<u32> {
    children
        .iter()
        .find(|(pid, visible)| *visible && *pid != frame_pid && *pid != 0)
        .map(|(pid, _)| *pid)
}

/// Basename of a full image path (case preserved; callers compare case-insensitively).
fn basename_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Exe basename for a pid via a query-limited handle. `None` when the process refuses us
/// (protected processes — R6 graceful: those never host UWP frames we can unwrap anyway).
fn exe_basename(pid: u32) -> Option<String> {
    // SAFETY: OpenProcess with the documented contract; the handle is closed here (this is
    // an on-demand path, not the sampler's cached-handle path).
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    // SAFETY: QueryFullProcessImageNameW writes at most buf.len() wide chars; failure → None.
    let path = unsafe {
        let mut buf = vec![0u16; 2048];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) == 0 {
            None
        } else {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        }
    };
    unsafe { CloseHandle(h) };
    path.map(|p| basename_of(&p).to_string())
}

struct ChildCollector {
    frame_pid: u32,
    kids: Vec<(u32, bool)>,
}

/// `EnumChildWindows` callback: record (pid, visible) for every child.
///
/// # Safety
/// `lparam` is a `*mut ChildCollector` cast to `LPARAM` by the caller; `EnumChildWindows`
/// invokes it synchronously on this thread.
unsafe extern "system" fn collect_child(hwnd: HANDLE, lparam: isize) -> i32 {
    let col = &mut *(lparam as *mut ChildCollector);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    col.kids.push((pid, IsWindowVisible(hwnd) != 0));
    1
}

/// The overlay class name as a stable NUL-terminated wide string.
fn overlay_class_w() -> &'static [u16] {
    static NAME: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| "ngtm-picker-overlay\0".encode_utf16().collect())
}

/// Resolve a screen point (virtual-desktop coordinates, as `GetCursorPos` reports) to the
/// owning process pid. UWP frames unwrap to the first visible child pid that differs.
pub fn pid_at_screen_point(x: i32, y: i32) -> Option<u32> {
    // SAFETY: WindowFromPoint/GetWindowThreadProcessId are documented; null hwnd → None.
    let hwnd = unsafe {
        let pt = POINT { x, y };
        windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint(pt)
    };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 {
        return None;
    }
    // UWP unwrap: the shell host's windows belong to the real app; walk its children.
    if exe_basename(pid).map_or(false, |n| is_application_frame_host(&n)) {
        let mut col = ChildCollector { frame_pid: pid, kids: Vec::new() };
        unsafe {
            EnumChildWindows(
                hwnd,
                Some(collect_child),
                &mut col as *mut ChildCollector as isize,
            )
        };
        if let Some(real) = pick_child_pid(pid, &col.kids) {
            return Some(real);
        }
    }
    Some(pid)
}

/// Convenience: the pid under the current cursor position.
pub fn pid_at_cursor() -> Option<u32> {
    // SAFETY: GetCursorPos fills a stack POINT; failure → None.
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return None;
    }
    pid_at_screen_point(pt.x, pt.y)
}

/// True while the left mouse button is physically held (GetAsyncKeyState). The picker uses
/// it to finish a gesture released outside the GPUI window (gpui never sees that mouse-up).
pub fn left_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // VK_LBUTTON = 0x01; the high bit of the returned SHORT means "currently down".
    (unsafe { GetAsyncKeyState(0x01) } & 0x8000u16 as i16) != 0
}

// ---------------------------------------------------------------------------
// Hold-to-pick session (background thread: global cursor tracking)
// ---------------------------------------------------------------------------
//
// gpui only delivers mouse events inside its own window, so a view-driven crosshair freezes
// the moment the pointer leaves NGTM. The pick session therefore rides its own thread:
// it polls the GLOBAL cursor + button state, paints the overlay from that thread (the
// overlay's thread_local state stays single-threaded by construction), and reports the
// outcome over a channel the UI frame pump drains (the shell.rs pattern).

#[derive(Debug, Clone, PartialEq)]
pub enum PickEvent {
    /// Released over a resolvable window: the owning pid.
    Done(u32),
    /// Released over nothing (or the gesture was abandoned): no target.
    Cancelled,
}

/// Pure release decision (unit-testable): a target always finishes; a targetless release
/// finishes the gesture once past the quick-click window (a bare click cancels cleanly
/// instead of leaving the crosshair armed forever).
pub fn pick_release_action(target: Option<u32>, elapsed_ms: u128) -> Option<PickEvent> {
    if let Some(pid) = target {
        return Some(PickEvent::Done(pid));
    }
    if elapsed_ms > 400 {
        return Some(PickEvent::Cancelled);
    }
    None // quick click with no target: stay armed (the button re-press / Esc cancels)
}

pub struct PickHandle {
    pub rx: std::sync::mpsc::Receiver<PickEvent>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PickHandle {
    /// Ask the session thread to wind down (it destroys its own overlay on exit — the
    /// overlay window belongs to that thread, so the UI must NOT destroy it directly).
    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Arm a hold-to-pick session: the thread tracks the global cursor until the button is
/// released (Done/Cancelled) or `stop` is called.
pub fn start_pick() -> PickHandle {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("ngtm-picker".into())
        .spawn(move || {
            let own = std::process::id();
            let armed = std::time::Instant::now();
            let mut target: Option<u32> = None;
            // Session phases: ARMED tracks the initial press gesture (drag-or-quick-click).
            // A quick click (released <400 ms, no target) flips to STICKY, where hover
            // tracking continues indefinitely and only a press+release over a window (or
            // stop()) ends the session — the elapsed check must NOT re-run in sticky, or
            // the crosshair cancels itself one poll after the quick-click window (owner
            // report 2026-12-13: "stays on cancel for a second then goes back").
            let mut sticky = false;
            let mut pressed = false;
            while !stop2.load(Ordering::Relaxed) {
                let down = left_button_down();
                let pid = pid_at_cursor().filter(|p| *p != own);
                if let Some(pid) = pid {
                    target = Some(pid);
                    if let Some(rect) = window_rect_for_pid(pid) {
                        show_highlight(rect);
                    }
                }
                if down {
                    if !pressed && sticky {
                        // Fresh press in sticky: re-resolve from the cursor, don't keep a
                        // stale target (clicking NGTM itself must not re-jump to the last
                        // hovered window).
                        target = None;
                    }
                    pressed = true;
                } else if pressed {
                    // A press cycle just completed.
                    pressed = false;
                    if sticky {
                        if let Some(pid) = target {
                            let _ = tx.send(PickEvent::Done(pid));
                            break;
                        }
                        // Clicked nothing — stay sticky.
                    } else {
                        match pick_release_action(target, armed.elapsed().as_millis()) {
                            Some(ev) => {
                                let _ = tx.send(ev);
                                break;
                            }
                            None => sticky = true,
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            // Same thread as the overlay creation — the thread_local teardown is exact.
            destroy_highlight();
        })
        .expect("spawn picker thread");
    PickHandle { rx, stop }
}

struct RectFinder {
    pid: u32,
    rect: Option<RECT>,
}

/// `EnumWindows` callback: first visible top-level window of the target pid wins.
///
/// # Safety
/// `lparam` is a `*mut RectFinder` cast to `LPARAM` by the caller; synchronous enumeration.
unsafe extern "system" fn collect_rect(hwnd: HANDLE, lparam: isize) -> i32 {
    let f = &mut *(lparam as *mut RectFinder);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == f.pid && IsWindowVisible(hwnd) != 0 {
        let mut r: RECT = unsafe { mem::zeroed() };
        if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
            f.rect = Some(r);
            return 0; // stop enumerating
        }
    }
    1
}

/// Screen rect of the first visible top-level window owned by `pid` (the highlight target).
/// `None` when the pid owns no visible window (hung/cloaked) — the caller keeps the last
/// highlight instead of flickering.
pub fn window_rect_for_pid(pid: u32) -> Option<RECT> {
    let mut f = RectFinder { pid, rect: None };
    // SAFETY: the callback only writes through the pointer we pass; EnumWindows is synchronous.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(collect_rect),
            &mut f as *mut RectFinder as isize,
        );
    }
    f.rect
}

// ---------------------------------------------------------------------------
// Layered highlight overlay (click-through, no-activate, topmost border around target)
// ---------------------------------------------------------------------------

/// Border thickness in px and color (NGTM accent orange 0xE08A3C, alpha 230).
const BORDER_PX: i32 = 3;
const BORDER_COLOR: u32 = 0xE63C_8AE0; // ULW_ALPHA uses straight BGRA

thread_local! {
    static OVERLAY_HWND: RefCell<HANDLE> = const { RefCell::new(std::ptr::null_mut()) };
    static DIB: RefCell<Option<(HDC, HBITMAP, *mut c_void, i32, i32)>> = const { RefCell::new(None) };
}

fn ensure_class() -> bool {
    // SAFETY: RegisterClassExW with a stable wide class name built from a zeroed template.
    let mut wc: WNDCLASSEXW = unsafe { mem::zeroed() };
    wc.lpfnWndProc = Some(def_window_proc);
    wc.lpszClassName = overlay_class_w().as_ptr();
    wc.style = CS_HREDRAW | CS_VREDRAW;
    unsafe { RegisterClassExW(&wc) != 0 }
}

/// Message proc: the overlay never activates or paints — it only moves. Swallow everything.
unsafe extern "system" fn def_window_proc(
    _hwnd: HANDLE,
    _msg: u32,
    _wp: usize,
    _lp: isize,
) -> isize {
    0
}

/// Show (or move) the highlight border around `rect` (screen coordinates). Creates the
/// overlay window + DIB on first use. Any failure degrades to "no highlight" (returns false).
pub fn show_highlight(rect: RECT) -> bool {
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w <= 0 || h <= 0 {
        return false;
    }
    OVERLAY_HWND.with(|slot| {
        let mut hwnd = *slot.borrow();
        if hwnd.is_null() {
            drop(slot);
            if !ensure_class() {
                return false;
            }
            // SAFETY: CreateWindowExW with documented styles; a layered popup never takes
            // focus and never receives input (WS_EX_TRANSPARENT).
            let h = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    overlay_class_w().as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    0,
                    0,
                    w,
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            if h.is_null() {
                return false;
            }
            OVERLAY_HWND.with(|s| *s.borrow_mut() = h);
            hwnd = h;
        }
        // SAFETY: SetWindowPos/ShowWindow on our own overlay; documented contracts.
        unsafe {
            SetWindowPos(hwnd, std::ptr::null_mut() /*HWND_TOP*/, rect.left, rect.top, w, h, SWP_NOZORDER);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        update_border_dib(hwnd, w, h)
    })
}

/// Paint the border DIB through UpdateLayeredWindow. Recreates the DIB when the size
/// changed. Returns false on any GDI failure (highlight simply does not show).
fn update_border_dib(hwnd: HANDLE, w: i32, h: i32) -> bool {
    DIB.with(|slot| {
        let mut cur = slot.borrow_mut();
        let need_new = match *cur {
            Some((_, _, _, cw, ch)) => cw != w || ch != h,
            None => true,
        };
        if need_new {
            if let Some((dc, bm, _, _, _)) = cur.take() {
                unsafe {
                    DeleteObject(bm as *mut _);
                    DeleteDC(dc);
                }
                // CreateDIBSection pixel memory belongs to the bitmap — no separate free.
            }
            // SAFETY: top-down 32bpp DIB; CreateDIBSection writes bits for w*h pixels.
            let mut bmi: BITMAPINFO = unsafe {
                BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h, // top-down
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: 0, /*BI_RGB*/
                        ..mem::zeroed()
                    },
                    bmiColors: [mem::zeroed(); 1],
                }
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dc = unsafe { GetDC(std::ptr::null_mut()) };
            let bm = unsafe { CreateDIBSection(dc, &mut bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0) };
            unsafe { ReleaseDC(std::ptr::null_mut(), dc) };
            if bm.is_null() || bits.is_null() {
                return false;
            }
            // Fill: fully transparent, then a solid accent border.
            let px = bits as *mut u32;
            unsafe {
                std::slice::from_raw_parts_mut(px, (w * h) as usize).iter_mut().for_each(|p| *p = 0);
                for y in 0..h {
                    for x in 0..w {
                        if x < BORDER_PX || x >= w - BORDER_PX || y < BORDER_PX || y >= h - BORDER_PX {
                            *px.add((y * w + x) as usize) = BORDER_COLOR;
                        }
                    }
                }
            }
            *cur = Some((dc, bm, bits, w, h));
        }
        let Some((_, bm, _, bw, bh)) = *cur else { return false };
        let src_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if src_dc.is_null() {
            return false;
        }
        // SAFETY: UpdateLayeredWindow with ULW_ALPHA over our own DIB; sizes match the DIB.
        let ok = unsafe {
            let mut blend = BLENDFUNCTION {
                BlendOp: 0, /*AC_SRC_OVER*/
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 0, /*AC_SRC_ALPHA*/
            };
            let src = POINT { x: 0, y: 0 };
            let mut src_size = windows_sys::Win32::Foundation::SIZE { cx: bw, cy: bh };
            let mut dst = POINT { x: 0, y: 0 };
            UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &mut dst, &mut src_size, src_dc, &src, 0, &mut blend, ULW_ALPHA) != 0
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), src_dc) };
        ok
    })
}

/// Destroy the overlay (called when picking ends). Safe to call repeatedly.
pub fn destroy_highlight() {
    OVERLAY_HWND.with(|slot| {
        let hwnd = *slot.borrow();
        if !hwnd.is_null() {
            // SAFETY: DestroyWindow on our own overlay.
            unsafe { DestroyWindow(hwnd) };
        }
        *slot.borrow_mut() = std::ptr::null_mut();
    });
    DIB.with(|slot| {
        if let Some((dc, bm, _, _, _)) = slot.borrow_mut().take() {
            unsafe {
                DeleteObject(bm as *mut _);
                DeleteDC(dc);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uwp_frame_detection_is_basename_and_case_insensitive() {
        assert!(is_application_frame_host("ApplicationFrameHost.exe"));
        assert!(is_application_frame_host("applicationframehost.exe"));
        // Callers pass basenames (basename_of splits paths before this check).
        assert!(is_application_frame_host(basename_of(r"C:\Windows\System32\ApplicationFrameHost.exe")));
        assert!(!is_application_frame_host("notepad.exe"));
        assert!(!is_application_frame_host("ApplicationFrameHost2.exe"));
        assert!(!is_application_frame_host(""));
    }

    #[test]
    fn child_pick_takes_first_visible_distinct_pid() {
        // Frame pid 100 hosts children: an invisible same-pid layer, then the real app.
        let kids = vec![(100, true), (100, false), (250, true), (300, false)];
        assert_eq!(pick_child_pid(100, &kids), Some(250));
        // No visible child → nothing to unwrap.
        assert_eq!(pick_child_pid(100, &[(100, true), (400, false)]), None);
        // Empty children.
        assert_eq!(pick_child_pid(100, &[]), None);
        // pid 0 is never a valid pick.
        assert_eq!(pick_child_pid(100, &[(0, true), (500, true)]), Some(500));
    }

    #[test]
    fn basename_helper() {
        assert_eq!(basename_of(r"C:\Windows\System32\notepad.exe"), "notepad.exe");
        assert_eq!(basename_of("C:/app/bin/tool.exe"), "tool.exe");
        assert_eq!(basename_of("bare.exe"), "bare.exe");
    }

    #[test]
    fn release_decision() {
        // A target always finishes, however fast.
        assert_eq!(pick_release_action(Some(42), 10), Some(PickEvent::Done(42)));
        // No target + quick click: stay armed.
        assert_eq!(pick_release_action(None, 100), None);
        // No target + dragged-and-dropped nowhere: cancel.
        assert_eq!(pick_release_action(None, 500), Some(PickEvent::Cancelled));
    }

    /// Live smoke (owner machine): the cursor sits somewhere on the desktop — resolve it
    /// without panicking (whatever comes back is valid).
    #[test]
    #[ignore]
    fn cursor_pid_smoke() {
        let _ = pid_at_cursor();
    }
}