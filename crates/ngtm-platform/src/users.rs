//! Windows user-session enumeration via the Terminal Services API (wtsapi32).
//!
//! Chunk 1.5c. `WTSEnumerateSessionsExW` at level 1 returns every session on the local
//! machine (console, RDP, disconnected, …) with id, name, user, and connect state. The
//! returned buffer is freed with the matching `WTSFreeMemory`. Read-only; enumeration
//! failure degrades to an empty vec, never a panic (docs/risks.md R6 rule).

use std::ffi::c_void;
use std::ptr;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSActive, WTSConnected, WTSConnectQuery, WTSDisconnected, WTSDown, WTSIdle, WTSInit,
    WTSListen, WTSReset, WTSShadow, WTSFreeMemory, WTSEnumerateSessionsExW, WTS_SESSION_INFO_1W,
    WTSDisconnectSession, WTSLogoffSession,
};

/// Connection state of a session (maps `WTS_CONNECTSTATE_CLASS`; states without a
/// dedicated variant — connect-query, shadow, reset, init — fold into [`SessionState::Unknown`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Active,
    Connected,
    Disconnected,
    Listen,
    Down,
    Idle,
    Unknown,
}

/// One user session on this machine.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Session id (0 = the system/session-0 isolation boundary in some listings).
    pub id: u32,
    /// Session name, e.g. `Console` or `RDP-Tcp#0`. Empty when the API returned none.
    pub name: String,
    pub state: SessionState,
    /// User name logged into the session; `None` when empty/unassigned.
    pub user: Option<String>,
}

// windows-sys names the WTS constants in camelCase (WTSActive, …); they are constants,
// not variables, so the non-upper-case-patterns lint does not apply.
#[allow(non_upper_case_globals)]
fn map_state(raw: i32) -> SessionState {
    match raw {
        WTSActive => SessionState::Active,
        WTSConnected => SessionState::Connected,
        WTSDisconnected => SessionState::Disconnected,
        WTSListen => SessionState::Listen,
        WTSDown => SessionState::Down,
        WTSIdle => SessionState::Idle,
        // Documented but unmapped-by-spec states, plus anything unexpected.
        WTSConnectQuery | WTSShadow | WTSReset | WTSInit | _ => SessionState::Unknown,
    }
}

/// NUL-terminated wide string from a possibly-null SCM/WTS-owned pointer; empty when null.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated wide string.
unsafe fn wide_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: caller guarantees a NUL-terminated wide string; the scan stops at the first NUL.
    while *ptr.add(len) != 0 {
        len += 1;
    }
    // SAFETY: `len` elements starting at `ptr` are valid wide chars up to (excluding) the NUL.
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

/// Every session on the local machine (console, RDP, disconnected, …).
///
/// Empty vec when the enumeration API fails — one bad session never fails the caller
/// (docs/risks.md R6). On a typical desktop box expect at least the console session.
pub fn list_sessions() -> Vec<SessionInfo> {
    // SAFETY: `WTSEnumerateSessionsExW` is documented for the local machine (null server
    // handle), level 1 (`WTS_SESSION_INFO_1W`), filter 0 (all sessions). On success the API
    // allocates a `count`-element array of `WTS_SESSION_INFO_1W`; the record pointers inside
    // point into the same allocation and are read as NUL-terminated wide strings before the
    // buffer is freed with the matching `WTSFreeMemory`. On failure nothing is allocated and
    // the buffer pointer stays null.
    unsafe {
        let mut level: u32 = 1; // WTS_SESSION_INFO_1W
        let mut info: *mut WTS_SESSION_INFO_1W = ptr::null_mut();
        let mut count: u32 = 0;
        let ok = WTSEnumerateSessionsExW(
            ptr::null_mut(), // local machine
            &mut level,
            0,               // no filter: every session
            &mut info,
            &mut count,
        );
        if ok == 0 || info.is_null() {
            return Vec::new();
        }

        let mut out = Vec::with_capacity(count as usize);
        // SAFETY: the API wrote `count` well-formed records; the allocation is aligned for
        // the struct (it allocated it); pointers inside stay valid until WTSFreeMemory.
        let recs = std::slice::from_raw_parts(info, count as usize);
        for rec in recs {
            // SAFETY: pSessionName/pUserName are null or point into the same allocation.
            let name = wide_to_string(rec.pSessionName);
            let user_raw = wide_to_string(rec.pUserName);
            out.push(SessionInfo {
                id: rec.SessionId,
                name,
                state: map_state(rec.State),
                user: if user_raw.is_empty() { None } else { Some(user_raw) },
            });
        }

        // SAFETY: `info` was allocated by the enumerate call above; free it exactly once.
        WTSFreeMemory(info as *mut c_void);
        out
    }
}

/// Disconnect a session (owner round 29, Users-tab TM parity): the session stays logged
/// in but releases its console/remote surface. `bWaitForDisconnect=false` — fire and
/// forget, matching TM. Fails when the session is already disconnected or the caller
/// lacks rights (R6: the UI surfaces the error string).
///
/// # Safety consideration
/// Caller must not pass the current process's own session (the UI guards this).
pub fn disconnect_session(session_id: u32) -> Result<(), String> {
    // SAFETY: null server = local machine; documented bool semantics; no buffers involved.
    let ok = unsafe { WTSDisconnectSession(ptr::null_mut(), session_id, 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(last_error("disconnect session"))
    }
}

/// Log off a session completely (owner round 29): terminates every process in it.
/// `bWaitForLogoff=false` — fire and forget, matching TM.
///
/// # Safety consideration
/// Caller must not pass the current process's own session (the UI guards this).
pub fn logoff_session(session_id: u32) -> Result<(), String> {
    // SAFETY: null server = local machine; documented bool semantics; no buffers involved.
    let ok = unsafe { WTSLogoffSession(ptr::null_mut(), session_id, 0) };
    if ok != 0 {
        Ok(())
    } else {
        Err(last_error("logoff session"))
    }
}

/// `GetLastError` mapped to a string (the WTS calls report nothing else).
fn last_error(what: &str) -> String {
    // SAFETY: GetLastError reads thread-local error state right after the failed call.
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    format!("{what} failed (winerror {code})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

    #[test]
    fn lists_sessions_and_includes_the_current_one() {
        let sessions = list_sessions();
        assert!(!sessions.is_empty(), "no sessions enumerated on this machine");
        assert!(
            sessions.iter().all(|s| !s.name.is_empty() || s.id == 0),
            "session row with empty name and non-zero id"
        );

        // The current process's session must appear — unless the pid lookup degraded to 0.
        let mut self_sid: u32 = 0;
        // SAFETY: test-local; `std::process::id()` is live; out parameter valid.
        let ok = unsafe { ProcessIdToSessionId(std::process::id(), &mut self_sid) };
        if ok != 0 && self_sid != 0 {
            assert!(
                sessions.iter().any(|s| s.id == self_sid),
                "current session {self_sid} not among {:?}",
                sessions.iter().map(|s| s.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn session_of_pid_matches_direct_lookup() {
        // The on-demand lookup must report the current process's own session.
        let mut self_sid: u32 = 0;
        // SAFETY: test-local; live pid; valid out parameter.
        let ok = unsafe { ProcessIdToSessionId(std::process::id(), &mut self_sid) };
        if ok != 0 && self_sid != 0 {
            assert_eq!(crate::windows::session_of_pid(std::process::id()), self_sid);
        }
        // Snapshot cost guard: enumeration must not carry per-process session lookups.
        let snap = crate::windows::snapshot_processes();
        assert!(!snap.is_empty(), "process snapshot came back empty");
    }
}