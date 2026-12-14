//! 8.2 Live per-file disk paths — the on-demand elevated ETW worker behind the
//! "Disk Activity" panel.
//!
//! Mirrors `net_worker.rs` exactly (owner-approved 2.c4 pattern): enabling spawns
//! `ngtm --disk-worker <outfile> <parent-pid> [stopflag]` through `runas` on a
//! background thread; the child runs one real-time ETW session with BOTH
//! `Microsoft-Windows-Kernel-File` and `Microsoft-Windows-Kernel-Disk` enabled,
//! aggregates per-(pid, path) IO, and appends `FILEIO` lines ~1 Hz; the parent tails
//! the file and turns windows into [`DiskUpdate::Files`] for the UI.
//!
//! Provider GUIDs verified on the target machine via `logman query providers`
//! (2026-12-13): Kernel-File `{EDD08927-9CC4-4E65-B970-C2560FB5C289}`, Kernel-Disk
//! `{C7BDE69A-E1E0-4177-B6EF-283AD1525271}`.
//!
//! **R3 caveat (payload layout):** the Kernel-File event payload is undocumented.
//! The field map used here (pid u32 LE @0, byte count u32 LE @4, UTF-16Z path @8)
//! is community-reported and NOT yet verified against a live elevated session —
//! exactly how 4.1 shipped Kernel-Network. The child fires an actionable
//! `DISKERR` status line when events arrive but none match the id map, so the
//! first real run is the empirical decode.
//!
//! Lifecycle guarantees (identical to net_worker): orphan safety via parent
//! liveness poll, graceful stop via stop-flag file (a hard-killed real-time
//! consumer can wedge the kernel provider machine-wide), R6/R7 error surfacing,
//! nothing on the sampling tick.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject};

const ERROR_ALREADY_EXISTS: u32 = 183;

/// Microsoft-Windows-Kernel-File (verified via `logman query providers`, 2026-12-13).
pub const KERNEL_FILE: GUID = GUID {
    data1: 0xEDD08927,
    data2: 0x9CC4,
    data3: 0x4E65,
    data4: [0xB9, 0x70, 0xC2, 0x56, 0x0F, 0xB5, 0xC2, 0x89],
};
/// Microsoft-Windows-Kernel-Disk (verified via `logman query providers`, 2026-12-13).
pub const KERNEL_DISK: GUID = GUID {
    data1: 0xC7BDE69A,
    data2: 0xE1E0,
    data3: 0x4177,
    data4: [0xB6, 0xEF, 0x28, 0x3A, 0xD1, 0x52, 0x52, 0x71],
};

/// Kernel-File event ids treated as file IO (community map, R3: re-derive on the
/// first live run if the numbers do not track reality). 10/11/12/13 = read-ish
/// operations, 20/21/22 = write-ish across the File Kernel Trace operation sets.
pub const FILE_READ_IDS: [u16; 4] = [10, 11, 12, 13];
pub const FILE_WRITE_IDS: [u16; 4] = [20, 21, 22, 23];

/// Classify a Kernel-File event id: `Some(true)` = write, `Some(false)` = read,
/// `None` = not aggregated.
#[inline]
pub fn classify_file_event(id: u16) -> Option<bool> {
    if FILE_READ_IDS.contains(&id) {
        Some(false)
    } else if FILE_WRITE_IDS.contains(&id) {
        Some(true)
    } else {
        None
    }
}

/// Decode one Kernel-File payload: `(pid, byte_count)` — pid u32 LE @0, bytes u32 LE
/// @4 (R3 layout). `None` when too short or pid 0 (R6: skip, never fatal).
pub fn decode_file_payload(payload: &[u8]) -> Option<(u32, u64)> {
    if payload.len() < 8 {
        return None;
    }
    let pid = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let bytes =
        u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as u64;
    if pid == 0 {
        return None;
    }
    Some((pid, bytes))
}

