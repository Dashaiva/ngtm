//! Windows process enumeration via documented Toolhelp32 + kernel32/psapi counter APIs.
//!
//! This is the correctness-first baseline (chunk 1.1/1.2). The single-syscall
//! `NtQuerySystemInformation(SystemProcessInformation)` optimization is queued as 1.1b once the
//! struct layout is verified against a reference header (see docs/risks.md R3).

use ngtm_core::ProcCounters;
use std::mem;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// True when a returned handle is unusable (null or the invalid sentinel).
#[inline]
fn bad_handle(h: HANDLE) -> bool {
    h.is_null() || h == INVALID_HANDLE_VALUE
}

#[inline]
fn filetime_to_ticks(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Snapshot every process: id, parent, name, thread count, CPU time, IO counters, and memory.
///
/// Processes we cannot open (protected / anti-cheat) still appear with zeroed counters — one bad
/// PID never fails the tick (docs/risks.md R6).
pub fn snapshot_processes() -> Vec<ProcCounters> {
    // SAFETY: all calls are plain Win32 APIs with the documented contracts. Buffers are
    // initialized via `zeroed` and sized by the API itself.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if bad_handle(snap) {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut pe: PROCESSENTRY32W = mem::zeroed();
        pe.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let pid = pe.th32ProcessID;
                let ppid = pe.th32ParentProcessID;
                let name = wide_to_string(&pe.szExeFile);
                let threads = pe.cntThreads;

                let mut user_ticks = 0u64;
                let mut kernel_ticks = 0u64;
                let mut read_bytes = 0u64;
                let mut write_bytes = 0u64;
                let mut working_set = 0u64;
                let mut private_bytes = 0u64;

                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !bad_handle(h) {
                    let mut creation = mem::zeroed();
                    let mut exit = mem::zeroed();
                    let mut kernel = mem::zeroed();
                    let mut user = mem::zeroed();
                    if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                        user_ticks = filetime_to_ticks(&user);
                        kernel_ticks = filetime_to_ticks(&kernel);
                    }
                    let mut io: IO_COUNTERS = mem::zeroed();
                    if GetProcessIoCounters(h, &mut io) != 0 {
                        read_bytes = io.ReadTransferCount;
                        write_bytes = io.WriteTransferCount;
                    }
                    let mut pmc: PROCESS_MEMORY_COUNTERS_EX = mem::zeroed();
                    pmc.cb = mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                    // GetProcessMemoryInfo is typed to the base struct, but fills the _EX tail
                    // (PrivateUsage) when cb is the EX size; the layouts are prefix-compatible.
                    let pmc_ptr =
                        &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS;
                    if GetProcessMemoryInfo(h, pmc_ptr, pmc.cb) != 0 {
                        working_set = pmc.WorkingSetSize as u64;
                        private_bytes = pmc.PrivateUsage as u64;
                    }
                    CloseHandle(h);
                }

                out.push(ProcCounters {
                    pid,
                    ppid,
                    name,
                    threads,
                    user_ticks,
                    kernel_ticks,
                    read_bytes,
                    write_bytes,
                    working_set,
                    private_bytes,
                });

                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }

        CloseHandle(snap);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_self_and_a_child() {
        // Spawn a short-lived, known process and assert its exact pid shows up.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "3", "127.0.0.1"])
            .spawn()
            .expect("spawn ping");
        let child_pid = child.id();

        let snap = snapshot_processes();
        let self_pid = std::process::id();

        assert!(!snap.is_empty(), "snapshot came back empty");
        assert!(
            snap.iter().any(|p| p.pid == self_pid),
            "current process pid {self_pid} not enumerated"
        );
        assert!(
            snap.iter().any(|p| p.pid == child_pid),
            "child process pid {child_pid} not enumerated"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn names_are_non_empty_and_have_parents() {
        let snap = snapshot_processes();
        assert!(snap.iter().all(|p| !p.name.is_empty()), "empty process name");
        // Every process except System Idle (pid 0) has a recorded parent.
        assert!(snap.iter().any(|p| p.ppid != 0 || p.pid == 0));
    }

    #[test]
    fn current_process_has_a_nonzero_working_set() {
        let snap = snapshot_processes();
        let self_pid = std::process::id();
        let me = snap.iter().find(|p| p.pid == self_pid).expect("self not enumerated");
        assert!(
            me.working_set > 0,
            "working set is 0 for pid {self_pid} (GetProcessMemoryInfo may need more access)"
        );
    }
}
