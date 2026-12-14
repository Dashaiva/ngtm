//! Per-process network collection (Phase 4.1b) — the net worker behind the Processes-tab
//! Net column.
//!
//! Owner decision 2026-12-11 (option A): **on-demand UAC elevated child**, the established
//! 2.c4 pattern. Enabling Net spawns `ngtm --net-worker <outfile> <parent-pid> [stopflag]` through the
//! `runas` verb (one UAC prompt = the user's consent gate) **on a background thread** —
//! `ShellExecuteExW` blocks the calling thread while the dialog is up (the shell pumps
//! messages), so calling it inline from the click handler killed the gpui frame pump
//! (owner freeze, 2026-12-12, heartbeat-proven). The child runs an ETW
//! real-time session against `Microsoft-Windows-Kernel-Network`, aggregates per-pid byte
//! counters, and appends per-window `NET <pid> <sent> <recv>` delta lines (active pids
//! only — audit C3) ~1 Hz. The parent tails that file on a background thread and turns
//! the windows into [`ngtm_core::NetRates`] snapshots for the UI.
//!
//! Lifecycle guarantees:
//! - **Orphan safety:** the child checks the parent's liveness every 500 ms and exits on
//!   its own if the parent is gone (crash, kill, logout) — no orphaned ETW sessions.
//! - **Stop:** the parent drops a stop-flag file and the child unwinds its ETW session
//!   itself (graceful); TerminateProcess is only a fallback. A hard kill of an attached
//!   real-time consumer can wedge the kernel provider machine-wide (observed 2026-12-11:
//!   silent until reboot), so graceful stop is the default.
//! - **House rules:** every failure returns a human-readable `Err(String)` (R7); a bad
//!   event never aborts the session (R6); nothing here runs on the sampling tick.
//!
//! **R3 caveat (payload layout):** the Kernel-Network event payload is undocumented. The
//! field map used here (send event ids 10/26/42/58, recv 11/27/43/59; payload = pid u32 +
//! byte count u32, little-endian) is the community-reported layout and is **not yet
//! verified against a live elevated session**. The first real run on a machine is the
//! empirical decode: if the numbers do not track reality, this module's constants are what
//! to re-derive (the 4.1 probe's offset-hunting harness shows how).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ngtm_core::NetRates;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Etw::*;
use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject};

// ---------------------------------------------------------------------------
// Pure decode helpers (unit-tested; the child and any future harness share them)
// ---------------------------------------------------------------------------

/// Kernel-Network event ids that report a SEND (community map, unverified — see module
/// docs): TCP v4/v6, UDP v4/v6.
pub const SEND_IDS: [u16; 4] = [10, 26, 42, 58];
/// Kernel-Network event ids that report a RECEIVE (community map, unverified).
pub const RECV_IDS: [u16; 4] = [11, 27, 43, 59];

/// Classify a Kernel-Network event id: `Some(true)` = send, `Some(false)` = receive,
/// `None` = not a flow event we aggregate.
#[inline]
pub fn classify_net_event(id: u16) -> Option<bool> {
    if SEND_IDS.contains(&id) {
        Some(true)
    } else if RECV_IDS.contains(&id) {
        Some(false)
    } else {
        None
    }
}

/// Decode one event payload: `(pid, byte_count)`, little-endian u32s at offsets 0/4.
/// `None` when the payload is too short (R6: a malformed event is skipped, never fatal).
pub fn decode_net_payload(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 8 {
        return None;
    }
    let pid = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let bytes = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    Some((pid, bytes))
}

/// Turn one raw event (id + payload slice) into an aggregation delta:
/// `(pid, sent_bytes, recv_bytes)`; `None` for non-flow ids, short payloads, or pid 0
/// (the kernel's idle/system pseudo-pid — aggregating it would smear traffic onto no one).
#[inline]
pub fn net_event_delta(id: u16, payload: &[u8]) -> Option<(u32, u64, u64)> {
    let is_send = classify_net_event(id)?;
    let (pid, bytes) = decode_net_payload(payload)?;
    if pid == 0 {
        return None;
    }
    let bytes = bytes as u64;
    Some(if is_send { (pid, bytes, 0) } else { (pid, 0, bytes) })
}

// ---------------------------------------------------------------------------
// Worker line protocol (child -> parent, via the temp file)
// ---------------------------------------------------------------------------

/// One parsed line of the worker's output file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerLine {
    /// Per-window byte deltas for a pid (audit C3: the child emits only the pids that
    /// moved in the window, never the full historical set):
    /// `NET <pid> <sent_bytes> <recv_bytes>`.
    Window(u32, u64, u64),
    /// A human-readable status line (`NETERR <msg>`), for the status bar (R7).
    Status(String),
}

