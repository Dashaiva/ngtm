//! ngtm-core — the sampling engine and process model.
//!
//! Pure logic and data types only: no UI, no OS calls. The platform layer fills in raw counters;
//! this crate turns them into rates. Everything here is headless-testable.

use std::collections::{HashMap, HashSet, VecDeque};

pub mod filter;
pub mod flight;
pub mod governor;
pub mod sensors;
pub mod power;
pub mod rules;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A point-in-time raw snapshot for one process (counters + window state).
///
/// Time fields are in 100 ns ticks (the Windows FILETIME unit). Byte fields are cumulative
/// counters or instantaneous sizes; rates come from differencing two snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcCounters {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// Human-friendly display name (exe FileDescription, e.g. "Google Chrome"), or `None`
    /// when unavailable (protected processes, no description). The UI shows this when
    /// present and falls back to `name`. Pure display sugar — never affects grouping,
    /// identity, or actions (pid is always the identity).
    pub friendly_name: Option<String>,
    pub threads: u32,
    pub user_ticks: u64,
    pub kernel_ticks: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Current working set size in bytes.
    pub working_set: u64,
    /// Process creation time in FILETIME ticks (100 ns since 1601-01-01), 0 when unknown
    /// (protected processes, layout gaps). Identity guard: a pid that gets reused carries a
    /// different creation time, so caches keyed (pid, create_time) stay exact (docs P1).
    pub create_time: u64,
    /// True when the process owns at least one visible top-level window (the "Apps" grouping).
    pub visible: bool,
}

impl ProcCounters {
    /// Working set in MiB (for display).
    #[inline]
    pub fn mem_mib(&self) -> f64 {
        self.working_set as f64 / (1024.0 * 1024.0)
    }

    /// Name to show the user: the friendly display name when known, else the raw exe name.
    #[inline]
    pub fn display_name(&self) -> &str {
        self.friendly_name.as_deref().unwrap_or(&self.name)
    }
}

/// 6.5: classify a Chromium/Electron/WebView2 child process command line into a concise
/// role tag for the grouped list's member rows. Pure (unit-tested, zero-dep). `None` =
/// no tag (browser main process, non-Chromium command line, or unreadable cmdline).
///
/// Recognized: `--type=renderer|gpu-process|utility|crashpad-handler|zygote` plus the
/// standalone `--extension-process` flag. `--type=browser` is the main process (no tag).
pub fn chromium_role(cmdline: &str) -> Option<&'static str> {
    let mut role = None;
    for tok in cmdline.split_whitespace() {
        // Extension processes carry both --extension-process and --type=renderer; the
        // specific tag wins regardless of token order.
        if tok == "--extension-process" {
            return Some("Extension");
        }
        if role.is_none() {
            if let Some(val) = tok.strip_prefix("--type=") {
                role = match val {
                    "renderer" => Some("Renderer"),
                    "gpu-process" => Some("GPU"),
                    "utility" => Some("Utility"),
                    "crashpad-handler" => Some("Crashpad"),
                    "zygote" => Some("Zygote"),
                    _ => None,
                };
            }
        }
    }
    role
}

/// 6.6: RFC 8259 string escaper for the hand-written CLI JSON output (zero-dep: the
/// CLI modes stay dependency-free). Escapes quote, backslash, and the control characters;
/// everything else passes through as UTF-8.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A quoted, escaped JSON string literal.
pub fn json_str(s: &str) -> String {
    format!("\"{}\"", json_escape(s))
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
        let (rx, tx) = net_mbps(prev.net_rx_bytes, cur.net_rx_bytes, prev.net_tx_bytes, cur.net_tx_bytes, wall_ns);
        s.net_rx_mbps = rx;
        s.net_tx_mbps = tx;
    }

    s
}

