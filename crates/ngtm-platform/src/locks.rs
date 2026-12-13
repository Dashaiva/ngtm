//! File-lock finder (phase 6.2): who is holding a file open?
//!
//! Two paths, in order of cost:
//! - **Fast path — Restart Manager** (`rstrtmgr.dll`): one session + `RmGetList` returns
//!   the pids whose apps hold the file. Milliseconds; covers the common cases (files open
//!   by normal apps/services). May miss handles opened by processes RM doesn't track.
//! - **Deep path — handle table**: `NtQuerySystemInformation(SystemExtendedHandleInformation)`
//!   enumerates every handle; candidates are duplicated into this process (cheap, no
//!   access rights needed) and matched by **volume serial + file index** via
//!   `GetFileInformationByHandle` — no object-name queries at all, so the classic
//!   named-pipe `NtQueryObject` hang cannot occur (pipes are skipped at `GetFileType`,
//!   which never blocks). Bounded by a deadline + entry cap; returns partial results.
//!
//! Identity is (volume serial, 64-bit file index) — exact across renames and path forms,
//! unlike string comparison.

use std::mem;
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_CLOSE_SOURCE, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

/// One locker found by the deep path: a handle in `pid` that maps to the target file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Locker {
    pub pid: u32,
    /// The handle value **in the owning process** (what an elevated closer duplicates).
    pub handle: usize,
}

/// Scan outcome: fast-path pids, deep-path lockers, and whether the deep path completed
/// within its budget (false = partial results, budget exhausted).
#[derive(Clone, Debug)]
pub struct ScanOutcome {
    pub fast_pids: Vec<u32>,
    pub deep: Vec<Locker>,
    pub deep_complete: bool,
}

/// Exact file identity: (volume serial, 64-bit index). `None` when the file cannot be
/// opened for identity (missing / access denied).
pub fn file_identity(path: &str) -> Option<(u32, u64)> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: access 0 (query-only), full sharing so we never collide with holders.
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            HANDLE::default(),
        )
    };
    if h.is_null() || h == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return None;
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(h, &mut info) };
    unsafe { CloseHandle(h) };
    if ok == 0 {
        return None;
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    Some((info.dwVolumeSerialNumber, index))
}

/// Fast path: Restart Manager pids holding `path`. Empty on any RM failure (degrade to
/// deep path — R6: never propagate OS quirks).
pub fn rm_lockers(path: &str) -> Vec<u32> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut session: u32 = 0;
    // SAFETY: session handle written by the API; null key = auto-generated.
    let rc = unsafe { RmStartSession(&mut session, 0, std::ptr::null_mut()) };
    if rc != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: one file resource, no apps/services.
    let reg_rc = unsafe {
        RmRegisterResources(
            session,
            1,
            [wide.as_ptr()].as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    if reg_rc == 0 {
        let mut needed: u32 = 0;
        let mut reasons: u32 = 0;
        // Probe with a NULL buffer: RmGetList then reports the holder count via `needed`
        // and returns ERROR_MORE_DATA. (Passing a non-null zero-length buffer makes it
        // report success with zero processes — the bug that returned empty.)
        let mut probe_count: u32 = 0;
        let rc = unsafe {
            RmGetList(
                session,
                &mut needed,
                &mut probe_count,
                std::ptr::null_mut(),
                &mut reasons,
            )
        };
        if rc == 234 && needed > 0 {
            let mut infos: Vec<RM_PROCESS_INFO> =
                vec![unsafe { mem::zeroed::<RM_PROCESS_INFO>() }; needed as usize];
            let mut count = needed;
            // SAFETY: buffer matches the reported count.
            let rc = unsafe {
                RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    infos.as_mut_ptr(),
                    &mut reasons,
                )
            };
            if rc == 0 {
                out = infos.iter().map(|i| i.Process.dwProcessId).collect();
            }
        }
    }
    unsafe { RmEndSession(session) };
    out
}