/// Extract a NUL-terminated UTF-16 path from the payload tail (R3: offset 8).
/// Returns `None` when absent/malformed — callers fall back to "<unknown>".
pub fn decode_file_path(payload: &[u8]) -> Option<String> {
    if payload.len() <= 8 {
        return None;
    }
    let tail = &payload[8..];
    // UTF-16LE: find the first NUL code unit pair.
    let mut units = 0usize;
    while units + 1 < tail.len() {
        if tail[units] == 0 && tail[units + 1] == 0 {
            break;
        }
        units += 2;
    }
    let bytes = &tail[..units.min(tail.len() & !1)];
    let u16s: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    let s = String::from_utf16_lossy(&u16s);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// One child output line: `FILEIO <pid> <read_bytes> <write_bytes> <path>`
/// (per-window deltas; path is the remainder, spaces included) or `DISKERR <msg>`.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerLine {
    FileIo(u32, u64, u64, String),
    Status(String),
}

/// Parse one output line. Unknown/garbage lines are `None` (lenient stream).
pub fn parse_worker_line(line: &str) -> Option<WorkerLine> {
    let mut it = line.splitn(5, ' ');
    match it.next()? {
        "FILEIO" => {
            let pid = it.next()?.parse().ok()?;
            let read = it.next()?.parse().ok()?;
            let write = it.next()?.parse().ok()?;
            let path = it.next()?.to_string();
            if path.is_empty() {
                None
            } else {
                Some(WorkerLine::FileIo(pid, read, write, path))
            }
        }
        "DISKERR" => {
            let msg = line["DISKERR".len()..].trim().to_string();
            if msg.is_empty() {
                None
            } else {
                Some(WorkerLine::Status(msg))
            }
        }
        _ => None,
    }
}

/// Update sent to the UI by the tail thread: per-(pid, path) read/write byte
/// deltas for the last window, or a human-readable status line.
#[derive(Debug, Clone)]
pub enum DiskUpdate {
    Files(Vec<(u32, String, u64, u64)>),
    Status(String),
}

/// Aggregate FILEIO deltas into per-(pid, path) window totals.
pub fn aggregate_window(lines: &mut Vec<(u32, String, u64, u64)>, pid: u32, path: &str, read: u64, write: u64) {
    if let Some(e) = lines.iter_mut().find(|e| e.0 == pid && e.1 == path) {
        e.2 += read;
        e.3 += write;
    } else {
        lines.push((pid, path.to_string(), read, write));
    }
}

// ---------------------------------------------------------------------------
// Parent side: spawn (UAC), tail, stop — mirrors net_worker one-for-one.
// ---------------------------------------------------------------------------

pub struct LaunchedWorker {
    pub child: usize,
    pub stop: std::sync::Arc<AtomicBool>,
    pub rx: Receiver<DiskUpdate>,
    pub join: std::thread::JoinHandle<()>,
}

pub enum LaunchResult {
    Ok(LaunchedWorker),
    Err(String),
}

pub struct DiskWorker {
    pub child: HANDLE,
    pub outfile: PathBuf,
    pub rx: Receiver<DiskUpdate>,
    pub launch_rx: Option<Receiver<LaunchResult>>,
    stop: std::sync::Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

/// The child command line (pure, for tests).
pub fn disk_worker_command(exe: &Path, outfile: &Path, parent_pid: u32) -> String {
    // Audit C3: escaper-wrapped arguments (see net_worker_command).
    format!(
        "{} --disk-worker {} {parent_pid}",
        crate::launch::arg_quote(&exe.display().to_string()),
        crate::launch::arg_quote(&outfile.display().to_string())
    )
}

pub fn disk_outfile_path() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ngtm-disk-{}-{id}.txt", std::process::id()))
}

/// Build a DiskWorker WITHOUT spawning anything — hermetic tests only.
#[doc(hidden)]
pub fn disk_worker_for_test() -> (DiskWorker, Sender<DiskUpdate>) {
    let (tx, rx) = mpsc::channel();
    let w = DiskWorker {
        child: std::ptr::null_mut(),
        outfile: std::env::temp_dir().join(format!("ngtm-disk-test-{}.txt", std::process::id())),
        rx,
        launch_rx: None,
        stop: std::sync::Arc::new(AtomicBool::new(false)),
        join: None,
    };
    (w, tx)
}

