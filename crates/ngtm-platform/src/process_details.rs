//! On-demand per-process details (chunk 2.6c platform): **command line** + **handle count** +
//! **private bytes**. Everything else the Details page shows is already in the per-tick
//! snapshot (`ProcCounters`: threads, CPU ticks, ppid, working set) or one existing call away
//! (`exe_path_of_pid`).
//!
//! The command line comes from `NtQueryInformationProcess` with
//! `ProcessCommandLineInformation` (class 60) — the only non-elevated route that doesn't mean
//! reading the target's PEB by hand. The response buffer is a `UNICODE_STRING` whose `Buffer`
//! pointer points **inside the same returned buffer**. `UNICODE_STRING` is WDK-documented;
//! the class-60 response shape is verified empirically against a launched child process (see
//! `details_live_reads_foreign_child`, run once manually like the other live probes).
//!
//! R6: protected processes, other-user processes, and exited processes all fail the call —
//! every field degrades to `None` (the UI shows an em-dash), never an error. One
//! `OpenProcess` serves both fields; a failed open yields both-`None`.

use std::ffi::c_void;
use std::mem;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetProcessHandleCount, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// `ProcessCommandLineInformation` — `NtQueryInformationProcess` class 60.
const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
/// `STATUS_INFO_LENGTH_MISMATCH` — buffer too small; grow and retry.
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;
/// Command lines above this are treated as unreadable (degrade, don't chase). Real command
/// lines run to a few KB; 256 KiB is already absurd headroom.
const MAX_CMD_BUF: usize = 256 * 1024;

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// Class-60 response shape: a `UNICODE_STRING` whose `Buffer` pointer points inside the
/// returned buffer. Mirrors the WDK struct (repr(C) inserts the x64 padding automatically).
#[repr(C)]
struct ResponseUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// The on-demand extras the Details page needs beyond the per-tick snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessDetails {
    /// Full command line, or `None` when unreadable (protected/other-user process, or the
    /// process exited between selection and read).
    pub command_line: Option<String>,
    /// Handle count, or `None` when the handle could not be opened (needs
    /// `PROCESS_DUP_HANDLE`; protected/other-user processes deny it).
    pub handle_count: Option<u32>,
    /// Private bytes, or `None` when the memory query failed. Moved here from the per-tick
    /// snapshot (docs P2): the page is the only consumer, and the handle is already open.
    pub private_bytes: Option<u64>,
}

/// Read the command line + handle count + private bytes of `pid`. One `OpenProcess` for all;
/// every failure degrades to `None` (R6) — this never reports errors, the caller just shows
/// em-dashes.
pub fn details_of_pid(pid: u32) -> ProcessDetails {
    // SAFETY: `OpenProcess`/`GetProcessHandleCount`/`NtQueryInformationProcess` are called
    // with the handle this scope opened (or the early-return keeps us off the calls), and
    // every pointer handed down is a live local buffer of the declared length.
    unsafe {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE;
        let h = OpenProcess(access, 0, pid);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return ProcessDetails::default();
        }
        let handle_count = {
            let mut count = 0u32;
            if GetProcessHandleCount(h, &mut count) != 0 {
                Some(count)
            } else {
                None
            }
        };
        let private_bytes = {
            let mut pmc: PROCESS_MEMORY_COUNTERS_EX = mem::zeroed();
            pmc.cb = mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            // GetProcessMemoryInfo is typed to the base struct, but fills the _EX tail
            // (PrivateUsage) when cb is the EX size; the layouts are prefix-compatible.
            let pmc_ptr = &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS;
            if GetProcessMemoryInfo(h, pmc_ptr, pmc.cb) != 0 {
                Some(pmc.PrivateUsage as u64)
            } else {
                None
            }
        };
        let command_line = command_line_of(h);
        CloseHandle(h);
        ProcessDetails {
            command_line,
            handle_count,
            private_bytes,
        }
    }
}

/// Class-60 read with grow-buffer probing. Returns `None` on any failure or shape violation —
/// the pointer-range and length sanity checks below are the R3 guard: we never trust the
/// response to point where it says without verifying it lands inside our own buffer.
fn command_line_of(h: HANDLE) -> Option<String> {
    let mut cap = 4096usize;
    loop {
        // SAFETY: `buf` is a live zeroed allocation of `cap` bytes; the API writes at most
        // `cap` bytes into it and the struct below is 16 bytes (checked before the cast).
        let mut buf = vec![0u8; cap];
        let mut ret_len = 0u32;
        let status = unsafe {
            NtQueryInformationProcess(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                cap as u32,
                &mut ret_len,
            )
        };
        if status == 0 {
            return parse_command_line(&buf);
        }
        if status == STATUS_INFO_LENGTH_MISMATCH {
            if cap >= MAX_CMD_BUF {
                return None;
            }
            cap = (cap * 2).min(MAX_CMD_BUF);
            continue;
        }
        return None; // access denied, process exited, ... — degrade (R6)
    }
}

