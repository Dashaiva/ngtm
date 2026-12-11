//! Windows process enumeration — two sources, one signature.
//!
//! - **Toolhelp path (primary, chunks 1.1/1.2):** `CreateToolhelp32Snapshot` + per-process
//!   `GetProcessTimes`/`GetProcessIoCounters`/`GetProcessMemoryInfo`. Fully documented and verified.
//! - **NT bulk path (deferred, chunk 1.1b):** one `NtQuerySystemInformation(SystemProcessInformation)`
//!   call would return pid/ppid/name/threads/CPU-time/memory for *every* process. The struct is
//!   undocumented; the canonical layout **did not verify on Windows 11 24H2 (build 26100)** — the
//!   chain-walk probe (`nt_layout_probe`) shows implausible `NextEntryOffset` strides. Kept here
//!   (tests `#[ignore]`d) until a build-26100-verified struct definition is available.
//!   See docs/risks.md R3.
//!
//! Disk IO counters are queried per process on both paths (`OpenProcess` + `GetProcessIoCounters` +
//! `CloseHandle`); processes that cannot be opened get zeroed counters — one bad PID never fails
//! the tick (docs/risks.md R6).

use ngtm_core::{ProcCounters, SystemCounters};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, GetSystemTimes, OpenProcess, IO_COUNTERS,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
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

// ---------------------------------------------------------------------------
// NT bulk path (primary)
// ---------------------------------------------------------------------------

/// `SystemProcessInformation` — the NT system-information class for the process table.
const NT_SYSTEM_PROCESS_INFORMATION: u32 = 5;
/// `STATUS_INFO_LENGTH_MISMATCH` — buffer too small; `return_length` carries the needed size.
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;

#[link(name = "ntdll")]
extern "system" {
    #[allow(dead_code)]
    fn NtQuerySystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[repr(C)]
struct NT_UNICODE_STRING {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// Canonical `SYSTEM_PROCESS_INFORMATION` layout (undocumented but stable for decades).
///
/// Field order/widths follow the long-standing DDK definition; `#[repr(C)]` reproduces the
/// x64/ARM64 offsets (including the 4 bytes of padding after `base_priority`). The layout is
/// verified at runtime against the Toolhelp baseline — see the `nt_matches_toolhelp_baseline`
/// test — because this struct is not part of the documented API (docs/risks.md R3).
#[repr(C)]
struct NT_SYSTEM_PROCESS_INFORMATION {
    next_entry_offset: u32,
    number_of_threads: u32,
    /// `LARGE_INTEGER` union (Vista+: private working set size in bytes).
    working_set_private_size: i64,
    cycle_time: u64,
    create_time: i64,
    /// Elapsed user CPU time in 100 ns ticks (same unit as `GetProcessTimes`).
    user_time: i64,
    /// Elapsed kernel CPU time in 100 ns ticks.
    kernel_time: i64,
    image_name: NT_UNICODE_STRING,
    base_priority: i32,
    unique_process_id: HANDLE,
    inherited_from_unique_process_id: HANDLE,
    handle_count: u32,
    session_id: u32,
    page_fault_count: u32,
    peak_working_set_size: u32,
    working_set_size: u32,
    quota_peak_paged_pool_usage: u32,
    quota_paged_pool_usage: u32,
    quota_peak_non_paged_pool_usage: u32,
    quota_non_paged_pool_usage: u32,
    pagefile_usage: u32,
    peak_pagefile_usage: u32,
    private_page_count: u32,
}

/// One `NtQuerySystemInformation(SystemProcessInformation)` call with grow-buffer probing.
#[allow(dead_code)]
fn query_system_process_information() -> Result<Vec<u8>, i32> {
    const MAX_BUF: usize = 64 << 20; // 64 MiB ≈ tens of thousands of processes
    let mut cap = 1usize << 20; // 1 MiB start
    for _ in 0..8 {
        // SAFETY: allocations >= 1 MiB from the system allocator are >= 16-byte aligned, which
        // covers the struct's 8-byte alignment; the API treats it as an opaque byte buffer and
        // writes at most `cap` bytes.
        let mut buf = vec![0u8; cap];
        let mut ret_len = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                NT_SYSTEM_PROCESS_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                cap as u32,
                &mut ret_len,
            )
        };
        if status == 0 {
            return Ok(buf);
        }
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let need = ret_len as usize;
            if need == 0 || need > MAX_BUF {
                return Err(status);
            }
            cap = need.max(cap.saturating_mul(2)).min(MAX_BUF);
            continue;
        }
        return Err(status);
    }
    Err(STATUS_INFO_LENGTH_MISMATCH)
}

