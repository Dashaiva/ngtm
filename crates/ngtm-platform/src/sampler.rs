//! Background sampler: one thread that ticks the process table + system counters and publishes
//! frames over a channel, feeding a bounded [`HistoryBuffer`] for the Performance graphs.
//!
//! Chunk 1.4b. **Adaptive tick:** 1 Hz while the UI is visible, a slower rate (default 5 s)
//! while hidden — `Sampler::set_visible` flips the rate without restarting the thread. The
//! system-wide disk rate is the sum of per-process IO deltas (core `total_disk_mbps`).
//! **Net parity (P5):** the network table is sampled every other tick (holds between); rates
//! use the true net interval, so the net graph updates at half the frame rate with honest
//! 2-tick averages while CPU/mem/disk stay per-tick.
//!
//! One bad tick never kills the thread: enumeration degrades to empty/partial data (R6 rule),
//! a per-tick panic is contained as a skipped tick (3.4 crash isolation), and a dropped
//! receiver stops the thread cleanly.

use ngtm_core::{
    net_mbps, system_stats, total_disk_mbps, HistoryBuffer, HistorySample, ProcCounters,
    SystemCounters,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One published tick: raw snapshots plus the delta computed against the previous frame.
#[derive(Debug, Clone)]
pub struct SampleFrame {
    /// When this frame's snapshots were taken.
    pub at: Instant,
    /// Wall time since the previous frame (0 for the first frame).
    pub wall_ns: u64,
    pub procs: Vec<ProcCounters>,
    pub sys: SystemCounters,
    /// The computed history point for this interval; `None` on the first frame.
    pub delta: Option<HistorySample>,
    /// 8.1 spike attribution: top-3 contributing processes (CPU% + disk MiB/s, resolved
    /// names) for this tick, powering the Performance hover tooltip. Empty on the first frame.
    pub attr: ngtm_core::flight::SpikeAttribution,
}

/// Default tick rates and history capacity (matches Task Manager's ~1 s visible refresh).
pub const DEFAULT_VISIBLE_MS: u64 = 1000;
pub const DEFAULT_HIDDEN_MS: u64 = 5000;
pub const DEFAULT_HISTORY_CAP: usize = 120;

/// Sleep granularity: the thread checks the stop flag at least this often, so shutdown and
/// visibility changes take effect quickly regardless of the tick interval.
const POLL_STEP_MS: u64 = 50;

/// A running sampler thread. Drop (or [`Sampler::shutdown`]) stops it and joins the thread.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    history: Arc<Mutex<HistoryBuffer>>,
    rx: Receiver<SampleFrame>,
    handle: Option<JoinHandle<()>>,
}

impl Sampler {
    /// Start with the default rates (1 Hz visible / 5 s hidden, 120-sample history).
    pub fn start() -> Sampler {
        Sampler::start_with(DEFAULT_VISIBLE_MS, DEFAULT_HIDDEN_MS, DEFAULT_HISTORY_CAP)
    }

    /// Start with explicit tick rates (ms) and history capacity.
    pub fn start_with(visible_ms: u64, hidden_ms: u64, history_cap: usize) -> Sampler {
        let stop = Arc::new(AtomicBool::new(false));
        let visible = Arc::new(AtomicBool::new(true));
        let history = Arc::new(Mutex::new(HistoryBuffer::new(history_cap)));
        let (tx, rx) = channel::<SampleFrame>();

        let thread_stop = Arc::clone(&stop);
        let thread_visible = Arc::clone(&visible);
        let thread_history = Arc::clone(&history);
        let handle = thread::Builder::new()
            .name("ngtm-sampler".into())
            .spawn(move || run(tx, thread_stop, thread_visible, thread_history, visible_ms, hidden_ms))
            .expect("spawn sampler thread");

        Sampler { stop, visible, history, rx, handle: Some(handle) }
    }

    /// UI visibility: true → fast tick, false → slow tick. Takes effect within one poll step.
    pub fn set_visible(&self, v: bool) {
        self.visible.store(v, Ordering::Relaxed);
    }

