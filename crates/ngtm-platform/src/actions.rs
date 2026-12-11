//! Process actions: termination (single process or whole subtree) and EcoQoS efficiency mode.
//!
//! Chunk 2.4a. House rules apply everywhere: never panic on a bad/denied pid, one outcome per
//! pid attempted, and degrade gracefully (docs/risks.md R6).
//!
//! **Terminate** — graceful first: if the pid owns a top-level window, `WM_CLOSE` is posted to
//! each and the process handle (opened with `SYNCHRONIZE`) is waited on for up to 2 s; still
//! alive (or no window at all) → `TerminateProcess`. `tree=true` builds the child map from the
//! CURRENT `snapshot_processes()` pass and terminates deepest-first (post-order, cycle-safe).
//! A pid that exits between the snapshot and the attempt simply reports `AlreadyGone`.
//!
//! **EcoQoS** — Windows 11 "efficiency mode" is power throttling: ON == throttling ON.
//! `SetProcessInformation(ProcessPowerThrottling)` with `StateMask` carrying
//! `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` turns throttling on; clearing it turns it off.
//! (`ProcessPowerThrottlingState` in the task brief is this class — windows-sys 0.61 names it
//! `ProcessPowerThrottling`, value 4; the struct is `{Version, ControlMask, StateMask}` — there
//! is no `PowerThrottlingOff` field; the semantics live in `StateMask`.)
//!
//! Build-26100 findings (verified empirically, see chunk 2.4a report):
//! - The set path needs `PROCESS_SET_INFORMATION` (MSDN agrees; the brief's
//!   `PROCESS_SET_QUOTA` alone is rejected with error 5). Both rights are requested for
//!   cross-build robustness.
//! - The readback `GetProcessInformation(ProcessPowerThrottling)` fails with
//!   ERROR_INVALID_PARAMETER (87) on Windows 11 24H2 build 26100 — even on the caller's
//!   own process immediately after a successful set — so `efficiency_mode` reports
//!   `Ok(None)` ("the OS cannot report it") when the query fails, per its contract.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, HANDLE,
    INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessInformation, OpenProcess, ProcessPowerThrottling,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SetProcessInformation,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

/// How long a graceful WM_CLOSE attempt gets before forcing (ms).
const GRACEFUL_WAIT_MS: u32 = 2000;

/// Result of a terminate attempt for one pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateOutcome {
    /// The pid did not exist (OpenProcess failed with ERROR_INVALID_PARAMETER).
    AlreadyGone,
    /// The process owned a top-level window; WM_CLOSE was posted and the process exited.
    Graceful,
    /// The process was terminated with TerminateProcess (no window, or WM_CLOSE timed out).
    Forced,
    /// The process could not be opened or terminated (protected process, rights, ...).
    AccessDenied,
}

/// True when a returned handle is unusable (null or the invalid sentinel).
#[inline]
fn bad_handle(h: HANDLE) -> bool {
    h.is_null() || h == INVALID_HANDLE_VALUE
}

/// Human-readable message for a Win32 error code (process-action flavor).
fn win32_message(op: &str, code: u32) -> String {
    let detail = match code {
        ERROR_ACCESS_DENIED => "access denied (administrator rights may be required)",
        ERROR_INVALID_PARAMETER => "invalid parameter (the pid does not exist)",
        _ => "unrecognized error code",
    };
    format!("{op} failed: Win32 error {code}: {detail}")
}

struct WindowSink {
    pid: u32,
    hwnds: Vec<HANDLE>,
}

/// EnumWindows callback: collect the top-level window handles of the target pid.
///
/// # Safety
/// `lparam` is a `*mut WindowSink` cast to `isize` by `windows_of_pid`; `EnumWindows`
/// invokes the callback synchronously on this thread before returning.
unsafe extern "system" fn collect_pid_windows(hwnd: HANDLE, lparam: isize) -> i32 {
    let sink = &mut *(lparam as *mut WindowSink);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == sink.pid {
        sink.hwnds.push(hwnd);
    }
    1 // keep enumerating
}

/// Top-level window handles owned by `pid` on the current desktop (empty when the pid has
/// none — or when its windows live on another desktop, which EnumWindows cannot see; the
/// caller then goes straight to forcing, which is the documented degradation).
fn windows_of_pid(pid: u32) -> Vec<HANDLE> {
    let mut sink = WindowSink {
        pid,
        hwnds: Vec::new(),
    };
    // SAFETY: the callback only writes through the `lparam` pointer passed here; EnumWindows
    // invokes it synchronously before returning.
    unsafe {
        EnumWindows(
            Some(collect_pid_windows),
            &mut sink as *mut WindowSink as isize,
        );
    }
    sink.hwnds
}

