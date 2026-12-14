//! 8.1 Spike-Attributing Bounded Flight Recorder — pure core model.
//!
//! Owner ask 2026-12-13: hovering a past spike on the Performance graphs must identify *what*
//! caused it, even if the process already exited. The sampler computes the top-3 contributing
//! processes per tick (CPU% and disk MiB/s — the two metrics derivable from `ProcCounters`
//! deltas alone) and interns their names so the ring buffer stays under a few MB even at the
//! 60-minute / 3,600-bucket retention.
//!
//! Design notes:
//! - `NameInterner` dedupes names into `Arc<str>`; buckets store a `u32` index, so a busy
//!   3,600-bucket window costs one interner table + a few hundred bytes of indices per bucket.
//! - `Contributor` is `Copy` (interned index + pid + value), keeping `BucketAttribution` `Copy`
//!   and the buffer allocation-free per push.
//! - Net/GPU attribution slots exist for forward-compat (per-process net needs the ETW path);
//!   they stay zero until a source is wired. CPU + disk are populated by the sampler today.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::{ProcCounters, cpu_pct, disk_mbps};

/// Deduplicating string table: `intern` returns a stable index; `get` resolves it back.
#[derive(Debug, Default, Clone)]
pub struct NameInterner {
    names: Vec<Arc<str>>,
    map: HashMap<String, u32>,
}

impl NameInterner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `s`, returning its index (reusing an existing one when the name repeats).
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&idx) = self.map.get(s) {
            return idx;
        }
        let idx = self.names.len() as u32;
        self.names.push(Arc::from(s));
        self.map.insert(s.to_string(), idx);
        idx
    }

    /// Resolve an interned index; out-of-range yields `"<gone>"` so a tooltip never panics.
    pub fn get(&self, idx: u32) -> &str {
        self.names.get(idx as usize).map(|a| a.as_ref()).unwrap_or("<gone>")
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// One contributing process at a spike: interned name + pid + metric value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Contributor {
    pub name_idx: u32,
    pub pid: u32,
    pub value: f64,
}

impl Contributor {
    pub fn is_empty(&self) -> bool {
        self.pid == 0 && self.value == 0.0
    }
}

/// Top-3 contributors per metric for one history bucket. `net`/future `gpu` stay zero until a
/// per-process source exists (CPU + disk are derivable from `ProcCounters` deltas alone).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BucketAttribution {
    pub cpu: [Contributor; 3],
    pub disk: [Contributor; 3],
    pub net: [Contributor; 3],
}

impl BucketAttribution {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Collect a `prev`->`cur` process pair map (keyed pid), skipping pids absent from `prev`
/// (new processes have no delta baseline this tick). HashMap-indexed so a 1 Hz tick stays
/// well inside the budget even with ~500 processes.
fn pair_map<'a>(prev: &'a [ProcCounters], cur: &'a [ProcCounters]) -> Vec<(u32, &'a ProcCounters, &'a ProcCounters)> {
    let prev_map: HashMap<u32, &ProcCounters> = prev.iter().map(|p| (p.pid, p)).collect();
    let mut out = Vec::with_capacity(cur.len());
    for c in cur {
        if let Some(p) = prev_map.get(&c.pid) {
            // Audit M2: a recycled pid (create_time mismatch, both known) has no valid
            // delta baseline — skip it instead of reporting a corrupted spike.
            if p.create_time != 0 && c.create_time != 0 && p.create_time != c.create_time {
                continue;
            }
            out.push((c.pid, *p, c));
        }
    }
    out
}

