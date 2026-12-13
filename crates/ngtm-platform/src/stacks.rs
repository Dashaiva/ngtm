//! On-demand stack snapshots for the Details Threads sub-tab (6.4b).
//!
//! dbghelp.dll is loaded **dynamically** (LoadLibraryW + GetProcAddress, cached for the
//! process lifetime) so the app carries no static dbghelp import at startup — the RAM
//! ceiling matters and dbghelp is only touched when someone asks for stacks. Symbol
//! resolution (Microsoft symbol server) is **off by default** ([`StackOptions::symbols`]);
//! without it frames show module+offset only. Everything degrades to empty/partial (R6):
//! a missing dbghelp, an access-denied thread, or a failed walk reports "no frames",
//! never an error.
//!
//! Signatures were verified against windows-sys 0.61 registry sources (build 26100):
//! StackWalk64/SymInitialize/SymFromAddr/SymCleanup (dbghelp), GetThreadContext +
//! CONTEXT/STACKFRAME64/SYMBOL_INFO (Diagnostics::Debug), psapi EnumProcessModulesEx/
//! GetModuleInformation/GetModuleBaseNameW (ProcessStatus), chunked ReadProcessMemory
//! (the 6.3 page-boundary rule: one big read crossing an unmapped page fails WHOLE).

use std::ffi::c_void;
use std::mem::{self, size_of};
use std::sync::OnceLock;

use windows_sys::core::PCSTR;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    ReadProcessMemory, GetThreadContext, SYMBOL_INFO, STACKFRAME64, CONTEXT, CONTEXT_ALL_AMD64,
    PFUNCTION_TABLE_ACCESS_ROUTINE64, PGET_MODULE_BASE_ROUTINE64, PREAD_PROCESS_MEMORY_ROUTINE64,
    PTRANSLATE_ADDRESS_ROUTINE64,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleBaseNameW, GetModuleInformation, MODULEINFO, LIST_MODULES_ALL,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

type StackWalk64Fn = unsafe extern "system" fn(
    u32,
    HANDLE,
    HANDLE,
    *mut STACKFRAME64,
    *mut c_void,
    PREAD_PROCESS_MEMORY_ROUTINE64,
    PFUNCTION_TABLE_ACCESS_ROUTINE64,
    PGET_MODULE_BASE_ROUTINE64,
    PTRANSLATE_ADDRESS_ROUTINE64,
) -> windows_sys::core::BOOL;
type SymInitializeFn =
    unsafe extern "system" fn(HANDLE, PCSTR, windows_sys::core::BOOL) -> windows_sys::core::BOOL;
type SymFromAddrFn =
    unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFO) -> windows_sys::core::BOOL;
type SymCleanupFn = unsafe extern "system" fn(HANDLE) -> windows_sys::core::BOOL;

/// The dynamically-loaded dbghelp entry points (all five must resolve; any miss = no
/// stack feature at all, R6).
struct Dbghelp {
    stack_walk: StackWalk64Fn,
    sym_init: SymInitializeFn,
    sym_from_addr: SymFromAddrFn,
    sym_cleanup: SymCleanupFn,
}

static DBGHELP: OnceLock<Option<Dbghelp>> = OnceLock::new();

fn dbghelp() -> Option<&'static Dbghelp> {
    DBGHELP.get_or_init(|| {
        // SAFETY: the module name is a static NUL-terminated wide string; the handles/
        // pointers below are only used while the module stays loaded (we never free it —
        // process lifetime).
        unsafe {
            let name: Vec<u16> = "dbghelp.dll".encode_utf16().chain([0u16]).collect();
            let h = LoadLibraryW(name.as_ptr());
            if h.is_null() {
                return None;
            }
            let grab = |n: &[u8]| GetProcAddress(h, n.as_ptr() as PCSTR);
            // SAFETY: the casts match the documented dbghelp export signatures (verified
            // against windows-sys 0.61 sources).
            Some(Dbghelp {
                stack_walk: mem::transmute(grab(b"StackWalk64\0")?),
                sym_init: mem::transmute(grab(b"SymInitialize\0")?),
                sym_from_addr: mem::transmute(grab(b"SymFromAddr\0")?),
                sym_cleanup: mem::transmute(grab(b"SymCleanup\0")?),
            })
        }
    })
    .as_ref()
}