/// True when the process behind `h` is still running (`GetExitCodeProcess != STILL_ACTIVE`
/// means it exited). A failing query is treated as "alive" — conservative: never claim
/// "gone" without evidence.
///
/// # Safety
/// `h` must be a valid process handle carrying at least `PROCESS_QUERY_LIMITED_INFORMATION`.
unsafe fn process_alive(h: HANDLE) -> bool {
    let mut code = 0u32;
    // SAFETY: `h` valid per caller; `code` is a valid out parameter.
    if GetExitCodeProcess(h, &mut code) != 0 {
        code == STILL_ACTIVE as u32
    } else {
        true
    }
}

/// Terminate one process: graceful WM_CLOSE first when it owns a top-level window, then
/// force. Never panics; an unrecognized OpenProcess failure reports AccessDenied rather
/// than falsely claiming the process is gone.
fn terminate_one(pid: u32) -> TerminateOutcome {
    // SAFETY: plain Win32 calls with documented contracts; the handle is closed on every
    // path; `GetLastError` is read immediately after the failing call.
    unsafe {
        let h = OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if bad_handle(h) {
            let err = GetLastError();
            return match err {
                ERROR_ACCESS_DENIED => TerminateOutcome::AccessDenied,
                ERROR_INVALID_PARAMETER => TerminateOutcome::AlreadyGone, // pid does not exist
                _ => TerminateOutcome::AccessDenied,
            };
        }

        // Zombie check: the process may have exited while another handle keeps its object
        // alive — TerminateProcess on such a process fails with error 5, which is not a
        // denial. Ask the exit code instead.
        if !process_alive(h) {
            CloseHandle(h);
            return TerminateOutcome::AlreadyGone;
        }

        let hwnds = windows_of_pid(pid);
        if !hwnds.is_empty() {
            for &hwnd in &hwnds {
                // SAFETY: hwnd came from EnumWindows on this desktop; WM_CLOSE/0/0 is the
                // documented "request close" message.
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            // SAFETY: `h` is valid and carries SYNCHRONIZE; bounded 2 s wait.
            let w = WaitForSingleObject(h, GRACEFUL_WAIT_MS);
            if w == WAIT_OBJECT_0 {
                CloseHandle(h);
                return TerminateOutcome::Graceful;
            }
        }

        // SAFETY: `h` is valid and carries PROCESS_TERMINATE.
        let ok = TerminateProcess(h, 1);
        if ok == 0 {
            // Race: it exited between the check and the terminate → AlreadyGone;
            // anything else is a genuine denial.
            let alive = process_alive(h);
            CloseHandle(h);
            return if alive {
                TerminateOutcome::AccessDenied
            } else {
                TerminateOutcome::AlreadyGone
            };
        }
        CloseHandle(h);
        TerminateOutcome::Forced
    }
}

/// Terminate one process (`tree=false`) or its whole subtree (`tree=true`, children first).
/// Returns one outcome per pid attempted; tree mode lists them deepest-first (post-order).
///
/// The child map comes from the CURRENT `snapshot_processes()` pass. A process that exits
/// between the snapshot and the attempt reports [`TerminateOutcome::AlreadyGone`]; cycles
/// in the ppid map are tolerated (every pid is attempted at most once).
pub fn terminate_process(pid: u32, tree: bool) -> Vec<(u32, TerminateOutcome)> {
    if !tree {
        return vec![(pid, terminate_one(pid))];
    }

    let snap = crate::windows::snapshot_processes();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in &snap {
        if p.ppid != 0 && p.ppid != p.pid {
            children.entry(p.ppid).or_default().push(p.pid);
        }
    }

    // Iterative post-order walk (children are appended before their parent); `visited`
    // makes a corrupt/cyclic ppid map harmless.
    let mut order: Vec<u32> = Vec::new();
    let mut visited: HashSet<u32> = HashSet::new();
    let mut stack: Vec<(u32, bool)> = vec![(pid, false)];
    while let Some((p, expanded)) = stack.pop() {
        if expanded {
            order.push(p);
            continue;
        }
        if !visited.insert(p) {
            continue;
        }
        stack.push((p, true));
        if let Some(kids) = children.get(&p) {
            for &k in kids {
                stack.push((k, false));
            }
        }
    }

    let mut out = Vec::with_capacity(order.len());
    for p in order {
        out.push((p, terminate_one(p)));
    }
    out
}

/// Put `pid` in (enabled=true) or out of (enabled=false) efficiency mode — Windows 11
/// EcoQoS, i.e. power throttling on/off. Access denied on protected processes is returned
/// as `Err` with the Win32 message.
///
/// The set path needs `PROCESS_SET_INFORMATION` on this build (MSDN agrees; the brief's
/// `PROCESS_SET_QUOTA` alone is rejected with error 5). Both rights are requested — the
/// wider mask costs nothing on own-user processes and keeps older builds working.
pub fn set_efficiency_mode(pid: u32, enabled: bool) -> Result<(), String> {
    // SAFETY: plain Win32 calls with documented contracts; the handle is closed on every
    // path; `GetLastError` is read immediately after the failing call; `state` is fully
    // initialized and outlives the call.
    unsafe {
        let h = OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if bad_handle(h) {
            return Err(win32_message("OpenProcess", GetLastError()));
        }
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            // Efficiency ON == throttling ON == the execution-speed bit SET in StateMask
            // (PowerThrottlingOff = FALSE); OFF == bit clear.
            StateMask: if enabled {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            } else {
                0
            },
        };
        let ok = SetProcessInformation(
            h,
            ProcessPowerThrottling,
            &state as *const PROCESS_POWER_THROTTLING_STATE as *const c_void,
            mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let err = if ok == 0 { Some(GetLastError()) } else { None };
        CloseHandle(h);
        match err {
            None => Ok(()),
            Some(code) => Err(win32_message("SetProcessInformation", code)),
        }
    }
}

/// Current efficiency mode of `pid`.
///
/// - `Ok(Some(bool))` — the OS reported the state.
/// - `Ok(None)` — the OS cannot report it: the query failed (on Windows 11 24H2 build
///   26100 `GetProcessInformation(ProcessPowerThrottling)` fails with error 87 even
///   immediately after a successful set) or the returned struct is not the known version.
/// - `Err` — the process could not be opened at all (bad pid, access denied).
pub fn efficiency_mode(pid: u32) -> Result<Option<bool>, String> {
    // SAFETY: plain Win32 calls with documented contracts; the handle is closed on every
    // path; `GetLastError` is read immediately after the failing call; `state` is
    // zero-initialized with the size the API expects.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if bad_handle(h) {
            return Err(win32_message("OpenProcess", GetLastError()));
        }
        let mut state: PROCESS_POWER_THROTTLING_STATE = mem::zeroed();
        let ok = GetProcessInformation(
            h,
            ProcessPowerThrottling,
            &mut state as *mut PROCESS_POWER_THROTTLING_STATE as *mut c_void,
            mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        CloseHandle(h);
        // A failed query means "the OS cannot report it" — None per the contract, not an
        // error (see module doc: build 26100 breaks this query).
        if ok != 0 && state.Version == PROCESS_POWER_THROTTLING_CURRENT_VERSION {
            Ok(Some(state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    /// RAII cleanup: on drop — including during a panic unwind — terminate the spawned
    /// tree best-effort, so no process (cmd, ping, or any grandchild) outlives the test.
    /// `tree=true` sweeps the pid plus anything currently parented to it; rows that are
    /// already gone simply report AlreadyGone.
    struct ProcGuard(u32);
    impl Drop for ProcGuard {
        fn drop(&mut self) {
            let _ = terminate_process(self.0, true);
        }
    }

    /// Spawn a ~60 s-lived cmd/ping pair and return the child handle + cleanup guard.
    fn spawn_long_lived() -> (Child, ProcGuard) {
        let child = Command::new("cmd.exe")
            .args(["/c", "ping -n 60 127.0.0.1 >nul"])
            .spawn()
            .expect("spawn cmd/ping");
        let pid = child.id();
        (child, ProcGuard(pid))
    }

    /// Poll `child.try_wait()` until the process is reaped; panic (cleaning up via the
    /// guard) if it is still alive after `timeout`.
    fn wait_dead(child: &mut Child, timeout: Duration, what: &str) {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    assert!(
                        Instant::now() < deadline,
                        "{what} still alive {timeout:?} after terminate"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("try_wait failed for {what}: {e}"),
            }
        }
    }

    /// Poll the process snapshot until `pid` is absent; panic (cleaning up via the guard)
    /// if it lingers past `timeout`.
    fn wait_gone_from_snapshot(pid: u32, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let gone = {
                let snap = crate::windows::snapshot_processes();
                !snap.iter().any(|p| p.pid == pid)
            };
            if gone {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "pid {pid} still in snapshot {timeout:?} after terminate"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn terminate_single_process_forces_and_reaps() {
        let (mut child, _guard) = spawn_long_lived();
        let pid = child.id();

        // A console-inherited cmd/ping owns no top-level window of its own, so the
        // graceful path finds nothing and the outcome must be Forced.
        let outcomes = terminate_process(pid, false);
        assert_eq!(
            outcomes,
            vec![(pid, TerminateOutcome::Forced)],
            "expected exactly one Forced outcome"
        );

        // Verified dead: try_wait completes with an exit status. The guard then sweeps
        // any ping grandchild that outlived its parent.
        wait_dead(&mut child, Duration::from_secs(3), "cmd/ping");
    }

    #[test]
    fn terminate_tree_kills_parent_and_children() {
        // Parent stays alive (its own 60 s ping) while `start /b` spawns a child cmd
        // (itself pinging). The child's ppid is the parent; the parent's other ping is
        // filtered out by name.
        let mut parent = Command::new("cmd.exe")
            .args([
                "/c",
                "start /b cmd.exe /c ping -n 60 127.0.0.1 >nul & ping -n 60 127.0.0.2 >nul",
            ])
            .spawn()
            .expect("spawn parent cmd");
        let parent_pid = parent.id();
        let _guard = ProcGuard(parent_pid);

        // Locate the child cmd via the ppid map (poll: `start` takes a moment).
        let child_pid = {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snap = crate::windows::snapshot_processes();
                if let Some(c) = snap
                    .iter()
                    .find(|p| p.ppid == parent_pid && p.name.eq_ignore_ascii_case("cmd.exe"))
                {
                    break c.pid;
                }
                assert!(
                    Instant::now() < deadline,
                    "no cmd.exe child of {parent_pid} appeared within 5s"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        };

        // Wait for the grandchild (the child cmd's ping) to appear BEFORE tree-
        // terminating: the child map comes from a fresh snapshot, and Windows does not
        // kill children when their parent dies — terminating before ping exists would
        // orphan it for its full 60 s run.
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let snap = crate::windows::snapshot_processes();
                if snap.iter().any(|p| p.ppid == child_pid) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "no process parented to child cmd {child_pid} within 3s"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        let outcomes = terminate_process(parent_pid, true);
        assert!(
            outcomes.iter().any(|(p, _)| *p == parent_pid),
            "root missing from outcomes: {outcomes:?}"
        );
        assert!(
            outcomes.iter().any(|(p, _)| *p == child_pid),
            "child missing from outcomes: {outcomes:?}"
        );
        // Post-order: children are attempted before the root.
        let root_pos = outcomes
            .iter()
            .position(|(p, _)| *p == parent_pid)
            .expect("root position");
        let child_pos = outcomes
            .iter()
            .position(|(p, _)| *p == child_pid)
            .expect("child position");
        assert!(
            child_pos < root_pos,
            "tree must terminate children before the parent: {outcomes:?}"
        );

        // Both dead, verified individually.
        wait_dead(&mut parent, Duration::from_secs(3), "parent cmd");
        wait_gone_from_snapshot(child_pid, Duration::from_secs(3));
    }

    #[test]
    fn efficiency_mode_round_trips() {
        let (child, _guard) = spawn_long_lived();
        let pid = child.id();

        // The SET half works on this build (verified empirically: it needs
        // PROCESS_SET_INFORMATION; PROCESS_SET_QUOTA alone is denied with error 5).
        set_efficiency_mode(pid, true).expect("set efficiency ON failed");
        match efficiency_mode(pid) {
            // Healthy build: full round-trip verification.
            Ok(Some(true)) => {}
            // Windows 11 24H2 build 26100: GetProcessInformation(ProcessPowerThrottling)
            // fails with error 87 even immediately after a successful set (own process
            // included) — the API degrades to "cannot report"; see module doc + report.
            Ok(None) => {}
            other => panic!("unexpected efficiency_mode after ON: {other:?}"),
        }
        set_efficiency_mode(pid, false).expect("set efficiency OFF failed");
        match efficiency_mode(pid) {
            Ok(Some(false)) | Ok(None) => {}
            other => panic!("unexpected efficiency_mode after OFF: {other:?}"),
        }
    }

    #[test]
    fn terminating_a_dead_pid_reports_already_gone() {
        let mut child = Command::new("cmd.exe")
            .args(["/c", "ping -n 1 127.0.0.1 >nul"])
            .spawn()
            .expect("spawn short cmd");
        let pid = child.id();
        // Reap it: the process has exited. While the Child handle is still held the
        // process object lingers as a zombie — TerminateProcess on it fails with error 5,
        // which the exit-code check must translate to AlreadyGone.
        child.wait().expect("wait for short cmd");

        let outcomes = terminate_process(pid, false);
        assert_eq!(
            outcomes,
            vec![(pid, TerminateOutcome::AlreadyGone)],
            "a reaped-but-held pid must report AlreadyGone"
        );

        // Release the handle: the pid is fully gone; OpenProcess fails with error 87.
        drop(child);
        let outcomes = terminate_process(pid, false);
        assert_eq!(
            outcomes,
            vec![(pid, TerminateOutcome::AlreadyGone)],
            "a fully released dead pid must report AlreadyGone"
        );
    }
}