/// Parse one output line. Unknown/garbage lines are `None` (lenient: the file is a
/// best-effort stream, never a crash source).
pub fn parse_worker_line(line: &str) -> Option<WorkerLine> {
    let mut it = line.split_whitespace();
    match it.next()? {
        "NET" => {
            let pid = it.next()?.parse().ok()?;
            let sent = it.next()?.parse().ok()?;
            let recv = it.next()?.parse().ok()?;
            Some(WorkerLine::Window(pid, sent, recv))
        }
        "NETERR" => {
            let msg = line["NETERR".len()..].trim().to_string();
            if msg.is_empty() {
                None
            } else {
                Some(WorkerLine::Status(msg))
            }
        }
        _ => None,
    }
}

/// Update sent to the UI by the tail thread.
#[derive(Debug, Clone)]
pub enum NetUpdate {
    /// A fresh rate snapshot (one entry per pid seen so far).
    Rates(Vec<(u32, NetRates)>),
    /// A status line from the child (already human-readable).
    Status(String),
}

/// Pure rate math for the tail thread (audit C3/m2): per-window deltas straight to
/// Mbps. The child emits per-second deltas of the ACTIVE pids only, so there is no
/// cumulative baseline to subtract and no first-seen special case.
pub fn window_rates(window: &HashMap<u32, (u64, u64)>, secs: f64) -> Vec<(u32, NetRates)> {
    let secs = if secs > 0.0 { secs } else { 1.0 };
    window
        .iter()
        .map(|(pid, (s, r))| (*pid, NetRates::from_bytes_delta(*s, *r, secs)))
        .collect()
}

// ---------------------------------------------------------------------------
// Parent side: spawn (UAC), tail, stop
// ---------------------------------------------------------------------------

/// Pieces of a launched worker. The launch (and tail spawn) happens off the UI thread;
/// the child handle crosses as a raw value because `HANDLE` is not `Send`.
pub struct LaunchedWorker {
    /// The elevated child process handle, as a raw value.
    pub child: usize,
    /// The stop flag the tail thread watches.
    pub stop: std::sync::Arc<AtomicBool>,
    /// The tail thread's update channel.
    pub rx: Receiver<NetUpdate>,
    /// The tail thread's join handle.
    pub join: std::thread::JoinHandle<()>,
}

/// Outcome of the background launch: `Ok` once the child is up and the tail runs,
/// `Err` with a human-readable message (declined UAC, spawn failure, ...).
pub enum LaunchResult {
    Ok(LaunchedWorker),
    Err(String),
}

/// A running net worker: the elevated child handle, its output file, the tail thread,
/// and the pending-launch receiver (Some until the background launch resolves).
pub struct NetWorker {
    /// The elevated child process handle (closed exactly once by [`stop_net_worker`]).
    /// Null while the launch is still pending (UAC dialog up) — [`net_worker_exited`]
    /// treats null as "not exited", so a pending worker never trips the death path.
    pub child: HANDLE,
    /// The temp file the child appends to (deleted on stop).
    pub outfile: PathBuf,
    /// Rate/status updates from the tail thread; the UI drains it per frame (`try_recv`).
    pub rx: Receiver<NetUpdate>,
    /// The pending-launch channel (drained per frame until it resolves; then None).
    pub launch_rx: Option<Receiver<LaunchResult>>,
    stop: std::sync::Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

/// The child command line (pure, for tests): exe quoted (paths may contain spaces), then
/// `--net-worker`, the quoted output file, and the parent pid.
pub fn net_worker_command(exe: &Path, outfile: &Path, parent_pid: u32) -> String {
    // Audit C3: every interpolated argument goes through the CommandLineToArgvW-safe
    // escaper (trailing backslashes / embedded quotes can no longer merge tokens).
    format!(
        "{} --net-worker {} {parent_pid}",
        crate::launch::arg_quote(&exe.display().to_string()),
        crate::launch::arg_quote(&outfile.display().to_string())
    )
}

/// A fresh, unique temp-file path for one worker run.
pub fn net_outfile_path() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ngtm-net-{}-{id}.txt", std::process::id()))
}

/// Build a NetWorker WITHOUT spawning anything — for downstream unit tests that need the
/// type but must never touch UAC or ETW (the null child reads as "not exited", so the
/// view's liveness check leaves it alone).
#[doc(hidden)]
pub fn net_worker_for_test() -> NetWorker {
    let (w, _tx) = net_worker_for_test_with_sender();
    w // _tx dropped: the tail never runs; the view just sees an empty stream
}

