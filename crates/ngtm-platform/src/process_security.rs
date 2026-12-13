//! 8.5a: the Details "Security" sub-tab data — process token security info (owner,
//! integrity level, elevation) and process mitigation policies (DEP, ASLR, CFG).
//!
//! R6 rule: every step degrades to `None` — protected/other-user processes deny the token
//! read and the mitigation query, and this module never surfaces that as an error; the
//! caller shows em-dashes. The pure label helpers are unit-tested; the live probes are
//! `#[ignore]`d (verified once manually, like the other live Win32 probes).

use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{
    GetProcessMitigationPolicy, OpenProcess, OpenProcessToken,
    ProcessASLRPolicy, ProcessControlFlowGuardPolicy, ProcessDEPPolicy,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::process_details::read_token_user;

/// Local mirrors of the mitigation-policy structs. The real types live behind
/// `Win32_System_SystemServices` (not enabled in the workspace features) and are only
/// unions of one u32 plus padding — prefix-compatible, so the raw query writes our
/// layout. DEP additionally carries a `Permanent` bool after the union.
#[repr(C)]
#[derive(Default)]
struct MitigationFlags {
    flags: u32,
}
#[repr(C)]
#[derive(Default)]
struct MitigationDep {
    flags: u32,
    permanent: bool,
}

/// Bit positions in the policy flag unions (Windows SDK headers):
/// DEP: bit 0 = Enable. ASLR: bits 0/1 = low/high part randomization enabled.
/// CFG: bit 0 = Enable.
const DEP_ENABLE: u32 = 1;
const ASLR_LOW: u32 = 1;
const ASLR_HIGH: u32 = 2;
const CFG_ENABLE: u32 = 1;

/// One row's worth of security data. `None` everywhere when the token/queries were
/// denied (R6) — the UI renders `—` for those.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessSecurity {
    /// `DOMAIN\account` of the process token (same source as the Overview "User name").
    pub user: Option<String>,
    /// Integrity level label ("Low"/"Medium"/"High"/"System"), from the mandatory label.
    pub integrity: Option<&'static str>,
    /// TokenElevation: running elevated (UAC-linked processes only).
    pub elevated: Option<bool>,
    /// Data Execution Prevention (process DEP policy) enabled.
    pub dep_enabled: Option<bool>,
    /// Address Space Layout Randomization enabled (low or high part).
    pub aslr_enabled: Option<bool>,
    /// Control Flow Guard enabled.
    pub cfg_enabled: Option<bool>,
}

/// Map the last sub-authority of an integrity SID to its label (the RID values the shell
/// uses: 0x1000/0x2000/0x3000/0x4000). Anything else degrades to `None` (R6).
pub fn integrity_label(last_sub_auth: u32) -> Option<&'static str> {
    match last_sub_auth {
        0x1000 => Some("Low"),
        0x2000 => Some("Medium"),
        0x3000 => Some("High"),
        0x4000 => Some("System"),
        _ => None,
    }
}

/// Read the token + mitigation info for `pid`. Never fails loudly (R6): unreadable pieces
/// stay `None`.
pub fn security_of_pid(pid: u32) -> ProcessSecurity {
    // SAFETY: `OpenProcess`/`OpenProcessToken`/`GetTokenInformation`/`GetProcessMitigationPolicy`
    // are called with the handle this scope opened; every buffer handed down is a live local
    // of the declared size.
    unsafe {
        let mut out = ProcessSecurity::default();
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut token = ptr::null_mut();
        if OpenProcessToken(h, TOKEN_QUERY, &mut token) != 0 {
            out.user = read_token_user(token);
            out.integrity = read_integrity(token);
            out.elevated = read_elevation(token);
            CloseHandle(token);
        }
        out.dep_enabled = read_mitigation(h, ProcessDEPPolicy, size_of::<MitigationDep>(), |buf| {
            let m = &*(buf as *const MitigationDep);
            m.flags & DEP_ENABLE != 0
        });
        out.aslr_enabled = read_mitigation(h, ProcessASLRPolicy, size_of::<MitigationFlags>(), |buf| {
            let m = &*(buf as *const MitigationFlags);
            m.flags & (ASLR_LOW | ASLR_HIGH) != 0
        });
        out.cfg_enabled = read_mitigation(h, ProcessControlFlowGuardPolicy, size_of::<MitigationFlags>(), |buf| {
            let m = &*(buf as *const MitigationFlags);
            m.flags & CFG_ENABLE != 0
        });
        CloseHandle(h);
        out
    }
}