/// Network throughput (Mbps) between two samples of the cumulative octet counters over an
/// explicit interval. Pure + unit-testable; used when the net sampling cadence differs from
/// the frame cadence (docs P5: the sampler samples the network table every other tick and
/// divides the delta by the true net-sample interval, not the frame interval).
pub fn net_mbps(prev_rx: u64, cur_rx: u64, prev_tx: u64, cur_tx: u64, wall_ns: u64) -> (f64, f64) {
    if wall_ns == 0 {
        return (0.0, 0.0);
    }
    let secs = wall_ns as f64 * 1e-9;
    let rx = cur_rx.saturating_sub(prev_rx) as f64 * 8.0 / secs / 1e6;
    let tx = cur_tx.saturating_sub(prev_tx) as f64 * 8.0 / secs / 1e6;
    (rx, tx)
}

// ---------------------------------------------------------------------------
// Per-process network rates (Phase 4.1: the Processes-tab Net column).
// ---------------------------------------------------------------------------

/// One process's latest known network rates. Filled by the net worker (ETW
/// Kernel-Network); the UI distinguishes **unknown** (no value at all - renders
/// an em-dash, because the worker is not collecting) from **measured idle**
/// (zeros - renders "0 Mbps"). Rates are Mbps (bits per second, decimal - the
/// same convention as [`net_mbps`]).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct NetRates {
    /// Send rate in Mbps.
    pub sent_mbps: f64,
    /// Receive rate in Mbps.
    pub recv_mbps: f64,
}

impl NetRates {
    /// Combined (sent + recv) rate in Mbps - the Net column's sort key.
    #[inline]
    pub fn total(self) -> f64 {
        self.sent_mbps + self.recv_mbps
    }

    /// True when both directions sit under the render-noise threshold: the UI
    /// shows a plain zero instead of direction arrows for genuinely idle rows.
    #[inline]
    pub fn is_idle(self) -> bool {
        self.sent_mbps < 0.05 && self.recv_mbps < 0.05
    }

    /// Build rates from byte deltas observed over `window_secs` seconds.
    /// A non-positive window degrades to a 1-second window (never divides by
    /// zero - R6).
    pub fn from_bytes_delta(sent_bytes: u64, recv_bytes: u64, window_secs: f64) -> Self {
        let secs = if window_secs > 0.0 { window_secs } else { 1.0 };
        Self {
            sent_mbps: bytes_to_mbps(sent_bytes as f64 / secs),
            recv_mbps: bytes_to_mbps(recv_bytes as f64 / secs),
        }
    }
}

/// Bytes per second -> Mbps (bits per second, decimal).
#[inline]
pub fn bytes_to_mbps(bytes_per_sec: f64) -> f64 {
    bytes_per_sec * 8.0 / 1_000_000.0
}

/// Combined disk throughput (read + write) in MiB/s between two samples.
///
/// System-wide disk = sum over processes present in both snapshots (a process that appears or
/// disappears mid-interval contributes nothing rather than corrupting the rate).
pub fn total_disk_mbps(prev: &[ProcCounters], cur: &[ProcCounters], wall_ns: u64) -> f64 {
    if wall_ns == 0 {
        return 0.0;
    }
    let prev_map: HashMap<u32, &ProcCounters> = prev.iter().map(|p| (p.pid, p)).collect();
    let mut bytes = 0f64;
    for p in cur {
        if let Some(pp) = prev_map.get(&p.pid) {
            // Audit M2: recycled pids have no valid baseline (same guard as pair_map).
            if pp.create_time != 0 && p.create_time != 0 && pp.create_time != p.create_time {
                continue;
            }
            bytes += p.read_bytes.saturating_sub(pp.read_bytes) as f64;
            bytes += p.write_bytes.saturating_sub(pp.write_bytes) as f64;
        }
    }
    let secs = wall_ns as f64 * 1e-9;
    bytes / secs / (1024.0 * 1024.0)
}

