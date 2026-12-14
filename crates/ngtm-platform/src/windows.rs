//! Windows process enumeration — two sources, one signature.
//!
//! - **NT bulk path (primary, chunk 1.1b):** one `NtQuerySystemInformation(SystemProcessInformation)`
//!   call returns pid/ppid/name/threads/CPU-time/memory for *every* process, including protected
//!   and SYSTEM ones the per-process APIs cannot open. The record layout is undocumented; the
//!   canonical DDK definition did **not** verify on Windows 11 24H2 (build 26100), so the offsets
//!   used here were decoded empirically and verified against the Toolhelp baseline
//!   (`nt_offset_discovery`: 210/210 PIDs, parents, names, thread counts; working set 99/99 on
//!   every process Toolhelp can read). A one-time startup self-check re-validates the decode
//!   against Toolhelp and falls back to the documented path if a future build shifts the layout.
//!   See docs/risks.md R3.
//! - **Toolhelp path (fallback + verification baseline, chunks 1.1/1.2):**
//!   `CreateToolhelp32Snapshot` + per-process `GetProcessTimes`/`GetProcessIoCounters`/
//!   `GetProcessMemoryInfo`. Fully documented; processes that cannot be opened (protected,
//!   SYSTEM) get zeroed counters there.
//!
//! Disk IO counters and friendly names are queried per process on both paths (`OpenProcess` +
//! `GetProcessIoCounters`/`QueryFullProcessImageNameW` + `CloseHandle`); processes that cannot
//! be opened get zeroed IO and fall back to the raw exe name — one bad PID never fails the tick
//! (docs/risks.md R6).

use ngtm_core::{ProcCounters, SystemCounters};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
};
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
use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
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

/// `SYSTEM_PROCESS_INFORMATION` record layout, **empirically decoded and verified on Windows 11
/// 24H2 (build 26100)** — see `nt_offset_discovery`: 210/210 PIDs, parents, names and thread
/// counts match the Toolhelp baseline, and `WorkingSetSize` matches 99/99 on every process
/// Toolhelp can read. The canonical DDK field list is *not* trustworthy here (it omits the
/// `HardFaultCount`/`NumberOfThreadsHigh64` pair and guesses a u32 working-set tail); the
/// offsets below are what the live kernel actually returns. Not a documented contract — the
/// startup self-check (R3 mitigation) re-verifies against Toolhelp and falls back to the
/// documented path if a future build shifts the layout.
#[repr(C)]
struct NT_SYSTEM_PROCESS_INFORMATION {
    next_entry_offset: u32, // 0x00
    number_of_threads: u32, // 0x04
    /// `LARGE_INTEGER` union (Vista+: private working set size in bytes).
    working_set_private_size: i64, // 0x08
    hard_fault_count: u32,         // 0x10
    number_of_threads_high64: u32, // 0x14
    cycle_time: u64,               // 0x18
    create_time: i64,              // 0x20
    /// Elapsed user CPU time in 100 ns ticks (same unit as `GetProcessTimes`).
    user_time: i64, // 0x28
    /// Elapsed kernel CPU time in 100 ns ticks.
    kernel_time: i64, // 0x30
    image_name: NT_UNICODE_STRING, // 0x38 (buffer pointer at 0x40)
    base_priority: i32,            // 0x48
    unique_process_id: HANDLE,                   // 0x50
    inherited_from_unique_process_id: HANDLE,    // 0x58
    handle_count: u32,                           // 0x60
    session_id: u32,                             // 0x64
    /// 0x68..0x90: undocumented region (page-directory base, pool counters, peak working set,
    /// ...). Deliberately not decoded — the UI needs nothing from it.
    _opaque: [u64; 5],
    /// Verified 99/99 against `K32GetProcessMemoryInfo::WorkingSetSize` (build 26100).
    working_set_size: u64, // 0x90
}

/// Bytes the last successful query actually needed (docs P4). The next buffer starts at the
/// observed need + headroom instead of a fixed 1 MiB zero-init every tick; the mismatch
/// probe below still grows on demand if the process count outgrows it. 0 = unknown.
static LAST_NT_BUF: AtomicUsize = AtomicUsize::new(0);

/// One `NtQuerySystemInformation(SystemProcessInformation)` call with grow-buffer probing.
fn query_system_process_information() -> Result<Vec<u8>, i32> {
    const MAX_BUF: usize = 64 << 20; // 64 MiB ≈ tens of thousands of processes
    const MIN_BUF: usize = 64 << 10; // below this the warm-start guess is worthless: start big
    const HEADROOM: usize = 256 << 10; // slack for process churn between ticks
    // P4: warm start from the previous success; cold start keeps the proven 1 MiB.
    let last = LAST_NT_BUF.load(Ordering::Relaxed);
    let mut cap = if last >= MIN_BUF {
        (last + HEADROOM).min(MAX_BUF)
    } else {
        1usize << 20 // 1 MiB start
    };
    for _ in 0..8 {
        // SAFETY: allocations >= 64 KiB from the system allocator are >= 16-byte aligned, which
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
            if ret_len > 0 {
                LAST_NT_BUF.store(ret_len as usize, Ordering::Relaxed);
            }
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

/// Decode a record's image name, refusing to read outside the snapshot buffer. A corrupt or
/// truncated record yields an empty name instead of running off the allocation (R3/R6).
fn nt_wide_to_string(s: &NT_UNICODE_STRING, base: *const u8, end: *const u8) -> String {
    if s.buffer.is_null() || s.length == 0 || s.length % 2 != 0 {
        return String::new();
    }
    let chars = (s.length as usize) / 2;
    let p = s.buffer as *const u8;
    let p_addr = p as usize;
    match p_addr.checked_add(chars * 2) {
        Some(q) if p >= base && q <= end as usize => {}
        _ => return String::new(),
    }
    // SAFETY: the name bytes are verified to lie inside the returned snapshot buffer.
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(s.buffer, chars)) }
}