/// Chunked remote read: the 6.3 page-boundary rule says one big ReadProcessMemory that
/// crosses an unmapped boundary fails WHOLE, so read in 4 KB pieces and stop early on
/// the first failure (dbghelp then ends the walk gracefully).
unsafe extern "system" fn read_target_memory(
    hprocess: HANDLE,
    addr: u64,
    buf: *mut c_void,
    size: u32,
    bytes_read: *mut u32,
) -> windows_sys::core::BOOL {
    let mut done = 0u32;
    while done < size {
        let want = (size - done).min(4096);
        let mut got = 0usize;
        let ok = ReadProcessMemory(
            hprocess,
            (addr + done as u64) as *const c_void,
            (buf as *mut u8).add(done as usize) as *mut c_void,
            want as usize,
            &mut got,
        );
        if ok == 0 || got == 0 {
            break;
        }
        done += got as u32;
    }
    if !bytes_read.is_null() {
        *bytes_read = done;
    }
    if done == size {
        1
    } else {
        0
    }
}

/// IMAGE_FILE_MACHINE_AMD64 (x64-only feature; the walk bails on other arches).
const MACHINE_AMD64: u32 = 0x8664;
/// dbghelp ADDRESS64 Mode: AddrModeFlat.
const ADDR_MODE_FLAT: i32 = 3;

/// How to capture one thread's stack.
#[derive(Clone, Debug)]
pub struct StackOptions {
    /// Resolve symbols from the Microsoft symbol server (OFF by default — remote
    /// downloads are opt-in; needs a cache dir, [`default_cache_dir`] when None).
    pub symbols: bool,
    /// Symbol cache dir override; None = [`default_cache_dir`].
    pub cache_dir: Option<String>,
    /// Frame cap, clamped to 1..=256 (default 32).
    pub max_frames: u32,
}

impl Default for StackOptions {
    fn default() -> Self {
        Self {
            symbols: false,
            cache_dir: None,
            max_frames: 32,
        }
    }
}

/// One stack frame: instruction pointer + best-effort attribution.
#[derive(Clone, Debug, PartialEq)]
pub struct StackFrame {
    pub ip: u64,
    /// Containing module name when the psapi module list resolves it.
    pub module: Option<String>,
    /// `ip - module base` (0 when no module matched).
    pub offset: u64,
    /// Symbol name when [`StackOptions::symbols`] resolved it.
    pub symbol: Option<String>,
}

/// Default symbol cache dir: `%LOCALAPPDATA%\NGTM\symbols` (temp fallback).
pub fn default_cache_dir() -> String {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| {
            std::path::Path::new(&d)
                .join("NGTM")
                .join("symbols")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("ngtm-symbols")
                .to_string_lossy()
                .into_owned()
        })
}