/// One computed point of system history (what the Performance-tab graphs plot).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HistorySample {
    pub cpu_pct: f64,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    /// Receive throughput, megabits per second.
    pub net_rx_mbps: f64,
    /// Transmit throughput, megabits per second.
    pub net_tx_mbps: f64,
    /// Physical-NIC receive rate (Mbps) — the sampler's physical-adapter filter: the true
    /// wire rate (all-interface sums double-count VPN/virtual/filter-duplicate adapters).
    pub net_phys_rx_mbps: f64,
    /// Physical-NIC transmit rate (Mbps).
    pub net_phys_tx_mbps: f64,
    /// System disk throughput, MiB/s (sum of per-process IO).
    pub disk_mbps: f64,
}

/// Bounded ring buffer of [`HistorySample`]s — oldest points evict when full.
///
/// The sampler feeds it at tick rate; the UI drains a snapshot for graphing. Capacity bounds
/// memory regardless of uptime (120 samples ≈ 2 minutes at 1 Hz).
#[derive(Debug, Clone)]
pub struct HistoryBuffer {
    cap: usize,
    samples: VecDeque<HistorySample>,
}

impl HistoryBuffer {
    pub fn new(cap: usize) -> Self {
        // Audit m7: cap 0 now means truly disabled (no storage, no per-tick work) — the
        // GUI never reads the history, so it runs with 0; CLI --hist/tests keep real caps.
        HistoryBuffer { cap, samples: VecDeque::with_capacity(cap) }
    }

    pub fn push(&mut self, s: HistorySample) {
        if self.cap == 0 {
            return;
        }
        if self.samples.len() == self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Oldest-first view of the retained samples.
    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, HistorySample> {
        self.samples.iter()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

// ---------------------------------------------------------------------------
// Process tree + Apps/Background grouping (chunk 1.4a)
// ---------------------------------------------------------------------------

/// One row of a flattened process tree: the process and its nesting depth (0 = root).
#[derive(Debug, Clone, Copy)]
pub struct TreeRow<'a> {
    pub proc: &'a ProcCounters,
    pub depth: usize,
}

/// Processes split the way Task Manager does: **Apps** — one entry per visible-window process
/// (the app "root"), each carrying its descendant group — and **Background** (everything else:
/// no visible window and no visible-window ancestor, flat, sorted by name).
#[derive(Debug)]
pub struct ProcessGroups<'a> {
    pub apps: Vec<AppGroup<'a>>,
    pub background: Vec<&'a ProcCounters>,
}

/// One app: the window-owning root plus its process group.
#[derive(Debug)]
pub struct AppGroup<'a> {
    pub root: &'a ProcCounters,
    /// Tree order, root first; `depth` is relative to the root (0).
    pub members: Vec<TreeRow<'a>>,
}

