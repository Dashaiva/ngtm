//! On-demand deep inspection of ONE process (6.3): the PEB environment block + current
//! directory, and the loaded-module list. Called only from user actions (Details sub-tab
//! switch / selection change) — never from the 1 Hz tick path. Everything degrades to
//! `None` / empty on failure (R6): access denied, a 32-bit target, a vanished pid, or an
//! unreadable PEB all report "no data", never an error.
//!
//! The PEB chain is read with `NtQueryInformationProcess(ProcessBasicInformation)` (resolved
//! from ntdll — not in windows-sys by design) + bounded `ReadProcessMemory`. Offsets are
//! x64, verified empirically on this build (26100) by `peb_offset_probe` — do not "fix"
//! offsets back to documented-header values without re-running the probe.

use std::mem;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, INVALID_FILE_ATTRIBUTES,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

/// PEB -> ProcessParameters (x64).
const PEB_PROCESS_PARAMETERS: usize = 0x20;
/// ProcessParameters -> Environment (PWSTR block of `KEY=***\0`, double-NUL terminated).
/// x64, build 26100 — verified by `peb_offset_probe` (block starts "ALLUSERSPROFILE=").
const PP_ENVIRONMENT: usize = 0x080;
/// ProcessParameters -> CurrentDirectory's DosPath buffer pointer. CURDIR sits at 0x030
/// (ULONG Length, ULONG MaximumLength, UNICODE_STRING DosPath{u16,u16,pad,ptr@+0x10}), so
/// the string pointer is PP+0x040. x64, build 26100 — verified by `peb_offset_probe`.
const PP_CWD_STRING: usize = 0x040;

/// Hard caps: env blocks are typically <64 KB; a runaway read must never happen.
const ENV_READ_BYTES: usize = 256 * 1024;
const ENV_ENTRY_CAP: usize = 4096;
const STRING_CAP: usize = 32 * 1024;

/// Bounded remote-memory reader over one process handle.
struct Reader {
    h: HANDLE,
}

impl Reader {
    /// Bytes copied (0 on failure). A partial copy is returned as-is — callers bound their
    /// own expectations (a truncated read simply means "less data than asked").
    fn read(&self, addr: usize, buf: &mut [u8]) -> usize {
        if buf.is_empty() {
            return 0;
        }
        let mut got: usize = 0;
        // SAFETY: h is a live process handle; buf/addr are caller-owned. A bad addr makes
        // ReadProcessMemory fail (FALSE) — it never dereferences user memory itself.
        let ok = unsafe {
            ReadProcessMemory(
                self.h,
                addr as *const std::ffi::c_void,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                buf.len(),
                &mut got,
            )
        };
        if ok == 0 {
            0
        } else {
            got
        }
    }

    fn read_usize(&self, addr: usize) -> Option<usize> {
        let mut b = [0u8; mem::size_of::<usize>()];
        if self.read(addr, &mut b) == b.len() {
            Some(usize::from_ne_bytes(b))
        } else {
            None
        }
    }

    /// NUL-terminated UTF-16 string at `addr`, bounded by `max` chars. Read in 256-byte
    /// chunks with a NUL early-exit: one big read fails outright when the string sits near
    /// an unmapped page boundary (probe-verified), chunked reads degrade gracefully.
    fn read_wstring(&self, addr: usize, max: usize) -> Option<String> {
        const CHUNK: usize = 256; // bytes; even -> units never straddle chunks
        let mut out: Vec<u16> = Vec::new();
        let mut a = addr;
        let mut remaining = max;
        while remaining > 0 {
            let want = CHUNK.min(remaining * 2);
            let mut buf = vec![0u8; want];
            let got = self.read(a, &mut buf);
            if got == 0 {
                break; // unmapped / denied: stop with what we have
            }
            let units: Vec<u16> = buf[..got]
                .chunks_exact(2)
                .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                .collect();
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            out.extend_from_slice(&units[..end]);
            if end < units.len() {
                break; // NUL found
            }
            if got < want {
                break; // short read = end of mapped region
            }
            a += got;
            remaining = remaining.saturating_sub(units.len());
        }
        if out.is_empty() {
            return None;
        }
        Some(String::from_utf16_lossy(&out))
    }
}