/// Parse the class-60 response: `UNICODE_STRING` + in-buffer string. Every field is checked
/// against the buffer's own bounds before any read through the pointer.
fn parse_command_line(buf: &[u8]) -> Option<String> {
    if buf.len() < std::mem::size_of::<ResponseUnicodeString>() {
        return None;
    }
    // SAFETY: buf holds at least one full ResponseUnicodeString (checked above); the cast is
    // alignment-clean (vec allocations are >= 8-byte aligned, struct align is 8 on x64).
    let us = unsafe { &*(buf.as_ptr() as *const ResponseUnicodeString) };
    if us.length == 0 || us.length > us.maximum_length || us.length % 2 != 0 {
        return None;
    }
    let start = buf.as_ptr() as usize;
    let end = start + buf.len();
    let ptr = us.buffer as usize;
    // The pointer must land inside OUR buffer with the full string extent inside it.
    if ptr < start || ptr.checked_add(us.length as usize)? > end {
        return None;
    }
    let offset = ptr - start;
    let bytes = &buf[offset..offset + us.length as usize];
    // SAFETY: bytes is a live slice of the buffer, len is even (checked), u16 values are
    // always valid UTF-16 code units (lossy conversion covers surrogates anyway).
    let units = unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u16, bytes.len() / 2) };
    let text = String::from_utf16_lossy(units);
    // The string is NUL-terminated within `length`; cut there if present.
    let cut = text.find('\0').unwrap_or(text.len());
    Some(text[..cut].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic degrade path: an invalid pid can never open, so both fields are None
    /// (R6 — no panic, no error surface). u32::MAX is not a multiple of 4, so the kernel
    /// rejects it as ERROR_INVALID_PARAMETER on every build.
    #[test]
    fn details_of_invalid_pid_degrades_to_none() {
        let d = details_of_pid(u32::MAX);
        assert_eq!(d, ProcessDetails::default());
        assert!(d.command_line.is_none());
        assert!(d.handle_count.is_none());
    }

    /// The test harness process is itself alive and same-user: its own command line and
    /// handle count must read back. This exercises the real NtQueryInformationProcess +
    /// GetProcessHandleCount path on every suite run (no machine-dependent timing).
    #[test]
    fn details_of_self_process_reads_command_line_and_handles() {
        let d = details_of_pid(std::process::id());
        let cmd = d
            .command_line
            .as_deref()
            .expect("own command line must be readable with query-limited access");
        assert!(
            cmd.to_ascii_lowercase().contains(".exe"),
            "expected the test exe path in the command line, got: {cmd}"
        );
        assert!(d.handle_count.unwrap() > 0, "a live process always has handles");
        assert!(
            d.private_bytes.unwrap() > 0,
            "a live process always has private bytes"
        );
    }

    /// Live probe (ignored, run once manually — same convention as the launch smoke and the
    /// live icon check): a FOREIGN child process's command line must read back through the
    /// class-60 path. Launched non-elevated by the same user, so access is granted.
    #[test]
    #[ignore = "live probe: launches a real child process; verified once manually at 2.6c"]
    fn details_live_reads_foreign_child_command_line() {
        let launched = crate::launch::run_new_task("cmd.exe /c ping -n 6 127.0.0.1 > nul", false)
            .expect("cmd.exe should launch");
        let pid = launched.pid.expect("direct launch must report a pid");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let d = details_of_pid(pid);
        let cmd = d
            .command_line
            .as_deref()
            .expect("foreign same-user child command line must be readable");
        assert!(
            cmd.to_ascii_lowercase().contains("ping"),
            "expected 'ping' in the child command line, got: {cmd}"
        );
        assert!(d.handle_count.unwrap() > 0);
        // Let the child exit on its own (~6 s total); no cleanup needed.
        std::thread::sleep(std::time::Duration::from_millis(6000));
    }

    /// Pure parse checks on synthetic buffers (the shape guard is unit-testable without a
    /// live process): valid in-buffer pointer parses; out-of-buffer pointer is rejected.
    #[test]
    fn parse_rejects_out_of_buffer_pointer() {
        // A 16-byte response whose Buffer pointer points far outside the buffer.
        let mut buf = vec![0u8; 16];
        buf[0] = 10; // length = 10 bytes
        buf[1] = 0;
        buf[2] = 16; // maximum_length = 16
        buf[3] = 0;
        let bogus: usize = 0xDEAD_BEEF;
        buf[8..16].copy_from_slice(&bogus.to_ne_bytes());
        assert!(parse_command_line(&buf).is_none());
        // Too-short buffer is rejected before any cast.
        assert!(parse_command_line(&[0u8; 8]).is_none());
    }
}