/// Per-PID extras that still need an open handle: IO counters and the friendly name.
/// Protected/SYSTEM processes refuse `OpenProcess` — they get zeroed IO and no friendly name
/// (exe-name fallback), exactly like the Toolhelp path (R6/R7: graceful).
///
/// Private usage is deliberately NOT here: it moved to the on-demand Details handle
/// (`process_details::details_of_pid`) — the per-tick `GetProcessMemoryInfo` ran for every
/// process but displayed nowhere except the Details page (docs P2, ~0.45 ms/tick).
///
/// IO handles are cached across ticks (S1, final sweep): the open+close syscall pair was
/// ~0.18 ms/tick of the IO core; one handle per live pid turns the per-tick cost into a pure
/// query. See `io_handle_for` for the safety argument.
///
/// `create_time` is the record-decoded creation time (FILETIME ticks), used as the pid-reuse
/// guard for the per-pid friendly-name cache: a hit with a *different* creation time means the
/// pid was recycled and the cache must be re-queried, not trusted (docs P1).
fn per_process_extras(pid: u32, create_time: u64) -> (u64, u64, Option<String>) {
    let h = io_handle_for(pid);
    if bad_handle(h) {
        return (0, 0, None);
    }
    // SAFETY: plain Win32 calls with documented contracts; the handle belongs to the cache
    // (pruning owns its lifetime) and must NOT be closed here.
    let mut io: IO_COUNTERS = unsafe { mem::zeroed() };
    let io_ok = unsafe { GetProcessIoCounters(h, &mut io) } != 0;
    if !io_ok {
        // Process exited or access revoked mid-tick: retire the handle so a later tick opens
        // fresh (the pid leaves the table anyway; pruning would catch it — this is belt-and-
        // suspenders for the same-tick case).
        drop_io_handle(pid);
        // Audit C2: h is CLOSED now — never touch it again this tick (use-after-close on a
        // recycled kernel handle is UB at the handle-table level).
        return (0, 0, None);
    }
    // P1: friendly-cache hits need no handle work; a miss queries the path via this handle.
    let friendly = friendly_cached(pid, create_time, h);
    (
        if io_ok { io.ReadTransferCount } else { 0 },
        if io_ok { io.WriteTransferCount } else { 0 },
        friendly,
    )
}

// ---------------------------------------------------------------------------
// Cross-tick IO handle cache (S1, docs/telemetry-perf-review.md "Final sweep")
// ---------------------------------------------------------------------------
//
// Measured: the per-tick IO core (open + GetProcessIoCounters + close x ~210 procs) cost
// 0.384 ms, of which the open/close syscall pair alone was 0.178 ms. Holding one handle per
// live pid cuts the tick cost to the pure query (~0.167 ms). Both safety questions were
// probed empirically (telprof M10/Z) before building this:
//
// - Zombie check: an exited process whose handle we hold does NOT reappear in the NT table,
//   so pruning against the live pid set releases it (CloseHandle) the moment it leaves.
// - Pid reuse: the kernel keeps the process object (and its pid) alive until the last handle
//   closes, so a pid cannot be recycled while its handle is cached — (pid -> handle) is
//   exact by construction; no per-tick validation syscall needed.
//
// R6: every failure path degrades to zeros / a fresh open, never a failed tick.

/// pid -> held process handle (IO counters; also serves the friendly-name path query).
static IO_HANDLES: OnceLock<Mutex<HashMap<u32, SendHandle>>> = OnceLock::new();

/// Raw `HANDLE`s are not `Send`/`Sync`. Sound here: the cache only ever moves a handle
/// between lock sections on the sampler thread (one owner per entry; closes happen under
/// the same lock or in the single-threaded prune).
#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

fn io_handles() -> &'static Mutex<HashMap<u32, SendHandle>> {
    IO_HANDLES.get_or_init(Default::default)
}

/// Lock with poison recovery: the critical sections below cannot panic mid-mutation, so a
/// poisoned lock still holds consistent data (R6: degrade, never fail the tick).
#[inline]
fn io_lock() -> std::sync::MutexGuard<'static, HashMap<u32, SendHandle>> {
    io_handles().lock().unwrap_or_else(|p| p.into_inner())
}

/// Peek without opening (test/diagnostic helper).
#[cfg(test)]
fn io_handle_cached(pid: u32) -> Option<HANDLE> {
    io_lock().get(&pid).map(|h| h.0)
}

/// The cached handle for `pid`, opening + caching one on a miss. Null/invalid on open failure
/// (protected processes — R6/R7 graceful). Callers must NOT close it; pruning owns lifetime.
fn io_handle_for(pid: u32) -> HANDLE {
    if let Some(&h) = io_lock().get(&pid) {
        return h.0;
    }
    // SAFETY: OpenProcess with the documented contract; a failed open returns invalid and is
    // never cached. The fresh handle goes straight into the cache (poison-recovering lock).
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if bad_handle(h) {
        return h;
    }
    io_lock().insert(pid, SendHandle(h));
    h
}

/// Remove + close one pid's handle (query failed: the process is gone or access revoked).
fn drop_io_handle(pid: u32) {
    if let Some(h) = io_lock().remove(&pid) {
        // SAFETY: the cache owned this handle; closing it here is the only close path.
        unsafe { CloseHandle(h.0); }
    }
}

/// Close + evict handles for pids no longer in the snapshot (bounded ~pid-count growth).
fn prune_io_handles(live: &HashSet<u32>) {
    io_lock().retain(|pid, h| {
        if live.contains(pid) {
            true
        } else {
            // SAFETY: the cache owned this handle; the pid left the table, so the process is
            // gone (or exiting) — closing releases the object and any retained memory.
            unsafe { CloseHandle(h.0); }
            false
        }
    });
}