/// Environment block + current directory of one process (PEB read).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PebInfo {
    /// Current working directory (DosPath), None when unreadable.
    pub cwd: Option<String>,
    /// Environment entries as `KEY=*** strings, in block order.
    pub env: Vec<String>,
}

/// Resolve `NtQueryInformationProcess` from ntdll (same pattern as locks.rs).
fn nt_query_information_process()
-> Option<unsafe extern "system" fn(HANDLE, u32, *mut u8, u32, *mut u32) -> i32> {
    // SAFETY: ntdll is loaded in every process; GetModuleHandleA returns NULL when absent.
    let ntdll = unsafe { GetModuleHandleA(b"ntdll\0".as_ptr() as *const u8) };
    if ntdll.is_null() {
        return None;
    }
    // SAFETY: the name is a valid NUL-terminated ANSI string; the returned FARPROC is the
    // documented NtQueryInformationProcess entry point.
    let far =
        unsafe { GetProcAddress(ntdll, b"NtQueryInformationProcess\0".as_ptr() as *const u8) };
    Some(unsafe { mem::transmute(far?) })
}

const PROCESS_BASIC_INFORMATION: u32 = 0;
// KERNEL QUIRK (build 26100, probe-verified): exactly 48 bytes works (classic struct, Peb
// at +8). A 64-byte buffer gets an 8-byte length header PREPENDED (shifting every field),
// and 96+ are rejected with STATUS_INFO_LENGTH_MISMATCH. Use 48; never "fix" this.
const PBI_LEN: u32 = 48;
// x64 layout: ULONG Reserved1 (+pad), PebBaseAddress, ULONG Reserved2[2], pid, affinity.
const PBI_PEB_OFFSET: usize = 0x08;

/// PEB environment block + CWD for `pid`. None when the process cannot be opened or the
/// chain cannot be read (R6 degrade).
pub fn peb_info(pid: u32) -> Option<PebInfo> {
    let qip = nt_query_information_process()?;
    // SAFETY: OpenProcess with read rights; the handle is closed on every path below.
    let h: HANDLE = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return None;
    }
    let r = Reader { h };
    let mut pbi = [0u8; PBI_LEN as usize];
    let mut ret = 0u32;
    // SAFETY: pbi/ret are stack locals of the right sizes; the class is the documented
    // ProcessBasicInformation value.
    let status = unsafe { qip(h, PROCESS_BASIC_INFORMATION, pbi.as_mut_ptr(), PBI_LEN, &mut ret) };
    if status != 0 {
        // SAFETY: closing a handle we opened.
        unsafe { CloseHandle(h) };
        return None;
    }
    let peb =
        usize::from_ne_bytes(pbi[PBI_PEB_OFFSET..PBI_PEB_OFFSET + 8].try_into().unwrap());
    let out = (|| {
        let pp = r.read_usize(peb.checked_add(PEB_PROCESS_PARAMETERS)?)?;
        let env_ptr = r.read_usize(pp.checked_add(PP_ENVIRONMENT)?)?;
        let env = read_env_block(&r, env_ptr);
        let cwd = r
            .read_usize(pp.checked_add(PP_CWD_STRING)?)
            .and_then(|buf| r.read_wstring(buf, STRING_CAP));
        Some(PebInfo { cwd, env })
    })();
    // SAFETY: closing a handle we opened.
    unsafe { CloseHandle(h) };
    out
}

/// Parse the double-NUL-terminated UTF-16 environment block at `addr`. Read in 4 KB
/// chunks: one big read fails outright when the block sits near an unmapped page boundary
/// (probe-verified on cmd.exe children), while chunked reads degrade gracefully. 4096 is
/// even, so a UTF-16 unit never straddles two chunks.
fn read_env_block(r: &Reader, addr: usize) -> Vec<String> {
    const CHUNK: usize = 4096;
    let mut out = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    let mut a = addr;
    let mut read_total = 0usize;
    loop {
        let want = CHUNK.min(ENV_READ_BYTES.saturating_sub(read_total));
        if want == 0 {
            break;
        }
        let mut buf = vec![0u8; want];
        let got = r.read(a, &mut buf);
        if got == 0 {
            break; // unmapped / access denied: stop with what we have
        }
        read_total += got;
        for u in buf[..got]
            .chunks_exact(2)
            .map(|c| u16::from_ne_bytes([c[0], c[1]]))
        {
            if u == 0 {
                if cur.is_empty() {
                    return out; // double NUL = end of block
                }
                out.push(String::from_utf16_lossy(&cur));
                cur.clear();
                if out.len() >= ENV_ENTRY_CAP {
                    return out;
                }
            } else {
                cur.push(u);
            }
        }
        if got < want {
            break; // short read = end of the mapped region
        }
        a += got;
    }
    out
}