/// Top-3 CPU% contributors between two process snapshots. `num_cpus` normalizes to a share of
/// total CPU (matches the per-row `cpu_pct` display). Ties break by pid for determinism.
pub fn top_cpu_contributors(
    prev: &[ProcCounters],
    cur: &[ProcCounters],
    wall_ns: u64,
    num_cpus: usize,
) -> [Contributor; 3] {
    let mut rows: Vec<Contributor> = pair_map(prev, cur)
        .iter()
        .map(|(pid, p, c)| Contributor {
            name_idx: u32::MAX, // placeholder; caller interns the display name
            pid: *pid,
            value: cpu_pct(p, c, wall_ns, num_cpus),
        })
        .filter(|c| c.value > 0.0)
        .collect();
    top3(&mut rows);
    let mut out = [Contributor::default(); 3];
    for (i, c) in rows.into_iter().take(3).enumerate() {
        out[i] = c;
    }
    out
}

/// Top-3 disk MiB/s contributors between two process snapshots. Ties break by pid.
pub fn top_disk_contributors(
    prev: &[ProcCounters],
    cur: &[ProcCounters],
    wall_ns: u64,
) -> [Contributor; 3] {
    let mut rows: Vec<Contributor> = pair_map(prev, cur)
        .iter()
        .map(|(pid, p, c)| Contributor {
            name_idx: u32::MAX,
            pid: *pid,
            value: disk_mbps(p, c, wall_ns),
        })
        .filter(|c| c.value > 0.0)
        .collect();
    top3(&mut rows);
    let mut out = [Contributor::default(); 3];
    for (i, c) in rows.into_iter().take(3).enumerate() {
        out[i] = c;
    }
    out
}

/// In-place top-3 selection (desc by value, then asc by pid) — partial sort, cheap for ~n rows.
fn top3(rows: &mut Vec<Contributor>) {
    rows.sort_by(|a, b| {
        b.value
            .partial_cmp(&a.value)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pid.cmp(&b.pid))
    });
    rows.truncate(3);
}

/// Intern a `top_*_contributors` result's names against `interner`, filling `name_idx`.
pub fn intern_contributors(rows: &mut [Contributor], procs: &[ProcCounters], interner: &mut NameInterner) {
    for c in rows.iter_mut() {
        if c.is_empty() {
            continue;
        }
        if let Some(p) = procs.iter().find(|p| p.pid == c.pid) {
            c.name_idx = interner.intern(p.display_name());
        }
    }
}

// ---------------------------------------------------------------------------
// Frame path (live hover tooltip): resolved names, no interner indirection.
// ---------------------------------------------------------------------------

/// One contributing process carried on a live frame for the hover tooltip: the resolved
/// display name as a shared `Arc<str>` (the interner dedupes upstream; the frame just shares).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpikeContributor {
    pub name: Arc<str>,
    pub pid: u32,
    pub value: f64,
}

impl SpikeContributor {
    pub fn is_empty(&self) -> bool {
        self.pid == 0 && self.value == 0.0
    }
}

/// Per-tick attribution for the live frame (CPU + disk populated; net reserved).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpikeAttribution {
    pub cpu: [SpikeContributor; 3],
    pub disk: [SpikeContributor; 3],
    pub net: [SpikeContributor; 3],
}

fn empty3() -> [SpikeContributor; 3] {
    [
        SpikeContributor::default(),
        SpikeContributor::default(),
        SpikeContributor::default(),
    ]
}

fn resolve(rows: &[Contributor], procs: &[ProcCounters]) -> [SpikeContributor; 3] {
    let mut out = empty3();
    for (i, c) in rows.iter().enumerate().take(3) {
        if c.is_empty() {
            continue;
        }
        let name = procs
            .iter()
            .find(|p| p.pid == c.pid)
            .map(|p| Arc::from(p.display_name()))
            .unwrap_or_else(|| Arc::from("<gone>"));
        out[i] = SpikeContributor { name, pid: c.pid, value: c.value };
    }
    out
}

