//! Phase 7.5 platform helpers: the foreground-window pid (the governor's never-demote
//! anchor) and the on-demand working-set trim.
//!
//! R6 everywhere: a bad/denied pid degrades to `None`/`Err`, never panics.

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// The pid owning the current foreground window (None when there is none — headless,
/// secure desktop, ...). One cheap user32 call; safe on the 1 Hz tick.
pub fn foreground_pid() -> Option<u32> {
    // SAFETY: GetForegroundWindow/GetWindowThreadProcessId with no out-buffer requirements.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: pid out-param initialized; hwnd is a valid window handle from the call above.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == 0 {
        None
    } else {
        Some(pid)
    }
}

/// Trim a process's working set (on-demand "free memory" action): pages move to the
/// standby/pagefile cache — the process slows on next touch, nothing is lost.
///
/// Build-26100 finding (probe-verified): despite MSDN naming only PROCESS_SET_QUOTA,
/// `EmptyWorkingSet` also rejects a SET_QUOTA-only handle with error 5 — the handle must
/// carry `PROCESS_QUERY_INFORMATION` as well (pseudo-handle and SET_QUOTA|QUERY both work).
pub fn trim_working_set(pid: u32) -> Result<(), String> {
    // SAFETY: OpenProcess with documented rights; the handle is closed below on every path.
    let h = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION, 0, pid) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError immediately after the failed call.
        return Err(format!(
            "trim working set: Win32 error {}",
            unsafe { GetLastError() }
        ));
    }
    // SAFETY: h is a valid process handle with SET_QUOTA; EmptyWorkingSet only touches it.
    let ok = unsafe { EmptyWorkingSet(h) };
    // SAFETY: h was opened above; close on every path.
    unsafe { CloseHandle(h) };
    if ok == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!(
            "EmptyWorkingSet: Win32 error {}",
            unsafe { GetLastError() }
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_pid_never_panics() {
        // Headless/CI may have no foreground window; either way the call must degrade.
        let _ = foreground_pid();
    }

    #[test]
    fn trim_working_set_on_a_live_child() {
        // Same busy-loop fixture as the UI harness (a zero-width `for /l` range would exit
        // instantly and race the trim).
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "for /l %i in (1,1,4000000000) do @rem"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn busy-loop child");
        let pid = child.id();
        let res = trim_working_set(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(res.is_ok(), "trim a live child: {res:?}");
    }

    #[test]
    fn trim_working_set_degrades_on_a_dead_pid() {
        // A pid that never existed: degrade to Err, never panic (R6).
        assert!(trim_working_set(3_999_999).is_err());
    }
}