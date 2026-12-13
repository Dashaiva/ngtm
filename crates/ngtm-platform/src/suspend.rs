//! Process suspend/resume (Phase 7.1): dynamic ntdll `NtSuspendProcess` / `NtResumeProcess`.
//!
//! The NT suspend/resume pair is not part of windows-sys, so it is resolved at runtime from
//! ntdll.dll — the same pattern [`crate::locks`] uses for `NtQuerySystemInformation`. Suspend
//! is per-process (every thread of the target stops scheduling); there is no per-thread
//! granularity here. The UI tracks which pids it suspended itself (the sampler carries no
//! wait-reason data), so detection costs zero extra syscalls.
//!
//! Safety: [`suspend_block_reason`] gates the critical set (csrss/wininit/lsass/smss/dwm,
//! pid <= 4) and [`suspend_process`] additionally refuses the NGTM process itself. Resume is
//! never blocked — resuming a suspended process can only help.

use std::mem;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};

/// NT suspend/resume signature: `NTSTATUS f(HANDLE)`. NTSTATUS 0 == success; negatives fail.
type NtHandleFn = unsafe extern "system" fn(HANDLE) -> i32;

/// Resolve a ntdll export by ASCII name (NUL-terminated), or None when unavailable.
fn resolve_nt(name: &[u8]) -> Option<NtHandleFn> {
    // SAFETY: GetModuleHandleA on a loaded system DLL; ntdll is always mapped.
    let ntdll = unsafe { GetModuleHandleA(b"ntdll\0".as_ptr() as *const u8) };
    if ntdll.is_null() {
        return None;
    }
    let mut buf = name.to_vec();
    buf.push(0);
    // SAFETY: GetProcAddress on the ntdll module handle with a NUL-terminated ASCII name.
    let Some(far) = (unsafe { GetProcAddress(ntdll, buf.as_ptr() as *const u8) }) else {
        return None;
    };
    // SAFETY: the resolved address is the documented `NTSTATUS f(HANDLE)` export.
    Some(unsafe { mem::transmute(far) })
}

/// Critical-process safety blocklist (roadmap 7.1): suspending these destabilizes the
/// machine. Returns Some(reason) when the name/pid must never be suspended. Name matching
/// is case-insensitive with a trailing `.exe` allowance (the sampler reports `cmd.exe`
/// style names; menu targets carry the same).
pub fn suspend_block_reason(name: &str, pid: u32) -> Option<&'static str> {
    if pid <= 4 {
        return Some("pid <= 4 is the System/Secure process family");
    }
    let base = name.trim_end_matches(".exe").to_ascii_lowercase();
    match base.as_str() {
        "csrss" => Some("CSRSS is critical to session integrity"),
        "wininit" => Some("Wininit is critical to session integrity"),
        "lsass" => Some("LSASS holds security authority; suspending it breaks logon"),
        "smss" => Some("SMSS is the session manager seed; suspending it kills the session"),
        "dwm" => Some("DWM composes the desktop; suspending it blanks the screen"),
        _ => None,
    }
}

/// Shared open+suspend/resume path. Returns Err with a human-readable reason (R6: degrade,
/// never panic). Access-denied on protected processes surfaces the Win32 code.
fn set_suspend(pid: u32, export: &[u8], op: &str) -> Result<(), String> {
    let Some(f) = resolve_nt(export) else {
        return Err(format!("{op}: symbol not found in ntdll"));
    };
    // SAFETY: OpenProcess on a pid the caller owns access to; the handle is closed below.
    let h = unsafe { OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid) };
    if h.is_null() {
        // SAFETY: GetLastError immediately after the failed OpenProcess.
        let code = unsafe { GetLastError() };
        return Err(format!(
            "{op}: cannot open pid {pid} (Win32 error {code})"
        ));
    }
    // SAFETY: h is a valid process handle with PROCESS_SUSPEND_RESUME; f is the resolved NT export.
    let status = unsafe { f(h) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if status < 0 {
        Err(format!("{op}: pid {pid} refused by the kernel (NTSTATUS {status:#X})"))
    } else {
        Ok(())
    }
}

/// Suspend every thread of `pid`. Refuses the blocklist (see [`suspend_block_reason`]) and
/// the NGTM process itself. `name` is the process image name for the blocklist check.
pub fn suspend_process(pid: u32, name: &str) -> Result<(), String> {
    if pid == std::process::id() {
        return Err("refusing to suspend the NGTM process itself".to_string());
    }
    if let Some(reason) = suspend_block_reason(name, pid) {
        return Err(format!("refusing to suspend {name}: {reason}"));
    }
    set_suspend(pid, b"NtSuspendProcess", "suspend")
}