/// Compute the live per-tick attribution: top-3 CPU% and disk MiB/s between two snapshots,
/// with resolved display names. `num_cpus` normalizes CPU to a share of total.
pub fn compute_attribution(
    prev: &[ProcCounters],
    cur: &[ProcCounters],
    wall_ns: u64,
    num_cpus: usize,
) -> SpikeAttribution {
    let cpu = top_cpu_contributors(prev, cur, wall_ns, num_cpus);
    let disk = top_disk_contributors(prev, cur, wall_ns);
    SpikeAttribution {
        cpu: resolve(&cpu, cur),
        disk: resolve(&disk, cur),
        net: empty3(),
    }
}

/// A bounded ring of attributed history buckets (oldest evicts when full). Mirrors
/// `HistoryBuffer`'s retention contract but carries per-bucket top-3 attribution.
#[derive(Debug, Clone)]
pub struct FlightRecorder {
    cap: usize,
    buckets: VecDeque<Bucket>,
    pub interner: NameInterner,
}

#[derive(Debug, Clone, Copy)]
pub struct Bucket {
    pub cpu_pct: f64,
    pub disk_mbps: f64,
    pub attribution: BucketAttribution,
}

impl FlightRecorder {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            buckets: VecDeque::with_capacity(cap.max(1)),
            interner: NameInterner::new(),
        }
    }

    pub fn push(&mut self, b: Bucket) {
        if self.buckets.len() == self.cap {
            self.buckets.pop_front();
        }
        self.buckets.push_back(b);
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, Bucket> {
        self.buckets.iter()
    }

    pub fn get(&self, i: usize) -> Option<&Bucket> {
        self.buckets.get(i)
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, name: &str, user: u64, read: u64, write: u64) -> ProcCounters {
        ProcCounters {
            pid,
            name: name.to_string(),
            user_ticks: user,
            read_bytes: read,
            write_bytes: write,
            ..Default::default()
        }
    }

    #[test]
    fn interner_dedupes_and_resolves() {
        let mut it = NameInterner::new();
        let a = it.intern("chrome.exe");
        let b = it.intern("chrome.exe");
        let c = it.intern("cmd.exe");
        assert_eq!(a, b, "same name reuses the index");
        assert_ne!(a, c);
        assert_eq!(it.get(a), "chrome.exe");
        assert_eq!(it.get(c), "cmd.exe");
        assert_eq!(it.get(9999), "<gone>", "out-of-range never panics");
        assert_eq!(it.len(), 2);
    }

    #[test]
    fn top_cpu_and_disk_pick_the_heaviest_three() {
        // prev baseline (all zero) -> cur deltas.
        let prev = vec![proc(1, "a", 0, 0, 0), proc(2, "b", 0, 0, 0), proc(3, "c", 0, 0, 0), proc(4, "d", 0, 0, 0)];
        let cur = vec![
            proc(1, "a", 100, 0, 0),  // light
            proc(2, "b", 900, 0, 0),  // heavy
            proc(3, "c", 500, 0, 0),  // mid
            proc(4, "d", 700, 0, 0),  // upper-mid
        ];
        let cpu = top_cpu_contributors(&prev, &cur, 1_000_000_000, 4);
        assert_eq!(cpu[0].pid, 2, "heaviest leads");
        assert_eq!(cpu[1].pid, 4);
        assert_eq!(cpu[2].pid, 3);
        // Only 3 slots: pid 1 (lightest) is dropped.

        let dprev = vec![proc(1, "a", 0, 0, 0), proc(2, "b", 0, 0, 0)];
        let dcur = vec![proc(1, "a", 0, 5_000_000, 0), proc(2, "b", 0, 1_000_000, 0)];
        let disk = top_disk_contributors(&dprev, &dcur, 1_000_000_000);
        assert_eq!(disk[0].pid, 1, "heaviest disk leads");
        assert!(disk[1].value > 0.0);
    }

    #[test]
    fn contributors_intern_to_display_names() {
        let mut it = NameInterner::new();
        let prev = vec![proc(7, "chrome", 0, 0, 0)];
        let cur = vec![proc(7, "chrome", 400, 0, 0)];
        let mut rows = top_cpu_contributors(&prev, &cur, 1_000_000_000, 1);
        intern_contributors(&mut rows, &cur, &mut it);
        assert!(!rows[0].is_empty());
        assert_eq!(it.get(rows[0].name_idx), "chrome");
    }

    #[test]
    fn recorder_evicts_oldest_and_keeps_order() {
        let mut r = FlightRecorder::new(3);
        for i in 0..5 {
            r.push(Bucket { cpu_pct: i as f64, disk_mbps: 0.0, attribution: BucketAttribution::empty() });
        }
        assert_eq!(r.len(), 3);
        assert_eq!(r.cap(), 3);
        let vals: Vec<f64> = r.iter().map(|b| b.cpu_pct).collect();
        assert_eq!(vals, vec![2.0, 3.0, 4.0], "oldest two evicted, order kept");
    }

    /// 8.1 verify: the heap ceiling for a full 60-minute (3,600-bucket) recorder with
    /// populated attribution. Core is zero-dep (no platform heap-walk), and `VecDeque` is a
    /// contiguous ring buffer, so the allocation is exactly `cap * size_of::<Bucket>()` plus
    /// the interner table. We fill a real recorder at scale (exercising push/evict) and assert
    /// the computed allocation stays under 3 MB.
    #[test]
    fn heap_ceiling_for_3600_buckets() {
        let mut r = FlightRecorder::new(3600);
        // Fill with realistic attributed buckets: 3 CPU + 3 disk contributors each, interned
        // names cycling through a small pool (worst case for the interner is bounded anyway).
        let names = ["chrome.exe", "msedge.exe", "cmd.exe", "powershell.exe", "svchost.exe"];
        let mut it_probe = NameInterner::new();
        let idx: Vec<u32> = names.iter().map(|n| it_probe.intern(n)).collect();
        for i in 0..3600 {
            let mk = |slot: usize| Contributor {
                name_idx: idx[slot % idx.len()],
                pid: (i as u32) + slot as u32,
                value: (slot as f64) + 1.0,
            };
            r.push(Bucket {
                cpu_pct: i as f64,
                disk_mbps: 0.5,
                attribution: BucketAttribution {
                    cpu: [mk(0), mk(1), mk(2)],
                    disk: [mk(3), mk(4), mk(0)],
                    net: [Contributor::default(); 3],
                },
            });
        }
        assert_eq!(r.len(), 3600);
        assert_eq!(r.cap(), 3600);
        // Exact ring allocation (VecDeque is contiguous) + a generous interner/table allowance.
        let ring_bytes = r.cap() * std::mem::size_of::<Bucket>();
        let total = ring_bytes + r.interner.len() * 64 + 4096;
        assert!(
            total < 3 * 1024 * 1024,
            "3,600 attributed buckets must stay under 3 MB (ring {ring_bytes} B + interner)"
        );
    }

    /// Structural size guarantee: each bucket is Copy and small, so 3,600 buckets are bounded
    /// by `3600 * size_of::<Bucket>()` + the interner. This is the real ceiling proof without a
    /// platform heap-walk dependency in core (zero-dep rule).
    #[test]
    fn structural_size_bound_for_3600_buckets() {
        let bucket = std::mem::size_of::<Bucket>();
        let contrib = std::mem::size_of::<Contributor>();
        let attr = std::mem::size_of::<BucketAttribution>();
        // 9 contributors * 16 bytes = 144, plus the two f64 metrics.
        assert_eq!(contrib, 16, "Contributor must be 16 bytes (u32+u32+f64)");
        assert_eq!(attr, 9 * 16, "BucketAttribution = 9 contributors");
        let total = 3600 * bucket + 3600 * 8; // + slack for VecDeque growth
        assert!(
            total < 3 * 1024 * 1024,
            "structural bound {total} bytes must be under 3 MB"
        );
    }
}