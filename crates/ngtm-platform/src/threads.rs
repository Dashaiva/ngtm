//! Per-thread inspection + wait-chain analysis for the Details Threads sub-tab (6.4).
//! On-demand only (tab activation / Analyze button / 2 s refresh while the tab is open) â€”
//! never on the 1 Hz tick path. Everything degrades to empty (R6): access denied, a
//! vanished pid, or an unavailable API reports "no data", never an error.
//!
//! Wait-chain bindings come from windows-sys `Win32::System::Diagnostics::Debug`
//! (advapi32 OpenThreadWaitChainSession / GetThreadWaitChain / CloseThreadWaitChainSession).
//! The WCT_* flag/node-count constants are not in windows-sys; they are re-declared below
//! from winapi's wct.rs (documented values).

use std::mem;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CloseThreadWaitChainSession, GetThreadWaitChain, OpenThreadWaitChainSession,
    WAITCHAIN_NODE_INFO, WctAlpcType, WctComActivationType, WctComType, WctCriticalSectionType,
    WctMaxType, WctMutexType, WctProcessWaitType, WctSendMessageType, WctSocketIoType,
    WctSmbIoType, WctThreadType, WctThreadWaitType, WctUnknownType,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, THREADENTRY32, TH32CS_SNAPTHREAD,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetExitCodeThread, GetThreadPriority, GetThreadTimes, OpenThread, THREAD_ALL_ACCESS,
    THREAD_QUERY_LIMITED_INFORMATION,
};

/// GetExitCodeThread reports STILL_ACTIVE while the thread runs.
const STILL_ACTIVE: u32 = 259;
/// WCTP_GETINFO_ALL_FLAGS (winapi wct.rs): out-of-proc + COM + critical-section info.
/// Probe-verified on build 26100: flags 0x7 returns full chains; every flag value works.
const WCT_GETINFO_ALL_FLAGS: u32 = 0x7;
/// WCT_MAX_NODE_COUNT: the kernel rejects any larger NodeCount with INVALID_PARAMETER
/// (probe-verified: count=64 → gle=87 on every call; count=16 → ok).
const CHAIN_CAP: usize = 16;

/// One thread of one process.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadInfo {
    pub tid: u32,
    /// Win32 start address (0 when unreadable).
    pub start_address: usize,
    /// GetThreadPriority value (negative = below normal, etc.).
    pub priority: i32,
    pub terminated: bool,
    /// user + kernel CPU in 100 ns ticks (GetThreadTimes).
    pub cpu_ticks: u64,
}

/// Enumerate one process's threads (Toolhelp snapshot + per-thread reads). Degrades to
/// empty/partial (R6).
pub fn thread_snapshot(pid: u32) -> Vec<ThreadInfo> {
    // SAFETY: snapshot handle closed below on every path; THREADENTRY32 zeroed + dwSize set
    // before each call, per the documented protocol.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut te: THREADENTRY32 = unsafe { mem::zeroed() };
    te.dwSize = mem::size_of::<THREADENTRY32>() as u32;
    // SAFETY: te is a valid zeroed THREADENTRY32 with dwSize set.
    let mut ok = unsafe { Thread32First(snap, &mut te) } != 0;
    while ok && out.len() < 2048 {
        if te.th32OwnerProcessID == pid {
            if let Some(info) = thread_info(te.th32ThreadID) {
                out.push(info);
            }
        }
        te.dwSize = mem::size_of::<THREADENTRY32>() as u32;
        // SAFETY: same buffer protocol, advanced to the next entry.
        ok = unsafe { Thread32Next(snap, &mut te) } != 0;
    }
    // SAFETY: closing the snapshot handle.
    unsafe { CloseHandle(snap) };
    out
}