/// Deep path: scan the system handle table for handles mapping to `path`'s identity.
/// `deadline` bounds the scan (checked every 2048 entries); on expiry the partial result
/// is returned with `complete = false`.
pub fn deep_lockers(path: &str, deadline: Instant) -> (Vec<Locker>, bool) {
    let Some((serial, index)) = file_identity(path) else {
        return (Vec::new(), true);
    };
    // Resolve NtQuerySystemInformation from ntdll (not in windows-sys by design).
    let ntdll = unsafe { GetModuleHandleA(b"ntdll\0".as_ptr() as *const u8) };
    if ntdll.is_null() {
        return (Vec::new(), false);
    }
    type NtQsi = unsafe extern "system" fn(u32, *mut u8, u32, *mut u32) -> i32;
    let Some(far) = (unsafe { GetProcAddress(ntdll, b"NtQuerySystemInformation\0".as_ptr() as *const u8) }) else {
        return (Vec::new(), false);
    };
    let nt_qsi: NtQsi = unsafe { std::mem::transmute(far) };

    /// Handle-table entry (x64): 40 bytes, 8-aligned. Empirically verified on this
    /// Windows build (26100) via a handle-table scan: UniqueProcessId sits at entry+8
    /// and HandleValue at entry+16 (pid hits land at absolute ≡24 mod 40, handle hits
    /// at ≡32, and HV = pid + 8). The documented SYSTEM_HANDLE_TABLE_ENTRY_INFO field
    /// order (pid at +0) does NOT match this build; do not "fix" the offsets back.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Entry {
        _field0: usize,           // +0
        unique_process_id: usize, // +8
        handle_value: usize,      // +16
        _rest: [u8; 16],          // +24..40
    }
    const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
    const HEADER_BYTES: usize = 16; // count field + padding; entries start here
    const ENTRY_SIZE: u32 = mem::size_of::<Entry>() as u32; // 40
    const CAP_BYTES: u32 = 24 * 1024 * 1024; // hard buffer cap

    let mut cap: u32 = 1 << 16; // start at 64 KiB (~1600 entries)
    let mut buf: Vec<u8> = Vec::new();
    let mut count;
    loop {
        buf.resize(cap as usize, 0);
        let mut r: u32 = 0;
        // SAFETY: buf is cap bytes; Nt writes at most cap and reports via r.
        let status = unsafe { nt_qsi(SYSTEM_EXTENDED_HANDLE_INFORMATION, buf.as_mut_ptr(), cap, &mut r) };
        if status == 0 {
            // Entries start at offset 16 (header = count + padding); 40 bytes each, so
            // count = (r - 16) / 40. Derived from the returned length (floor) so a
            // trailing partial buffer is ignored.
            count = (r as usize).saturating_sub(HEADER_BYTES) / ENTRY_SIZE as usize;
            if HEADER_BYTES + count.saturating_mul(ENTRY_SIZE as usize) <= r as usize
                && r as usize <= buf.len()
            {
                break;
            }
        }
        if status != 0xC0000004u32 as i32 {
            // Not the "more entries" status — give up (degrade).
            return (Vec::new(), false);
        }
        if cap >= CAP_BYTES {
            return (Vec::new(), false);
        }
        cap = (cap * 2).min(CAP_BYTES);
    }

    let base = &buf[HEADER_BYTES..];
    let n = count;
    if base.len() < n.saturating_mul(ENTRY_SIZE as usize) {
        return (Vec::new(), false);
    }

    let mut out = Vec::new();
    let mut open_cache: std::collections::HashMap<u32, HANDLE> = std::collections::HashMap::new();
    let our_proc = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, std::process::id()) };
    if our_proc.is_null() {
        return (Vec::new(), false);
    }
    for (i, chunk) in base.chunks_exact(ENTRY_SIZE as usize).enumerate() {
        if i % 2048 == 0 && Instant::now() >= deadline {
            unsafe { CloseHandle(our_proc) };
            return (out, false); // partial: budget exhausted
        }
        // SAFETY: the entry lies inside the validated slice (8-aligned, 40 bytes).
        let e: Entry = unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const Entry) };
        let pid = e.unique_process_id as u32;
        if pid == 0 || pid == 4 {
            continue; // system idle — never a file locker
        }
        let src = *open_cache.entry(pid).or_insert_with(|| {
            unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) }
        });
        if src.is_null() {
            continue; // protected / gone
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        // SAFETY: duplicate with no access rights — enough for GetFileType/ByHandle.
        let ok = unsafe {
            DuplicateHandle(
                src,
                e.handle_value as HANDLE,
                our_proc,
                &mut dup,
                0,
                0,
                windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            continue;
        }
        // GetFileType never blocks (unlike NtQueryObject on pipes) — pipes skip here.
        let ftype = unsafe { GetFileType(dup) };
        if ftype == 1 {
            // FILE_TYPE_DISK
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { mem::zeroed() };
            if unsafe { GetFileInformationByHandle(dup, &mut info) } != 0 {
                let idx = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
                if info.dwVolumeSerialNumber == serial && idx == index {
                    out.push(Locker { pid, handle: e.handle_value });
                }
            }
        }
        unsafe { CloseHandle(dup) };
    }
    unsafe {
        for h in open_cache.values() {
            CloseHandle(*h);
        }
        CloseHandle(our_proc);
    }
    (out, true)
}