/// One loaded module (name + full path).
#[derive(Clone, Debug, PartialEq)]
pub struct ModuleInfo {
    pub name: String,
    pub path: String,
}

/// True when `path` exists AND is a directory. Used to flag dead PATH entries (6.3).
/// Any failure (bad path, access denied, gone) degrades to false (R6).
pub fn dir_exists(path: &str) -> bool {
    let mut wbuf: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: wbuf is a valid NUL-terminated wide string owned by this call.
    let attr = unsafe { GetFileAttributesW(wbuf.as_ptr()) };
    attr != INVALID_FILE_ATTRIBUTES && (attr & FILE_ATTRIBUTE_DIRECTORY) != 0
}

fn c_wstring(a: &[u16]) -> String {
    let end = a.iter().position(|&u| u == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..end])
}

/// Loaded modules of `pid` via the Toolhelp snapshot. Empty on failure (R6). The 32-bit
/// flag makes WOW64 targets enumerate their 32-bit modules too.
pub fn modules(pid: u32) -> Vec<ModuleInfo> {
    // SAFETY: snapshot handle closed below on every path; MODULEENTRY32W is zeroed and its
    // dwSize set before each call, per the documented protocol.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut me: MODULEENTRY32W = unsafe { mem::zeroed() };
    me.dwSize = mem::size_of::<MODULEENTRY32W>() as u32;
    // SAFETY: me is a valid zeroed MODULEENTRY32W with dwSize set.
    let mut ok = unsafe { Module32FirstW(snap, &mut me) } != 0;
    while ok && out.len() < 4096 {
        out.push(ModuleInfo {
            name: c_wstring(&me.szModule),
            path: c_wstring(&me.szExePath),
        });
        me.dwSize = mem::size_of::<MODULEENTRY32W>() as u32;
        // SAFETY: same buffer protocol, advanced to the next entry.
        ok = unsafe { Module32NextW(snap, &mut me) } != 0;
    }
    // SAFETY: closing the snapshot handle.
    unsafe { CloseHandle(snap) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-read: our own PEB must always be readable; the env block parses and CWD exists.
    #[test]
    fn peb_info_reads_self() {
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let info = peb_info(me).expect("self PEB readable");
        assert!(
            info.env.iter().any(|e| e.starts_with("ALLUSERSPROFILE=")),
            "env block parsed (first entries: {:?})",
            &info.env.iter().take(3).collect::<Vec<_>>()
        );
        assert!(info.cwd.is_some(), "cwd present");
        assert!(!info.cwd.clone().unwrap().is_empty());
    }

    /// Child read: a spawned process with a custom env var + working dir must expose both
    /// through the PEB, and its modules must enumerate. Fully hermetic (scratch dir, short-
    /// lived child, cleaned up).
    #[test]
    fn peb_info_reads_child_env_cwd_and_modules() {
        let dir = std::env::temp_dir().join(format!("ngtm_peb_child_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "ping -n 10 127.0.0.1 >nul"])
            .env("NGTM_PEB_PROBE", "hello_env")
            .current_dir(&dir)
            .spawn()
            .expect("spawn child");
        // Give the child a moment to build its PEB before reading.
        std::thread::sleep(std::time::Duration::from_millis(700));
        let info = peb_info(child.id()).expect("child PEB readable");
        assert!(
            info.env.iter().any(|e| e == "NGTM_PEB_PROBE=hello_env"),
            "custom env var visible in the child's PEB block"
        );
        let cwd = info.cwd.unwrap_or_default();
        let dir_name = dir.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(
            cwd.to_lowercase().contains(&dir_name),
            "cwd should be the spawn dir, got {cwd:?}"
        );
        let mods = modules(child.id());
        assert!(
            mods.iter().any(|m| m.name.eq_ignore_ascii_case("cmd.exe")),
            "cmd.exe in modules"
        );
        assert!(
            mods.iter().any(|m| m.name.eq_ignore_ascii_case("kernel32.dll")),
            "kernel32.dll in modules"
        );
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A bogus pid degrades to None/empty (R6), never panics.
    #[test]
    fn peb_info_degrades_on_bogus_pid() {
        assert!(peb_info(0x7FFFFFF0).is_none());
        assert!(modules(0x7FFFFFF0).is_empty());
    }

    /// dir_exists: a real directory yes; a bogus path no; a FILE (not dir) no.
    #[test]
    fn dir_exists_flags_directories_only() {
        let dir = std::env::temp_dir();
        assert!(dir_exists(&dir.to_string_lossy()), "temp dir exists");
        let bogus = dir.join("ngtm_no_such_dir_7f3a9");
        assert!(!dir_exists(&bogus.to_string_lossy()), "missing path is false");
        // The test binary's own exe is a file, not a directory.
        if let Ok(exe) = std::env::current_exe() {
            assert!(!dir_exists(&exe.to_string_lossy()), "a file is not a directory");
        }
    }

    /// Diagnostic probe (run with `cargo test -p ngtm-platform peb_offset_probe -- --ignored
    /// --nocapture`): scans the CURRENT process's PEB chain and prints every candidate
    /// pointer with a preview, so the Environment / CurrentDirectory offsets can be
    /// re-verified on a new OS build without guessing.
    #[test]
    #[ignore]
    fn peb_offset_probe() {
        unsafe {
            let Some(qip) = nt_query_information_process() else {
                eprintln!("[probe] no ntdll");
                return;
            };
            let h = windows_sys::Win32::System::Threading::GetCurrentProcess();
            // Size sweep: find a buffer length the kernel accepts for class 0.
            let mut chosen: Option<(u32, Vec<u8>, u32)> = None;
            for &len in &[48u32, 64, 96, 256, 1024] {
                let mut buf = vec![0u8; len as usize];
                let mut ret = 0u32;
                let st = qip(h, PROCESS_BASIC_INFORMATION, buf.as_mut_ptr(), len, &mut ret);
                eprintln!("[probe] sweep len={len} status={st:#x} ret={ret}");
                if st == 0 && chosen.is_none() {
                    chosen = Some((len, buf, ret));
                }
            }
            let Some((len, pbi, ret)) = chosen else {
                eprintln!("[probe] no accepted buffer length");
                return;
            };
            eprintln!("[probe] using len={len} pbi actual size={ret}");
            let peb =
                usize::from_ne_bytes(pbi[8..16].try_into().unwrap());
            let r = Reader { h };
            eprintln!("[probe] peb={peb:#x}");
            let printable = |s: &str| {
                let n = s.chars().count();
                n > 0 && s.chars().filter(|c| !c.is_control()).count() * 2 >= n
            };
            for pp_off in [0x10usize, 0x18, 0x20, 0x28] {
                let Some(pp) = r.read_usize(peb + pp_off) else { continue };
                if pp == 0 {
                    continue;
                }
                let mut hits = 0;
                for o in (0x000..0x500).step_by(8) {
                    let Some(p) = r.read_usize(pp + o) else { continue };
                    if p == 0 || p < 0x10000 {
                        continue;
                    }
                    let prev = r.read_wstring(p, 48).unwrap_or_default();
                    let prev2 = r.read_wstring(p + 0x10, 48).unwrap_or_default();
                    if printable(&prev) || printable(&prev2) {
                        hits += 1;
                        eprintln!(
                            "[probe] pp_off={pp_off:#x} o={o:#05x} p={p:#x} prev={prev:?} p+10={prev2:?}"
                        );
                    }
                }
                eprintln!("[probe] pp_off={pp_off:#x} pp={pp:#x} hits={hits}");
            }
        }
    }
}