fn thread_info(tid: u32) -> Option<ThreadInfo> {
    // The start-address class (9) demands broad access on this build (probe-verified:
    // QUERY and QUERY_LIMITED both return ACCESS_DENIED; ALL_ACCESS works). Try ALL first;
    // protected targets fall back to LIMITED (start address degrades to 0, R6).
    let mut h: HANDLE = unsafe { OpenThread(THREAD_ALL_ACCESS, 0, tid) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        // SAFETY: same tid, query-limited rights.
        h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    }
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut exit_code = 0u32;
    // SAFETY: exit_code is a stack local; a failed call leaves it untouched (terminated=false
    // would be wrong, so failure counts as terminated â€” the thread is gone either way).
    let terminated =
        unsafe { GetExitCodeThread(h, &mut exit_code) } == 0 || exit_code != STILL_ACTIVE;
    // SAFETY: query-limited handle.
    let priority = unsafe { GetThreadPriority(h) };
    // SAFETY: GetThreadTimes requires ALL FOUR pointers non-null on this build (NULLs
    // fault); the creation/exit values are discarded.
    let mut kf: FILETIME = unsafe { mem::zeroed() };
    let mut uf: FILETIME = unsafe { mem::zeroed() };
    let mut cf: FILETIME = unsafe { mem::zeroed() };
    let mut ef: FILETIME = unsafe { mem::zeroed() };
    let cpu_ticks = if unsafe {
        GetThreadTimes(h, &mut cf, &mut ef, &mut kf, &mut uf)
    } == 0
    {
        0
    } else {
        let kt = ((kf.dwHighDateTime as u64) << 32) | kf.dwLowDateTime as u64;
        let ut = ((uf.dwHighDateTime as u64) << 32) | uf.dwLowDateTime as u64;
        kt.saturating_add(ut)
    };
    let start_address = nt_start_address(h).unwrap_or(0);
    // SAFETY: closing a handle we opened.
    unsafe { CloseHandle(h) };
    Some(ThreadInfo {
        tid,
        start_address,
        priority,
        terminated,
        cpu_ticks,
    })
}

/// NtQueryInformationThread(ThreadQuerySetWin32StartAddress = 9) â€” the only way to a
/// thread's start address (no public win32 equivalent).
fn nt_start_address(h: HANDLE) -> Option<usize> {
    // SAFETY: ntdll is loaded in every process.
    let ntdll = unsafe { GetModuleHandleA(b"ntdll\0".as_ptr() as *const u8) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: valid ANSI name; the FARPROC is the documented export.
    let Some(far) = (unsafe {
        GetProcAddress(ntdll, b"NtQueryInformationThread\0".as_ptr() as *const u8)
    }) else {
        return None;
    };
    type NtQit = unsafe extern "system" fn(HANDLE, u32, *mut u8, u32, *mut u32) -> i32;
    let f: NtQit = unsafe { mem::transmute(far) };
    let mut addr = 0usize;
    let mut ret = 0u32;
    // SAFETY: addr/ret are stack locals; class 9 is ThreadQuerySetWin32StartAddress.
    let st = unsafe {
        f(
            h,
            9,
            (&mut addr as *mut usize).cast(),
            mem::size_of::<usize>() as u32,
            &mut ret,
        )
    };
    if st == 0 {
        Some(addr)
    } else {
        None
    }
}

/// One decoded wait-chain node.
#[derive(Clone, Debug, PartialEq)]
pub struct WaitNode {
    /// Human type name ("Mutex", "ALPC", "Thread", ...).
    pub type_name: &'static str,
    /// Keyed-object name when the kernel provides one.
    pub object_name: Option<String>,
    /// Owner pid/tid â€” set on Thread nodes only (0 = unknown).
    pub pid: u32,
    pub tid: u32,
}

/// One thread's wait chain (GetThreadWaitChain result).
#[derive(Clone, Debug, PartialEq)]
pub struct WaitChain {
    pub tid: u32,
    pub nodes: Vec<WaitNode>,
    /// The kernel flagged a cycle (deadlock) on this chain.
    pub cycle: bool,
}

fn type_name(t: i32) -> &'static str {
    match t {
        x if x == WctCriticalSectionType => "Critical section",
        x if x == WctSendMessageType => "SendMessage",
        x if x == WctMutexType => "Mutex",
        x if x == WctAlpcType => "ALPC",
        x if x == WctComType => "COM",
        x if x == WctThreadWaitType => "Thread wait",
        x if x == WctProcessWaitType => "Process wait",
        x if x == WctThreadType => "Thread",
        x if x == WctComActivationType => "COM activation",
        x if x == WctSocketIoType => "Socket I/O",
        x if x == WctSmbIoType => "SMB I/O",
        x if x == WctUnknownType || x >= WctMaxType => "Unknown",
        _ => "Unknown",
    }
}

fn c_wstring(a: &[u16]) -> String {
    let end = a.iter().position(|&u| u == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..end])
}