/// Spawn the elevated disk-worker child + tail thread (background launch; see
/// [`ngtm_platform::net_worker::start_net_worker`] for why the shell call must not
/// run inline). The worker is *pending* (null child, `launch_rx` Some) until the
/// background launch resolves.
pub fn start_disk_worker() -> Result<DiskWorker, String> {
    let exe = std::env::current_exe()
        .map_err(|_| "Disk activity unavailable: the app path cannot be resolved.".to_string())?;
    let outfile = disk_outfile_path();
    File::create(&outfile).map_err(|e| format!("Cannot create the disk data file: {e}"))?;
    let stopflag = outfile.with_extension("stop");
    let params = format!(
        "--disk-worker {} {} {}",
        crate::launch::arg_quote(&outfile.display().to_string()),
        std::process::id(),
        crate::launch::arg_quote(&stopflag.display().to_string())
    );
    let exe_s = exe.display().to_string();
    // Audit M1 (mirrors net_worker): ONE stop flag shared by the worker and the launch
    // thread — cancelling a pending launch aborts it cleanly (late child closed, no tail).
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let launch_stop = std::sync::Arc::clone(&stop);
    let (tx, launch_rx) = mpsc::channel::<LaunchResult>();
    let launch_outfile = outfile.clone();
    let launch = std::thread::Builder::new()
        .name("ngtm-disk-launch".into())
        .spawn(move || {
            let child = match crate::launch::launch_runas(&exe_s, &params) {
                Ok(c) if !c.is_null() => c,
                Ok(_) => {
                    let _ = tx.send(LaunchResult::Err(
                        "The elevated launch completed without a process handle to observe.".to_string(),
                    ));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(LaunchResult::Err(e));
                    return;
                }
            };
            // Audit M1: stop() fired while the dialog was up — abandon the launch.
            if launch_stop.load(Ordering::Relaxed) {
                // SAFETY: the handle came from this thread's shell call; nothing else owns it.
                unsafe { CloseHandle(child) };
                return;
            }
            let stop = launch_stop;
            let (tail_tx, tail_rx) = mpsc::channel::<DiskUpdate>();
            let tail_outfile = launch_outfile;
            let tail_stop = std::sync::Arc::clone(&stop);
            let join = match std::thread::Builder::new()
                .name("ngtm-disk-tail".into())
                .spawn(move || tail_worker_file(&tail_outfile, &tail_stop, tail_tx))
            {
                Ok(j) => j,
                Err(e) => {
                    unsafe { CloseHandle(child) };
                    let _ = tx.send(LaunchResult::Err(format!(
                        "Cannot start the disk tail thread: {e}"
                    )));
                    return;
                }
            };
            let _ = tx.send(LaunchResult::Ok(LaunchedWorker {
                child: child as usize,
                stop,
                rx: tail_rx,
                join,
            }));
        });
    let launch = launch.map_err(|e| {
        let _ = std::fs::remove_file(&outfile);
        format!("Cannot start the disk launch thread: {e}")
    })?;
    drop(launch);
    let (dead_tx, dead_rx) = mpsc::channel::<DiskUpdate>();
    drop(dead_tx);
    Ok(DiskWorker {
        child: std::ptr::null_mut(),
        outfile,
        rx: dead_rx,
        launch_rx: Some(launch_rx),
        stop,
        join: None,
    })
}