/// Depth-first flattening over a subset of `procs`, restricted to the given indices.
///
/// Roots are subset members whose parent is *not* in the subset (covers pid 0, gone parents,
/// and the Apps-vs-Background boundary). Children are visited in (name, pid) order. A visited
/// set makes parent cycles safe: a repeated node is simply not re-emitted.
fn tree_over_subset(procs: &[ProcCounters], subset: &[usize]) -> Vec<(usize, usize)> {
    if subset.is_empty() {
        return Vec::new();
    }
    let subset_pids: HashSet<u32> = subset.iter().map(|&i| procs[i].pid).collect();
    // 5.2 recycled-PID guard: a parent→child link is only accepted when the parent's
    // creation time is not AFTER the child's (a child cannot predate its parent). A stale
    // ppid pointing at a recycled, younger pid drops here and the process becomes a root.
    // Unknown create times (0) keep the link — degradation stays lenient (R6).
    let create_of: HashMap<u32, u64> =
        subset.iter().map(|&i| (procs[i].pid, procs[i].create_time)).collect();
    let mut children: HashMap<u32, Vec<usize>> = HashMap::with_capacity(subset.len());
    for &i in subset {
        let ppid = procs[i].ppid;
        if subset_pids.contains(&ppid) {
            if let (Some(&pc), Some(&cc)) = (create_of.get(&ppid), create_of.get(&procs[i].pid)) {
                if pc != 0 && cc != 0 && pc > cc {
                    continue;
                }
            }
        }
        children.entry(ppid).or_default().push(i);
    }
    for v in children.values_mut() {
        // Cached key: one lowercase alloc per element instead of per comparator call
        // (docs P3, ~7.6x on 210 names). Tuple key preserves the pid tiebreak.
        v.sort_by_cached_key(|&i| (procs[i].display_name().to_lowercase(), procs[i].pid));
    }

    let mut roots: Vec<usize> = subset
        .iter()
        .copied()
        .filter(|&i| !subset_pids.contains(&procs[i].ppid) || procs[i].ppid == procs[i].pid)
        .collect();
    roots.sort_by_cached_key(|&i| (procs[i].display_name().to_lowercase(), procs[i].pid));

    // Explicit stack (reverse-pushed to keep pre-order) — no recursion-depth worry on deep chains.
    let mut stack: Vec<(usize, usize)> =
        roots.into_iter().rev().map(|i| (i, 0)).collect();
    let mut out = Vec::with_capacity(subset.len());
    let mut visited = vec![false; procs.len()];
    while let Some((i, depth)) = stack.pop() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        out.push((i, depth));
        if let Some(kids) = children.get(&procs[i].pid) {
            for &k in kids.iter().rev() {
                stack.push((k, depth + 1));
            }
        }
    }

    // Pure cycles (no root exists): seed each remaining member as a depth-0 root so nothing is
    // dropped. Nesting inside the cycle is best-effort.
    let mut leftover: Vec<usize> = subset.iter().copied().filter(|&i| !visited[i]).collect();
    leftover.sort_by_cached_key(|&i| (procs[i].name.to_lowercase(), procs[i].pid));
    for seed in leftover {
        if visited[seed] {
            continue;
        }
        stack.push((seed, 0));
        while let Some((i, depth)) = stack.pop() {
            if visited[i] {
                continue;
            }
            visited[i] = true;
            out.push((i, depth));
            if let Some(kids) = children.get(&procs[i].pid) {
                for &k in kids.iter().rev() {
                    stack.push((k, depth + 1));
                }
            }
        }
    }
    out
}

/// Flatten the whole process table into a depth-first tree (Task Manager "Details" style).
///
/// Roots are processes whose parent is absent from the table (e.g. pid 0 / System Idle, or a
/// parent that exited between snapshots).
pub fn process_tree(procs: &[ProcCounters]) -> Vec<TreeRow<'_>> {
    let subset: Vec<usize> = (0..procs.len()).collect();
    tree_over_subset(procs, &subset)
        .into_iter()
        .map(|(i, depth)| TreeRow { proc: &procs[i], depth })
        .collect()
}

/// Parent-chain walk cap: a cycle must never hang or fail a tick (R6).
const ANCESTOR_WALK_CAP: usize = 64;

