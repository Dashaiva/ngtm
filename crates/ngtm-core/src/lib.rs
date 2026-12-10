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

/// A raw system-wide counter snapshot (one sample).
///
/// CPU ticks are 100 ns units from `GetSystemTimes` (on Windows the kernel value *includes*
/// idle). Network octets are cumulative interface counters. Memory is instantaneous.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemCounters {
    pub idle_ticks: u64,
    pub kernel_ticks: u64,
    pub user_ticks: u64,
    pub mem_total_bytes: u64,
    pub mem_avail_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
}

/// Computed system-wide stats between two samples.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemStats {
    /// Total CPU utilization percent (0-100) across all cores.
    pub cpu_pct: f64,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub mem_pct: f64,
    /// Receive throughput in megabits per second.
    pub net_rx_mbps: f64,
    /// Transmit throughput in megabits per second.
    pub net_tx_mbps: f64,
}

/// Compute system stats from two samples `wall_ns` apart.
///
/// CPU: Windows `GetSystemTimes` reports kernel time *including* idle, so
/// busy = (kernel + user) - idle and total = kernel + user.
pub fn system_stats(prev: &SystemCounters, cur: &SystemCounters, wall_ns: u64) -> SystemStats {
    let mut s = SystemStats::default();

    // Memory is instantaneous (not a delta).
    s.mem_total_bytes = cur.mem_total_bytes;
    s.mem_used_bytes = cur.mem_total_bytes.saturating_sub(cur.mem_avail_bytes);
    if cur.mem_total_bytes > 0 {
        s.mem_pct = s.mem_used_bytes as f64 / cur.mem_total_bytes as f64 * 100.0;
    }

    if wall_ns > 0 {
        let d_kernel = cur.kernel_ticks.saturating_sub(prev.kernel_ticks);
        let d_user = cur.user_ticks.saturating_sub(prev.user_ticks);
        let d_idle = cur.idle_ticks.saturating_sub(prev.idle_ticks);
        let d_total = d_kernel.saturating_add(d_user);
        if d_total > 0 {
            let d_busy = d_total.saturating_sub(d_idle);
            s.cpu_pct = (d_busy as f64 / d_total as f64 * 100.0).clamp(0.0, 100.0);
        }
        let secs = wall_ns as f64 * 1e-9;
        let d_rx = cur.net_rx_bytes.saturating_sub(prev.net_rx_bytes) as f64;
        let d_tx = cur.net_tx_bytes.saturating_sub(prev.net_tx_bytes) as f64;
        s.net_rx_mbps = d_rx * 8.0 / secs / 1e6;
        s.net_tx_mbps = d_tx * 8.0 / secs / 1e6;
    }

    s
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

    #[test]
    fn system_cpu_pct_busy() {
        let prev = SystemCounters::default();
        let cur = SystemCounters { kernel_ticks: 1000, user_ticks: 200, idle_ticks: 300, ..Default::default() };
        // total = kernel+user = 1200; busy = 1200 - idle(300) = 900 -> 75%
        let s = system_stats(&prev, &cur, 1_000_000_000);
        assert!((s.cpu_pct - 75.0).abs() < 0.01, "got {}", s.cpu_pct);
    }

    #[test]
    fn system_mem_used_and_pct() {
        let cur = SystemCounters { mem_total_bytes: 16 * 1024, mem_avail_bytes: 4 * 1024, ..Default::default() };
        let s = system_stats(&cur, &cur, 0);
        assert_eq!(s.mem_used_bytes, 12 * 1024);
        assert!((s.mem_pct - 75.0).abs() < 0.01);
    }

    #[test]
    fn system_net_mbps() {
        let prev = SystemCounters::default();
        let cur = SystemCounters { net_rx_bytes: 1_250_000, ..Default::default() };
        let s = system_stats(&prev, &cur, 1_000_000_000);
        // 1_250_000 B * 8 = 10 Mbit over 1 s = 10 Mbps
        assert!((s.net_rx_mbps - 10.0).abs() < 0.01, "got {}", s.net_rx_mbps);
    }
}