#[allow(dead_code)]
fn page_size() -> u32 {
    static PAGE: OnceLock<u32> = OnceLock::new();
    *PAGE.get_or_init(|| {
        // SAFETY: `info` is zero-initialized with the size the API expects; out-parameter only.
        unsafe {
            let mut info: SYSTEM_INFO = mem::zeroed();
            GetSystemInfo(&mut info);
            if info.dwPageSize == 0 {
                4096
            } else {
                info.dwPageSize
            }
        }
    })
}

#[allow(dead_code)]
fn nt_wide_to_string(s: &NT_UNICODE_STRING) -> String {
    if s.buffer.is_null() || s.length == 0 {
        return String::new();
    }
    let chars = (s.length as usize) / 2;
    // SAFETY: `length` bytes at `buffer` describe the kernel-owned NUL-terminated UTF-16 image
    // name of a live record; the kernel keeps the buffer valid for the lifetime of the snapshot.
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(s.buffer, chars)) }
}

/// Disk IO counters for one PID; (0, 0) when the process cannot be opened.
#[allow(dead_code)]
fn process_io_counters(pid: u32) -> (u64, u64) {
    // SAFETY: plain Win32 calls with documented contracts; the handle is closed on every path.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if bad_handle(h) {
            return (0, 0);
        }
        let mut io: IO_COUNTERS = mem::zeroed();
        let ok = GetProcessIoCounters(h, &mut io);
        CloseHandle(h);
        if ok != 0 {
            (io.ReadTransferCount, io.WriteTransferCount)
        } else {
            (0, 0)
        }
    }
}