/// Like [`net_worker_for_test`], but also hands back the sender end of the update channel so
/// a test can push real [`NetUpdate`] values through the exact path the tail thread uses.
pub fn net_worker_for_test_with_sender() -> (NetWorker, Sender<NetUpdate>) {
    let (tx, rx) = mpsc::channel();
    let w = NetWorker {
        child: std::ptr::null_mut(),
        outfile: std::env::temp_dir().join(format!("ngtm-net-test-{}.txt", std::process::id())),
        rx,
        launch_rx: None,
        stop: std::sync::Arc::new(AtomicBool::new(false)),
        join: None,
    };
    (w, tx)
}

/// Spawn the elevated net-worker child and its tail thread.
///
/// The launch (`ShellExecuteExW` "runas") runs on a **background thread**: the shell call
/// blocks the calling thread while the UAC dialog is up (and the shell pumps messages), and
/// an inline call from the click handler killed the gpui frame pump (owner freeze,
/// 2026-12-12, heartbeat-proven). The returned worker is therefore *pending* (null child,
/// `launch_rx` Some) until the background launch resolves; the UI drains `launch_rx` per
/// frame and fills the pieces in.
///
/// Errors returned here are synchronous only (app path, temp file); the async outcomes
/// (declined UAC, spawn failure, tail-spawn failure) arrive as `LaunchResult::Err`.
pub fn start_net_worker() -> Result<NetWorker, String> {
    let exe = std::env::current_exe()
        .map_err(|_| "Net collection unavailable: the app path cannot be resolved.".to_string())?;
    let outfile = net_outfile_path();
    // Create/truncate up front so the tail thread has something to open even before the
    // child starts (and a stale file from a previous run never leaks into this one).
    File::create(&outfile).map_err(|e| format!("Cannot create the net data file: {e}"))?;
    let stopflag = outfile.with_extension("stop");
    let params = format!(
        "--net-worker {} {} {}",
        crate::launch::arg_quote(&outfile.display().to_string()),
        std::process::id(),
        crate::launch::arg_quote(&stopflag.display().to_string())
    );
    let exe_s = exe.display().to_string();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (tx, launch_rx) = mpsc::channel::<LaunchResult>();
    let launch_outfile = outfile.clone();
    // Audit M1: ONE stop flag shared by the worker and the launch thread — cancelling a
    // pending launch (UAC dialog still up) must abort the launch cleanly instead of
    // leaking a child handle + an endless tail thread.
    let launch_stop = std::sync::Arc::clone(&stop);
    let launch = std::thread::Builder::new()
        .name("ngtm-net-launch".into())
        .spawn(move || {
            let child = match crate::launch::launch_runas(&exe_s, &params) {
                Ok(c) if !c.is_null() => c,
                Ok(_) => {
                    let _ = tx.send(LaunchResult::Err(
                        "The elevated launch completed without a process handle to observe."
                            .to_string(),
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
            let (tail_tx, tail_rx) = mpsc::channel::<NetUpdate>();
            let tail_outfile = launch_outfile;
            let tail_stop = std::sync::Arc::clone(&stop);
            let tail_report = tail_tx.clone();
            let join = match std::thread::Builder::new()
                .name("ngtm-net-tail".into())
                .spawn(move || {
                    // R6: a panic here must not die silently - the chip would stay "on"
                    // with a dead stream; report on the status line instead.
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        tail_worker_file(&tail_outfile, &tail_stop, tail_tx)
                    }));
                    if res.is_err() {
                        let _ = tail_report.send(NetUpdate::Status(
                            "net worker: the tail thread stopped unexpectedly; toggle off/on"
                                .to_string(),
                        ));
                    }
                }) {
                Ok(j) => j,
                Err(e) => {
                    unsafe {
                        CloseHandle(child);
                    }
                    let _ = tx.send(LaunchResult::Err(format!(
                        "Cannot start the net tail thread: {e}"
                    )));
                    return;
                }
            };
            // SAFETY: the handle value came from this process's shell call and stays valid;
            // the UI reconstructs it on the same process.
            let _ = tx.send(LaunchResult::Ok(LaunchedWorker {
                child: child as usize,
                stop,
                rx: tail_rx,
                join,
            }));
        });
    let launch = launch.map_err(|e| {
        let _ = std::fs::remove_file(&outfile);
        format!("Cannot start the net launch thread: {e}")
    })?;
    drop(launch);
    // Placeholder rx (its tx drops at once: closed stream); the real tail channel arrives
    // with LaunchResult::Ok and replaces it.
    let (dead_tx, dead_rx) = mpsc::channel::<NetUpdate>();
    drop(dead_tx);
    Ok(NetWorker {
        child: std::ptr::null_mut(),
        outfile,
        rx: dead_rx,
        launch_rx: Some(launch_rx),
        stop,
        join: None,
    })
}

/// Tail the child's output file: parse per-window delta lines, emit rate snapshots ~1 Hz.
/// Runs on the `ngtm-net-tail` thread; exits when `stop` is set or the file becomes
/// unreadable (the latter reports a status line first — R6/R7).
fn tail_worker_file(outfile: &Path, stop: &std::sync::Arc<AtomicBool>, tx: Sender<NetUpdate>) {
    // The launcher pre-creates the file, so opening should succeed at once; the retry window
    // is defensive (AV locks, slow temp dirs). If it still fails, REPORT - a silent give-up
    // here hides a whole stream behind an "on" chip (R7: failures surface).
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
        let _ = tx.send(NetUpdate::Status(
            "net worker: the data file never became readable; toggle off/on to retry".to_string(),
        ));
        return;
    };
    let _ = file.seek(SeekFrom::Start(0));
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    // Audit C3: the child emits per-window deltas of active pids only — accumulate the
    // window, flush rates, clear. No cumulative maps, no dead-pid retention.
    let mut window: HashMap<u32, (u64, u64)> = HashMap::new();
    let mut last_flush = Instant::now();
    let tick = Duration::from_millis(250);
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                // No new data: fall through to the flush timer, then sleep.
            }
            Ok(_) => {
                match parse_worker_line(line.trim()) {
                    Some(WorkerLine::Window(pid, s, r)) => {
                        let e = window.entry(pid).or_insert((0, 0));
                        e.0 = e.0.saturating_add(s);
                        e.1 = e.1.saturating_add(r);
                    }
                    Some(WorkerLine::Status(m)) => {
                        if tx.send(NetUpdate::Status(m)).is_err() {
                            return; // view gone
                        }
                    }
                    None => {}
                }
                // Loop immediately to drain a full batch before timing the window.
                continue;
            }
            Err(_) => {
                let _ = tx.send(NetUpdate::Status(
                    "net worker: lost its data stream (file unreadable)".to_string(),
                ));
                return;
            }
        }
        if last_flush.elapsed() >= Duration::from_secs(1) && !window.is_empty() {
            let secs = last_flush.elapsed().as_secs_f64();
            let rates = window_rates(&window, secs);
            window.clear();
            last_flush = Instant::now();
            if tx.send(NetUpdate::Rates(rates)).is_err() {
                return; // view gone
            }
        }
        std::thread::sleep(tick);
    }
}