/// Snapshot the whole process table with one NT call. Memory, CPU time and thread counts come
/// from the record itself — which is why protected/SYSTEM processes (lsass, dwm, MsMpEng, ...)
/// show real values here where the per-process Toolhelp reads cannot open them. IO counters,
/// IO counters and friendly names still need `OpenProcess` per PID (R6/R7: graceful zeros).
/// Private usage is read on demand by the Details page instead (P2).
/// `None` when NT refuses or the chain fails to decode — the caller falls back to Toolhelp.
fn snapshot_processes_nt() -> Option<Vec<ProcCounters>> {
    let buf = query_system_process_information().ok()?;
    let mut out: Vec<ProcCounters> = Vec::with_capacity(256);

    // SAFETY: the buffer holds a chain of `NT_SYSTEM_PROCESS_INFORMATION` records linked by
    // `next_entry_offset` (bytes, 0 = last). Every pointer below is checked to stay inside the
    // buffer before being dereferenced, and the name pointer is verified to lie inside the
    // buffer too, so corrupt/truncated data stops the walk (or yields an empty name) instead
    // of running off the allocation.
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
            let mut name = nt_wide_to_string(&rec.image_name, base, end);
            if pid == 0 && name.is_empty() {
                // NT leaves the image name empty for the system process; Toolhelp calls it
                // "[System Process]" — match it so both paths are indistinguishable.
                name = "[System Process]".to_string();
            }
            let (read_bytes, write_bytes, friendly) =
                per_process_extras(pid, rec.create_time.max(0) as u64);
            out.push(ProcCounters {
                pid,
                ppid,
                name,
                friendly_name: friendly,
                threads: rec.number_of_threads,
                user_ticks: rec.user_time.max(0) as u64,
                kernel_ticks: rec.kernel_time.max(0) as u64,
                read_bytes,
                write_bytes,
                working_set: rec.working_set_size,
                create_time: rec.create_time.max(0) as u64,
                visible: false, // filled by snapshot_processes from the EnumWindows pass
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
                let mut friendly: Option<String> = None;
                let mut create_time = 0u64;

                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !bad_handle(h) {
                    let mut creation = mem::zeroed();
                    let mut exit = mem::zeroed();
                    let mut kernel = mem::zeroed();
                    let mut user = mem::zeroed();
                    if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                        user_ticks = filetime_to_ticks(&user);
                        kernel_ticks = filetime_to_ticks(&kernel);
                        create_time = filetime_to_ticks(&creation);
                    }
                    let mut io: IO_COUNTERS = mem::zeroed();
                    if GetProcessIoCounters(h, &mut io) != 0 {
                        read_bytes = io.ReadTransferCount;
                        write_bytes = io.WriteTransferCount;
                    }
                    let mut pmc: PROCESS_MEMORY_COUNTERS_EX = mem::zeroed();
                    pmc.cb = mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                    // GetProcessMemoryInfo is typed to the base struct, but fills the _EX tail
                    // when cb is the EX size; the layouts are prefix-compatible. Only the
                    // working set is used here — private usage moved to the Details page (P2).
                    let pmc_ptr =
                        &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS;
                    if GetProcessMemoryInfo(h, pmc_ptr, pmc.cb) != 0 {
                        working_set = pmc.WorkingSetSize as u64;
                    }
                    // Friendly display name: exe path -> cached FileDescription (None when
                    // unavailable — protected processes, description-less exes).
                    friendly = friendly_cached(pid, create_time, h);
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
                    create_time,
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

/// Pid -> (creation time, friendly name) for the per-tick friendly-name path.
///
/// The NT record already carries the creation time (FILETIME ticks); keying the cache by
/// (pid, create_time) lets the per-tick loop skip the `QueryFullProcessImageNameW` path
/// query entirely on a hit (~1.26 ms/tick at 210 procs). Pid reuse is exact: a recycled pid
/// has a different creation time -> miss -> re-query. Entries are pruned against the live
/// pid set at the end of each snapshot.
static FRIENDLY_BY_PID: OnceLock<Mutex<HashMap<u32, (u64, Option<String>)>>> = OnceLock::new();

fn friendly_by_pid() -> &'static Mutex<HashMap<u32, (u64, Option<String>)>> {
    FRIENDLY_BY_PID.get_or_init(Default::default)
}

/// Friendly display name for a process, served from the per-pid cache when the pid still
/// carries the same creation time; otherwise the path query runs once and the result caches.
///
/// `create_time == 0` means "unknown" (protected processes refuse the handle, the Toolhelp
/// path could not read times): no caching, plain query every time — correctness over speed
/// on the fallback path (R6: never fail a tick over one process).
fn friendly_cached(pid: u32, create_time: u64, h: HANDLE) -> Option<String> {
    if create_time != 0 {
        if let Ok(cache) = friendly_by_pid().lock() {
            if let Some((ct, name)) = cache.get(&pid) {
                if *ct == create_time {
                    return name.clone();
                }
            }
        }
    }
    let name = process_image_path(h).and_then(|p| friendly_name_for_path(&p));
    if create_time != 0 {
        if let Ok(mut cache) = friendly_by_pid().lock() {
            cache.insert(pid, (create_time, name.clone()));
        }
    }
    name
}

/// Drop pid entries that are no longer in the snapshot (bounded ~pid-count growth).
fn prune_friendly_by_pid(live: &HashSet<u32>) {
    if let Ok(mut cache) = friendly_by_pid().lock() {
        cache.retain(|pid, _| live.contains(pid));
    }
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
            && len >= 4
        {
            // Audit C1: slice to the ACTUAL returned length (a single-language PE has one
            // pair = 4 bytes; multilingual PEs can have many) and read pairs with
            // chunks_exact — the old fixed [u16; 4] cast panicked on 3+ pairs.
            let n = (len as usize) / 2;
            let pairs = unsafe { std::slice::from_raw_parts(p as *const u16, n) };
            for chunk in pairs.chunks_exact(2) {
                langs.push((chunk[0], chunk[1]));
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
///
/// Public for the Startup page (2.6a): startup entries carry exe paths, and TM shows the
/// FileDescription there too. Same cache as the per-tick friendly-name path.
pub fn friendly_name_for_path(path: &str) -> Option<String> {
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
        // Audit m6: stack-first — the 4 KB heap Vec churned on every call; only genuinely
        // long (extended-length) paths pay the allocation.
        let mut small = [0u16; 512];
        let mut len = small.len() as u32;
        if QueryFullProcessImageNameW(h, 0, small.as_mut_ptr(), &mut len) == 0 {
            if GetLastError() != 122 /* ERROR_INSUFFICIENT_BUFFER */ || len == 0 {
                return None;
            }
            let mut buf = vec![0u16; len as usize];
            len = buf.len() as u32;
            if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) == 0 {
                return None;
            }
            return Some(String::from_utf16_lossy(&buf[..len as usize]));
        }
        Some(String::from_utf16_lossy(&small[..len as usize]))
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// NT bulk-path mode, decided once at startup by the layout self-check (R3 mitigation).
static NT_MODE: OnceLock<bool> = OnceLock::new();

/// Snapshot every process: id, parent, name, thread count, CPU time, IO counters, memory, and
/// window visibility.
///
/// Primary source: one `NtQuerySystemInformation(SystemProcessInformation)` call, whose record
/// layout was empirically decoded and verified against the Toolhelp baseline on build 26100
/// (`nt_offset_discovery`). Because memory/CPU come from the record itself, protected and
/// SYSTEM processes (lsass, dwm, MsMpEng, ...) show real values instead of zeros.
///
/// The layout is not a documented contract. The first call runs a one-time self-check that
/// cross-validates the NT decode against a Toolhelp snapshot (PID overlap, name density,
/// working-set agreement); any mismatch flips the session to the documented Toolhelp path for
/// its lifetime, and a failing NT query falls back per tick. See docs/risks.md R3.
pub fn snapshot_processes() -> Vec<ProcCounters> {
    let visible = visible_pids();
    let nt_mode = *NT_MODE.get_or_init(nt_layout_self_check);
    let mut out = if nt_mode {
        match snapshot_processes_nt() {
            Some(v) => v,
            None => snapshot_processes_toolhelp(),
        }
    } else {
        snapshot_processes_toolhelp()
    };
    for p in &mut out {
        p.visible = visible.contains(&p.pid);
    }
    let live: HashSet<u32> = out.iter().map(|p| p.pid).collect();
    prune_friendly_by_pid(&live);
    prune_io_handles(&live);
    out
}

/// One-time layout verification: decode the NT table and cross-check it against Toolhelp.
/// Returns true when the NT path is trustworthy on this build/machine.
fn nt_layout_self_check() -> bool {
    let tl = snapshot_processes_toolhelp();
    match snapshot_processes_nt() {
        Some(nt) => nt_records_pass(&nt, &tl),
        None => false,
    }
}

/// Validation gate for the NT decode (pure — unit-testable with fabricated inputs).
///
/// Checks, in order: a plausible record count, PID sanity (at most one pid-0 record, no absurd
/// values), name density, then agreement with the Toolhelp baseline: >=90% PID overlap, >=60%
/// working-set agreement within snapshot-drift tolerance, and creation-time agreement within
/// FILETIME drift tolerance. A future Windows build that shifts the record layout fails here
/// and the caller keeps the documented Toolhelp path (R3 mitigation).
fn nt_records_pass(nt: &[ProcCounters], tl: &[ProcCounters]) -> bool {
    if nt.len() < 16 || tl.is_empty() {
        return false;
    }
    let zero_pids = nt.iter().filter(|p| p.pid == 0).count();
    if zero_pids > 1 || nt.iter().any(|p| p.pid != 0 && p.pid >= (1 << 24)) {
        return false;
    }
    let non_zero = nt.len() - zero_pids;
    let named = nt.iter().filter(|p| p.pid != 0 && !p.name.is_empty()).count();
    if named * 5 < non_zero * 4 {
        return false; // <80% named: the decode is reading garbage
    }
    let nt_map: std::collections::HashMap<u32, &ProcCounters> =
        nt.iter().map(|p| (p.pid, p)).collect();
    let mut overlap = 0usize;
    let mut ws_checked = 0usize;
    let mut ws_ok = 0usize;
    let mut ct_checked = 0usize;
    let mut ct_ok = 0usize;
    for t in tl {
        if let Some(n) = nt_map.get(&t.pid) {
            overlap += 1;
            if t.working_set > 0 {
                ws_checked += 1;
                // Working sets drift between the two snapshots; allow 5% or 4 MiB.
                let tol = (t.working_set / 20).max(4 << 20);
                if n.working_set.abs_diff(t.working_set) <= tol {
                    ws_ok += 1;
                }
            }
            if t.create_time != 0 && n.create_time != 0 {
                ct_checked += 1;
                // Creation times are immutable: allow only tiny decode drift (ms-scale).
                if n.create_time.abs_diff(t.create_time) < 10_000 {
                    ct_ok += 1;
                }
            }
        }
    }
    if overlap * 10 < tl.len() * 9 {
        return false; // <90% PID overlap: the pid field is suspect
    }
    if ws_checked > 0 && ws_ok * 5 < ws_checked * 3 {
        return false; // <60% working-set agreement: the memory field is suspect
    }
    if ct_checked > 0 && ct_ok * 5 < ct_checked * 3 {
        return false; // <60% creation-time agreement: the 0x20 field is suspect
    }
    true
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
    let mut c = sample_system_core();
    let (rx, tx) = sample_net();
    c.net_rx_bytes = rx;
    c.net_tx_bytes = tx;
    c
}

/// The cheap core of [`sample_system`]: CPU times + physical memory (~0.02 ms). The expensive
/// network table is sampled separately by [`sample_net`] so the sampler can run it on a slower
/// cadence (docs P5: `GetIfTable2` is ~96% of system sampling).
pub fn sample_system_core() -> SystemCounters {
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
    }
    c
}

/// Network octets summed across all interfaces — the `GetIfTable2` slice of [`sample_system`]
/// (~0.5 ms; the sampler calls this every other tick, docs P5). Zeroes on failure (R6).
pub fn sample_net() -> (u64, u64) {
    // Audit nit (dead code): the old body duplicated sample_net_split's GetIfTable2 walk;
    // delegate and take the all-interface pair.
    let (rx, tx, _, _) = sample_net_split();
    (rx, tx)
}

/// One `GetIfTable2` walk: (all-interface rx, tx, physical-NIC rx, tx).
///
/// The physical filter is derived empirically from the owner's machine (R3 probe,
/// 2026-12-12): IfType 6 (Ethernet) / 71 (802.11), minus NDIS filter-binding duplicates
/// (every WFP/QoS/WiFi-filter row mirrors the base adapter's counters; their Description
/// ends "-0000") and virtual overlays (Description contains "Virtual" — Hamachi, Wi-Fi
/// Direct). Tunnels (WireGuard 53, Teredo/6to4/SSTP 131), loopback (24) and PPPoE (23)
/// fall out via IfType. This is the true wire rate: the process-level ETW sum double-
/// counts VPN traffic (app layer + tunnel layer see the same bytes).
pub fn sample_net_split() -> (u64, u64, u64, u64) {
    // SAFETY: GetIfTable2 fills the table pointer on success; FreeMibTable releases it. The
    // row walk stays inside NumEntries, which the API itself writes.
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table) == 0 && !table.is_null() {
            let t = &*table;
            let rows = t.Table.as_ptr();
            let (mut rx, mut tx, mut prx, mut ptx) = (0u64, 0u64, 0u64, 0u64);
            for i in 0..t.NumEntries as usize {
                let row = &*rows.add(i);
                rx = rx.saturating_add(row.InOctets);
                tx = tx.saturating_add(row.OutOctets);
                if is_physical_nic(row) {
                    prx = prx.saturating_add(row.InOctets);
                    ptx = ptx.saturating_add(row.OutOctets);
                }
            }
            FreeMibTable(table as *const c_void);
            (rx, tx, prx, ptx)
        } else {
            (0, 0, 0, 0)
        }
    }
}

/// Description of an interface row as a UTF-8 string (NDIS rows carry UTF-16 names).
fn if_row_desc(row: &MIB_IF_ROW2) -> String {
    let mut v = Vec::new();
    for &c in &row.Description {
        if c == 0 {
            break;
        }
        v.push(c);
    }
    String::from_utf16_lossy(&v)
}

/// True for real NICs only — the filter contract lives on [`sample_net_split`].
fn is_physical_nic(row: &MIB_IF_ROW2) -> bool {
    if row.Type != 6 && row.Type != 71 {
        return false;
    }
    // Audit m6: scan the UTF-16 description in place — the old code allocated a
    // Vec<u16> + String per row per tick just for two substring checks.
    let end = row
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(row.Description.len());
    let d = &row.Description[..end];
    let tail: Vec<u16> = "-0000".encode_utf16().collect();
    let ends_0000 = d.len() >= tail.len() && d[d.len() - tail.len()..] == tail[..];
    if ends_0000 {
        return false;
    }
    let virt: Vec<u16> = "Virtual".encode_utf16().collect();
    !d.windows(virt.len()).any(|w| *w == virt[..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P5 split: the cheap core carries CPU + memory and leaves the net fields zeroed;
    /// `sample_net` returns the octets on its own; `sample_system` == core + net.
    #[test]
    fn sample_system_core_and_net_split() {
        let core = sample_system_core();
        assert_eq!(core.net_rx_bytes, 0, "core must not touch the net table");
        assert_eq!(core.net_tx_bytes, 0);
        assert!(core.mem_total_bytes > 0, "memory read failed");
        // Cumulative octets are monotonic: the combined sample's net fields must land
        // between two back-to-back sample_net reads around it (R6: never negative).
        let (rx0, tx0) = sample_net();
        let full = sample_system();
        let (rx1, tx1) = sample_net();
        assert!(full.net_rx_bytes >= rx0 && full.net_rx_bytes <= rx1, "rx {} outside [{rx0}, {rx1}]", full.net_rx_bytes);
        assert!(full.net_tx_bytes >= tx0 && full.net_tx_bytes <= tx1, "tx {} outside [{tx0}, {tx1}]", full.net_tx_bytes);
        assert!(full.mem_total_bytes > 0);
    }

    fn wchar_str<const N: usize>(a: &[u16; N]) -> String {
        let mut v = Vec::new();
        for &c in a {
            if c == 0 {
                break;
            }
            v.push(c);
        }
        String::from_utf16_lossy(&v)
    }

    /// Owner probe (2026-12-12): the physical filter keeps base NIC rows and drops filter
    /// bindings, virtual overlays, and tunnels. Synthetic rows — no live table needed.
    #[test]
    fn physical_nic_filter_matches_the_owner_probe() {
        fn row(if_type: u32, desc: &str) -> MIB_IF_ROW2 {
            let mut r = MIB_IF_ROW2::default();
            r.Type = if_type;
            for (i, c) in desc.encode_utf16().chain(std::iter::once(0u16)).enumerate() {
                r.Description[i] = c;
            }
            r
        }
        assert!(is_physical_nic(&row(6, "Realtek Gaming 2.5GbE Family Controller")));
        assert!(is_physical_nic(&row(71, "RZ616 Wi-Fi 6E 160MHz")));
        assert!(!is_physical_nic(&row(
            6,
            "Realtek Gaming 2.5GbE Family Controller-WFP Native MAC Layer LightWeight Filter-0000"
        )));
        assert!(!is_physical_nic(&row(71, "Microsoft Wi-Fi Direct Virtual Adapter")));
        assert!(!is_physical_nic(&row(6, "LogMeIn Hamachi Virtual Ethernet Adapter")));
        assert!(!is_physical_nic(&row(53, "WireGuard Tunnel")));
        assert!(!is_physical_nic(&row(24, "Software Loopback Interface 1")));
        assert!(!is_physical_nic(&row(131, "Microsoft 6to4 Adapter")));
    }

    /// Diagnostic (R3, owner machine 2026-12-12): dump the full interface table so the
    /// physical-vs-virtual filter is derived from observation, not guesswork. Run:
    /// `cargo test -p ngtm-platform dump_interface_table -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_interface_table() {
        // SAFETY: GetIfTable2 fills the pointer on success; FreeMibTable releases it.
        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            assert_eq!(GetIfTable2(&mut table), 0, "GetIfTable2 failed");
            let t = &*table;
            let rows = t.Table.as_ptr();
            for i in 0..t.NumEntries as usize {
                let row = &*rows.add(i);
                let g = &row.InterfaceGuid;
                println!(
                    "IFACE {i}: Idx={} Guid={:08x}-{:04x}-{:04x} IfType={} PhysMedia={} Conn={} Tun={} In={} Out={} Desc='{}'",
                    row.InterfaceIndex,
                    g.data1,
                    g.data2,
                    g.data3,
                    row.Type,
                    row.PhysicalMediumType,
                    row.ConnectionType,
                    row.TunnelType,
                    row.InOctets,
                    row.OutOctets,
                    wchar_str(&row.Description),
                );
            }
            FreeMibTable(table as *const c_void);
        }
    }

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

    /// Live-machine cross-check: the empirically decoded NT layout must agree with the
    /// documented Toolhelp baseline on every dimension (docs/risks.md R3). If a Windows
    /// update shifts the record layout, this test fails loudly — re-run `nt_offset_discovery`
    /// to re-derive the offsets, then update the struct.
    ///
    /// IGNORED: depends on live process state (churn between the two snapshots).
    #[test]
    #[ignore = "live-machine cross-check; run manually after platform changes"]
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

    /// Deep decode + validation of the build-26100 `SYSTEM_PROCESS_INFORMATION` layout (R3).
    /// Hypothesis (winternl order, corroborated by the chain walk and the name scan):
    ///   0x00 NextEntryOffset u32 | 0x04 NumberOfThreads u32 | 0x08 WorkingSetPrivateSize i64
    ///   0x10 HardFaultCount u32 | 0x14 NumberOfThreadsHigh64 u32 | 0x18 CycleTime u64
    ///   0x20 CreateTime i64 | 0x28 UserTime i64 | 0x30 KernelTime i64
    ///   0x38 ImageName UNICODE_STRING (Length u16, MaxLen u16, Buffer ptr @0x40)
    ///   0x48 BasePriority | 0x50 UniqueProcessId u64 | 0x58 InheritedFromUniqueProcessId u64
    /// The WorkingSetSize offset is identified empirically: candidate offsets after 0x58 are
    /// value-matched against Toolhelp's working_set for every process Toolhelp could read
    /// (ws > 0), with drift tolerance. Read-only and bounds-checked throughout: a pointer is
    /// dereferenced only after being verified to land inside the returned buffer.
    #[test]
    #[ignore = "NT layout decoding in progress (R3)"]
    fn nt_offset_discovery() {
        let tl = snapshot_processes_toolhelp();
        // pid -> (ppid, name, working_set, threads) ground truth from Toolhelp.
        let tl_by_pid: std::collections::HashMap<u32, (u32, String, u64, u32)> = tl
            .iter()
            .map(|p| (p.pid, (p.ppid, p.name.clone(), p.working_set, p.threads)))
            .collect();

        let buf = query_system_process_information().expect("NT query failed");
        let base = buf.as_ptr() as usize;
        let end = base + buf.len();
        println!("buf.len={} toolhelp_procs={}", buf.len(), tl.len());

        let r_u16 = |o: usize| -> u16 {
            if o + 2 <= buf.len() {
                unsafe { ((base + o) as *const u16).read_unaligned() }
            } else {
                u16::MAX
            }
        };
        let r_u32 = |o: usize| -> u32 {
            if o + 4 <= buf.len() {
                unsafe { ((base + o) as *const u32).read_unaligned() }
            } else {
                u32::MAX
            }
        };
        let r_u64 = |o: usize| -> u64 {
            if o + 8 <= buf.len() {
                unsafe { ((base + o) as *const u64).read_unaligned() }
            } else {
                u64::MAX
            }
        };
        let in_buf = |p: u64| p >= base as u64 && p < end as u64;
        let read_name = |p: u64, len_bytes: u16| -> Option<String> {
            if !in_buf(p) {
                return None;
            }
            let off = (p - base as u64) as usize;
            let chars = (len_bytes as usize) / 2;
            if off + chars * 2 > buf.len() {
                return None;
            }
            let ptr = (base + off) as *const u16;
            Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, chars) }))
        };

        // Candidate offsets for WorkingSetSize (everything after InheritedFromUniqueProcessId
        // @0x58 that plausibly holds a SIZE_T). The winner is identified by value-matching.
        const WS_CANDIDATES: [usize; 8] = [0x60, 0x68, 0x70, 0x78, 0x80, 0x88, 0x90, 0x98];

        struct Rec {
            pid: u32,
            ppid: u32,
            threads: u32,
            name: String,
            ws: [u64; 8],
            ut: u64,
            kt: u64,
        }
        let mut recs: Vec<Rec> = Vec::new();
        let mut off = 0usize;
        let mut chain_breaks = 0;
        while off + 0x60 <= buf.len() {
            let next = r_u32(off);
            let pid = r_u64(off + 0x50) as u32;
            let ppid = r_u64(off + 0x58) as u32;
            let threads = r_u32(off + 4);
            let nl = r_u16(off + 0x38);
            let bp = r_u64(off + 0x40);
            let name = if nl >= 2 && nl % 2 == 0 {
                read_name(bp, nl).unwrap_or_default()
            } else {
                String::new()
            };
            let mut ws = [0u64; 8];
            for (i, &o) in WS_CANDIDATES.iter().enumerate() {
                ws[i] = r_u64(off + o);
            }
            let ut = r_u64(off + 0x28);
            let kt = r_u64(off + 0x30);
            recs.push(Rec { pid, ppid, threads, name, ws, ut, kt });
            if next == 0 {
                break;
            }
            if next < 0x60 || next > 0x10000 {
                println!("chain break: off={off:#x} next={next:#x} implausible");
                chain_breaks += 1;
                break;
            }
            off += next as usize;
        }
        println!("nt_records={} chain_breaks={chain_breaks}", recs.len());

        // Hex dump of the first few record heads, correctly offset this time.
        {
            let mut off = 0usize;
            for idx in 0..4 {
                if off + 0x60 > buf.len() {
                    break;
                }
                println!("head #{idx} off={off:#x}:");
                for row in (0..0x60).step_by(8) {
                    println!("  +{row:#05x}: {:016x} {:016x}", r_u64(off + row), r_u64(off + row + 8));
                }
                let next = r_u32(off);
                if next == 0 || next < 0x60 || next > 0x10000 {
                    break;
                }
                off += next as usize;
            }
        }

        // --- validation against Toolhelp ---
        let mut cmp = 0usize;
        let mut name_ok = 0usize;
        let mut ppid_ok = 0usize;
        let mut thr_ok = 0usize;
        let mut ws_ok = [0usize; 8];
        let mut ws_cmp = [0usize; 8];
        let mut unreadable: Vec<String> = Vec::new();
        let mut samples: Vec<String> = Vec::new();
        for r in &recs {
            if r.pid == 0 {
                println!(
                    "pid0 record: threads={} name={:?} (toolhelp calls it [System Process])",
                    r.threads, r.name
                );
                continue;
            }
            if let Some((tppid, tname, tws, tthr)) = tl_by_pid.get(&r.pid) {
                cmp += 1;
                if r.name.eq_ignore_ascii_case(tname) {
                    name_ok += 1;
                } else if samples.len() < 40 {
                    println!("name mismatch pid={:<6} nt={:?} tl={:?}", r.pid, r.name, tname);
                }
                if r.ppid == *tppid {
                    ppid_ok += 1;
                }
                if r.threads == *tthr {
                    thr_ok += 1;
                }
                if *tws > 0 {
                    for (i, &v) in r.ws.iter().enumerate() {
                        ws_cmp[i] += 1;
                        // Working sets drift between the two snapshots; allow 5% or 4 MiB.
                        let tol = (*tws / 20).max(4 << 20);
                        if v.abs_diff(*tws) <= tol {
                            ws_ok[i] += 1;
                        }
                    }
                    if samples.len() < 14 {
                        samples.push(format!(
                            "pid={:<6} {:22.22} tl.ws={:<10} nt={}",
                            r.pid,
                            tname,
                            tws,
                            r.ws.iter().map(|v| format!("{v}")).collect::<Vec<_>>().join(",")
                        ));
                    }
                } else {
                    // Toolhelp could not read this one (protected/SYSTEM). Show what NT gives.
                    unreadable.push(format!(
                        "pid={:<6} {:22.22} nt ws_cands=[{}] ut={} kt={}",
                        r.pid,
                        r.name,
                        r.ws.iter().map(|v| format!("{v}")).collect::<Vec<_>>().join(","),
                        r.ut,
                        r.kt
                    ));
                }
            }
        }
        println!("\ncompared={cmp} name_ok={name_ok} ppid_ok={ppid_ok} thr_ok={thr_ok}");
        for (i, &o) in WS_CANDIDATES.iter().enumerate() {
            println!("ws_cand {o:#05x}: {}/{}", ws_ok[i], ws_cmp[i]);
        }
        println!("\n--- samples (toolhelp-readable) ---");
        for s in &samples {
            println!("{s}");
        }
        println!("\n--- toolhelp-unreadable (protected/SYSTEM) — NT values ---");
        for s in unreadable.iter().take(30) {
            println!("{s}");
        }
        println!("unreadable_total={}", unreadable.len());

        // Sanity: the test binary itself should show plausible CPU time in ut/kt.
        let me = std::process::id();
        if let Some(r) = recs.iter().find(|r| r.pid == me) {
            println!("\nself pid={me} ut={} kt={} (100ns ticks)", r.ut, r.kt);
        }
    }

    /// Compile-time guard: the record struct must reproduce the empirically verified offsets
    /// (build 26100, `nt_offset_discovery`). A refactor that shifts any field fails here
    /// before a wrong decode can ship.
    #[test]
    fn nt_struct_offsets_match_verified_layout() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, next_entry_offset), 0x00);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, number_of_threads), 0x04);
        assert_eq!(
            offset_of!(NT_SYSTEM_PROCESS_INFORMATION, working_set_private_size),
            0x08
        );
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, hard_fault_count), 0x10);
        assert_eq!(
            offset_of!(NT_SYSTEM_PROCESS_INFORMATION, number_of_threads_high64),
            0x14
        );
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, cycle_time), 0x18);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, create_time), 0x20);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, user_time), 0x28);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, kernel_time), 0x30);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, image_name), 0x38);
        assert_eq!(offset_of!(NT_UNICODE_STRING, buffer), 0x08);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, base_priority), 0x48);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, unique_process_id), 0x50);
        assert_eq!(
            offset_of!(NT_SYSTEM_PROCESS_INFORMATION, inherited_from_unique_process_id),
            0x58
        );
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, handle_count), 0x60);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, session_id), 0x64);
        assert_eq!(offset_of!(NT_SYSTEM_PROCESS_INFORMATION, working_set_size), 0x90);
        assert_eq!(mem::size_of::<NT_SYSTEM_PROCESS_INFORMATION>(), 0x98);
    }

    /// The pid-keyed friendly cache (P1): same creation time -> exact hit; pid reuse with a
    /// different creation time -> miss. Verified through the live snapshot path: two
    /// consecutive snapshots must agree on every pid's create_time and friendly name.
    #[test]
    fn friendly_pid_cache_is_stable_across_snapshots() {
        let a = snapshot_processes();
        let b = snapshot_processes();
        let a_map: std::collections::HashMap<u32, &ProcCounters> = a.iter().map(|p| (p.pid, p)).collect();
        for pb in &b {
            if let Some(pa) = a_map.get(&pb.pid) {
                // Live processes keep their creation time; only recycled pids differ.
                assert_eq!(
                    pa.create_time, pb.create_time,
                    "create_time changed for live pid {} (recycled?)", pb.pid
                );
                assert_eq!(
                    pa.friendly_name, pb.friendly_name,
                    "friendly name flipped for pid {} {}", pb.pid, pb.name
                );
            }
        }
    }

    /// S1: the IO handle cache reuses one open per pid; the handle provably refers to the
    /// expected process; drop + re-open work.
    #[test]
    fn io_handle_cache_reuses_and_validates() {
        // Verify the handle's pid via NtQueryInformationProcess(ProcessBasicInformation):
        // windows-sys 0.61 exports neither GetProcessIdOfHandle (absent from the MSVC stub
        // lib too) nor a basic-info helper here, and ntdll is already linked in this module.
        // Layout is the WDK-documented PROCESS_BASIC_INFORMATION (note: ExitStatus leads —
        // UniqueProcessId sits at offset 32, NOT 0; reading offset 0 was this test's first bug).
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
        #[repr(C)]
        struct ProcessBasicInfo {
            exit_status: i32,      // 0x00
            peb_base_address: u64, // 0x08
            affinity_mask: u64,    // 0x10
            base_priority: i32,    // 0x18
            unique_process_id: u64,// 0x20
            inherited_from_unique_process_id: u64, // 0x28
        }
        const PROCESS_BASIC_INFORMATION: u32 = 0;
        let pid_of = |h: HANDLE| -> u32 {
            let mut info: ProcessBasicInfo = unsafe { mem::zeroed() };
            let mut ret = 0u32;
            // SAFETY: class 0 writes the struct above (48 bytes) into the live zeroed local;
            // the buffer length matches its size exactly.
            let status = unsafe {
                NtQueryInformationProcess(
                    h,
                    PROCESS_BASIC_INFORMATION,
                    &mut info as *mut ProcessBasicInfo as *mut c_void,
                    mem::size_of::<ProcessBasicInfo>() as u32,
                    &mut ret,
                )
            };
            if status != 0 {
                return 0;
            }
            info.unique_process_id as u32
        };
        let pid = std::process::id();
        let h1 = io_handle_for(pid);
        assert!(!bad_handle(h1), "self handle must open");
        let h2 = io_handle_for(pid);
        assert_eq!(h1, h2, "second call must reuse the cached handle");
        // The cached handle really refers to this process (S1 exactness, live-checked).
        assert_eq!(pid_of(h1), pid, "cached handle refers to the wrong process");
        // Drop removes the entry; a later call opens fresh.
        drop_io_handle(pid);
        assert!(io_handle_cached(pid).is_none(), "dropped entry must be gone");
        let h3 = io_handle_for(pid);
        assert!(!bad_handle(h3), "re-open after drop must work");
        // Cached query agrees with a fresh open+query on the same process (counters are
        // cumulative: cached <= fresh, and the gap is one test's duration — tiny).
        let q = |h: HANDLE| {
            let mut io: IO_COUNTERS = unsafe { mem::zeroed() };
            unsafe { GetProcessIoCounters(h, &mut io) };
            (io.ReadTransferCount, io.WriteTransferCount)
        };
        let cached = q(h3);
        let h_fresh = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        assert!(!bad_handle(h_fresh));
        let fresh = q(h_fresh);
        unsafe { CloseHandle(h_fresh); }
        drop_io_handle(pid); // tidy: leave no entry behind for parallel tests
        assert!(fresh.0 >= cached.0 && fresh.0 - cached.0 < (64 << 20), "read counters diverged: {cached:?} vs {fresh:?}");
        assert!(fresh.1 >= cached.1 && fresh.1 - cached.1 < (64 << 20), "write counters diverged: {cached:?} vs {fresh:?}");
    }

    /// S1: pruning against the live set evicts entries for pids no longer live. (The evicted
    /// handle is closed inside the retain closure — deliberately not re-queried here: a closed
    /// handle value could be reused by a parallel test's OpenProcess in the microsecond window,
    /// making any post-close query flaky. The eviction contract is what the cache owns.)
    #[test]
    fn prune_io_handles_closes_evicted() {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, std::process::id()) };
        assert!(!bad_handle(h));
        let fake_pid = u32::MAX - 1;
        io_lock().insert(fake_pid, SendHandle(h));
        let live: HashSet<u32> = [std::process::id()].into_iter().collect();
        prune_io_handles(&live);
        assert!(io_handle_cached(fake_pid).is_none(), "evicted entry must be gone");
    }

    /// The P4 warm start: a successful query records its `ret_len`, and the next query starts
    /// from that need + headroom (still succeeding — the mismatch probe is the safety net).
    #[test]
    fn nt_query_warm_starts_from_previous_need() {
        let first = query_system_process_information().expect("first NT query must succeed");
        assert!(!first.is_empty(), "decode buffer empty");
        let need = LAST_NT_BUF.load(Ordering::Relaxed);
        assert!(need > 0 && need < (64 << 20), "implausible recorded need: {need}");
        // Second call: warm start (need + 256 KiB headroom) must still succeed; the recorded
        // need may drift a little with process churn between the two calls — sanity only.
        let second = query_system_process_information().expect("warm-started NT query must succeed");
        assert!(!second.is_empty(), "warm-started decode buffer empty");
        let need2 = LAST_NT_BUF.load(Ordering::Relaxed);
        assert!(
            need2 > 0 && need2.abs_diff(need) < (4 << 20),
            "warm-start need drifted implausibly: {need} -> {need2}"
        );
    }

    /// The startup self-check must accept a decode that agrees with the Toolhelp baseline and
    /// reject every plausible layout-shift signature (R3 mitigation).
    #[test]
    fn nt_self_check_gates_the_layout() {
        let fake = |pid: u32, name: &str, ws: u64| ProcCounters {
            pid,
            ppid: 4,
            name: name.to_string(),
            friendly_name: None,
            threads: 1,
            user_ticks: 0,
            kernel_ticks: 0,
            read_bytes: 0,
            write_bytes: 0,
            working_set: ws,
            create_time: 1_700_000_000_000_000,
            visible: false,
        };
        let baseline: Vec<ProcCounters> =
            (1..=40).map(|i| fake(i, &format!("p{i}.exe"), (i as u64) << 20)).collect();

        // Empty decode or too-few records: refuse.
        assert!(!nt_records_pass(&[], &baseline));
        let tiny: Vec<ProcCounters> = (1..=4).map(|i| fake(i, "p.exe", 1 << 20)).collect();
        assert!(!nt_records_pass(&tiny, &baseline));

        // Agreeing decode: accept.
        let agree: Vec<ProcCounters> =
            (1..=40).map(|i| fake(i, &format!("p{i}.exe"), (i as u64) << 20)).collect();
        assert!(nt_records_pass(&agree, &baseline));

        // PIDs from a shifted field land outside the plausible range: refuse.
        let garbage_pids: Vec<ProcCounters> =
            (1..=40).map(|i| fake(0x0100_0000 + i, "x.exe", 1 << 20)).collect();
        assert!(!nt_records_pass(&garbage_pids, &baseline));

        // Right PIDs, shifted working-set field: refuse.
        let ws_shift: Vec<ProcCounters> =
            (1..=40).map(|i| fake(i, &format!("p{i}.exe"), 0xdead_beef)).collect();
        assert!(!nt_records_pass(&ws_shift, &baseline));

        // Right PIDs, unreadable names: refuse.
        let unnamed: Vec<ProcCounters> = (1..=40).map(|i| fake(i, "", 1 << 20)).collect();
        assert!(!nt_records_pass(&unnamed, &baseline));

        // Right PIDs/working set, shifted create-time field (a wildly different FILETIME):
        // refuse — the 0x20 decode guard must catch it (P1 cache depends on this field).
        let ct_shift: Vec<ProcCounters> = (1..=40)
            .map(|i| ProcCounters {
                create_time: 9_999_999_999_999_999,
                ..fake(i, &format!("p{i}.exe"), (i as u64) << 20)
            })
            .collect();
        assert!(!nt_records_pass(&ct_shift, &baseline));
    }
}