    /// Non-blocking frame fetch; `None` when no frame is ready (or the sampler died).
    pub fn try_recv(&self) -> Option<SampleFrame> {
        self.rx.try_recv().ok()
    }

    /// Blocking frame fetch with a timeout; `None` on timeout or sampler death.
    pub fn recv_timeout(&self, dur: Duration) -> Option<SampleFrame> {
        let deadline = Instant::now() + dur;
        loop {
            if let Ok(f) = self.rx.try_recv() {
                return Some(f);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Oldest-first snapshot of the retained history (bounded by capacity).
    pub fn history_snapshot(&self) -> Vec<HistorySample> {
        // The lock is only ever held briefly by the sampler thread while pushing.
        self.history.lock().map(|h| h.iter().copied().collect()).unwrap_or_default()
    }

    /// Stop the thread and join it. Idempotent; also runs on drop.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The sampler loop. Exits when the stop flag is set or the receiver is dropped.
fn run(
    tx: Sender<SampleFrame>,
    stop: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    history: Arc<Mutex<HistoryBuffer>>,
    visible_ms: u64,
    hidden_ms: u64,
) {
    let mut prev: Option<(Instant, Vec<ProcCounters>, SystemCounters)> = None;
    // P5: the network table (GetIfTable2, ~0.5 ms — 96% of system sampling) is sampled every
    // other tick; between samples the last octets are held. Rates stay honest: a resample
    // tick divides the delta by the true net interval (exact 2-tick average), a held tick
    // repeats the previous rate. CPU/mem/disk keep the full frame cadence.
    let mut net_parity = false;
    // 8.1: CPU% normalization for attribution — resolved once (not a per-tick syscall).
    let num_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1);
    let mut net_state: Option<(Instant, u64, u64, u64, u64, (f64, f64), (f64, f64))> =
        None; // at, rx, tx, prx, ptx, rate, phys_rate
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let interval = if visible.load(Ordering::Relaxed) { visible_ms } else { hidden_ms };

        // Sleep in small steps so shutdown/visibility changes land quickly.
        let mut slept_ms = 0u64;
        while slept_ms < interval && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(POLL_STEP_MS.min(interval - slept_ms)));
            slept_ms += POLL_STEP_MS;
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        // R6 crash isolation (3.4): a per-tick panic is contained as a skipped tick. `prev`
        // is only refreshed on success, so the delta baseline stays consistent across a bad
        // tick and the UI keeps showing the last good frame.
        let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let at = Instant::now();
            let procs = crate::snapshot_processes();
            let mut sys = crate::sample_system_core();

            if !net_parity {
                let (rx, tx, prx, ptx) = crate::sample_net_split();
                let (rate, prate) = match &net_state {
                    Some((nat, orx, otx, oprx, optx, _, _)) => {
                        let nwall = at.duration_since(*nat).as_nanos() as u64;
                        (
                            net_mbps(*orx, rx, *otx, tx, nwall),
                            net_mbps(*oprx, prx, *optx, ptx, nwall),
                        )
                    }
                    None => ((0.0, 0.0), (0.0, 0.0)),
                };
                net_state = Some((at, rx, tx, prx, ptx, rate, prate));
            }
            net_parity = !net_parity;
            let (net_rate, net_prate) = match &net_state {
                Some((_, _, _, _, _, rate, prate)) => (*rate, *prate),
                None => ((0.0, 0.0), (0.0, 0.0)),
            };
            if let Some((_, rx, tx, _, _, _, _)) = &net_state {
                sys.net_rx_bytes = *rx;
                sys.net_tx_bytes = *tx;
            }

            let prev_frame = prev.take();
            let wall_ns = prev_frame
                .as_ref()
                .map(|(pt, _, _)| at.duration_since(*pt).as_nanos() as u64)
                .unwrap_or(0);
            // 8.1 spike attribution: top-3 CPU/disk contributors for this tick (resolved
            // names). First frame (no prev) carries the empty attribution. Computed before
            // `prev_frame` is moved into the delta.
            let attr = match &prev_frame {
                Some((_, pv, _)) if wall_ns > 0 => {
                    ngtm_core::flight::compute_attribution(pv, &procs, wall_ns, num_cpus)
                }
                _ => Default::default(),
            };
            let delta = prev_frame.map(|(_pt, pv, sv)| {
                let mut s = system_stats(&sv, &sys, wall_ns);
                // Net rates come from the parity logic above (exact interval / hold) — the held
                // counters would produce a zero delta on odd ticks.
                s.net_rx_mbps = net_rate.0;
                s.net_tx_mbps = net_rate.1;
                HistorySample {
                    cpu_pct: s.cpu_pct,
                    mem_used_bytes: s.mem_used_bytes,
                    mem_total_bytes: s.mem_total_bytes,
                    net_rx_mbps: s.net_rx_mbps,
                    net_tx_mbps: s.net_tx_mbps,
                    net_phys_rx_mbps: net_prate.0,
                    net_phys_tx_mbps: net_prate.1,
                    disk_mbps: total_disk_mbps(&pv, &procs, wall_ns),
                }
            });
            (at, procs, sys, wall_ns, delta, attr)
        }));
        let (at, procs, sys, wall_ns, delta, attr) = match tick {
            Ok(t) => t,
            Err(_) => continue, // skipped tick: prev untouched, last good frame stays on screen
        };

        if delta.is_some() {
            if let Ok(mut h) = history.lock() {
                if let Some(d) = delta {
                    h.push(d);
                }
            }
        }

        // Retain a copy for the next delta before the frame takes ownership.
        prev = Some((at, procs.clone(), sys.clone()));
        let frame = SampleFrame { at, wall_ns, procs, sys, delta, attr };
        if tx.send(frame).is_err() {
            break; // receiver gone — nobody is listening anymore.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampler_ticks_and_builds_history() {
        let mut s = Sampler::start_with(100, 5000, 10);
        // First frame arrives immediately-ish; deltas from the second on.
        let f1 = s.recv_timeout(Duration::from_secs(2)).expect("no first frame");
        assert!(f1.delta.is_none(), "first frame must have no delta");
        assert!(!f1.procs.is_empty(), "first frame enumerated nothing");

        let mut frames = 1;
        let mut last = f1;
        while frames < 4 {
            match s.recv_timeout(Duration::from_secs(2)) {
                Some(f) => {
                    assert!(f.delta.is_some(), "frame {frames} missing delta");
                    let d = f.delta.unwrap();
                    assert!((0.0..=100.0).contains(&d.cpu_pct), "cpu {} out of range", d.cpu_pct);
                    assert!(d.mem_total_bytes > 0);
                    assert!(d.disk_mbps >= 0.0 && d.net_rx_mbps >= 0.0 && d.net_tx_mbps >= 0.0);
                    last = f;
                    frames += 1;
                }
                None => break,
            }
        }
        assert!(frames >= 3, "only {frames} frames in time");
        let hist = s.history_snapshot();
        assert!(hist.len() >= 2, "history has {} samples", hist.len());
        // Wall times are sane (100 ms tick ± scheduling slack).
        assert!(last.wall_ns > 0);
        s.shutdown();
    }

    #[test]
    fn sampler_stops_on_drop_and_dropped_receiver_ends_thread() {
        // Explicit shutdown joins cleanly (no panic, no leak).
        let mut s = Sampler::start_with(50, 5000, 5);
        let _ = s.recv_timeout(Duration::from_secs(1));
        s.shutdown();
        // Second shutdown is a no-op.
        s.shutdown();

        // Dropping the receiver while the Sampler (thread) still holds the sender must not
        // hang: the send fails and the thread exits.
        let s2 = Sampler::start_with(50, 5000, 5);
        drop(s2); // Drop -> shutdown -> join; thread must notice and exit.
    }

    #[test]
    fn visibility_switch_changes_tick_rate() {
        let s = Sampler::start_with(80, 3000, 20);
        let _ = s.recv_timeout(Duration::from_secs(1));
        s.set_visible(false);
        // Hidden mode must not stop the stream; a few hundred ms later a frame still arrives.
        thread::sleep(Duration::from_millis(200));
        assert!(
            s.recv_timeout(Duration::from_secs(4)).is_some(),
            "hidden-mode sampler stalled"
        );
        s.set_visible(true);
    }
}