/// Capture one thread's call stack (suspend → context → StackWalk64 → resume). Empty on
/// any failure (R6). Symbols stay unresolved unless [`StackOptions::symbols`].
pub fn thread_stack(pid: u32, tid: u32, opts: &StackOptions) -> Vec<StackFrame> {
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (pid, tid, opts);
        return Vec::new();
    }
    #[cfg(target_arch = "x86_64")]
    {
        let Some(dbg) = dbghelp() else {
            return Vec::new();
        };
        // SAFETY: query+vm-read on the target; both handles closed on every path below.
        let hproc = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if hproc.is_null() || hproc == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        // SAFETY: context+suspend+query rights on the target thread.
        let hthread = unsafe {
            OpenThread(
                THREAD_GET_CONTEXT | THREAD_SUSPEND_RESUME | THREAD_QUERY_INFORMATION,
                0,
                tid,
            )
        };
        if hthread.is_null() || hthread == INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(hproc) };
            return Vec::new();
        }
        // SAFETY: the target thread is suspended for the walk and resumed on EVERY path
        // (including a failed GetThreadContext); the context buffer is zeroed + sized.
        let ips = unsafe {
            SuspendThread(hthread);
            let mut ctx: CONTEXT = mem::zeroed();
            ctx.ContextFlags = CONTEXT_ALL_AMD64;
            let ips = if GetThreadContext(hthread, &mut ctx) != 0 {
                walk(dbg, hproc, hthread, &mut ctx, opts.max_frames)
            } else {
                Vec::new()
            };
            ResumeThread(hthread);
            ips
        };
        unsafe { CloseHandle(hthread) };
        let mut frames: Vec<StackFrame> = ips
            .into_iter()
            .map(|ip| StackFrame {
                ip,
                module: None,
                offset: 0,
                symbol: None,
            })
            .collect();
        if opts.symbols {
            // SAFETY: hproc is still open; dbghelp manages its own symbol state.
            unsafe { resolve_symbols(dbg, hproc, opts, &mut frames) };
        }
        let mods = module_map(hproc);
        unsafe { CloseHandle(hproc) };
        for f in frames.iter_mut() {
            if let Some((base, _size, name)) = mods
                .iter()
                .find(|(b, s, _)| f.ip >= *b && f.ip < b.saturating_add(*s))
            {
                f.module = Some(name.clone());
                f.offset = f.ip.saturating_sub(*base);
            }
        }
        frames
    }
}

/// The StackWalk64 loop: seed the frame from the context's RIP/RSP/RBP, walk until the
/// cap, a failure, or a null IP.
#[cfg(target_arch = "x86_64")]
unsafe fn walk(
    dbg: &Dbghelp,
    hproc: HANDLE,
    hthread: HANDLE,
    ctx: &mut CONTEXT,
    max: u32,
) -> Vec<u64> {
    // SAFETY: STACKFRAME64 zeroed before use; context pointer valid for the call.
    let mut frame: STACKFRAME64 = unsafe { mem::zeroed() };
    frame.AddrPC.Offset = ctx.Rip;
    frame.AddrPC.Mode = ADDR_MODE_FLAT;
    frame.AddrStack.Offset = ctx.Rsp;
    frame.AddrStack.Mode = ADDR_MODE_FLAT;
    frame.AddrFrame.Offset = ctx.Rbp;
    frame.AddrFrame.Mode = ADDR_MODE_FLAT;
    let mut ips = Vec::new();
    let max = (max as usize).clamp(1, 256);
    while ips.len() < max {
        // SAFETY: NULL function-table/module-base/translate routines = a pure context
        // walk (no symbol machinery); the read routine is the chunked one above.
        let ok = unsafe {
            (dbg.stack_walk)(
                MACHINE_AMD64,
                hproc,
                hthread,
                &mut frame,
                ctx as *mut CONTEXT as *mut c_void,
                Some(read_target_memory),
                None,
                None,
                None,
            )
        };
        if ok == 0 {
            break;
        }
        let ip = frame.AddrPC.Offset;
        if ip == 0 {
            break;
        }
        ips.push(ip);
    }
    ips
}

/// Opt-in symbol resolution: SymInitialize with the SRV cache path, then SymFromAddr per
/// frame. Any failure leaves the frames module+offset only (R6).
#[cfg(target_arch = "x86_64")]
unsafe fn resolve_symbols(
    dbg: &Dbghelp,
    hproc: HANDLE,
    opts: &StackOptions,
    frames: &mut [StackFrame],
) {
    let cache = opts
        .cache_dir
        .clone()
        .unwrap_or_else(default_cache_dir);
    let _ = std::fs::create_dir_all(&cache);
    let path = format!("SRV*{cache}*https://msdl.microsoft.com/download/symbols");
    let cpath: Vec<u8> = path.bytes().chain([0u8]).collect();
    // SAFETY: cpath is a NUL-terminated ANSI buffer owned by this call; the symbol buffer
    // below is sized SizeOfStruct + NameLen.
    if unsafe { (dbg.sym_init)(hproc, cpath.as_ptr(), 1) } == 0 {
        return;
    }
    const NAME_CAP: usize = 512;
    let mut buf = vec![0u8; size_of::<SYMBOL_INFO>() + NAME_CAP];
    let si = buf.as_mut_ptr() as *mut SYMBOL_INFO;
    unsafe {
        (*si).SizeOfStruct = size_of::<SYMBOL_INFO>() as u32;
        (*si).MaxNameLen = NAME_CAP as u32;
    }
    let mut disp = 0u64;
    for f in frames.iter_mut() {
        // SAFETY: si points at the sized buffer; dbghelp writes at most MaxNameLen bytes.
        if unsafe { (dbg.sym_from_addr)(hproc, f.ip, &mut disp, si) } != 0 {
            let n = ((*si).NameLen as usize).min(NAME_CAP);
            if n > 0 {
                // SAFETY: the name bytes live inside the buffer we own.
                let bytes = unsafe { std::slice::from_raw_parts((*si).Name.as_ptr() as *const u8, n) };
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(n);
                if let Ok(s) = String::from_utf8(bytes[..end].to_vec()) {
                    if !s.is_empty() {
                        f.symbol = Some(s);
                    }
                }
            }
        }
    }
    // SAFETY: hproc still open; cleanup releases dbghelp's per-process state.
    unsafe { (dbg.sym_cleanup)(hproc) };
}