/// Tail the child's output file: parse FILEIO lines into ~1 Hz window snapshots.
fn tail_worker_file(outfile: &Path, stop: &std::sync::Arc<AtomicBool>, tx: Sender<DiskUpdate>) {
    let mut file = None;
    for _ in 0..120 {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match File::open(outfile) {
            Ok(f) => {
                file = Some(f);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    let Some(mut file) = file else {
        let _ = tx.send(DiskUpdate::Status(
            "disk worker: the data file never became readable; close and reopen the panel".to_string(),
        ));
        return;
    };
    let _ = file.seek(SeekFrom::Start(0));
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    // Audit m2: the old Vec + linear aggregate_window scan was O(N^2) per second —
    // hash the window instead (same (pid, path) merge semantics).
    let mut window: HashMap<(u32, String), (u64, u64)> = HashMap::new();
    let mut last_flush = Instant::now();
    let tick = Duration::from_millis(250);
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {}
            Ok(_) => {
                match parse_worker_line(line.trim()) {
                    Some(WorkerLine::FileIo(pid, r, w, path)) => {
                        let e = window.entry((pid, path)).or_insert((0, 0));
                        e.0 = e.0.saturating_add(r);
                        e.1 = e.1.saturating_add(w);
                    }
                    Some(WorkerLine::Status(m)) => {
                        if tx.send(DiskUpdate::Status(m)).is_err() {
                            return;
                        }
                    }
                    None => {}
                }
                continue;
            }
            Err(_) => {
                let _ = tx.send(DiskUpdate::Status(
                    "disk worker: lost its data stream (file unreadable)".to_string(),
                ));
                return;
            }
        }
        if last_flush.elapsed() >= Duration::from_secs(1) && !window.is_empty() {
            let snap: Vec<(u32, String, u64, u64)> = window
                .iter()
                .map(|((pid, path), (r, w))| (*pid, path.clone(), *r, *w))
                .collect();
            window.clear();
            last_flush = Instant::now();
            if tx.send(DiskUpdate::Files(snap)).is_err() {
                return;
            }
        }
        std::thread::sleep(tick);
    }
}

/// True when the tail thread has finished while the worker is still running.
pub fn disk_tail_finished(worker: &DiskWorker) -> bool {
    worker.join.as_ref().map(|h| h.is_finished()).unwrap_or(false)
}

impl DiskWorker {
    /// Fill in the pieces delivered by the background launch.
    pub fn adopt_launched(&mut self, lw: LaunchedWorker) {
        // SAFETY: the handle value came from this process's shell call.
        self.child = lw.child as HANDLE;
        self.rx = lw.rx;
        self.join = Some(lw.join);
        self.stop = lw.stop;
        self.launch_rx = None;
    }
}

/// Stop the worker (audit C1 — the old version leaked the elevated ETW child AND the
/// tail thread every time the panel closed): set the shared stop flag, drop the stop-flag
/// file (the child unwinds its ETW session itself — graceful, never hard-kill first),
/// then on a DETACHED thread wait for the child (bounded, TerminateProcess only on
/// timeout), join the tail, and only then remove the temp files. A pending launch gets
/// the flag file + shared abort (the launch thread closes a late child).
pub fn stop_disk_worker(mut worker: DiskWorker) {
    worker.stop.store(true, Ordering::Relaxed);
    let flag = worker.outfile.with_extension("stop");
    if worker.launch_rx.take().is_some() {
        // Pending: the shared stop flag aborts the launch thread; the flag file covers an
        // already-spawned child.
        let _ = std::fs::write(&flag, b"");
        let _ = std::fs::remove_file(&worker.outfile);
        return;
    }
    if !worker.child.is_null() {
        let _ = std::fs::write(&flag, b"");
    }
    let child = worker.child;
    let join = worker.join.take();
    worker.child = std::ptr::null_mut();
    let outfile = worker.outfile.clone();
    // HANDLE is not Send: the raw value crosses as usize (same trick as LaunchedWorker).
    let child_raw = child as usize;
    std::thread::spawn(move || {
        if child_raw != 0 {
            let child = child_raw as HANDLE;
            // SAFETY: bounded wait on our own child handle; terminate only on timeout.
            let exited = unsafe { WaitForSingleObject(child, 3000) } == WAIT_OBJECT_0;
            if !exited {
                unsafe {
                    TerminateProcess(child, 0);
                    WaitForSingleObject(child, 1000);
                }
            }
            unsafe { CloseHandle(child) };
        }
        if let Some(j) = join {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&outfile);
        let _ = std::fs::remove_file(&flag);
    });
}

/// True when the child has exited (null child = pending launch, never "exited").
pub fn disk_worker_exited(worker: &DiskWorker) -> bool {
    if worker.child.is_null() {
        return false;
    }
    // SAFETY: the handle came from this process's shell call.
    unsafe { WaitForSingleObject(worker.child, 0) == WAIT_OBJECT_0 }
}

// ---------------------------------------------------------------------------
// Child side: the elevated collector (`ngtm --disk-worker <outfile> <parent-pid> [stopflag]`)
// ---------------------------------------------------------------------------

fn file_map() -> &'static Mutex<HashMap<(u32, String), (u64, u64)>> {
    static M: OnceLock<Mutex<HashMap<(u32, String), (u64, u64)>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn raw_count() -> &'static AtomicU64 {
    static C: AtomicU64 = AtomicU64::new(0);
    &C
}