/// Expose the tail thread's loop for diagnostics (an `#[ignore]`d test points it at a
/// live worker file to isolate child-vs-tail failures; never called in production).
#[doc(hidden)]
pub fn tail_worker_file_for_test(outfile: &Path, tx: Sender<NetUpdate>, millis: u64) {
    let outfile = outfile.to_path_buf();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let s = std::sync::Arc::clone(&stop);
    let handle = std::thread::spawn(move || tail_worker_file(&outfile, &s, tx));
    std::thread::sleep(Duration::from_millis(millis));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

/// True when the tail thread has finished while the worker is still considered running
/// (crash, or the file never opened). Test doubles (no thread) report false.
pub fn net_tail_finished(worker: &NetWorker) -> bool {
    worker.join.as_ref().map(|h| h.is_finished()).unwrap_or(false)
}

impl NetWorker {
    /// Fill in the pieces delivered by the background launch (called when the pending
    /// `launch_rx` resolves with `LaunchResult::Ok`).
    pub fn adopt_launched(&mut self, lw: LaunchedWorker) {
        // The handle value came from this process's shell call and stays valid for the
        // process lifetime; a plain integer cast carries it across the thread boundary.
        self.child = lw.child as HANDLE;
        self.stop = lw.stop;
        self.rx = lw.rx;
        self.join = Some(lw.join);
        self.launch_rx = None;
    }
}

/// Stop a running worker: graceful-stop the child (flag file; the child unwinds its ETW
/// session itself), join the tail thread, close handles, remove the temp files. Never
/// fails the caller: every step tolerates an already-dead counterpart (R6). A pending
/// worker (launch still up in the UAC dialog) sets the shared stop flag — the launch
/// thread aborts itself (closing a late child) — and the flag file covers an already-
/// spawned child.
/// Audit M1: the wait/join used to run INLINE on the UI thread (up to 4 s); they now run
/// on a detached cleanup thread.
pub fn stop_net_worker(mut worker: NetWorker) {
    worker.stop.store(true, Ordering::Relaxed);
    let stopflag = worker.outfile.with_extension("stop");
    if worker.launch_rx.take().is_some() {
        // Pending: the shared stop flag aborts the launch thread; the flag file is the
        // stop signal for a child that was already spawned.
        let _ = std::fs::write(&stopflag, b"");
        let _ = std::fs::remove_file(&worker.outfile);
        return;
    }
    if !worker.child.is_null() {
        // Graceful stop: drop the flag file so the child unwinds its ETW session itself.
        // A hard kill of an attached real-time consumer can wedge the kernel provider
        // machine-wide (observed 2026-12-11: silent until reboot), so TerminateProcess is
        // only the fallback when the child does not exit in time.
        let _ = std::fs::write(&stopflag, b"");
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
        let _ = std::fs::remove_file(&stopflag);
    });
}

