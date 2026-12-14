//! ngtm-app — the application entry point.
//!
//! Launch behaviour:
//! - **No args (double-click / Start menu): opens the GPUI window.** No console flashes —
//!   the exe is built with the `windows` subsystem (see attribute below).
//! - `--list`, `--watch [ms]`, `--bench [n]`, `--sys [ms]`, `--tree`, `--hist [n]`: headless CLI
//!   modes for diagnostics. They still work from a terminal (stdout is inherited); with no
//!   console attached their output simply goes nowhere.

// No console window when launched from Explorer. CLI modes still print when run from a real
// terminal (the child inherits the console handle).
#![windows_subsystem = "windows"]

use ngtm_core::{
    cpu_pct, disk_mbps, group_processes, system_stats, ProcCounters, SystemCounters,
};
use ngtm_platform::{sample_system, snapshot_processes};
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn main() {
    // Round 51: --startup-timing anchor (set before anything else; the flag/env decides
    // whether the probes print). T_START costs one OnceLock set — negligible either way.
    let _ = ngtm_ui::T_START.set(std::time::Instant::now());
    let args: Vec<String> = std::env::args().collect();
    let timing =
        args.iter().any(|a| a == "--startup-timing") || std::env::var_os("NGTM_STARTUP_TIMING").is_some();
    if timing {
        ngtm_ui::TIMING_ON.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // No args => desktop launch => the UI. CLI modes are explicit. `--startup-timing`
    // itself is not a mode — it rides the UI launch.
    let mode = match args.get(1) {
        Some(s) if s != "--startup-timing" => s.as_str(),
        _ => "--ui",
    };
    // 6.6: `--json` switches any supported headless mode to RFC 8259 output.
    let json = args.iter().any(|a| a == "--json");
    match mode {
        "--bench" => {
            let n = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(50);
            bench(n);
        }
        "--watch" => {
            let interval = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
            watch(interval);
        }
        "--sys" => {
            let interval = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
            sys_watch(interval);
        }
        "--list" => list(json),
        "--tree" => tree(json),
        "--ports" => ports(json),
        "--locks" => locks_cli(&args, json),
        "--inspect" => inspect_cli(&args, json),
        "--ui" => ui(),
        "--svc" => svc_cli(&args),
        "--set-run" => set_run_cli(&args),
        "--del-run" => del_run_cli(&args),
        "--close-handle" => close_handle_cli(&args),
        "--net-worker" => net_worker_cli(&args),
        "--disk-worker" => disk_worker_cli(&args),
        "--hist" => {
            let ticks = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            hist(ticks);
        }
        _ => list(json),
    }
}

fn num_cpus() -> usize {
    std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1)
}

fn list(json: bool) {
    let mut v = snapshot_processes();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    if json {
        // 6.6: RFC 8259 output (hand-written; ngtm-core stays zero-dep).
        let items: Vec<String> = v
            .iter()
            .map(|p| {
                format!(
                    "{{\"pid\":{},\"ppid\":{},\"name\":{},\"threads\":{},\"mem_mib\":{:.1}}}",
                    p.pid,
                    p.ppid,
                    ngtm_core::json_str(&p.name),
                    p.threads,
                    p.mem_mib()
                )
            })
            .collect();
        println!("{{\"processes\":[{}]}}", items.join(","));
        return;
    }
    println!(
        "{:<40} {:>8} {:>8} {:>8} {:>10}",
        "Name", "PID", "PPID", "Threads", "Mem"
    );
    for p in &v {
        println!(
            "{:<40} {:>8} {:>8} {:>8} {:>9.1}M",
            p.name,
            p.pid,
            p.ppid,
            p.threads,
            p.mem_mib()
        );
    }
    println!("-- {} processes --", v.len());
}