/// Resume every thread of `pid` (the inverse of [`suspend_process`]; never blocked).
pub fn resume_process(pid: u32) -> Result<(), String> {
    set_suspend(pid, b"NtResumeProcess", "resume")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    #[test]
    fn blocklist_covers_the_critical_set() {
        assert!(suspend_block_reason("csrss.exe", 500).is_some());
        assert!(suspend_block_reason("CSRSS", 500).is_some());
        assert!(suspend_block_reason("wininit.exe", 600).is_some());
        assert!(suspend_block_reason("lsass.exe", 700).is_some());
        assert!(suspend_block_reason("smss.exe", 400).is_some());
        assert!(suspend_block_reason("dwm.exe", 900).is_some());
        // pid <= 4 is the System/Secure family even under an unknown name.
        assert!(suspend_block_reason("mystery.exe", 4).is_some());
        // Ordinary processes are never blocked by name.
        assert!(suspend_block_reason("notepad.exe", 12_345).is_none());
        assert!(suspend_block_reason("cmd.exe", 8_000).is_none());
    }

    /// Busy-loop child: `cmd /c for /l %i in (...) do @rem` burns one core in a single
    /// process for a long time (rem is a no-op; the loop itself is the work).
    fn spawn_busy_loop() -> (u32, std::process::Child) {
        let mut child = Command::new("cmd.exe")
            .args([
                "/c",
                "for /l %i in (1,1,4000000000) do @rem",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn busy-loop child");
        let pid = child.id();
        (pid, child)
    }

    /// Total kernel+user time consumed by `pid` in 100-ns units (None when unopenable).
    fn cpu_100ns(pid: u32) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        // SAFETY: OpenProcess with query rights on a live pid owned by the test.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        // SAFETY: h is valid; the FILETIME out-params are initialized.
        let ok = unsafe {
            GetProcessTimes(
                h,
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        // SAFETY: closing the query handle.
        unsafe { CloseHandle(h) };
        if ok == FALSE {
            return None;
        }
        let k = (kernel.dwHighDateTime as u64) << 32 | kernel.dwLowDateTime as u64;
        let u = (user.dwHighDateTime as u64) << 32 | user.dwLowDateTime as u64;
        Some(k + u)
    }

    #[test]
    fn suspend_freezes_cpu_and_resume_restores_it() {
        let (pid, mut child) = spawn_busy_loop();
        // Give the loop a moment to start burning.
        std::thread::sleep(Duration::from_millis(300));

        // Running: CPU time must advance across a 200 ms window.
        let a = cpu_100ns(pid).expect("open running child");
        std::thread::sleep(Duration::from_millis(200));
        let b = cpu_100ns(pid).expect("open running child");
        assert!(
            b > a,
            "busy loop must consume CPU while running (delta {})",
            b as i64 - a as i64
        );

        // Suspend: the same window must show ~zero CPU consumption.
        suspend_process(pid, "cmd.exe").expect("suspend busy loop");
        std::thread::sleep(Duration::from_millis(100));
        let c = cpu_100ns(pid).expect("open suspended child");
        std::thread::sleep(Duration::from_millis(200));
        let d = cpu_100ns(pid).expect("open suspended child");
        // 200 ms of one core is ~200_000 units of 100 ns; allow generous scheduling slack
        // but a suspended process cannot advance at all beyond straggler rounding.
        assert!(
            d == c,
            "suspended process must not consume CPU (delta {})",
            d as i64 - c as i64
        );

        // Resume: CPU advances again.
        resume_process(pid).expect("resume busy loop");
        std::thread::sleep(Duration::from_millis(50));
        let e = cpu_100ns(pid).expect("open resumed child");
        std::thread::sleep(Duration::from_millis(200));
        let f = cpu_100ns(pid).expect("open resumed child");
        assert!(
            f > e,
            "resumed process must consume CPU again (delta {})",
            f as i64 - e as i64
        );

        // Clean up: kill the child so the test never leaks a busy loop.
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn suspend_refuses_self_and_blocklist() {
        // Self-PID refusal happens before any syscall.
        let err = suspend_process(std::process::id(), "ngtm.exe").unwrap_err();
        assert!(err.contains("NGTM"), "self refusal, got: {err}");
        // Blocklist refusal happens before any syscall too.
        let err = suspend_process(777_777, "lsass.exe").unwrap_err();
        assert!(err.contains("refusing"), "blocklist refusal, got: {err}");
    }

    #[test]
    fn suspend_dead_pid_degrades_to_error() {
        // R6: a vanished pid returns Err, never panics. pid 4_000_000 is past any realistic
        // pid-reuse range, so OpenProcess must fail with invalid parameter.
        let err = suspend_process(4_000_000, "ghost.exe").unwrap_err();
        assert!(err.contains("cannot open"), "degraded error, got: {err}");
    }
}