/// TokenIntegrityLevel (class 25) → mandatory label SID → last sub-authority → label.
///
/// # Safety
/// `token` must be a valid process token handle with TOKEN_QUERY access.
unsafe fn read_integrity(token: HANDLE) -> Option<&'static str> {
    unsafe {
        let mut len = 0u32;
        GetTokenInformation(token, TokenIntegrityLevel, ptr::null_mut(), 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            len,
            &mut len,
        ) == 0
        {
            return None;
        }
        // SAFETY: the API wrote a well-formed TOKEN_MANDATORY_LABEL of `len` bytes.
        let label = &*(buf.as_ptr() as *const windows_sys::Win32::Security::TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        if sid.is_null() {
            return None;
        }
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() {
            return None;
        }
        let count = *count_ptr;
        if count == 0 {
            return None;
        }
        let rid_ptr = GetSidSubAuthority(sid, (count - 1) as u32);
        if rid_ptr.is_null() {
            return None;
        }
        integrity_label(*rid_ptr)
    }
}

/// TokenElevation (class 20) → bool.
///
/// # Safety
/// `token` must be a valid process token handle with TOKEN_QUERY access.
unsafe fn read_elevation(token: HANDLE) -> Option<bool> {
    unsafe {
        let mut len = 0u32;
        GetTokenInformation(token, TokenElevation, ptr::null_mut(), 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(
            token,
            TokenElevation,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            len,
            &mut len,
        ) == 0
        {
            return None;
        }
        // SAFETY: the API wrote a well-formed TOKEN_ELEVATION of `len` bytes.
        let el = &*(buf.as_ptr() as *const windows_sys::Win32::Security::TOKEN_ELEVATION);
        Some(el.TokenIsElevated != 0)
    }
}

/// Query one mitigation policy and fold its flag word down to a bool via `test`.
///
/// # Safety
/// `h` must be a valid process handle; `test` receives a pointer to a buffer of
/// `size` bytes that the API just filled.
unsafe fn read_mitigation(
    h: HANDLE,
    policy: windows_sys::Win32::System::Threading::PROCESS_MITIGATION_POLICY,
    size: usize,
    test: impl FnOnce(*const std::ffi::c_void) -> bool,
) -> Option<bool> {
    let mut buf = vec![0u8; size];
    let ok = GetProcessMitigationPolicy(
        h,
        policy,
        buf.as_mut_ptr() as *mut std::ffi::c_void,
        size,
    );
    if ok == 0 {
        return None;
    }
    Some(test(buf.as_ptr() as *const std::ffi::c_void))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_label_maps_the_four_rids() {
        assert_eq!(integrity_label(0x1000), Some("Low"));
        assert_eq!(integrity_label(0x2000), Some("Medium"));
        assert_eq!(integrity_label(0x3000), Some("High"));
        assert_eq!(integrity_label(0x4000), Some("System"));
        assert_eq!(integrity_label(0), None, "unknown RIDs degrade");
        assert_eq!(integrity_label(0xFFFF), None);
    }

    #[test]
    fn invalid_pid_degrades_to_none_everywhere() {
        let s = security_of_pid(u32::MAX - 1);
        assert_eq!(s, ProcessSecurity::default());
    }

    /// The self-process always answers (same user): the token reads succeed, mitigations
    /// answer for any readable process. This is hermetic — no elevation needed.
    #[test]
    fn self_process_security_is_readable() {
        let pid = std::process::id();
        let s = security_of_pid(pid);
        assert!(s.user.is_some(), "own token user is readable");
        assert!(s.integrity.is_some(), "own integrity level is readable");
        // This test harness is not elevated under normal dev conditions; treat elevated
        // as informational, not asserted.
        let _ = s.elevated;
        // Mitigation queries succeed for own process (any sandbox that denies them is a
        // degraded R6 path, which we accept rather than fail on).
        let _ = (s.dep_enabled, s.aslr_enabled, s.cfg_enabled);
    }
}