/// Measure raw snapshot cost back-to-back (the per-tick enumeration cost, no sleep).
fn bench(n: usize) {
    // Audit m8: n=0 panicked on times[0] / len()-1 underflow.
    let n = n.max(1);
    let mut times = Vec::with_capacity(n);
    let mut last_count = 0;
    for _ in 0..n {
        let t0 = Instant::now();
        let snap = snapshot_processes();
        times.push(t0.elapsed());
        last_count = snap.len();
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let p99 = times[((times.len() - 1) * 99) / 100];
    println!("bench: {n} ticks, procs={last_count}");
    println!("tick cost  p50={:?}  p99={:?}   (target <= 3ms)", p50, p99);
}

/// Sample every `interval_ms`, print the top processes by CPU with live rates.
fn watch(interval_ms: u64) {
    let cpus = num_cpus();
    let mut prev: Option<(Instant, Vec<ProcCounters>)> = None;
    println!("watching (Ctrl+C to stop), interval={interval_ms}ms, {cpus} logical cpus");
    loop {
        let t = Instant::now();
        let snap = snapshot_processes();

        let mut rows: Vec<(f64, f64, &ProcCounters)> = Vec::new();
        if let Some((pt, pv)) = &prev {
            let wall = pt.elapsed().as_nanos() as u64;
            let map: HashMap<u32, &ProcCounters> = pv.iter().map(|p| (p.pid, p)).collect();
            for p in &snap {
                if let Some(pp) = map.get(&p.pid) {
                    rows.push((cpu_pct(pp, p, wall, cpus), disk_mbps(pp, p, wall), p));
                }
            }
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        }

        print!("\x1B[2J\x1B[H"); // clear + home
        println!(
            "{:<32} {:>7} {:>6} {:>9} {:>9} {:>9}",
            "Name", "PID", "CPU", "Mem", "Disk", "Threads"
        );
        for (cpu, disk, p) in rows.iter().take(20) {
            println!(
                "{:<32} {:>7} {:>5.1}% {:>8.1}M {:>7.1}M {:>9}",
                truncate(&p.name, 32),
                p.pid,
                cpu,
                p.mem_mib(),
                disk,
                p.threads
            );
        }
        if rows.is_empty() {
            println!("(first sample — rates appear next tick)  procs={}", snap.len());
        }

        prev = Some((t, snap));
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
}

/// Sample system-wide counters every `interval_ms` and print CPU / memory / network.
fn sys_watch(interval_ms: u64) {
    let mut prev: Option<(Instant, SystemCounters)> = None;
    println!("system counters (Ctrl+C to stop), interval={interval_ms}ms");
    loop {
        let t = Instant::now();
        let cur = sample_system();
        print!("\x1B[2J\x1B[H"); // clear + home
        if let Some((pt, pv)) = &prev {
            let wall = pt.elapsed().as_nanos() as u64;
            let s = system_stats(pv, &cur, wall);
            println!("CPU   {:6.1}%", s.cpu_pct);
            println!(
                "MEM   {:6.1}%   {:.0} / {:.0} MiB",
                s.mem_pct,
                s.mem_used_bytes as f64 / 1048576.0,
                s.mem_total_bytes as f64 / 1048576.0
            );
            println!("NET   rx {:8.2} Mbps    tx {:8.2} Mbps", s.net_rx_mbps, s.net_tx_mbps);
        } else {
            println!("(first sample — rates appear next tick)");
        }
        prev = Some((t, cur));
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
}

/// GPUI window (chunk 2.1). Single-instance: a second launch exits quietly.
fn ui() {
    if !claim_single_instance() {
        eprintln!("NGTM is already running.");
        std::process::exit(0);
    }
    // owner 20:21: the disk-statics WMI chain is slow (~60 s) - pre-warm it off the
    // UI thread so the Performance tab never blocks. Round 51 (bench 8ff10ce, cold
    // 409 ms): the prewarm is deferred ~2 s so WMI COM + the d3d11 probe do not contend
    // with GPUI on the loader lock during cold launch. PerfData::new() still triggers
    // it immediately if the Performance tab opens first (idempotent Once).
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        ngtm_platform::perf_data::prewarm_disk_extras();
    });
    // Round 46: explicit taskbar icon. The taskbar fell back to the exe's group icon,
    // which the shell's icon cache rendered tiny; WM_SETICON with the freshly-loaded
    // resource icon bypasses that. The gpui window appears a moment after run() starts,
    // so retry briefly off the main thread (R6: silent no-op if it never appears).
    std::thread::spawn(|| {
        for _ in 0..100 {
            if ngtm_platform::shell::set_main_window_icon() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    ngtm_ui::run();
}

/// Audit C3: the elevated children run with admin rights, so their argv is validated,
/// not just quoted. Worker outfile/stopflag must be an `ngtm-*` file DIRECTLY under
/// %TEMP% (that is where the parent constructs them).
fn temp_path_ok(p: &str) -> bool {
    let path = std::path::Path::new(p);
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if !name.starts_with("ngtm-") {
        return false;
    }
    let Some(par) = path.parent() else {
        return false;
    };
    let Ok(t) = std::env::temp_dir().canonicalize() else {
        return false;
    };
    matches!(par.canonicalize(), Ok(pc) if pc == t)
}

/// Audit C3: registry value names for startup entries are plain names — never paths.
fn safe_value_name(n: &str) -> bool {
    !n.is_empty() && !n.contains('\\') && !n.contains('/') && !n.contains("..")
}

/// Audit C3: the exact StartupApproved subkeys the UI can legitimately target.
const APPROVED_SUBKEYS: [&str; 3] = ["Run", "Run32", "StartupFolder"];

/// Audit C3: the exact source subkeys run_sources() emits (plus "" for folder entries).
const SOURCE_SUBKEYS: [&str; 5] = [
    "",
    "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
    "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
    "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Run",
    "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
];

/// Audit C3: a folder target must be exactly the user or common Startup folder.
fn startup_folder_ok(f: &str) -> bool {
    if f.is_empty() {
        return true;
    }
    let norm = |s: &str| s.trim_end_matches(['\\', '/']).to_lowercase();
    let f_n = norm(f);
    for base in [std::env::var("APPDATA"), std::env::var("ProgramData")] {
        if let Ok(b) = base {
            let known = norm(&format!("{b}\\Microsoft\\Windows\\Start Menu\\Programs\\Startup"));
            if f_n == known {
                return true;
            }
        }
    }
    false
}

/// Headless net-collection mode (4.1b on-demand UAC): `ngtm --net-worker <outfile> <parent-pid>`.
/// The elevated child that streams per-pid network counters to `outfile` for the parent UI.
/// Like [`svc_cli`]: never a window, never the single-instance mutex; 0 = clean stop,
/// 1 = the ETW session could not start (mapped NETERR line in the file), 2 = usage error.
fn net_worker_cli(args: &[String]) {
    // `--net-worker <outfile> <parent-pid> [stopflag]` - the stopflag file (optional for
    // old callers) is the graceful-stop signal: the child unwinds its ETW session itself
    // instead of being hard-killed while attached (a wedged kernel provider is unrecoverable).
    let code = match (args.get(2), args.get(3)) {
        (Some(out), Some(pid)) if temp_path_ok(out) => match pid.parse::<u32>() {
            Ok(p) => {
                let stop = args.get(4);
                if stop.is_some_and(|s| !temp_path_ok(s)) {
                    2
                } else {
                    ngtm_platform::net_worker::run_net_worker_child(
                        std::path::Path::new(out),
                        p,
                        None,
                        stop.map(std::path::Path::new),
                    )
                }
            }
            Err(_) => 2,
        },
        _ => 2,
    };
    std::process::exit(code);
}

/// Headless disk-activity mode (8.2 on-demand UAC): `ngtm --disk-worker <outfile> <parent-pid> [stopflag]`.
/// The elevated child that streams per-(pid, path) file-IO deltas to `outfile` for the
/// parent UI. Same contract as [`net_worker_cli`]: never a window, never the mutex;
/// 0 = clean stop, 1 = ETW session could not start (DISKERR line in the file), 2 = usage.
fn disk_worker_cli(args: &[String]) {
    let code = match (args.get(2), args.get(3)) {
        (Some(out), Some(pid)) if temp_path_ok(out) => match pid.parse::<u32>() {
            Ok(p) => {
                let stop = args.get(4);
                if stop.is_some_and(|s| !temp_path_ok(s)) {
                    2
                } else {
                    ngtm_platform::disk_worker::run_disk_worker_child(
                        std::path::Path::new(out),
                        p,
                        None,
                        stop.map(std::path::Path::new),
                    )
                }
            }
            Err(_) => 2,
        },
        _ => 2,
    };
    std::process::exit(code);
}

/// Headless service-control mode (2.c4 on-demand UAC): `ngtm --svc <action> <name>`.
/// Runs the SCM operation and exits — 0 on success, 1 on failure, 2 on a usage error.
///
/// This is the elevated retry child: the UI relaunches NGTM elevated (UAC prompt) with
/// these args when a direct service action hits access-denied. It must NEVER open a window,
/// tray, or contend for the single-instance mutex (the running instance holds it) — so it
/// runs before/independently of [`ui`]. The outcome reaches the parent through the exit
/// code (there is no console to read output through; the exe is a `windows` subsystem).
fn svc_cli(args: &[String]) {
    let (code, msg) = svc_action(args);
    if let Some(m) = msg {
        eprintln!("{m}");
    }
    std::process::exit(code);
}

/// 8.5c: headless machine-wide startup toggle — `ngtm --set-run <hkcu|hklm> <subkey>
/// <value-name> <on|off>`. The elevated child that writes the StartupApproved blob and
/// exits (0 success, 1 failure, 2 usage). Same contract as `svc_cli`: never a window,
/// never the single-instance mutex.
fn set_run_cli(args: &[String]) {
    let (code, msg) = set_run_action(args);
    if let Some(m) = msg {
        eprintln!("{m}");
    }
    std::process::exit(code);
}

/// The pure half of [`set_run_cli`]: parse + run, returning `(exit_code, stderr_message)`.
fn set_run_action(args: &[String]) -> (i32, Option<String>) {
    let (hive, subkey, name, state) = match (args.get(2), args.get(3), args.get(4), args.get(5)) {
        (Some(h), Some(s), Some(n), Some(st)) => (h.as_str(), s.as_str(), n.as_str(), st.as_str()),
        _ => {
            return (
                2,
                Some("usage: ngtm --set-run <hkcu|hklm> <subkey> <value-name> <on|off>".to_string()),
            )
        }
    };
    let enable = match state {
        "on" => true,
        "off" => false,
        _ => return (2, Some(format!("unknown state: {state}"))),
    };
    // Audit C3: elevated child — allowlist the hive, subkey, and value name.
    if hive != "hkcu" && hive != "hklm" {
        return (2, Some(format!("hive rejected: {hive}")));
    }
    if !APPROVED_SUBKEYS.contains(&subkey) {
        return (2, Some(format!("subkey rejected: {subkey}")));
    }
    if !safe_value_name(name) {
        return (2, Some(format!("value name rejected: {name}")));
    }
    match ngtm_platform::startup::set_startup_enabled(hive, subkey, name, enable) {
        Ok(()) => (0, None),
        Err(e) => (1, Some(e)),
    }
}

/// Round 45: headless startup-entry delete — `ngtm --del-run <source-subkey>
/// <source-folder> <value-name> <approved-subkey>` (any of the first three may be empty
/// when not applicable; at least one target must be). The elevated child removes the
/// Run/RunOnce value and/or the Startup-folder file, clears the approval blob, and exits
/// (0 success, 1 failure, 2 usage). Same contract as `set_run_cli`: never a window,
/// never the single-instance mutex.
fn del_run_cli(args: &[String]) {
    let (code, msg) = del_run_action(args);
    if let Some(m) = msg {
        eprintln!("{m}");
    }
    std::process::exit(code);
}

/// The pure half of [`del_run_cli`]: parse + run, returning `(exit_code, stderr_message)`.
fn del_run_action(args: &[String]) -> (i32, Option<String>) {
    let (subkey, folder, name, approved) = match (args.get(2), args.get(3), args.get(4), args.get(5)) {
        (Some(s), Some(f), Some(n), Some(ap)) => (s.as_str(), f.as_str(), n.as_str(), ap.as_str()),
        _ => {
            return (
                2,
                Some("usage: ngtm --del-run <source-subkey> <source-folder> <value-name> <approved-subkey>".to_string()),
            )
        }
    };
    // Audit C3: elevated child — allowlist subkeys, verify the folder is a real Startup
    // folder, and reject path-shaped value names.
    if !SOURCE_SUBKEYS.contains(&subkey) {
        return (2, Some(format!("source subkey rejected: {subkey}")));
    }
    if !APPROVED_SUBKEYS.contains(&approved) && !approved.is_empty() {
        return (2, Some(format!("approved subkey rejected: {approved}")));
    }
    if !startup_folder_ok(folder) {
        return (2, Some(format!("folder rejected: {folder}")));
    }
    if !name.is_empty() && !safe_value_name(name) {
        return (2, Some(format!("value name rejected: {name}")));
    }
    match ngtm_platform::startup::delete_startup_entry("hklm", subkey, folder, name, approved) {
        Ok(()) => (0, None),
        Err(e) => (1, Some(e)),
    }
}

/// The pure half of [`svc_cli`]: parse + run, returning `(exit_code, stderr_message)`.
/// Split from the exit wrapper so the parsing and the SCM degradation are unit-testable
/// without killing the test process.
fn svc_action(args: &[String]) -> (i32, Option<String>) {
    let (action, name) = match (args.get(2), args.get(3)) {
        (Some(v), Some(n)) => (v.as_str(), n.as_str()),
        _ => {
            return (
                2,
                Some("usage: ngtm --svc <start|stop|restart> <service-name>".to_string()),
            )
        }
    };
    let result = match action {
        "start" => ngtm_platform::services::start_service(name),
        "stop" => ngtm_platform::services::stop_service(name),
        "restart" => ngtm_platform::services::restart_service(name),
        _ => return (2, Some(format!("unknown service action: {action}"))),
    };
    match result {
        Ok(()) => (0, None),
        Err(e) => (1, Some(e)),
    }
}

/// Headless handle-close mode (6.2 lock finder): `ngtm --close-handle <pid> <handle-value>`.
/// The elevated child that closes one remote handle (DUPLICATE_CLOSE_SOURCE) and exits —
/// 0 on success, 1 on failure, 2 on a usage error. Same contract as [`svc_cli`]: never a
/// window, never the single-instance mutex.
fn close_handle_cli(args: &[String]) {
    let (code, msg) = close_handle_action(args);
    if let Some(m) = msg {
        eprintln!("{m}");
    }
    std::process::exit(code);
}

/// The pure half of [`close_handle_cli`]: parse + close, returning `(exit_code, stderr)`.
/// The handle value is decimal (what the UI sends) or `0x`-prefixed hex.
fn close_handle_action(args: &[String]) -> (i32, Option<String>) {
    let (pid_s, hv_s) = match (args.get(2), args.get(3)) {
        (Some(p), Some(h)) => (p.as_str(), h.as_str()),
        _ => {
            return (
                2,
                Some("usage: ngtm --close-handle <pid> <handle-value>".to_string()),
            )
        }
    };
    let pid: u32 = match pid_s.parse() {
        Ok(v) => v,
        Err(_) => return (2, Some(format!("invalid pid: {pid_s}"))),
    };
    let handle: usize = match if hv_s.len() > 2 && (hv_s.starts_with("0x") || hv_s.starts_with("0X")) {
        usize::from_str_radix(&hv_s[2..], 16)
    } else {
        hv_s.parse()
    } {
        Ok(v) => v,
        Err(_) => return (2, Some(format!("invalid handle value: {hv_s}"))),
    };
    match ngtm_platform::close_handle(pid, handle) {
        true => (0, None),
        false => (1, Some(format!("failed to close handle {handle:#x} in pid {pid}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svc_cli_usage_errors() {
        let (code, msg) = svc_action(&["ngtm".to_string(), "--svc".to_string()]);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("usage"));
        let (code, msg) = svc_action(&[
            "ngtm".to_string(),
            "--svc".to_string(),
            "fly".to_string(),
            "EventLog".to_string(),
        ]);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("unknown service action"));
    }

    #[test]
    fn svc_cli_bogus_service_fails_clean() {
        // A nonexistent service fails at OpenServiceW with mapped 1060 — no elevation, no
        // window: the exact degradation the elevated child would hit first (R6/R7).
        let (code, msg) = svc_action(&[
            "ngtm".to_string(),
            "--svc".to_string(),
            "start".to_string(),
            "__ngtm_nonexistent__".to_string(),
        ]);
        assert_eq!(code, 1);
        assert!(msg.unwrap().contains("1060"));
    }

    #[test]
    fn del_run_cli_usage_and_no_target() {
        // Missing args -> usage (2).
        let (code, msg) = del_run_action(&["ngtm".to_string(), "--del-run".to_string()]);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("usage"));
        // All-empty targets -> platform usage error (1), nothing touched.
        let (code, msg) = del_run_action(&[
            "ngtm".to_string(),
            "--del-run".to_string(),
            String::new(),
            String::new(),
            "X".to_string(),
            String::new(),
        ]);
        assert_eq!(code, 1);
        assert!(msg.unwrap().contains("no delete target"));
    }

    #[test]
    fn set_run_cli_usage_and_hive_errors() {
        // Missing args -> usage (2).
        let (code, msg) = set_run_action(&["ngtm".to_string(), "--set-run".to_string()]);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("usage"));
        // Bad state -> usage (2).
        let (code, _) = set_run_action(&[
            "ngtm".to_string(),
            "--set-run".to_string(),
            "hkcu".to_string(),
            "Run".to_string(),
            "X".to_string(),
            "maybe".to_string(),
        ]);
        assert_eq!(code, 2);
        // Unknown hive -> validation reject (2, audit C3: the elevated child allowlists
        // the hive before the platform layer ever sees it), no write attempted.
        let (code, msg) = set_run_action(&[
            "ngtm".to_string(),
            "--set-run".to_string(),
            "bogus".to_string(),
            "Run".to_string(),
            "X".to_string(),
            "on".to_string(),
        ]);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("hive rejected"));
    }
}

/// True when this process is the first NGTM instance (named-mutex claim).
///
/// The mutex handle is intentionally never closed: dropping it would release the claim while
/// the first instance still runs.
fn claim_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "NGTM_SingleInstance_Mutex"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: documented kernel32 call; null attributes = default security; the returned
    // handle is leaked on purpose (see doc).
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if h.is_null() {
        return true; // cannot create the mutex — allow start rather than block.
    }
    // HANDLE is Copy: there is nothing to forget. Leaving the handle open (never CloseHandle)
    // is what holds the single-instance claim for the process lifetime.
    let _ = h;
    // SAFETY: GetLastError read immediately after the call that may have set it.
    let last = unsafe { GetLastError() };
    last != ERROR_ALREADY_EXISTS // first instance iff the mutex was newly created
}

/// Tree view: Apps (one group per visible-window root, members nested) then Background
/// processes (flat).
fn tree(json: bool) {
    let snap = snapshot_processes();
    let g = group_processes(&snap);
    if json {
        // 6.6: flat member list with depth (the tree is implicit via ppid+depth).
        let mut members: Vec<String> = Vec::new();
        for group in &g.apps {
            for row in &group.members {
                members.push(format!(
                    "{{\"pid\":{},\"ppid\":{},\"name\":{},\"depth\":{},\"mem_mib\":{:.1}}}",
                    row.proc.pid,
                    row.proc.ppid,
                    ngtm_core::json_str(&row.proc.name),
                    row.depth,
                    row.proc.mem_mib()
                ));
            }
        }
        for p in &g.background {
            members.push(format!(
                "{{\"pid\":{},\"ppid\":{},\"name\":{},\"depth\":0,\"mem_mib\":{:.1}}}",
                p.pid,
                p.ppid,
                ngtm_core::json_str(&p.name),
                p.mem_mib()
            ));
        }
        println!(
            "{{\"apps\":{},\"background\":{},\"processes\":[{}]}}",
            g.apps.len(),
            g.background.len(),
            members.join(",")
        );
        return;
    }

    let apps_mem: f64 = g
        .apps
        .iter()
        .flat_map(|a| a.members.iter())
        .map(|r| r.proc.mem_mib())
        .sum();
    let bg_mem: f64 = g.background.iter().map(|p| p.mem_mib()).sum();

    println!("== Apps ({}) ==", g.apps.len());
    for group in &g.apps {
        for row in &group.members {
            let indent = "  ".repeat(row.depth);
            println!(
                "{indent}{} {} {:>8.1}M",
                truncate(&row.proc.name, 44),
                row.proc.pid,
                row.proc.mem_mib()
            );
        }
    }
    println!("   subtotal {apps_mem:.0} MiB");

    println!();
    println!("== Background processes ({}) ==", g.background.len());
    for p in g.background.iter().take(40) {
        println!("{} {} {:>8.1}M", truncate(&p.name, 44), p.pid, p.mem_mib());
    }
    if g.background.len() > 40 {
        println!("   … {} more", g.background.len() - 40);
    }
    println!("   subtotal {bg_mem:.0} MiB");

    println!(
        "-- {} processes: {} apps, {} background --",
        snap.len(),
        g.apps.len(),
        g.background.len()
    );
}

/// 6.6: ports mode — the live socket table (same source as the Ports tab), text or JSON.
fn ports(json: bool) {
    let rows = ngtm_platform::list_ports();
    if json {
        let items: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "{{\"proto\":{},\"local\":{},\"local_port\":{},\"remote\":{},\"remote_port\":{},\"state\":{},\"pid\":{}}}",
                    ngtm_core::json_str(r.proto.label()),
                    ngtm_core::json_str(&r.local),
                    r.local_port,
                    ngtm_core::json_str(&r.remote),
                    r.remote_port,
                    ngtm_core::json_str(&r.state),
                    r.pid
                )
            })
            .collect();
        println!("{{\"ports\":[{}]}}", items.join(","));
        return;
    }
    println!("{:<5} {:<25} {:>6} {:<25} {:>6} {:<12} {:>8}", "Proto", "Local", "LPort", "Remote", "RPort", "State", "PID");
    for r in &rows {
        println!(
            "{:<5} {:<25} {:>6} {:<25} {:>6} {:<12} {:>8}",
            r.proto.label(),
            truncate(&r.local, 25),
            r.local_port,
            truncate(&r.remote, 25),
            r.remote_port,
            truncate(&r.state, 12),
            r.pid
        );
    }
    println!("-- {} sockets --", rows.len());
}