/// True when the child process has exited on its own (crash, denied child start, ...).
/// The UI polls this per frame so an unexpected death surfaces as a status line instead
/// of silently freezing the Net column.
pub fn net_worker_exited(worker: &NetWorker) -> bool {
    if worker.child.is_null() {
        // Unpollable (test doubles / defensive): never claim an exit we cannot observe.
        // Production never sees null — `start_net_worker` fails instead of launching.
        return false;
    }
    // SAFETY: the handle came from the successful launch and is closed exactly once by
    // `stop_net_worker`; polling it here is race-free against that single owner.
    // (Assigned first: `unsafe { .. } == X` as a tail mis-parses — see HANDOFF gotchas.)
    let wait = unsafe { WaitForSingleObject(worker.child, 0) };
    wait == WAIT_OBJECT_0
}

// ---------------------------------------------------------------------------
// Child side: the elevated collector (`ngtm --net-worker <outfile> <parent-pid> [stopflag]`)
// ---------------------------------------------------------------------------

/// Per-pid byte counters in the child for the CURRENT window: (sent, recv). Drained
/// (mem::take) at every ~1 Hz flush — the emitted lines are per-window deltas (audit C3).
static NET_MAP: OnceLock<Mutex<HashMap<u32, (u64, u64)>>> = OnceLock::new();
/// Raw (non-empty) event records seen by the consumer - counts EVERY record, classified or
/// not, so the status line can distinguish "provider delivered nothing" from "events arrived
/// but no id matched" (the R3 payload-layout signal).
static RAW_COUNT: OnceLock<AtomicU64Alias> = OnceLock::new();

type AtomicU64Alias = std::sync::atomic::AtomicU64;

fn net_map() -> &'static Mutex<HashMap<u32, (u64, u64)>> {
    NET_MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn raw_count() -> &'static AtomicU64Alias {
    RAW_COUNT.get_or_init(|| std::sync::atomic::AtomicU64::new(0))
}

/// Microsoft-Windows-Kernel-Network.
const KERNEL_NETWORK: GUID = GUID {
    data1: 0x7DD42A49,
    data2: 0x5329,
    data3: 0x4832,
    data4: [0x8D, 0xFD, 0x43, 0xD9, 0x79, 0x15, 0x3A, 0x88],
};

const ERROR_ALREADY_EXISTS: u32 = 183;

unsafe extern "system" fn record_callback(rec: *mut EVENT_RECORD) {
    if rec.is_null() {
        return;
    }
    // SAFETY: the caller (ProcessTrace) guarantees a valid record for this callback.
    let r = unsafe { &*rec };
    let len = r.UserDataLength as usize;
    if len == 0 || r.UserData.is_null() {
        return;
    }
    // Count every non-empty record BEFORE classification: raw > 0 with classified == 0 is
    // the payload-layout signal; raw == 0 means the provider delivered nothing at all.
    raw_count().fetch_add(1, Ordering::Relaxed);
    // Cap the borrow: we only ever read the first 8 bytes, but stay within the record.
    let n = len.min(64);
    // SAFETY: UserData points at `n` readable bytes for the callback's duration.
    let payload = unsafe { std::slice::from_raw_parts(r.UserData as *const u8, n) };
    let id = r.EventHeader.EventDescriptor.Id;
    if let Some((pid, sent, recv)) = net_event_delta(id, payload) {
        let mut map = net_map().lock().unwrap_or_else(|e| e.into_inner());
        let e = map.entry(pid).or_insert((0, 0));
        e.0 = e.0.saturating_add(sent);
        e.1 = e.1.saturating_add(recv);
    }
}