/// Split processes into Apps (one group per visible-window root, descendants nested — a
/// visible-window child of a visible parent is its *own* root, Task-Manager style) and
/// Background (flat, name-sorted). A process joins the group of its nearest visible-window
/// ancestor; processes with none are background.
pub fn group_processes(procs: &[ProcCounters]) -> ProcessGroups<'_> {
    let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(procs.len());
    for (i, p) in procs.iter().enumerate() {
        by_pid.entry(p.pid).or_insert(i);
    }
    // Nearest visible-window ancestor, inclusive of `start`; None when the chain leaves the
    // process table or cycles past the cap.
    let nearest_visible = |start: usize| -> Option<usize> {
        let mut cur = start;
        for _ in 0..ANCESTOR_WALK_CAP {
            if procs[cur].visible {
                return Some(cur);
            }
            let ppid = procs[cur].ppid;
            if ppid == procs[cur].pid {
                return None;
            }
            match by_pid.get(&ppid) {
                Some(&next) => cur = next,
                None => return None,
            }
        }
        None
    };

    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut background: Vec<&ProcCounters> = Vec::new();
    for i in 0..procs.len() {
        match nearest_visible(i) {
            Some(r) => groups.entry(r).or_default().push(i),
            None => background.push(&procs[i]),
        }
    }

    let mut roots: Vec<usize> = groups.keys().copied().collect();
    roots.sort_by_cached_key(|&i| (procs[i].display_name().to_lowercase(), procs[i].pid));
    let mut apps = Vec::with_capacity(roots.len());
    for r in roots {
        let members = groups.remove(&r).unwrap_or_default();
        let tree = tree_over_subset(procs, &members);
        // Cycle edge: the walk may seed a non-root member first; rebase depths on the actual
        // root so the root is always depth 0 and nothing goes negative.
        let root_depth = tree
            .iter()
            .find(|(i, _)| procs[*i].pid == procs[r].pid)
            .map(|(_, d)| *d)
            .unwrap_or(0);
        apps.push(AppGroup {
            root: &procs[r],
            members: tree
                .into_iter()
                .map(|(i, d)| TreeRow {
                    proc: &procs[i],
                    depth: d.saturating_sub(root_depth),
                })
                .collect(),
        });
    }
    background.sort_by_cached_key(|p| (p.display_name().to_lowercase(), p.pid));
    ProcessGroups { apps, background }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, ppid: u32, name: &str, visible: bool) -> ProcCounters {
        ProcCounters { pid, ppid, name: name.to_string(), visible, ..Default::default() }
    }

    #[test]
    fn tree_depths_and_sibling_order() {
        // root(a) -> child(c), root(b); c -> grandchild(d). Children sort by name.
        let procs = vec![
            proc(1, 0, "b.exe", false),
            proc(2, 0, "a.exe", false),
            proc(3, 2, "c.exe", false),
            proc(4, 3, "d.exe", false),
        ];
        let tree = process_tree(&procs);
        let order: Vec<(&str, usize)> = tree.iter().map(|r| (r.proc.name.as_str(), r.depth)).collect();
        assert_eq!(order, vec![("a.exe", 0), ("c.exe", 1), ("d.exe", 2), ("b.exe", 0)]);
    }

    #[test]
    fn tree_orphans_become_roots() {
        // Parent 99 is gone: its child must still appear, at depth 0.
        let procs = vec![proc(10, 99, "orphan.exe", false), proc(11, 0, "root.exe", false)];
        let tree = process_tree(&procs);
        assert_eq!(tree.len(), 2);
        assert!(tree.iter().any(|r| r.proc.pid == 10 && r.depth == 0));
        assert!(tree.iter().all(|r| r.depth == 0), "orphans/roots must be depth 0");
    }

    /// 5.2 recycled-PID guard: a child whose create_time predates its (in-table) parent's
    /// is an impossible link — the ppid must point at a recycled pid. The child becomes a
    /// root instead of nesting under a process born after it. Equal/unknown times stay lenient.
    #[test]
    fn tree_drops_false_parent_links_from_pid_recycling() {
        let mut parent = proc(10, 1, "parent.exe", false);
        parent.create_time = 100;
        let mut child = proc(20, 10, "child.exe", false);
        child.create_time = 50; // predates the parent -> impossible link
        let procs = [parent, child];
        let tree = process_tree(&procs);
        assert!(
            tree.iter().all(|r| r.depth == 0),
            "false parent link must drop: {:?}",
            tree.iter().map(|r| (r.proc.pid, r.depth)).collect::<Vec<_>>()
        );
        // Valid chronology keeps the nesting.
        let mut parent2 = proc(10, 1, "parent.exe", false);
        parent2.create_time = 50;
        let mut child2 = proc(20, 10, "child.exe", false);
        child2.create_time = 100;
        let procs2 = [parent2, child2];
        let tree2 = process_tree(&procs2);
        assert_eq!(tree2[1].depth, 1, "valid parent-child stays nested");
        // Unknown create times (0) stay lenient.
        let procs3 = [proc(10, 1, "p.exe", false), proc(20, 10, "c.exe", false)];
        let tree3 = process_tree(&procs3);
        assert_eq!(tree3[1].depth, 1, "unknown times keep the link");
    }

    #[test]
    fn tree_survives_cycles() {
        // 20 -> 21 -> 22 -> 20 (cycle). Nothing may panic or loop; every proc appears once.
        let procs = vec![proc(20, 22, "x.exe", false), proc(21, 20, "y.exe", false), proc(22, 21, "z.exe", false)];
        let tree = process_tree(&procs);
        assert_eq!(tree.len(), 3, "cycle must not drop or duplicate rows");
    }

    #[test]
    fn grouping_splits_apps_from_background() {
        let procs = vec![
            proc(1, 0, "app.exe", true),
            proc(2, 1, "app-child.exe", true),
            proc(3, 0, "svc.exe", false),
        ];
        let g = group_processes(&procs);
        // Two window-owning processes = two app groups (a visible child of a visible parent
        // is its own root, Task-Manager style — not nested under the parent).
        assert_eq!(g.apps.len(), 2);
        assert_eq!(g.background.len(), 1);
        assert_eq!(g.background[0].name, "svc.exe");
        assert!(g.apps.iter().all(|a| a.members.len() == 1));
        // Roots are name-sorted ('-' sorts before '.').
        assert_eq!(g.apps[0].root.name, "app-child.exe");
        assert_eq!(g.apps[1].root.name, "app.exe");
    }

    #[test]
    fn display_name_and_sorting_use_friendly_names() {
        // display_name falls back to the raw exe name...
        let plain = proc(1, 0, "chrome.exe", false);
        assert_eq!(plain.display_name(), "chrome.exe");
        // ...and prefers the friendly name when present.
        let mut named = proc(2, 0, "chrome.exe", false);
        named.friendly_name = Some("Google Chrome".to_string());
        assert_eq!(named.display_name(), "Google Chrome");

        // App roots sort by DISPLAY name: "zz.exe" with friendly "Beta App" sorts after
        // "aa.exe" (no friendly), even though its raw name sorts last.
        let mut zz = proc(10, 0, "zz.exe", true);
        zz.friendly_name = Some("Beta App".to_string());
        let aa = proc(20, 0, "aa.exe", true);
        let procs = vec![zz, aa];
        let g = group_processes(&procs);
        assert_eq!(g.apps[0].root.pid, 20, "aa.exe must sort before 'Beta App'");
        assert_eq!(g.apps[1].root.pid, 10);

        // Background sorts by display name too.
        let mut svc = proc(30, 0, "zzsvc.exe", false);
        svc.friendly_name = Some("Alpha Service".to_string());
        let other = proc(40, 0, "beta.exe", false);
        let procs = vec![svc, other];
        let g = group_processes(&procs);
        assert_eq!(g.background[0].pid, 30, "'Alpha Service' must sort before beta.exe");
    }

    #[test]
    fn grouping_nests_hidden_descendants_under_visible_ancestor() {
        // shell root with a hidden helper chain; a visible tool child becomes its OWN root
        // with its hidden child; nothing lands in background.
        let procs = vec![
            proc(1, 0, "shell.exe", true),
            proc(2, 1, "helper.exe", false),
            proc(3, 2, "deep.exe", false),
            proc(4, 1, "tool.exe", true),
            proc(5, 4, "tool-child.exe", false),
        ];
        let g = group_processes(&procs);
        assert_eq!(g.apps.len(), 2, "shell + tool roots");
        let shell = g.apps.iter().find(|a| a.root.name == "shell.exe").unwrap();
        assert_eq!(shell.members.len(), 3, "shell + helper + deep");
        assert_eq!(shell.members[0].depth, 0);
        assert_eq!(shell.members[1].depth, 1);
        assert_eq!(shell.members[2].depth, 2);
        let tool = g.apps.iter().find(|a| a.root.name == "tool.exe").unwrap();
        assert_eq!(tool.members.len(), 2);
        assert_eq!(tool.members[1].proc.name, "tool-child.exe");
        assert!(g.background.is_empty());
    }

    #[test]
    fn grouping_cycle_is_safe() {
        // a (visible) <-> b (hidden): b joins a's group; nothing hangs, nothing drops.
        let procs = vec![
            proc(10, 11, "a.exe", true),
            proc(11, 10, "b.exe", false),
        ];
        let g = group_processes(&procs);
        assert_eq!(g.apps.len(), 1);
        assert_eq!(g.apps[0].members.len(), 2);
        assert!(g.background.is_empty());
    }

    #[test]
    fn grouping_orphans_without_visible_ancestor_are_background() {
        let procs = vec![
            proc(1, 2, "svc.exe", false),
            proc(2, 3, "services.exe", false),
        ];
        let g = group_processes(&procs);
        assert!(g.apps.is_empty());
        assert_eq!(g.background.len(), 2);
    }

    #[test]
    fn total_disk_mbps_sums_processes_and_ignores_churn() {
        let a = vec![
            proc(1, 0, "x.exe", false),
            proc(2, 0, "y.exe", false), // disappears before the next sample
        ];
        let mut c1 = a[0].clone();
        c1.read_bytes = 5 * 1024 * 1024;
        c1.write_bytes = 5 * 1024 * 1024;
        let mut c2 = proc(3, 0, "z.exe", false); // fresh pid: true churn, not in prev
        c2.read_bytes = 99 * 1024 * 1024; // must not count
        let c = vec![c1, c2];
        let mbps = total_disk_mbps(&a, &c, 1_000_000_000); // over 1 s
        assert!((mbps - 10.0).abs() < 0.01, "got {mbps}");
    }

    #[test]
    fn history_buffer_evicts_oldest_and_keeps_order() {
        let mut h = HistoryBuffer::new(3);
        for i in 0..5 {
            h.push(HistorySample { cpu_pct: i as f64, ..Default::default() });
        }
        assert_eq!(h.len(), 3);
        let vals: Vec<f64> = h.iter().map(|s| s.cpu_pct).collect();
        assert_eq!(vals, vec![2.0, 3.0, 4.0]);
    }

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

    /// P5: the net helper divides by an explicit interval — the sampler calls it with the true
    /// net-sample span (2 frames), not the frame span.
    #[test]
    fn net_mbps_uses_the_given_interval() {
        // 1.25 MB in 2 s = 5 Mbps (the same bytes over 1 s would be 10).
        let (rx, tx) = net_mbps(0, 1_250_000, 0, 625_000, 2_000_000_000);
        assert!((rx - 5.0).abs() < 0.01, "rx got {rx}");
        assert!((tx - 2.5).abs() < 0.01, "tx got {tx}");
        // Zero interval degrades to zero, never divides by zero.
        assert_eq!(net_mbps(0, 999, 0, 999, 0), (0.0, 0.0));
        // Counter reset (cumulative wrap) saturates to zero delta, never negative.
        let (rx2, tx2) = net_mbps(5_000_000, 1_000, 5_000_000, 1_000, 1_000_000_000);
        assert_eq!((rx2, tx2), (0.0, 0.0));
    }

    // -- Phase 4.1: per-process net rates --------------------------------------

    #[test]
    fn net_rates_from_bytes_delta() {
        // 1.25 MB/s = 10 Mbps both ways over a 1 s window.
        let n = NetRates::from_bytes_delta(1_250_000, 1_250_000, 1.0);
        assert!((n.sent_mbps - 10.0).abs() < 0.01, "sent got {}", n.sent_mbps);
        assert!((n.recv_mbps - 10.0).abs() < 0.01, "recv got {}", n.recv_mbps);
        // Same bytes over a 2 s window = half the rate.
        let n2 = NetRates::from_bytes_delta(1_250_000, 1_250_000, 2.0);
        assert!((n2.sent_mbps - 5.0).abs() < 0.01);
        // A non-positive window degrades to 1 s, never divides by zero (R6).
        let n3 = NetRates::from_bytes_delta(1_250_000, 0, 0.0);
        assert!((n3.sent_mbps - 10.0).abs() < 0.01);
        assert_eq!(n3.recv_mbps, 0.0);
    }

    #[test]
    fn net_rates_total_and_idle() {
        let n = NetRates { sent_mbps: 2.5, recv_mbps: 0.3 };
        assert!((n.total() - 2.8).abs() < 1e-9);
        assert!(!n.is_idle(), "2.5 Mbps sent is not idle");
        let idle = NetRates { sent_mbps: 0.01, recv_mbps: 0.04 };
        assert!(idle.is_idle(), "both directions under noise is idle");
        assert!(!NetRates { sent_mbps: 0.0, recv_mbps: 0.2 }.is_idle());
        assert!(NetRates::default().is_idle());
    }

    #[test]
    fn bytes_to_mbps_is_decimal_bits() {
        // 125_000 B/s * 8 = 1 Mbit/s = 1 Mbps (decimal, matching net_mbps).
        assert!((bytes_to_mbps(125_000.0) - 1.0).abs() < 1e-9);
        assert_eq!(bytes_to_mbps(0.0), 0.0);
    }

    #[test]
    fn chromium_role_classifies_child_types() {
        // 6.5: concise role tags for Chromium/Electron/WebView2 children.
        assert_eq!(chromium_role("chrome.exe --type=renderer --field-trial=abc"), Some("Renderer"));
        assert_eq!(chromium_role("chrome.exe --type=gpu-process"), Some("GPU"));
        assert_eq!(chromium_role("chrome.exe --type=utility --utility-sub-type=network.mojom.NetworkService"), Some("Utility"));
        assert_eq!(chromium_role("chrome.exe --type=crashpad-handler"), Some("Crashpad"));
        assert_eq!(chromium_role("chrome.exe --type=zygote"), Some("Zygote"));
        assert_eq!(chromium_role("chrome.exe --extension-process --type=renderer"), Some("Extension"));
        assert_eq!(chromium_role("chrome.exe --type=renderer --extension-process"), Some("Extension"));
        // Main process / unknown type / non-Chromium: no tag.
        assert_eq!(chromium_role("chrome.exe --type=browser"), None);
        assert_eq!(chromium_role("chrome.exe --type=weird"), None);
        assert_eq!(chromium_role("notepad.exe"), None);
        assert_eq!(chromium_role(""), None);
        // The flag must be a standalone token, not a substring of an argument value.
        assert_eq!(chromium_role("app.exe --msg=--type=renderer"), None);
    }

    #[test]
    fn json_escape_rfc8259_basics() {
        // 6.6: the CLI JSON escaper.
        assert_eq!(json_escape("plain"), "plain");
        assert_eq!(json_escape("a\"b"), "a\\\"b");
        assert_eq!(json_escape("a\\b"), "a\\\\b");
        assert_eq!(json_escape("a\nb"), "a\\nb");
        assert_eq!(json_escape("a\tb"), "a\\tb");
        assert_eq!(json_escape("a\u{1}b"), "a\\u0001b");
        assert_eq!(json_str("hi"), "\"hi\"");
        // UTF-8 passes through untouched.
        assert_eq!(json_escape("café ✓"), "café ✓");
        assert_eq!(json_escape(""), "");
    }
}