/// 6.6: locks mode — `ngtm --locks <path> [--json]`: who holds the file (fast RM path +
/// 2 s-budgeted deep handle scan, same engine as the UI lock finder).
fn locks_cli(args: &[String], json: bool) {
    let Some(path) = args.get(2) else {
        eprintln!("usage: ngtm --locks <path> [--json]");
        std::process::exit(2);
    };
    let outcome = ngtm_platform::scan(path, true, Instant::now() + Duration::from_secs(2));
    if json {
        let deep: Vec<String> = outcome
            .deep
            .iter()
            .map(|l| format!("{{\"pid\":{},\"handle\":{}}}", l.pid, l.handle))
            .collect();
        println!(
            "{{\"path\":{},\"fast_pids\":[{}],\"deep\":[{}],\"deep_complete\":{}}}",
            ngtm_core::json_str(path),
            outcome.fast_pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(","),
            deep.join(","),
            outcome.deep_complete
        );
        return;
    }
    println!("lockers of {path}:");
    for pid in &outcome.fast_pids {
        println!("  pid {pid} (fast path)");
    }
    for l in &outcome.deep {
        println!("  pid {} handle {}", l.pid, l.handle);
    }
    if !outcome.deep_complete {
        println!("  (deep scan incomplete — budget exhausted)");
    }
    if outcome.fast_pids.is_empty() && outcome.deep.is_empty() {
        println!("  (none found)");
    }
}