unsafe extern "system" fn record_callback(rec: *mut EVENT_RECORD) {
    if rec.is_null() {
        return;
    }
    let r = unsafe { &*rec };
    let h = &r.EventHeader;
    // Audit C3: only Kernel-File events carry the (pid, bytes, UTF-16 path) layout —
    // KERNEL_DISK events have a different payload and no path; feeding them to the
    // decoder corrupted Disk Activity rows.
    if !guid_eq(&h.ProviderId, &KERNEL_FILE) {
        return;
    }
    // Audit C3: classify BEFORE touching UserData — no per-event Vec<u8> copy on the
    // system-wide firehose (borrow the slice; non-matching ids cost nothing).
    let Some(is_write) = classify_file_event(h.EventDescriptor.Id) else {
        return;
    };
    let len = r.UserDataLength as usize;
    if len == 0 || r.UserData.is_null() {
        return;
    }
    raw_count().fetch_add(1, Ordering::Relaxed);
    // Sanity cap: file-event payloads are tiny; the cap only guards a corrupt length.
    let n = len.min(8192);
    let payload = unsafe { std::slice::from_raw_parts(r.UserData as *const u8, n) };
    let Some((pid, bytes)) = decode_file_payload(payload) else {
        return;
    };
    let path = decode_file_path(payload).unwrap_or_else(|| "<unknown>".to_string());
    let mut map = file_map().lock().unwrap_or_else(|e| e.into_inner());
    let e = map.entry((pid, path)).or_insert((0, 0));
    if is_write {
        e.1 += bytes;
    } else {
        e.0 += bytes;
    }
}

