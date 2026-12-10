//! ngtm-core — the sampling engine and process model.
//!
//! Pure logic and data types only: no UI, no OS calls. The platform layer fills in raw counters;
//! this crate turns them into rates. Everything here is headless-testable.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A point-in-time raw counter snapshot for one process.
///
/// Time fields are in 100 ns ticks (the Windows FILETIME unit). Byte fields are cumulative
/// counters or instantaneous sizes; rates come from differencing two snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcCounters {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub threads: u32,
    pub user_ticks: u64,
    pub kernel_ticks: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Current working set size in bytes.
    pub working_set: u64,
    /// Private bytes in bytes.
    pub private_bytes: u64,
}

impl ProcCounters {
    /// Working set in MiB (for display).
    #[inline]
    pub fn mem_mib(&self) -> f64 {
        self.working_set as f64 / (1024.0 * 1024.0)
    }
}

/// CPU percent of total system capacity between two samples of the same process.
///
/// `wall_ns` is the elapsed wall time between the samples; `num_cpus` normalizes to a share of
/// total capacity (a single-threaded process on an 8-core box tops out near 12.5%).
pub fn cpu_pct(prev: &ProcCounters, cur: &ProcCounters, wall_ns: u64, num_cpus: usize) -> f64 {
    if wall_ns == 0 || num_cpus == 0 {
        return 0.0;
    }
    let dt_ticks = cur
        .user_ticks
        .saturating_sub(prev.user_ticks)
        .saturating_add(cur.kernel_ticks.saturating_sub(prev.kernel_ticks));
    let cpu_secs = dt_ticks as f64 * 1e-7; // 1 tick = 100 ns = 1e-7 s
    let wall_secs = wall_ns as f64 * 1e-9;
    (cpu_secs / wall_secs / num_cpus as f64 * 100.0).max(0.0)
}

/// Combined disk throughput (read + write) in MiB/s between two samples.
pub fn disk_mbps(prev: &ProcCounters, cur: &ProcCounters, wall_ns: u64) -> f64 {
    if wall_ns == 0 {
        return 0.0;
    }
    let bytes = cur
        .read_bytes
        .saturating_sub(prev.read_bytes)
        .saturating_add(cur.write_bytes.saturating_sub(prev.write_bytes)) as f64;
    let secs = wall_ns as f64 * 1e-9;
    bytes / secs / (1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_pct_single_core_half() {
        let prev = ProcCounters::default();
        let mut cur = prev.clone();
        cur.user_ticks = 5_000_000; // 5e6 * 100ns = 0.5 s of CPU
        let pct = cpu_pct(&prev, &cur, 1_000_000_000, 1); // over 1 s wall, 1 cpu
        assert!((pct - 50.0).abs() < 0.01, "got {pct}");
    }

    #[test]
    fn cpu_pct_normalized_by_cpus() {
        let prev = ProcCounters::default();
        let mut cur = prev.clone();
        cur.user_ticks = 10_000_000; // 1.0 s of CPU
        let pct = cpu_pct(&prev, &cur, 1_000_000_000, 8); // 8 cores
        assert!((pct - 12.5).abs() < 0.01, "got {pct}");
    }

    #[test]
    fn cpu_pct_zero_wall_is_zero() {
        assert_eq!(cpu_pct(&ProcCounters::default(), &ProcCounters::default(), 0, 4), 0.0);
    }

    #[test]
    fn disk_mbps_basic() {
        let prev = ProcCounters::default();
        let mut cur = prev.clone();
        cur.read_bytes = 10 * 1024 * 1024; // 10 MiB
        let mbps = disk_mbps(&prev, &cur, 1_000_000_000); // over 1 s
        assert!((mbps - 10.0).abs() < 0.01, "got {mbps}");
    }

    #[test]
    fn counters_do_not_go_negative_on_counter_reset() {
        let prev = ProcCounters { user_ticks: 100, ..Default::default() };
        let cur = ProcCounters { user_ticks: 50, ..Default::default() }; // process restarted / wrapped
        assert_eq!(cur.user_ticks.saturating_sub(prev.user_ticks), 0);
    }

    #[test]
    fn mem_mib_converts_working_set() {
        let p = ProcCounters { working_set: 5 * 1024 * 1024, ..Default::default() };
        assert!((p.mem_mib() - 5.0).abs() < 0.001);
    }
}