/// Run the elevated collector until the parent is gone (or `limit` elapses — tests pass
/// a bound so a machine where ETW IS available cannot hang the suite). Returns the
/// process exit code: 0 = clean stop, 1 = the session could not start (a mapped NETERR
/// line was written first — R7).
pub fn run_net_worker_child(
    outfile: &Path,
    parent_pid: u32,
    limit: Option<Duration>,
    stopflag: Option<&Path>,
) -> i32 {
    let started = Instant::now();

    // -- 0. Parent liveness handle (audit M1: opened ONCE with SYNCHRONIZE and polled —
    // the old re-OpenProcess every 500 ms could succeed on a recycled pid).
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let parent_h = unsafe { OpenProcess(SYNCHRONIZE, 0, parent_pid) };

    // -- 1. Start a dedicated real-time session (proven recipe from the 4.1 spike) -----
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
        let name = format!("NGTM-Net-{parent_pid}-{attempt}");
        let mut b = TraceBuf {
            props: unsafe { std::mem::zeroed() },
            name: [0u16; 64],
        };
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        for (i, ch) in name_w.iter().enumerate().take(64) {
            b.name[i] = *ch;
        }
        let name_off =
            (&b.name as *const u16 as usize) - (&b as *const TraceBuf as usize);
        b.props.Wnode.BufferSize = std::mem::size_of::<TraceBuf>() as u32;
        b.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        b.props.Wnode.ClientContext = 1; // QPC timestamps
        b.props.BufferSize = 64; // KB per buffer
        b.props.MinimumBuffers = 8;
        b.props.MaximumBuffers = 64;
        b.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        b.props.LoggerNameOffset = name_off as u32;
        b.props.LogFileNameOffset = 0;
        let err = unsafe {
            StartTraceW(
                &mut handle,
                b.name.as_ptr(),
                &mut b.props,
            )
        };
        start_err = err;
        if err == 0 || err != ERROR_ALREADY_EXISTS {
            tbuf = Some(b);
            break;
        }
    }
    let Some(mut tbuf) = tbuf else {
        let _ = append_line(
            outfile,
            &format!("NETERR kernel-network session start failed (error {start_err})"),
        );
        return 1;
    };
    let name_ptr = tbuf.name.as_ptr() as *const u16;

    // -- 2. Enable the provider ---------------------------------------------------------
    let enable_err =
        unsafe { EnableTraceEx2(handle, &KERNEL_NETWORK, 1, 5, u64::MAX, 0, 5000, std::ptr::null()) };
    if enable_err != 0 {
        let _ =
            append_line(outfile, &format!("NETERR provider enable failed (error {enable_err})"));
        unsafe {
            StopTraceW(handle, name_ptr, &mut tbuf.props);
        }
        return 1;
    }

    // -- 3. Attach the real-time consumer -------------------------------------------------
    let mut lf: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    lf.LoggerName = name_ptr as *mut u16;
    lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    lf.Anonymous2.EventRecordCallback = Some(record_callback);
    let consumer = unsafe { OpenTraceW(&mut lf) };
    // Audit C2: OpenTraceW fails with INVALID_PROCESSTRACE_HANDLE (u64::MAX), not 0.
    if consumer.Value == u64::MAX {
        let _ = append_line(outfile, "NETERR real-time consumer attach failed");
        unsafe {
            StopTraceW(handle, name_ptr, &mut tbuf.props);
        }
        return 1;
    }
    // The consumer stops on its own when the session is torn down at cleanup; anything
    // earlier means ProcessTrace died behind our back (a silent stream death - R6/R7).
    let expected_exit = std::sync::Arc::new(AtomicBool::new(false));
    let trace_thread = std::thread::spawn({
        let outfile = outfile.to_path_buf();
        let expected_exit = std::sync::Arc::clone(&expected_exit);
        move || {
            let mut h = [consumer];
            // SAFETY: single-element array of the valid consumer handle from OpenTraceW.
            let rc =
                unsafe { ProcessTrace(h.as_mut_ptr(), 1, std::ptr::null(), std::ptr::null()) };
            if !expected_exit.load(Ordering::Relaxed) {
                let _ = append_line(
                    &outfile,
                    &format!("NETERR consumer stopped early (ProcessTrace rc {rc})"),
                );
            }
        }
    });

    // -- 4. Stream per-window deltas to the output file ~1 Hz -----------------------------
    let mut last_write = Instant::now() - Duration::from_secs(1);
    let mut warned = false;
    let mut warned_idle = false;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(limit) = limit {
            if started.elapsed() >= limit {
                break;
            }
        }
        // Orphan safety (audit M1): poll the parent handle opened at startup.
        if parent_h.is_null()
            || unsafe { WaitForSingleObject(parent_h, 0) } == WAIT_OBJECT_0
        {
            break;
        }
        // Graceful stop: the parent drops a flag file; unwinding the session here keeps
        // the kernel provider out of the wedged state a hard kill can cause.
        if let Some(flag) = stopflag {
            if flag.exists() {
                break;
            }
        }
        if last_write.elapsed() >= Duration::from_secs(1) {
            // Audit C3: drain the map under the lock (mem::take) and emit only pids that
            // actually moved — the old loop cloned+sorted every historical pid every
            // second and retained dead pids forever (file + RAM growth).
            let drained =
                std::mem::take(&mut *net_map().lock().unwrap_or_else(|e| e.into_inner()));
            let mut out = String::new();
            for (pid, (s, r)) in drained {
                if s > 0 || r > 0 {
                    out.push_str(&format!("NET {pid} {s} {r}\n"));
                }
            }
            if !out.is_empty() {
                let _ = append_lines(outfile, &out);
            } else if started.elapsed() >= Duration::from_secs(15) {
                // Actionable R3 signal: events ARE arriving but none matched the id map -
                // the payload layout needs re-derivation. Fire once, early.
                let raw = raw_count().load(Ordering::Relaxed);
                if !warned && raw > 0 {
                    warned = true;
                    let _ = append_line(
                        outfile,
                        &format!(
                            "NETERR {raw} events arrived but none matched the id map - payload layout re-derivation needed"
                        ),
                    );
                } else if !warned_idle && started.elapsed() >= Duration::from_secs(120) {
                    // Informational only: a genuinely idle machine can emit nothing; do not
                    // cry wolf at 15 s (that false alarm overwrote the UI status line once).
                    warned_idle = true;
                    let _ = append_line(
                        outfile,
                        "NETERR no network events in 120 s - machine idle or ETW blocked",
                    );
                }
            }
            last_write = Instant::now();
        }
    }

    // -- 5. Cleanup (the session dies with the process; be tidy regardless) ----------------
    // From here the ProcessTrace return is expected: mark it so the consumer thread does
    // not report a false "stopped early".
    expected_exit.store(true, Ordering::Relaxed);
    // Audit M1: StopTraceW FIRST — that is what releases ProcessTrace; the old
    // CloseTrace+join-before-StopTrace order could stall on ETW flush timers and hit the
    // parent's terminate fallback.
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