/// (base, size, name) for every module of the target, via psapi. Empty on any failure.
#[cfg(target_arch = "x86_64")]
fn module_map(hproc: HANDLE) -> Vec<(u64, u64, String)> {
    const MAX_MODULES: usize = 1024;
    let mut bases: Vec<*mut c_void> = vec![std::ptr::null_mut(); MAX_MODULES];
    let mut cb = 0u32;
    // SAFETY: buffers owned here, sized before the calls.
    let ok = unsafe {
        EnumProcessModulesEx(
            hproc,
            bases.as_mut_ptr() as *mut *mut c_void,
            (MAX_MODULES * size_of::<*mut c_void>()) as u32,
            &mut cb,
            LIST_MODULES_ALL,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let n = (cb as usize / size_of::<*mut c_void>()).min(bases.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let base = bases[i];
        if base.is_null() {
            continue;
        }
        let mut info: MODULEINFO = unsafe { mem::zeroed() };
        // SAFETY: info sized via size_of before the call.
        if unsafe { GetModuleInformation(hproc, base, &mut info, size_of::<MODULEINFO>() as u32) }
            == 0
        {
            continue;
        }
        let mut name_buf = [0u16; 260];
        let len = unsafe { GetModuleBaseNameW(hproc, base, name_buf.as_mut_ptr(), 260) };
        let end = name_buf[..len as usize]
            .iter()
            .position(|&u| u == 0)
            .unwrap_or(len as usize);
        out.push((
            info.lpBaseOfDll as u64,
            info.SizeOfImage as u64,
            String::from_utf16_lossy(&name_buf[..end]),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Symbols are off by default (roadmap: remote symbol server is opt-in).
    #[test]
    fn symbols_default_off() {
        let o = StackOptions::default();
        assert!(!o.symbols);
        assert_eq!(o.max_frames, 32);
        assert!(!default_cache_dir().is_empty());
    }

    /// Hermetic: a parked sibling thread of OUR process walks with frames (no external
    /// process needed; the thread parks on a channel recv).
    #[test]
    fn stack_walks_a_parked_sibling_thread() {
        let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let h = std::thread::spawn(move || {
            let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            let _ = tid_tx.send(tid);
            let _ = gate_rx.recv();
        });
        let tid = tid_rx.recv().expect("tid");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let frames = thread_stack(std::process::id(), tid, &StackOptions::default());
        assert!(
            !frames.is_empty(),
            "a parked thread must yield frames (dbghelp present on every Windows)"
        );
        assert!(frames[0].ip != 0, "first frame ip must be non-zero");
        drop(gate_tx); // let the sibling finish
        let _ = h.join();
    }

    /// Bogus pid/tid degrade to empty (R6).
    #[test]
    fn bogus_target_degrades_to_empty() {
        assert!(thread_stack(0x7FFFFFF0, 0, &StackOptions::default()).is_empty());
        assert!(thread_stack(std::process::id(), 0x7FFFFFF0, &StackOptions::default()).is_empty());
    }
}