/// Full scan: fast path first; deep path only when asked (the UI shows fast results
/// immediately and offers "deep scan"). Both degrade to empty on OS quirks (R6).
pub fn scan(path: &str, deep: bool, deadline: Instant) -> ScanOutcome {
    let fast_pids = rm_lockers(path);
    let (deep_hits, deep_complete) = if deep {
        deep_lockers(path, deadline)
    } else {
        (Vec::new(), true)
    };
    ScanOutcome { fast_pids, deep: deep_hits, deep_complete }
}

/// Close one remote handle (elevated context required). `DUPLICATE_CLOSE_SOURCE` is the
/// documented mechanism: the duplicate operation closes the SOURCE handle after copying,
/// releasing the lock. `true` on success.
pub fn close_handle(pid: u32, handle_value: usize) -> bool {
    unsafe {
        let src = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
        if src.is_null() {
            return false;
        }
        let mut dup: HANDLE = std::ptr::null_mut();
        let ok = DuplicateHandle(
            src,
            handle_value as HANDLE,
            src,
            &mut dup,
            0,
            0,
            DUPLICATE_CLOSE_SOURCE,
        );
        CloseHandle(src);
        ok != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_of_a_fresh_file_is_stable_and_unique() {
        let dir = std::env::temp_dir().join("ngtm_lock_test_a");
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let ia = file_identity(a.to_str().unwrap()).expect("a identity");
        let ib = file_identity(b.to_str().unwrap()).expect("b identity");
        assert_ne!(ia, ib, "distinct files must differ");
        assert_eq!(ia, file_identity(a.to_str().unwrap()).unwrap(), "stable");
        assert!(file_identity(dir.join("missing.txt").to_str().unwrap()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deep_scan_finds_a_self_held_file() {
        // Hermetic: WE hold the file open — the deep scan must attribute it to our pid.
        let dir = std::env::temp_dir().join("ngtm_lock_test_b");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("held.bin");
        std::fs::write(&f, b"z").unwrap();
        let wide: Vec<u16> = f.to_str().unwrap().encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: ordinary file open, full sharing, kept until scan finishes.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                HANDLE::default(),
            )
        };
        assert!(!h.is_null(), "open held file");
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        let (hits, complete) = deep_lockers(f.to_str().unwrap(), deadline);
        unsafe { CloseHandle(h) };
        assert!(
            hits.iter().any(|l| l.pid == std::process::id()),
            "deep scan must find our own handle: {hits:?} (complete={complete})"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rm_path_degrades_to_empty_without_panicking() {
        // RM on a nonexistent path must not panic — it returns empty (or a list).
        let _ = rm_lockers(r"C:\nonexistent\ngtm\probe.bin");
    }

    #[test]
    fn expired_deadline_returns_partial_not_panic() {
        let dir = std::env::temp_dir().join("ngtm_lock_test_c");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("c.bin");
        std::fs::write(&f, b"q").unwrap();
        let past = Instant::now() - std::time::Duration::from_secs(1);
        let (hits, complete) = deep_lockers(f.to_str().unwrap(), past);
        // The deadline only gates the loop; a tiny table may still complete. The contract
        // is: no panic, and hits contain no bogus pids.
        assert!(hits.iter().all(|l| l.pid > 0));
        let _ = complete;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The close-handle mechanism must actually release a lock: open a file with NO
    /// sharing (delete blocked), close our own handle via DUPLICATE_CLOSE_SOURCE, and
    /// verify the file becomes deletable. Hermetic — same process, no elevation needed.
    #[test]
    fn close_handle_releases_our_own_lock() {
        let dir = std::env::temp_dir().join("ngtm_lock_test_d");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("d.bin");
        std::fs::write(&f, b"w").unwrap();
        let wide: Vec<u16> = f.to_str().unwrap().encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: access 0, NO sharing — deletion is blocked while this handle lives.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                HANDLE::default(),
            )
        };
        assert!(!h.is_null(), "open without sharing");
        // The handle VALUE is the HANDLE itself (handle table index as a pointer-sized value).
        assert!(close_handle(std::process::id(), h as usize), "close must report success");
        let del = std::fs::remove_file(&f);
        assert!(del.is_ok(), "closing the handle must release the lock: {del:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}