/// The elevated child body: one real-time session, Kernel-File + Kernel-Disk
/// enabled, `FILEIO` deltas streamed ~1 Hz. Returns the process exit code.
pub fn run_disk_worker_child(
    outfile: &Path,
    parent_pid: u32,
    limit: Option<Duration>,
    stopflag: Option<&Path>,
) -> i32 {
    let started = Instant::now();

    // -- 0. Parent liveness handle (audit M1: opened ONCE with SYNCHRONIZE and polled).
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let parent_h = unsafe { OpenProcess(SYNCHRONIZE, 0, parent_pid) };

    // -- 1. Start a dedicated real-time session (net_worker's proven recipe) -----
    // Audit m3: a #[repr(C)] stack struct guarantees EVENT_TRACE_PROPERTIES alignment
    // (the old Vec<u8> cast relied on allocator luck) and drops the heap buffer.
    #[repr(C)]
    struct TraceBuf {
        props: EVENT_TRACE_PROPERTIES,
        name: [u16; 64],
    }
    let mut start_err = 0u32;
    let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
    let mut tbuf: Option<TraceBuf> = None;
    for attempt in 0..5 {
        let name = format!("NGTM-Disk-{parent_pid}-{attempt}");
        let mut b = TraceBuf {
            props: unsafe { std::mem::zeroed() },
            name: [0u16; 64],
        };
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        for (i, ch) in name_w.iter().enumerate().take(64) {
            b.name[i] = *ch;
        }
        let name_off = (&b.name as *const u16 as usize) - (&b as *const TraceBuf as usize);
        b.props.Wnode.BufferSize = std::mem::size_of::<TraceBuf>() as u32;
        b.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        b.props.Wnode.ClientContext = 1;
        b.props.BufferSize = 64;
        b.props.MinimumBuffers = 8;
        b.props.MaximumBuffers = 64;
        b.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        b.props.LoggerNameOffset = name_off as u32;
        b.props.LogFileNameOffset = 0;
        let err = unsafe { StartTraceW(&mut handle, b.name.as_ptr(), &mut b.props) };
        start_err = err;
        if err == 0 || err != ERROR_ALREADY_EXISTS {
            tbuf = Some(b);
            break;
        }
    }
    let Some(mut tbuf) = tbuf else {
        let _ = append_line(outfile, &format!("DISKERR session start failed (error {start_err})"));
        return 1;
    };
    let name_ptr = tbuf.name.as_ptr() as *const u16;

    // -- 2. Enable BOTH providers --------------------------------------------------
    for guid in [&KERNEL_FILE, &KERNEL_DISK] {
        let err =
            unsafe { EnableTraceEx2(handle, guid, 1, 5, u64::MAX, 0, 5000, std::ptr::null()) };
        if err != 0 {
            let _ = append_line(outfile, &format!("DISKERR provider enable failed (error {err})"));
            unsafe {
                StopTraceW(handle, name_ptr, &mut tbuf.props);
            }
            return 1;
        }
    }

    // -- 3. Attach the real-time consumer -------------------------------------------
    let mut lf: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    lf.LoggerName = name_ptr as *mut u16;
    lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    lf.Anonymous2.EventRecordCallback = Some(record_callback);
    let consumer = unsafe { OpenTraceW(&mut lf) };
    // Audit C2: OpenTraceW fails with INVALID_PROCESSTRACE_HANDLE (u64::MAX), not 0.
    if consumer.Value == u64::MAX {
        let _ = append_line(outfile, "DISKERR real-time consumer attach failed");
        unsafe {
            StopTraceW(handle, name_ptr, &mut tbuf.props);
        }
        return 1;
    }
    let expected_exit = std::sync::Arc::new(AtomicBool::new(false));
    let trace_thread = std::thread::spawn({
        let outfile = outfile.to_path_buf();
        let expected_exit = std::sync::Arc::clone(&expected_exit);
        move || {
            let mut h = [consumer];
            let rc = unsafe { ProcessTrace(h.as_mut_ptr(), 1, std::ptr::null(), std::ptr::null()) };
            if !expected_exit.load(Ordering::Relaxed) {
                let _ = append_line(&outfile, &format!("DISKERR consumer stopped early (rc {rc})"));
            }
        }
    });

    // -- 4. Stream per-(pid, path) window deltas ~1 Hz ------------------------------
    let mut last_write = Instant::now() - Duration::from_secs(1);
    let mut warned = false;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(limit) = limit {
            if started.elapsed() >= limit {
                break;
            }
        }
        // Orphan safety (audit M1): poll the parent handle opened at startup.
        if parent_h.is_null() || unsafe { WaitForSingleObject(parent_h, 0) } == WAIT_OBJECT_0 {
            break;
        }
        if let Some(flag) = stopflag {
            if flag.exists() {
                break;
            }
        }
        if last_write.elapsed() >= Duration::from_secs(1) {
            // Audit C3: drain under the lock (mem::take) and emit only active deltas —
            // the old loop cloned+sorted every historical key and retained idle keys
            // forever (unbounded RAM).
            let drained =
                std::mem::take(&mut *file_map().lock().unwrap_or_else(|e| e.into_inner()));
            let mut out = String::new();
            for ((pid, path), (r, w)) in drained {
                if r > 0 || w > 0 {
                    out.push_str(&format!("FILEIO {pid} {r} {w} {path}\n"));
                }
            }
            if !out.is_empty() {
                let _ = append_lines(outfile, &out);
            } else if !warned && started.elapsed() >= Duration::from_secs(15) {
                let raw = raw_count().load(Ordering::Relaxed);
                if raw > 0 {
                    warned = true;
                    let _ = append_line(
                        outfile,
                        &format!("DISKERR {raw} events arrived but none matched the id map - payload layout re-derivation needed"),
                    );
                }
            }
            last_write = Instant::now();
        }
    }

    // -- 5. Cleanup ------------------------------------------------------------------
    expected_exit.store(true, Ordering::Relaxed);
    // Audit M1: StopTraceW FIRST — that is what releases ProcessTrace.
    unsafe {
        StopTraceW(handle, name_ptr, &mut tbuf.props);
    }
    unsafe {
        CloseTrace(consumer);
    }
    let _ = trace_thread.join();
    if !parent_h.is_null() {
        // SAFETY: opened by this function at startup.
        unsafe { CloseHandle(parent_h) };
    }
    0
}

