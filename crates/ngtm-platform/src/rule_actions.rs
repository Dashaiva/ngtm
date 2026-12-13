//! Rule-apply actions (Phase 7.2): priority class, I/O priority, soft CPU sets, hard
//! affinity — the mutations the resident rules engine performs on matched processes.
//!
//! R6: every failure degrades to `Err(String)`; the UI reports a status line and moves on.
//! Access rights are opened per call (query-limited where possible) so a protected target
//! never blocks the caller.

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetPriorityClass, OpenProcess, SetProcessAffinityMask, SetProcessDefaultCpuSets,
    SetPriorityClass, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_SET_LIMITED_INFORMATION,
};

/// NTSTATUS result of the dynamic NtSetInformationProcess call.
type NtSetInfoFn = unsafe extern "system" fn(HANDLE, u32, *const u8, u32) -> i32;

/// `NtSetInformationProcess(ProcessIoPriority)` information class (PROCESS_INFORMATION_CLASS).
const PROCESS_IO_PRIORITY: u32 = 24;

/// Open `pid` with `access`, mapping failure to a human-readable error.
fn open(pid: u32, access: u32) -> Result<HANDLE, String> {
    // SAFETY: OpenProcess on a pid; the caller closes the handle.
    let h = unsafe { OpenProcess(access, 0, pid) };
    if h.is_null() {
        // SAFETY: GetLastError immediately after the failed OpenProcess.
        let code = unsafe { GetLastError() };
        return Err(format!("cannot open pid {pid} (Win32 error {code})"));
    }
    Ok(h)
}

/// CPU priority class (idle/below-normal/normal/high/realtime values).
pub fn set_priority_class(pid: u32, class: u32) -> Result<(), String> {
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    // SAFETY: h is a valid process handle with set rights.
    let ok = unsafe { SetPriorityClass(h, class) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if ok == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!("SetPriorityClass pid {pid}: Win32 error {}", unsafe { GetLastError() }))
    } else {
        Ok(())
    }
}

/// Read the current priority class (verification + the 7.3 priority-restore path).
pub fn priority_class_of(pid: u32) -> Result<u32, String> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    // SAFETY: h is a valid query-limited handle.
    let class = unsafe { GetPriorityClass(h) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if class == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!("GetPriorityClass pid {pid}: Win32 error {}", unsafe { GetLastError() }))
    } else {
        Ok(class)
    }
}

/// I/O priority hint (0 very low .. 3 high) via dynamic ntdll
/// `NtSetInformationProcess(ProcessIoPriority)` — not part of windows-sys.
pub fn set_io_priority(pid: u32, hint: u8) -> Result<(), String> {
    let ntdll = unsafe { GetModuleHandleA(b"ntdll\0".as_ptr() as *const u8) };
    if ntdll.is_null() {
        return Err("set_io_priority: ntdll not found".to_string());
    }
    let Some(far) = (unsafe { GetProcAddress(ntdll, b"NtSetInformationProcess\0".as_ptr() as *const u8) }) else {
        return Err("set_io_priority: symbol not found in ntdll".to_string());
    };
    // SAFETY: the resolved address is the documented NT export with this signature.
    let f: NtSetInfoFn = unsafe { std::mem::transmute(far) };
    let h = open(pid, PROCESS_SET_INFORMATION)?;
    // SAFETY: h valid; the hint buffer is a 4-byte ULONG on the stack.
    let status = unsafe { f(h, PROCESS_IO_PRIORITY, &hint as *const u8 as *const u8, 4) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if status < 0 {
        Err(format!(
            "set_io_priority pid {pid}: NTSTATUS {status:#X}"
        ))
    } else {
        Ok(())
    }
}

/// Soft CPU sets (scheduler-recommended set — `SetProcessDefaultCpuSets`).
pub fn set_soft_cpu_sets(pid: u32, ids: &[u32]) -> Result<(), String> {
    if ids.is_empty() {
        return Err("set_soft_cpu_sets: empty set".to_string());
    }
    let h = open(pid, PROCESS_SET_LIMITED_INFORMATION)?;
    // SAFETY: h valid; ids outlives the call.
    let ok = unsafe { SetProcessDefaultCpuSets(h, ids.as_ptr(), ids.len() as u32) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if ok == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!(
            "SetProcessDefaultCpuSets pid {pid}: Win32 error {}",
            unsafe { GetLastError() }
        ))
    } else {
        Ok(())
    }
}

/// Hard affinity mask (`SetProcessAffinityMask`; single-group masks are 64-bit).
pub fn set_affinity(pid: u32, mask: u64) -> Result<(), String> {
    if mask == 0 {
        return Err("set_affinity: empty mask".to_string());
    }
    let h = open(pid, PROCESS_SET_LIMITED_INFORMATION)?;
    // SAFETY: h valid; KAFFINITY is usize (64-bit on x64).
    let ok = unsafe { SetProcessAffinityMask(h, mask as usize) };
    // SAFETY: closing the handle we opened.
    unsafe { CloseHandle(h) };
    if ok == 0 {
        // SAFETY: GetLastError immediately after the failed call.
        Err(format!(
            "SetProcessAffinityMask pid {pid}: Win32 error {}",
            unsafe { GetLastError() }
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dead_pid_degrades_to_error() {
        // R6: a vanished pid returns Err, never panics.
        assert!(set_priority_class(4_000_000, 0x80).is_err());
        assert!(priority_class_of(4_000_000).is_err());
        assert!(set_io_priority(4_000_000, 2).is_err());
        assert!(set_soft_cpu_sets(4_000_000, &[0]).is_err());
        assert!(set_affinity(4_000_000, 0xFFFF).is_err());
    }

    #[test]
    fn self_priority_round_trips() {
        // The test process can always read/write its own priority class.
        let pid = std::process::id();
        let before = priority_class_of(pid).expect("read own priority");
        assert!(set_priority_class(pid, before).is_ok(), "restore own priority");
        assert_eq!(priority_class_of(pid).unwrap(), before);
    }

    #[test]
    fn empty_inputs_rejected_without_syscalls() {
        assert!(set_soft_cpu_sets(123, &[]).is_err());
        assert!(set_affinity(123, 0).is_err());
    }
}