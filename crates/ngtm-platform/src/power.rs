//! App-triggered power control (Phase 7.4): the Win32 side of the rules engine —
//! active power-scheme read/switch (powrprof) and sleep inhibition
//! (SetThreadExecutionState). The ref-count DECISIONS live in [`ngtm_core::power`].
//!
//! R6: every failure degrades to `Err`/None; nothing here panics.

use windows_sys::Win32::System::Power::{
    PowerGetActiveScheme, PowerSetActiveScheme, SetThreadExecutionState, ES_CONTINUOUS,
    ES_SYSTEM_REQUIRED,
};
use windows_sys::Win32::System::Registry::HKEY;

/// Parse a GUID string (`{8-4-4-4-12}` or bare `8-4-4-4-12`) into the raw bytes the
/// Win32 API wants. Mixed-endian per the Windows GUID layout. None on malformed input.
pub fn parse_guid(s: &str) -> Option<windows_sys::core::GUID> {
    let s = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5 {
        return None;
    }
    let expect = [8, 4, 4, 4, 12];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != expect[i] || !part.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
    }
    let hex = |part: &str| u32::from_str_radix(part, 16).ok();
    // data1/data2/data3 are little-endian u32s; data4 is a byte array where the string's
    // 4-hex group maps to data4[0..2] and the 12-hex group to data4[2..8], both in
    // string (memory) order.
    let d1 = hex(parts[0])?;
    let d2 = hex(parts[1])?;
    let d3 = hex(parts[2])?;
    let g4 = hex_str_bytes(parts[3])?;
    let g5 = hex_str_bytes(parts[4])?;
    let mut data4 = [0u8; 8];
    data4[0] = g4[0];
    data4[1] = g4[1];
    data4[2..8].copy_from_slice(&g5);
    Some(windows_sys::core::GUID {
        data1: d1,
        data2: d2 as u16,
        data3: d3 as u16,
        data4,
    })
}

/// The last GUID group as 8 big-endian bytes (2 per hex pair, pair order preserved).
fn hex_str_bytes(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)? as u8;
        let lo = (bytes[i + 1] as char).to_digit(16)? as u8;
        out.push(hi << 4 | lo);
        i += 2;
    }
    Some(out)
}

/// The machine's currently active power scheme, as a GUID string (None on failure).
///
/// GOTCHA: powrprof returns ERROR_SUCCESS (0) on success — the MSDN "nonzero" note is
/// wrong for this pair; verified empirically (returned 0 with a valid GUID, err 0).
pub fn active_scheme() -> Option<String> {
    // SAFETY: NULL user-root power key is the documented default scope. The API allocates
    // the GUID (a documented 16-byte leak per call — this runs only on power activation,
    // never per tick).
    let mut ptr: *mut windows_sys::core::GUID = std::ptr::null_mut();
    let ok = unsafe { PowerGetActiveScheme(std::ptr::null_mut(), &mut ptr) };
    if ok != 0 || ptr.is_null() {
        return None;
    }
    // SAFETY: the API wrote a valid GUID into the allocation on success.
    let guid = unsafe { *ptr };
    Some(format_guid(&guid))
}

/// Format a GUID the Windows canonical way (`{…}`): data4 prints in memory order,
/// split 2 bytes / 6 bytes.
fn format_guid(g: &windows_sys::core::GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2..8]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>()
    )
}

/// Switch the active power scheme to `guid_str` (canonical or bare GUID string).
pub fn set_scheme(guid_str: &str) -> Result<(), String> {
    let Some(guid) = parse_guid(guid_str) else {
        return Err(format!("malformed power-scheme GUID: {guid_str}"));
    };
    // SAFETY: NULL user-root power key (documented default); the GUID outlives the call.
    let ok = unsafe { PowerSetActiveScheme(std::ptr::null_mut(), &guid) };
    if ok != 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!(
            "PowerSetActiveScheme: Win32 error {}",
            unsafe { windows_sys::Win32::Foundation::GetLastError() }
        ))
    } else {
        Ok(())
    }
}

/// Assert (on) or release (off) the sleep-inhibition request. ES_CONTINUOUS alone
/// clears a previous assertion; the OS also drops it when the process exits.
pub fn set_keep_awake(on: bool) -> Result<(), String> {
    let flags = if on {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: SetThreadExecutionState with documented flags; the return value is the
    // previous state (non-zero) — we only care that the call did not fail outright.
    let prev = unsafe { SetThreadExecutionState(flags) };
    if prev == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!(
            "SetThreadExecutionState: Win32 error {}",
            unsafe { windows_sys::Win32::Foundation::GetLastError() }
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_round_trip() {
        let g = parse_guid("{00000000-0000-0000-0000-000000000000}").unwrap();
        assert_eq!(format_guid(&g), "{00000000-0000-0000-0000-000000000000}");
        // Bare form parses identically.
        assert_eq!(
            parse_guid("fecf727c-5e3f-4f1e-9b46-1e3f5a2b8f6c").unwrap().data1,
            0xFECF727C
        );
        // Mixed-endian check: data1/data2/data3 round-trip through the canonical string.
        let s = "{FECF727C-5E3F-4F1E-9B46-1E3F5A2B8F6C}";
        let g = parse_guid(s).unwrap();
        assert_eq!(format_guid(&g), s);
    }

    #[test]
    fn malformed_guids_rejected() {
        assert!(parse_guid("not-a-guid").is_none());
        assert!(parse_guid("{12345}").is_none());
        assert!(parse_guid("{zzzzzzzz-0000-0000-0000-000000000000}").is_none());
        assert!(parse_guid("{12345678-1234-1234-1234-12345678901}").is_none());
    }

    #[test]
    fn active_scheme_reads_and_same_scheme_switch_is_safe() {
        // Read the current scheme (every Windows box has one).
        let cur = active_scheme().expect("active scheme");
        assert!(cur.starts_with('{') && cur.ends_with('}'), "canonical form: {cur}");
        // Re-applying the SAME scheme is a no-op switch — safe to test, never mutates
        // the owner's power configuration.
        assert!(set_scheme(&cur).is_ok(), "same-scheme switch must succeed");
        assert_eq!(active_scheme().as_deref(), Some(cur.as_str()));
    }

    #[test]
    fn keep_awake_assert_and_release() {
        // Assert then release: both calls must succeed; the OS drops any residual
        // assertion when the test process exits anyway.
        assert!(set_keep_awake(true).is_ok());
        assert!(set_keep_awake(false).is_ok());
    }
}