fn append_line(outfile: &Path, line: &str) -> std::io::Result<()> {
    append_lines(outfile, &format!("{line}\n"))
}

fn append_lines(outfile: &Path, data: &str) -> std::io::Result<()> {
    let mut f = OpenOptions::new().append(true).create(true).open(outfile)?;
    f.write_all(data.as_bytes())?;
    f.flush()
}

/// GUID equality (windows-sys GUID does not impl PartialEq; audit C3 provider filter).
fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1
        && a.data2 == b.data2
        && a.data3 == b.data3
        && a.data4 == b.data4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_routes_read_write_ids() {
        assert_eq!(classify_file_event(10), Some(false));
        assert_eq!(classify_file_event(13), Some(false));
        assert_eq!(classify_file_event(20), Some(true));
        assert_eq!(classify_file_event(23), Some(true));
        assert_eq!(classify_file_event(99), None);
    }

    #[test]
    fn decode_reads_little_endian_pid_and_bytes() {
        let mut p = vec![0u8; 8];
        p[0..4].copy_from_slice(&0x0000_1234u32.to_le_bytes()); // pid 0x1234
        p[4..8].copy_from_slice(&4096u32.to_le_bytes());
        let (pid, bytes) = decode_file_payload(&p).expect("decode");
        assert_eq!(pid, 0x1234);
        assert_eq!(bytes, 4096);
        assert!(decode_file_payload(&[0u8; 7]).is_none(), "short payload skipped");
        p[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(decode_file_payload(&p).is_none(), "pid 0 is not a process");
    }

    #[test]
    fn decode_extracts_utf16_path() {
        let mut p = vec![0u8; 8];
        p.extend_from_slice(&"C:\\Windows\\note.txt".encode_utf16_le_with_nul());
        let path = decode_file_path(&p).expect("path");
        assert_eq!(path, "C:\\Windows\\note.txt");
        assert!(decode_file_path(&[0u8; 8]).is_none(), "no path tail");
    }

    #[test]
    fn parse_worker_lines() {
        assert_eq!(
            parse_worker_line("FILEIO 4242 1024 2048 C:\\a b.txt"),
            Some(WorkerLine::FileIo(4242, 1024, 2048, "C:\\a b.txt".to_string()))
        );
        assert_eq!(
            parse_worker_line("DISKERR payload layout re-derivation needed"),
            Some(WorkerLine::Status("payload layout re-derivation needed".to_string()))
        );
        assert_eq!(parse_worker_line("garbage"), None);
        assert_eq!(parse_worker_line("FILEIO x 1 2 p"), None);
    }

    #[test]
    fn aggregate_window_merges_same_pid_path() {
        let mut w: Vec<(u32, String, u64, u64)> = Vec::new();
        aggregate_window(&mut w, 7, "a.txt", 100, 0);
        aggregate_window(&mut w, 7, "a.txt", 0, 50);
        aggregate_window(&mut w, 8, "b.txt", 10, 10);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0], (7, "a.txt".to_string(), 100, 50));
        assert_eq!(w[1], (8, "b.txt".to_string(), 10, 10));
    }

    #[test]
    fn worker_command_quotes_paths_and_carries_the_pid() {
        let cmd = disk_worker_command(
            Path::new(r"C:\Program Files\NGTM\ngtm.exe"),
            Path::new(r"C:\Temp\ngtm-disk-1.txt"),
            4242,
        );
        assert!(cmd.contains("--disk-worker"), "{cmd}");
        assert!(cmd.contains(r#""C:\Program Files\NGTM\ngtm.exe""#), "{cmd}");
        assert!(cmd.ends_with(" 4242"), "{cmd}");
    }
}

/// Small test-only helper: UTF-16LE bytes + NUL for [`decode_file_path`].
trait EncodeUtf16LeWithNul {
    fn encode_utf16_le_with_nul(&self) -> Vec<u8>;
}

impl EncodeUtf16LeWithNul for str {
    fn encode_utf16_le_with_nul(&self) -> Vec<u8> {
        self.encode_utf16()
            .flat_map(|u| [(u & 0xFF) as u8, (u >> 8) as u8])
            .chain([0, 0])
            .collect()
    }
}