/// Wait chains for every thread of `pid`. Empty when the session cannot be opened (R6).
pub fn wait_chains(pid: u32) -> Vec<WaitChain> {
    // SAFETY: flags 0, no callback; the session handle is closed below.
    let session = unsafe { OpenThreadWaitChainSession(0, None) };
    if session.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for t in thread_snapshot(pid) {
        let mut nodes = vec![WAITCHAIN_NODE_INFO::default(); CHAIN_CAP];
        let mut count = CHAIN_CAP as u32;
        let mut cycle: i32 = 0; // BOOL
        // SAFETY: nodes buffer owned by this frame with capacity `count`; session valid.
        let ok = unsafe {
            GetThreadWaitChain(
                session,
                0,
                WCT_GETINFO_ALL_FLAGS,
                t.tid,
                &mut count,
                nodes.as_mut_ptr(),
                &mut cycle,
            )
        };
        if ok == 0 {
            continue; // chain unavailable for this thread
        }
        let mut wn = Vec::new();
        for i in 0..(count as usize).min(CHAIN_CAP) {
            let n = &nodes[i];
            let tn = type_name(n.ObjectType);
            // SAFETY: reading the active union member per ObjectType (Thread vs lock).
            let (pid_o, tid_o, name) = if n.ObjectType == WctThreadType {
                let to = unsafe { n.Anonymous.ThreadObject };
                (to.ProcessId, to.ThreadId, None)
            } else {
                let lo = unsafe { n.Anonymous.LockObject };
                let s = c_wstring(&lo.ObjectName);
                (0, 0, if s.is_empty() { None } else { Some(s) })
            };
            wn.push(WaitNode {
                type_name: tn,
                object_name: name,
                pid: pid_o,
                tid: tid_o,
            });
        }
        out.push(WaitChain {
            tid: t.tid,
            nodes: wn,
            cycle: cycle != 0,
        });
    }
    // SAFETY: closing the session we opened.
    unsafe { CloseThreadWaitChainSession(session) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-read smoke: our own test process has threads; start addresses are non-zero for
    /// live threads and CPU ticks are sane.
    #[test]
    fn thread_snapshot_reads_self() {
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let rows = thread_snapshot(me);
        assert!(!rows.is_empty(), "test process has threads");
        assert!(
            rows.iter().any(|r| !r.terminated),
            "at least one live thread"
        );
        assert!(
            rows.iter().any(|r| r.start_address != 0),
            "start addresses resolve"
        );
    }

    /// Bogus pid degrades to empty (R6).
    #[test]
    fn thread_snapshot_degrades_on_bogus_pid() {
        assert!(thread_snapshot(0x7FFFFFF0).is_empty());
        assert!(wait_chains(0x7FFFFFF0).is_empty());
    }

    /// Roadmap verify: a synthetic two-thread deadlock (thread 1 holds A wants B, thread 2
    /// holds B wants A) must be detected by the wait-chain analyzer. The second waits use
    /// bounded timeouts so the test self-cleans.
    #[test]
    fn wait_chains_detect_two_thread_deadlock() {
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        let uniq = std::process::id();
        let na: Vec<u16> = format!("ngtm_dlx_a_{uniq}").encode_utf16().chain([0u16]).collect();
        let nb: Vec<u16> = format!("ngtm_dlx_b_{uniq}").encode_utf16().chain([0u16]).collect();
        unsafe {
            let ha = CreateMutexW(std::ptr::null(), 0, na.as_ptr());
            let hb = CreateMutexW(std::ptr::null(), 0, nb.as_ptr());
            assert!(!ha.is_null() && !hb.is_null());
            let me = windows_sys::Win32::System::Threading::GetCurrentProcessId();
            // Raw handles are not Send; cross the thread boundary as usize.
            let (ha_u, hb_u) = (ha as usize, hb as usize);
            let t1 = std::thread::spawn(move || {
                // SAFETY: the handles stay alive for the join below.
                let (ha, hb) = (ha_u as HANDLE, hb_u as HANDLE);
                // Hold A, then block on B (windows-sys fns are safe; handles stay alive
                // for the join below).
                WaitForSingleObject(ha, u32::MAX);
                std::thread::sleep(std::time::Duration::from_millis(150));
                WaitForSingleObject(hb, 5000);
            });
            let t2 = std::thread::spawn(move || {
                let (ha, hb) = (ha_u as HANDLE, hb_u as HANDLE);
                // Hold B, then block on A.
                WaitForSingleObject(hb, u32::MAX);
                std::thread::sleep(std::time::Duration::from_millis(150));
                WaitForSingleObject(ha, 5000);
            });
            // Both threads are now blocked on each other's mutex.
            std::thread::sleep(std::time::Duration::from_millis(700));
            let chains = wait_chains(me);
            let deadlocked: Vec<_> = chains.iter().filter(|c| c.cycle).collect();
            assert!(
                !deadlocked.is_empty(),
                "deadlock not detected; chains={chains:?}"
            );
            t1.join().unwrap();
            t2.join().unwrap();
            CloseHandle(ha);
            CloseHandle(hb);
        }
    }
}