/// Append one line to the output file (create-if-gone tolerated; failures are silent —
/// the parent's tail simply sees nothing, R6).
fn append_line(outfile: &Path, line: &str) -> std::io::Result<()> {
    append_lines(outfile, &format!("{line}\n"))
}

fn append_lines(outfile: &Path, data: &str) -> std::io::Result<()> {
    let mut f = OpenOptions::new().append(true).create(true).open(outfile)?;
    f.write_all(data.as_bytes())?;
    f.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_covers_the_community_id_map() {
        assert_eq!(classify_net_event(10), Some(true));
        assert_eq!(classify_net_event(58), Some(true));
        assert_eq!(classify_net_event(11), Some(false));
        assert_eq!(classify_net_event(59), Some(false));
        assert_eq!(classify_net_event(9), None, "non-flow ids are ignored");
        assert_eq!(classify_net_event(0), None);
    }

    #[test]
    fn decode_reads_little_endian_pid_and_size() {
        // pid 0x0000_01F4 = 500, size 0x0002_A6B4 = 173_748.
        let payload = [0xF4, 0x01, 0x00, 0x00, 0xB4, 0xA6, 0x02, 0x00];
        assert_eq!(decode_net_payload(&payload), Some((500, 173_748)));
        // Short payloads degrade to None (R6), never panic.
        assert_eq!(decode_net_payload(&[1, 2, 3]), None);
        assert_eq!(decode_net_payload(&[]), None);
    }

    #[test]
    fn event_delta_routes_send_recv_and_drops_pid_zero() {
        let mut payload = [0u8; 8];
        payload[..4].copy_from_slice(&4242u32.to_le_bytes());
        payload[4..].copy_from_slice(&1500u32.to_le_bytes());
        assert_eq!(net_event_delta(10, &payload), Some((4242, 1500, 0)));
        assert_eq!(net_event_delta(11, &payload), Some((4242, 0, 1500)));
        // pid 0 is the kernel's pseudo-pid: never aggregated.
        payload[..4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(net_event_delta(26, &payload), None);
        // Non-flow id: no aggregation.
        let mut real = [0u8; 8];
        real[..4].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(net_event_delta(3, &real), None);
    }

    #[test]
    fn parse_worker_lines() {
        assert_eq!(
            parse_worker_line("NET 4242 1500 300"),
            Some(WorkerLine::Window(4242, 1500, 300))
        );
        assert_eq!(
            parse_worker_line("NETERR session start failed (error 5)"),
            Some(WorkerLine::Status("session start failed (error 5)".to_string()))
        );
        assert_eq!(parse_worker_line("garbage"), None);
        assert_eq!(parse_worker_line("NET abc 1 2"), None, "non-numeric counters drop");
        assert_eq!(parse_worker_line(""), None);
        assert_eq!(parse_worker_line("NETERR"), None, "empty status drops");
    }

    /// Audit C3/m2: per-window deltas go straight to Mbps — no cumulative baseline, no
    /// first-seen special case.
    #[test]
    fn window_rates_convert_deltas_to_mbps() {
        let mut window = HashMap::new();
        window.insert(1u32, (2_000_000u64, 500_000u64));
        let rates = window_rates(&window, 1.0);
        let m: HashMap<u32, NetRates> = rates.into_iter().collect();
        // +2 MB over 1 s = 16 Mbps sent; 500 KB recv = 4 Mbps.
        assert!((m[&1].sent_mbps - 16.0).abs() < 0.01, "got {}", m[&1].sent_mbps);
        assert!((m[&1].recv_mbps - 4.0).abs() < 0.01, "got {}", m[&1].recv_mbps);
        // Zero secs degrades to 1.0 (never divides by zero).
        let r2 = window_rates(&window, 0.0);
        assert!((r2[0].1.sent_mbps - 16.0).abs() < 0.01);
    }

    #[test]
    fn worker_command_quotes_paths_and_carries_the_pid() {
        let exe = Path::new(r"C:\Program Files\NGTM\ngtm.exe");
        let out = Path::new(r"C:\Temp\ngtm-net-1.txt");
        let cmd = net_worker_command(exe, out, 4242);
        assert_eq!(
            cmd,
            r#""C:\Program Files\NGTM\ngtm.exe" --net-worker "C:\Temp\ngtm-net-1.txt" 4242"#
        );
    }

    #[test]
    fn outfile_paths_are_unique_per_call() {
        let a = net_outfile_path();
        let b = net_outfile_path();
        assert_ne!(a, b, "concurrent runs must not share a file");
        assert!(a.starts_with(std::env::temp_dir()));
    }

    /// Smoke: the child must degrade gracefully when the ETW session cannot start (the
    /// standard-user outcome verified in the 4.1 spike) — mapped NETERR line + exit 1,
    /// never a panic, never a hang (the `limit` bound covers machines where ETW IS
    /// available to the test process: the run then times out cleanly and exits 0).
    #[test]
    fn child_degrades_gracefully_and_never_hangs() {
        let outfile = net_outfile_path();
        // Probe our own pid as "parent" so the liveness check passes trivially.
        let code = run_net_worker_child(
            &outfile,
            std::process::id(),
            Some(Duration::from_millis(1500)),
            None,
        );
        assert!(code == 0 || code == 1, "exit code must be 0 or 1, got {code}");
        let content = std::fs::read_to_string(&outfile).unwrap_or_default();
        if code == 1 {
            assert!(
                content.contains("NETERR"),
                "a failed start must leave a mapped status line, got: {content:?}"
            );
        }
        let _ = std::fs::remove_file(&outfile);
    }
}
#[cfg(test)]
mod diag_tests {
    use super::*;

    /// Diagnostic (run on demand): point the REAL tail loop at a live worker file and
    /// report what arrives. Isolate child-vs-tail failures without touching the UI.
    #[test]
    #[ignore]
    fn diag_tail_live_worker_file() {
        let path = std::env::var("NGTM_DIAG_NETFILE").unwrap_or_else(|_| {
            std::env::temp_dir()
                .join("ngtm-net-diag.txt")
                .display()
                .to_string()
        });
        eprintln!("diag: tailing {path}");
        let (tx, rx) = mpsc::channel();
        tail_worker_file_for_test(Path::new(&path), tx, 3000);
        let mut rates = 0;
        let mut statuses = Vec::new();
        let mut sample = Vec::new();
        let mut best: Vec<(u32, f64, f64)> = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                NetUpdate::Rates(r) => {
                    rates += 1;
                    if sample.is_empty() && !r.is_empty() {
                        sample = r.iter().take(4).map(|(p, n)| (*p, n.sent_mbps, n.recv_mbps)).collect();
                    }
                    // Keep the emission with the largest total rate seen.
                    let total: f64 = r.iter().map(|(_, n)| n.sent_mbps + n.recv_mbps).sum();
                    let best_total: f64 = best.iter().map(|(_, s, rc)| s + rc).sum();
                    if total > best_total {
                        best = r.iter().take(4).map(|(p, n)| (*p, n.sent_mbps, n.recv_mbps)).collect();
                    }
                }
                NetUpdate::Status(m) => statuses.push(m),
            }
        }
        eprintln!("diag: rates={rates} statuses={statuses:?} first={sample:?} best={best:?}");
    }
}
