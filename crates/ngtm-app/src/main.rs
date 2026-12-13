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
    let args: Vec<String> = std::env::args().collect();
    // No args => desktop launch => the UI. CLI modes are explicit.
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("--ui");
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
        "--tree" => tree(),
        "--ui" => ui(),
        "--svc" => svc_cli(&args),
        "--close-handle" => close_handle_cli(&args),
        "--net-worker" => net_worker_cli(&args),
        "--hist" => {
            let ticks = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            hist(ticks);
        }
        _ => list(),
    }
}

fn num_cpus() -> usize {
    std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1)
}

fn list() {
    let mut v = snapshot_processes();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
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
    // owner 20:21: the disk-statics WMI chain is slow (~60 s) — pre-warm it off the
    // UI thread at startup so the Performance tab never blocks.
    ngtm_platform::perf_data::prewarm_disk_extras();
    ngtm_ui::run();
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
        (Some(out), Some(pid)) => match pid.parse::<u32>() {
            Ok(p) => ngtm_platform::net_worker::run_net_worker_child(
                std::path::Path::new(out),
                p,
                None,
                args.get(4).map(std::path::Path::new),
            ),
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
fn tree() {
    let snap = snapshot_processes();
    let g = group_processes(&snap);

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