/// 6.6: inspect mode — `ngtm --inspect <pid> [--json]`: on-demand details (command line,
/// CWD, owner, handles, threads, wait-chain cycle flag).
fn inspect_cli(args: &[String], json: bool) {
    let Some(pid) = args.get(2).and_then(|s| s.parse::<u32>().ok()) else {
        eprintln!("usage: ngtm --inspect <pid> [--json]");
        std::process::exit(2);
    };
    let details = ngtm_platform::details_of_pid(pid);
    let peb = ngtm_platform::peb_info(pid);
    let threads = ngtm_platform::thread_snapshot(pid);
    let cycle = ngtm_platform::wait_chains(pid).iter().any(|c| c.cycle);
    if json {
        let tids: Vec<String> = threads
            .iter()
            .map(|t| {
                format!(
                    "{{\"tid\":{},\"priority\":{},\"terminated\":{}}}",
                    t.tid,
                    t.priority,
                    t.terminated
                )
            })
            .collect();
        println!(
            "{{\"pid\":{},\"command_line\":{},\"cwd\":{},\"user\":{},\"handles\":{},\"private_bytes\":{},\"threads\":[{}],\"wait_cycle\":{}}}",
            pid,
            opt_str(details.command_line.as_deref()),
            opt_str(peb.as_ref().and_then(|p| p.cwd.as_deref())),
            opt_str(details.user.as_deref()),
            opt_num(details.handle_count),
            opt_num(details.private_bytes),
            tids.join(","),
            cycle
        );
        return;
    }
    println!("inspect {pid}:");
    println!("  command line: {}", details.command_line.as_deref().unwrap_or("(unavailable)"));
    println!("  cwd:          {}", peb.as_ref().and_then(|p| p.cwd.as_deref()).unwrap_or("(unavailable)"));
    println!("  user:         {}", details.user.as_deref().unwrap_or("(unavailable)"));
    println!("  handles:      {}", opt_num(details.handle_count));
    println!("  threads:      {}{}", threads.len(), if cycle { "  (WAIT CHAIN CYCLE — deadlock)" } else { "" });
}