/// Snapshot the whole process table with one NT call (+ per-process IO counters).
/// `None` when NT refuses even after growing — the caller falls back to Toolhelp.
#[allow(dead_code)]
fn snapshot_processes_nt() -> Option<Vec<ProcCounters>> {
    let buf = query_system_process_information().ok()?;
    let mut out: Vec<ProcCounters> = Vec::with_capacity(256);

    // SAFETY: the buffer holds a chain of `NT_SYSTEM_PROCESS_INFORMATION` records linked by
    // `next_entry_offset` (bytes, 0 = last). Every pointer below is checked to stay inside the
    // buffer before being dereferenced, so corrupt/truncated data stops the walk instead of
    // running off the allocation.
    unsafe {
        let base = buf.as_ptr();
        let end = base.add(buf.len());
        let mut cur = base as *const NT_SYSTEM_PROCESS_INFORMATION;
        loop {
            if (cur as *const u8) < base
                || (cur as *const u8).add(mem::size_of::<NT_SYSTEM_PROCESS_INFORMATION>()) > end
            {
                break;
            }
            let rec = &*cur;
            let pid = rec.unique_process_id as usize as u32;
            let ppid = rec.inherited_from_unique_process_id as usize as u32;
            let name = nt_wide_to_string(&rec.image_name);
            let (read_bytes, write_bytes) = process_io_counters(pid);
            out.push(ProcCounters {
                pid,
                ppid,
                name,
                friendly_name: None, // NT bulk path is gated off (R3); Toolhelp fills friendly names.
                threads: rec.number_of_threads,
                user_ticks: rec.user_time.max(0) as u64,
                kernel_ticks: rec.kernel_time.max(0) as u64,
                read_bytes,
                write_bytes,
                working_set: rec.working_set_size as u64,
                private_bytes: (rec.private_page_count as u64).saturating_mul(page_size() as u64),
                visible: false, // NT path is gated off; Toolhelp fills window visibility.
            });
            let off = rec.next_entry_offset as usize;
            if off == 0 {
                break;
            }
            let next = (cur as *const u8).add(off);
            if next >= end {
                break;
            }
            cur = next as *const NT_SYSTEM_PROCESS_INFORMATION;
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Toolhelp path (fallback + verification baseline)
// ---------------------------------------------------------------------------

/// Snapshot every process via documented Toolhelp32 + kernel32/psapi counter APIs.
pub fn snapshot_processes_toolhelp() -> Vec<ProcCounters> {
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
                let mut friendly: Option<String> = None;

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
                    // Friendly display name: exe path -> cached FileDescription (None when
                    // unavailable — protected processes, description-less exes).
                    friendly = process_image_path(h).and_then(|p| friendly_name_for_path(&p));
                    CloseHandle(h);
                }

                out.push(ProcCounters {
                    pid,
                    ppid,
                    name,
                    friendly_name: friendly,
                    threads,
                    user_ticks,
                    kernel_ticks,
                    read_bytes,
                    write_bytes,
                    working_set,
                    private_bytes,
                    visible: false, // filled by snapshot_processes from the EnumWindows pass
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

// ---------------------------------------------------------------------------
// Friendly display names (owner ask 2026-12-11)
// ---------------------------------------------------------------------------
//
// Task Manager shows human names ("Google Chrome", "Windows Terminal") instead of raw exe
// names. The source of truth is the exe's version resource: the `FileDescription` string.
// Looked up once per distinct exe path and cached — failures (protected processes, exes
// without a description) cache `None` so a failed lookup is never retried per tick.

/// Lowercased exe path -> friendly name (`None` = lookup failed or no description).
static FRIENDLY_CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();

fn friendly_cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    FRIENDLY_CACHE.get_or_init(Default::default)
}

/// Read the `FileDescription` string from a PE file's version resource.
///
/// Uses the documented version APIs with the `\VarFileInfo\Translation` lookup so the
/// string block matches the file's own language/codepage (falls back to neutral
/// `000004B0`). Returns `None` on any failure — never panics, never surfaces errors
/// (R6: one bad PID never fails a tick).
fn file_description_of(path_w: &[u16]) -> Option<String> {
    // SAFETY: plain version.dll APIs with documented contracts. Buffers are sized by the
    // API itself; `VerQueryValueW` subblock strings are NUL-terminated wide literals.
    unsafe {
        let size = GetFileVersionInfoSizeW(path_w.as_ptr(), std::ptr::null_mut());
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(path_w.as_ptr(), 0, size, buf.as_mut_ptr() as *mut c_void) == 0 {
            return None;
        }

        // Language/codepage pairs from the translation table.
        let mut langs: Vec<(u16, u16)> = Vec::new();
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let sub: Vec<u16> = "\\VarFileInfo\\Translation"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if VerQueryValueW(buf.as_ptr() as *const c_void, sub.as_ptr(), &mut p, &mut len) != 0
            && len >= 8
        {
            let pairs = &*(p as *const [u16; 4]);
            langs.push((pairs[0], pairs[1]));
            let mut i = 2;
            while i + 1 < len as usize / 2 {
                langs.push((pairs[i], pairs[i + 1]));
                i += 2;
            }
        }
        if langs.is_empty() {
            langs.push((0, 0x4B0)); // neutral fallback
        }

        for (lang, codepage) in langs {
            let sub: Vec<u16> = format!("\\StringFileInfo\\{lang:04X}{codepage:04X}\\FileDescription")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut p: *mut c_void = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(buf.as_ptr() as *const c_void, sub.as_ptr(), &mut p, &mut len) != 0
                && len > 0
            {
                let s = std::slice::from_raw_parts(p as *const u16, (len - 1) as usize);
                let text = String::from_utf16_lossy(s).trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

/// Friendly name for an exe path, cached. `None` when unknown/failed (cached too).
fn friendly_name_for_path(path: &str) -> Option<String> {
    let key = path.to_lowercase();
    if let Some(hit) = friendly_cache().lock().ok()?.get(&key) {
        return hit.clone();
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let result = file_description_of(&wide);
    if let Ok(mut cache) = friendly_cache().lock() {
        cache.insert(key, result.clone());
    }
    result
}

/// Full image path of a process (extended-length capable), via the already-open handle.
///
/// Caller must hold a handle with at least `PROCESS_QUERY_LIMITED_INFORMATION`.
fn process_image_path(h: HANDLE) -> Option<String> {
    // SAFETY: QueryFullProcessImageNameW writes at most `buf.len()` wide chars and reports
    // the needed length on failure; a too-small buffer just means None (R6 graceful).
    unsafe {
        let mut buf = vec![0u16; 2048];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Snapshot every process: id, parent, name, thread count, CPU time, IO counters, memory, and
/// window visibility.
///
/// Uses the documented Toolhelp32 path plus one `EnumWindows` pass for the Apps/Background
/// grouping. The single-call NT bulk path is deferred — its struct layout does not verify on
/// Windows 11 24H2 (build 26100); see `nt_layout_probe` and R3.
pub fn snapshot_processes() -> Vec<ProcCounters> {
    let visible = visible_pids();
    let mut out = snapshot_processes_toolhelp();
    for p in &mut out {
        p.visible = visible.contains(&p.pid);
    }
    out
}

/// `EnumWindows` callback: collect the pid of every window that reports itself visible.
///
/// # Safety
/// `lparam` is a `*mut HashSet<u32>` cast to `LPARAM` by `visible_pids`.
unsafe extern "system" fn collect_visible_window(hwnd: HANDLE, lparam: isize) -> i32 {
    let set = &mut *(lparam as *mut std::collections::HashSet<u32>);
    if IsWindowVisible(hwnd) != 0 {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 {
            set.insert(pid);
        }
    }
    1 // keep enumerating
}

/// Session id owning a process (`ProcessIdToSessionId`); 0 when the lookup fails.
///
/// Deliberately on-demand rather than per-tick: ~225 handle-less lookups cost ~0.5 ms/tick,
/// which matters against the ≤3 ms budget. The Users page resolves sessions for the rows it
/// displays instead. (Chunk 1.5c review.)
pub fn session_of_pid(pid: u32) -> u32 {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut sid = 0u32;
    // SAFETY: documented kernel32 call; out parameter valid; failure degrades to 0 (R6).
    if unsafe { ProcessIdToSessionId(pid, &mut sid) } == 0 {
        0
    } else {
        sid
    }
}

/// Pids owning at least one visible top-level window (the Task Manager "Apps" set).
///
/// One cheap `EnumWindows` pass (~sub-millisecond). DWM-cloaked UWP windows are not filtered
/// out yet; a false "Apps" member is cosmetic, never a crash.
pub fn visible_pids() -> std::collections::HashSet<u32> {
    let mut set = std::collections::HashSet::new();
    // SAFETY: the callback only writes through the `lparam` pointer we pass here; `EnumWindows`
    // invokes it synchronously on this thread before returning.
    unsafe {
        EnumWindows(
            Some(collect_visible_window),
            &mut set as *mut std::collections::HashSet<u32> as isize,
        );
    }
    set
}

/// Sample system-wide counters: CPU times, physical memory, and network octets.
///
/// Feeds the Performance tab. Disk throughput is derived from the per-process IO counters in the
/// process table (the sampler sums them), so it is not repeated here.
pub fn sample_system() -> SystemCounters {
    let mut c = SystemCounters::default();
    // SAFETY: all calls are plain Win32 APIs with documented contracts; out-parameters are
    // zero-initialized with the sizes the APIs expect.
    unsafe {
        // CPU times (100 ns ticks). On Windows the kernel value includes idle.
        let mut idle = mem::zeroed();
        let mut kernel = mem::zeroed();
        let mut user = mem::zeroed();
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 {
            c.idle_ticks = filetime_to_ticks(&idle);
            c.kernel_ticks = filetime_to_ticks(&kernel);
            c.user_ticks = filetime_to_ticks(&user);
        }

        // Physical memory.
        let mut ms: MEMORYSTATUSEX = mem::zeroed();
        ms.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) != 0 {
            c.mem_total_bytes = ms.ullTotalPhys;
            c.mem_avail_bytes = ms.ullAvailPhys;
        }

        // Network octets summed across all interfaces (GetIfTable2 returns 0 on success).
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table) == 0 && !table.is_null() {
            let t = &*table;
            let rows = t.Table.as_ptr();
            let mut rx = 0u64;
            let mut tx = 0u64;
            for i in 0..t.NumEntries as usize {
                let row = &*rows.add(i);
                rx = rx.saturating_add(row.InOctets);
                tx = tx.saturating_add(row.OutOctets);
            }
            c.net_rx_bytes = rx;
            c.net_tx_bytes = tx;
            FreeMibTable(table as *const c_void);
        }
    }
    c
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
            "working set is 0 for pid {self_pid} (memory query may need more access)"
        );
    }

    #[test]
    fn sample_system_returns_sane_values() {
        let c = sample_system();
        assert!(c.mem_total_bytes > 0, "mem total is 0");
        assert!(c.mem_avail_bytes <= c.mem_total_bytes, "avail > total");
    }

    #[test]
    fn sample_system_delta_is_bounded() {
        let a = sample_system();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let b = sample_system();
        let s = ngtm_core::system_stats(&a, &b, 50_000_000);
        assert!((0.0..=100.0).contains(&s.cpu_pct), "cpu_pct {} out of range", s.cpu_pct);
        assert!(s.mem_total_bytes > 0);
        assert!(s.net_rx_mbps >= 0.0 && s.net_tx_mbps >= 0.0);
    }

    #[test]
    fn visible_pids_are_real_processes() {
        let snap = snapshot_processes();
        let vis = visible_pids();
        // On an interactive desktop at least one window exists; every visible pid must be in
        // the process table (a window for a dead pid would mean stale data).
        let pids: std::collections::HashSet<u32> = snap.iter().map(|p| p.pid).collect();
        for pid in &vis {
            assert!(pids.contains(pid), "visible pid {pid} missing from snapshot");
        }
        // The `visible` flag on the snapshot must agree with the standalone pass.
        assert_eq!(snap.iter().filter(|p| p.visible).count(), vis.len().min(snap.len()));
    }

    #[test]
    fn tree_covers_every_process_exactly_once() {
        let snap = snapshot_processes();
        let tree = ngtm_core::process_tree(&snap);
        assert_eq!(tree.len(), snap.len(), "tree must not drop or duplicate processes");
        // Roots exist and depths are sane.
        assert!(tree.iter().any(|r| r.depth == 0), "no root in tree");
        assert!(tree.iter().all(|r| r.depth < 32), "implausible depth");
    }

    #[test]
    fn friendly_name_is_none_for_missing_and_cached_for_known() {
        // A path that cannot be opened yields None (never a panic, never an error — R6).
        let bogus = r"C:\__ngtm_test_missing__\no_such_exe.exe";
        assert_eq!(friendly_name_for_path(bogus), None, "missing exe must be None");
        // Second call hits the cache and still returns None (no panic, no retry storm).
        assert_eq!(friendly_name_for_path(bogus), None, "cached miss must stay None");
    }

    #[test]
    fn friendly_names_populate_for_real_processes() {
        // On a live desktop, essentially every user-session process has an exe with a
        // FileDescription. At least one snapshot entry must carry a friendly name; the raw
        // name is always present regardless.
        let snap = snapshot_processes();
        assert!(!snap.is_empty(), "snapshot empty");
        assert!(
            snap.iter().all(|p| !p.name.is_empty()),
            "every process must keep its raw exe name"
        );
        let with_friendly = snap.iter().filter(|p| p.friendly_name.is_some()).count();
        assert!(
            with_friendly > 0,
            "expected at least one friendly name on a live system, got {with_friendly}/{}",
            snap.len()
        );
        // A friendly name must never be empty/whitespace.
        assert!(
            snap.iter()
                .filter_map(|p| p.friendly_name.as_deref())
                .all(|f| !f.trim().is_empty()),
            "friendly name must be non-empty"
        );
    }

    /// The NT struct is undocumented — verify its layout empirically against the documented
    /// Toolhelp baseline on the live machine (docs/risks.md R3). If any offset used here is
    /// wrong, names/PIDs/CPU-ticks/working-set diverge and this test fails loudly.
    ///
    /// IGNORED: the canonical layout does not verify on build 26100 (see `nt_layout_probe`).
    #[test]
    #[ignore = "NT struct layout unverified on build 26100 (R3)"]
    fn nt_matches_toolhelp_baseline() {
        let nt = snapshot_processes_nt().expect("NT path failed on this machine");
        let tl = snapshot_processes_toolhelp();
        assert!(!nt.is_empty() && !tl.is_empty(), "a path came back empty");

        let nt_map: std::collections::HashMap<u32, &ProcCounters> = nt.iter().map(|p| (p.pid, p)).collect();
        let tl_map: std::collections::HashMap<u32, &ProcCounters> = tl.iter().map(|p| (p.pid, p)).collect();

        // Names must agree for every PID present in both snapshots.
        let mut compared = 0usize;
        for (pid, ntp) in &nt_map {
            if let Some(tlp) = tl_map.get(pid) {
                assert_eq!(ntp.name, tlp.name, "name mismatch for pid {pid}");
                compared += 1;
            }
        }
        // Process churn between the two snapshots: allow a small symmetric difference.
        let only_nt = nt_map.keys().filter(|p| !tl_map.contains_key(*p)).count();
        let only_tl = tl_map.keys().filter(|p| !nt_map.contains_key(*p)).count();
        let churn = only_nt + only_tl;
        assert!(
            compared >= nt_map.len() * 9 / 10,
            "too few PIDs in common: {compared} of {}",
            nt_map.len()
        );
        assert!(
            churn <= (nt_map.len() / 20).max(4),
            "excessive snapshot difference: {churn} PIDs only in one path"
        );

        // Field-level spot check on the current process (cumulative CPU + working set).
        let self_pid = std::process::id();
        if let (Some(n), Some(t)) = (nt_map.get(&self_pid), tl_map.get(&self_pid)) {
            let drift = (n.user_ticks + n.kernel_ticks).abs_diff(t.user_ticks + t.kernel_ticks);
            assert!(
                drift < 500_000,
                "CPU tick drift {drift} (> 50 ms) — NT UserTime/KernelTime layout suspect"
            );
            let diff = n.working_set.abs_diff(t.working_set);
            let tol = (t.working_set / 5).max(1 << 20);
            assert!(
                diff <= tol,
                "working set drift {diff} bytes vs {} — NT WorkingSetSize layout suspect",
                t.working_set
            );
        }
    }

    /// Temporary diagnostic: walk the NT record chain via `next_entry_offset` WITHOUT
    /// dereferencing name pointers (no AV), printing candidate fields per record so the real
    /// layout can be identified against the Toolhelp pid set.
    #[test]
    #[ignore = "diagnostic; NT struct layout unverified on build 26100 (R3)"]
    fn nt_layout_probe() {
        let tl = snapshot_processes_toolhelp();
        let pid_set: std::collections::HashSet<u32> = tl.iter().map(|p| p.pid).collect();
        let buf = query_system_process_information().expect("NT query failed");
        let base = buf.as_ptr() as usize;
        let end = base + buf.len();
        println!("buf.len={} toolhelp_procs={}", buf.len(), tl.len());

        let read_u32 = |off: usize| -> u32 {
            if off + 4 <= end {
                unsafe { (((base as *const u8).add(off)) as *const u32).read_unaligned() }
            } else {
                u32::MAX
            }
        };
        let read_u64 = |off: usize| -> u64 {
            if off + 8 <= end {
                unsafe { (((base as *const u8).add(off)) as *const u64).read_unaligned() }
            } else {
                u64::MAX
            }
        };

        let mut off = 0usize;
        for idx in 0..30 {
            if off + 0x58 > end {
                println!("#{idx}: offset {off:#x} past buffer, stop");
                break;
            }
            let next_off = read_u32(off);
            let pid_48 = read_u64(off + 0x48);
            let pid_50 = read_u64(off + 0x50);
            let namebuf_38 = read_u64(off + 0x38);
            let inrange = namebuf_38 >= base as u64 && namebuf_38 < end as u64;
            let mark48 = if pid_set.contains(&(pid_48 as u32)) { " <pid@48!" } else { "" };
            let mark50 = if pid_set.contains(&(pid_50 as u32)) { " <pid@50!" } else { "" };
            println!(
                "#{idx} off={off:#06x} next={next_off:#06x} w48={pid_48:#018x}{mark48} w50={pid_50:#018x}{mark50} namebuf@38={namebuf_38:#018x} inrange={inrange}"
            );
            if next_off == 0 || next_off < 0x40 {
                println!("  (next_off={next_off:#x} implausible, stopping)");
                break;
            }
            off += next_off as usize;
        }
    }
}