fn opt_str(s: Option<&str>) -> String {
    match s {
        Some(s) => ngtm_core::json_str(s),
        None => "null".to_string(),
    }
}

fn opt_num<T: std::fmt::Display>(n: Option<T>) -> String {
    n.map(|v| v.to_string()).unwrap_or_else(|| "null".to_string())
}

/// Run the background sampler for `ticks` frames and dump the ring-buffer history.
fn hist(ticks: usize) {
    use ngtm_platform::Sampler;
    println!("sampler: collecting {ticks} frames (100ms tick), then history dump");
    let s = Sampler::start_with(100, 5000, 60);
    let mut frames = 0;
    while frames < ticks {
        match s.recv_timeout(std::time::Duration::from_secs(3)) {
            Some(_) => frames += 1,
            None => break,
        }
    }
    let hist = s.history_snapshot();
    println!(
        "{:>4} {:>8} {:>8} {:>10} {:>10} {:>9}",
        "#", "CPU%", "MEM%", "NET rx", "NET tx", "DISK"
    );
    for (i, h) in hist.iter().enumerate() {
        let mem_pct = if h.mem_total_bytes > 0 {
            h.mem_used_bytes as f64 / h.mem_total_bytes as f64 * 100.0
        } else {
            0.0
        };
        println!(
            "{i:>4} {:>7.1}% {:>7.1}% {:>9.2}M {:>9.2}M {:>8.2}M",
            h.cpu_pct,
            mem_pct,
            h.net_rx_mbps,
            h.net_tx_mbps,
            h.disk_mbps
        );
    }
    println!("-- {} history samples (cap 60) --", hist.len());
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}
