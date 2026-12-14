//! Performance page (parity build): per-component sidebar + resource pages, TM-style.
//!
//! Sidebar: CPU / Memory / Disk 0..n / real NICs / GPUs — each item carries a mini
//! activity-graph thumbnail + a name line + a detail line ("9% 4.20 GHz", "28.7/31.6 GB
//! (91%)", "SATA · 0%", "S: 0 R: 0 Kbps"); clicking selects. The selected component gets a
//! page: caption + graph(s) + stat fields (device name top-right). CPU page has the
//! Total ↔ Logical-processors toggle (per-core grid, TM-style). Data comes from
//! [`ngtm_platform::perf_data`]; [`PerfHist`] retains ≤120 samples (~2 min) per component
//! and per logical core.
//!
//! The scaling math stays pure and unit-tested; widgets only paint what it returns. Units:
//! CPU percent, disk MiB/s, network Mbps/Kbps adaptive, memory bytes. Empty history renders
//! em-dashes / flat graphs — never a panic (R6).

use gpui::{
    canvas, div, point, prelude::*, px, rgb, Bounds, IntoElement, PathBuilder, Pixels, ScrollHandle, Window,
};
use ngtm_core::flight::SpikeAttribution;
use ngtm_core::sensors::{SensorKind, SensorSnapshot};
use ngtm_platform::perf_data::{PerfSnapshot, PerfStatics};
use std::collections::{HashMap, VecDeque};

use crate::tokens::{self, accents, Theme};

/// Default timeline window (seconds of 1 Hz samples). The top-bar dropdown drives the cap.
pub const DEFAULT_WINDOW: usize = 60;

/// Sidebar selection. `Disk`/`Net`/`Gpu` carry the component index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PerfSel {
    Cpu,
    Mem,
    Disk(usize),
    Net(usize),
    Gpu(usize),
}

/// CPU graph view: single total line, or the per-core grid (TM toggle).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CpuView {
    #[default]
    Total,
    PerCore,
}

/// Round 53 item 3: spike-attribution ring cap — one bucket per frame is plenty for the
/// "top: ..." tooltip, and a 24h window (86400 frames) would otherwise retain 86400
/// `SpikeAttribution`s (names are Arc<str> clones). processes.rs maps graph indices
/// through the retention offset when the two rings diverge.
const ATTR_MAX: usize = 3600;

/// Per-component rolling history, pushed once per frame while the tab is active (warmup
/// frames skipped by the caller — PDH's first collect can report a bogus spike).
pub struct PerfHist {
    /// Retained samples per series = timeline window seconds (dropdown-driven).
    pub cap: usize,
    pub cpu: VecDeque<f64>,
    /// One series per logical core (TM per-core grid).
    pub cpu_cores: Vec<VecDeque<f64>>,
    pub mem_used: VecDeque<f64>,
    pub mem_total: u64,
    /// Indexed by physical-disk number: `[active_pct, read_bps, write_bps]`.
    pub disks: Vec<VecDeque<[f64; 3]>>,
    /// Parallel to the snapshot's PDH-ordered NIC list: `[rx_bps, tx_bps]`.
    pub nets: Vec<VecDeque<[f64; 2]>>,
    pub gpus: Vec<VecDeque<f64>>,
    /// Per GPU: per-engine series (label, ring) in first-seen order.
    pub gpu_engines: Vec<Vec<(&'static str, VecDeque<f64>)>>,
    /// Per GPU: dedicated/shared usage bytes (memory graph slots).
    pub gpu_ded: Vec<VecDeque<f64>>,
    pub gpu_shared: Vec<VecDeque<f64>>,
    /// 8.1 spike attribution: top-3 contributors per bucket, parallel to the CPU bucket ring
    /// (one entry per pushed frame). Powers the hover tooltip's "what caused this spike".
    pub attr: VecDeque<SpikeAttribution>,
}

impl Default for PerfHist {
    fn default() -> Self {
        Self {
            cap: DEFAULT_WINDOW,
            cpu: VecDeque::new(),
            cpu_cores: Vec::new(),
            mem_used: VecDeque::new(),
            mem_total: 0,
            disks: Vec::new(),
            nets: Vec::new(),
            gpus: Vec::new(),
            gpu_engines: Vec::new(),
            gpu_ded: Vec::new(),
            gpu_shared: Vec::new(),
            attr: VecDeque::new(),
        }
    }
}

/// Retain only the newest `cap` samples of every series (timeline dropdown change).
pub fn set_cap(h: &mut PerfHist, cap: usize) {
    fn trim<T>(q: &mut VecDeque<T>, cap: usize) {
        while q.len() > cap {
            q.pop_front();
        }
        // Audit C6: pop_front never returns memory — a 24h->60s window switch would
        // otherwise leak the peak capacity until exit.
        if q.capacity() > cap.saturating_mul(2) {
            q.shrink_to_fit();
        }
    }
    h.cap = cap;
    trim(&mut h.cpu, cap);
    for q in h.cpu_cores.iter_mut() {
        trim(q, cap);
    }
    trim(&mut h.mem_used, cap);
    for q in h.disks.iter_mut() {
        trim(q, cap);
    }
    for q in h.nets.iter_mut() {
        trim(q, cap);
    }
    for q in h.gpus.iter_mut() {
        trim(q, cap);
    }
    for es in h.gpu_engines.iter_mut() {
        for (_, q) in es.iter_mut() {
            trim(q, cap);
        }
    }
    for q in h.gpu_ded.iter_mut() {
        trim(q, cap);
    }
    for q in h.gpu_shared.iter_mut() {
        trim(q, cap);
    }
    trim(&mut h.attr, cap.min(ATTR_MAX));
}

fn push_cap<T: Copy>(v: &mut VecDeque<T>, x: T, cap: usize) {
    if v.len() >= cap {
        v.pop_front();
    }
    v.push_back(x);
}

impl PerfHist {
    pub fn push(&mut self, s: &PerfSnapshot) {
        let cap = self.cap;
        push_cap(&mut self.cpu, s.cpu_total_pct, cap);
        while self.cpu_cores.len() < s.cpu_per_core.len() {
            self.cpu_cores.push(VecDeque::new());
        }
        for (i, v) in s.cpu_per_core.iter().enumerate() {
            push_cap(&mut self.cpu_cores[i], *v, cap);
        }
        let used = s.mem.total.saturating_sub(s.mem.avail.min(s.mem.total));
        push_cap(&mut self.mem_used, used as f64, cap);
        self.mem_total = s.mem.total;
        while self.disks.len() < s.disk.len() {
            self.disks.push(VecDeque::new());
        }
        for (i, d) in s.disk.iter().enumerate() {
            push_cap(&mut self.disks[i], [d.active_pct, d.read_bps, d.write_bps], cap);
        }
        while self.nets.len() < s.net.len() {
            self.nets.push(VecDeque::new());
        }
        for (i, n) in s.net.iter().enumerate() {
            push_cap(&mut self.nets[i], [n.rx_bps, n.tx_bps], cap);
        }
        while self.gpus.len() < s.gpu.len() {
            self.gpus.push(VecDeque::new());
        }
        for (i, g) in s.gpu.iter().enumerate() {
            push_cap(&mut self.gpus[i], g.util_pct, cap);
        }
        while self.gpu_engines.len() < s.gpu.len() {
            self.gpu_engines.push(Vec::new());
        }
        while self.gpu_ded.len() < s.gpu.len() {
            self.gpu_ded.push(VecDeque::new());
        }
        while self.gpu_shared.len() < s.gpu.len() {
            self.gpu_shared.push(VecDeque::new());
        }
        for (i, g) in s.gpu.iter().enumerate() {
            // Audit m8: a known engine missing from this tick still advances one slot
            // (0.0) — otherwise its ring drifts off the shared time axis.
            for pos in 0..self.gpu_engines[i].len() {
                let known = self.gpu_engines[i][pos].0;
                if !g.engines.iter().any(|(l, _)| *l == known) {
                    push_cap(&mut self.gpu_engines[i][pos].1, 0.0, cap);
                }
            }
            for (label, v) in &g.engines {
                if let Some(pos) = self.gpu_engines[i].iter().position(|(l, _)| l == label) {
                    push_cap(&mut self.gpu_engines[i][pos].1, *v, cap);
                } else {
                    let mut q = VecDeque::new();
                    push_cap(&mut q, *v, cap);
                    self.gpu_engines[i].push((*label, q));
                }
            }
            push_cap(&mut self.gpu_ded[i], g.dedicated_bytes as f64, cap);
            push_cap(&mut self.gpu_shared[i], g.shared_bytes as f64, cap);
        }
    }
}

/// Retain one attribution bucket parallel to the CPU ring (non-Copy: names are Arc<str>).
impl PerfHist {
    pub fn push_attr(&mut self, a: SpikeAttribution) {
        // Round 53 item 3: independent cap — attr never exceeds ATTR_MAX buckets even
        // when the window (and the CPU ring) grows past it.
        let cap = self.cap.min(ATTR_MAX);
        if self.attr.len() >= cap {
            self.attr.pop_front();
        }
        self.attr.push_back(a);
    }
}

/// One sidebar row: selection, name line, detail line, mini-graph series + its y scale
/// (Some = fixed 0..max; None = autoscale).
pub struct SidebarItem {
    pub sel: PerfSel,
    pub label: String,
    pub detail: String,
    pub series: Vec<f64>,
    pub y_max: Option<f64>,
}

/// Generic sidebar kind for a NIC (owner 2026-12-12: "Ethernet"/"WiFi" labels; the
/// hardware name rides the detail line).
fn net_kind(name: &str) -> &'static str {
    let l = name.to_lowercase();
    if l.contains("wi-fi") || l.contains("wifi") || l.contains("wireless") || l.contains("802.11") {
        "WiFi"
    } else {
        "Ethernet"
    }
}

pub fn mbps(bps: f64) -> f64 {
    bps * 8.0 / 1_000_000.0
}

/// Adaptive rate label from raw bytes/sec: Kbps under 1 Mbps, Mbps above (TM sidebar style).
fn fmt_rate_pair(rx_bps: f64, tx_bps: f64) -> String {
    let unit = |bps: f64| {
        let m = mbps(bps);
        if m < 1.0 {
            format!("{:.0} Kbps", m * 1000.0)
        } else {
            format!("{:.0} Mbps", m)
        }
    };
    format!("S: {} R: {}", unit(tx_bps), unit(rx_bps))
}

fn truncate(s: &str, max_chars: usize) -> String {
    // chars (not bytes): wide adapter names must not cut mid-glyph.
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Cache size label: "512 KB" / "8.0 MB" / "96.0 MB".
fn fmt_cache(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

/// GB with one decimal (sidebar memory detail).
fn fmt_gb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// Sidebar rows in display order: CPU, Memory, disks (static list order), PDH NICs, GPUs.
pub fn sidebar_items(
    snap: Option<&PerfSnapshot>,
    data: Option<&PerfStatics>,
    hist: &PerfHist,
) -> Vec<SidebarItem> {
    let mut out = Vec::new();
    let em = "—";
    // CPU
    let (cpu_detail, cpu_series) = match (snap, data) {
        (Some(s), Some(d)) => {
            let mhz = s.cpu_cur_mhz.unwrap_or(d.cpu.base_mhz as f64);
            (
                format!("{:.0}% {}", s.cpu_total_pct, fmt_ghz(mhz)),
                hist.cpu.iter().copied().collect(),
            )
        }
        _ => (em.to_string(), Vec::new()),
    };
    out.push(SidebarItem {
        sel: PerfSel::Cpu,
        label: "CPU".into(),
        detail: cpu_detail,
        series: cpu_series,
        // owner round 14 (supersedes round 9): fixed 0-100 axis with a 5px inset —
        // 0% sits 5px above the box bottom, 100% 5px from the top; a low % must
        // read as low, not fill the box.
        y_max: Some(100.0),
    });
    // Memory
    let mem_detail = snap
        .map(|s| {
            if s.mem.total == 0 {
                em.to_string()
            } else {
                let used = s.mem.total.saturating_sub(s.mem.avail);
                format!(
                    "{}/{} GB ({:.0}%)",
                    fmt_gb(used),
                    fmt_gb(s.mem.total),
                    used as f64 / s.mem.total as f64 * 100.0
                )
            }
        })
        .unwrap_or_else(|| em.to_string());
    out.push(SidebarItem {
        sel: PerfSel::Mem,
        label: "Memory".into(),
        detail: mem_detail,
        series: hist.mem_used.iter().copied().collect(),
        y_max: if snap.map(|s| s.mem.total).unwrap_or(0) > 0 {
            Some(snap.map(|s| s.mem.total).unwrap_or(0) as f64)
        } else {
            None
        },
    });
    // Disks
    if let Some(data) = data {
        for d in &data.disks {
            let live = snap.and_then(|s| s.disk.get(d.index));
            let vol = live.and_then(|l| l.volume).map(|c| format!(" ({c})")).unwrap_or_default();
            let detail = match live {
                Some(l) => format!("{} · {:.0}%", d.bus, l.active_pct),
                None => d.bus.clone(),
            };
            let series = hist
                .disks
                .get(d.index)
                .map(|q| q.iter().map(|t| t[0]).collect())
                .unwrap_or_default();
            out.push(SidebarItem {
                sel: PerfSel::Disk(d.index),
                label: format!("Disk {}{vol}", d.index),
                detail,
                series,
                // round 14b (owner 16:51): fixed 0-100 like CPU — a low % must read low.
                y_max: Some(100.0),
            });
        }
    }
    // NICs: generic kind labels (Ethernet/WiFi); the hardware name rides the detail line.
    if let Some(s) = snap {
        let mut per_kind: HashMap<&str, usize> = HashMap::new();
        for n in &s.net {
            *per_kind.entry(net_kind(&n.name)).or_default() += 1;
        }
        for (i, n) in s.net.iter().enumerate() {
            let kind = net_kind(&n.name);
            let label = if per_kind[kind] > 1 {
                let nth = s.net.iter().take(i + 1).filter(|m| net_kind(&m.name) == kind).count();
                format!("{kind} {nth}")
            } else {
                kind.to_string()
            };
            let series = hist
                .nets
                .get(i)
                .map(|q| q.iter().map(|t| t[0]).collect())
                .unwrap_or_default();
            out.push(SidebarItem {
                sel: PerfSel::Net(i),
                label,
                detail: format!("{} · {}", truncate(&n.name, 22), fmt_rate_pair(n.rx_bps, n.tx_bps)),
                series,
                y_max: None,
            });
        }
    }
    // GPUs
    if let (Some(data), Some(s)) = (data, snap) {
        for (i, g) in data.gpus.iter().enumerate() {
            let util = s.gpu.get(i).map(|g| g.util_pct).unwrap_or(0.0);
            let series = hist
                .gpus
                .get(i)
                .map(|q| q.iter().copied().collect())
                .unwrap_or_default();
            out.push(SidebarItem {
                sel: PerfSel::Gpu(i),
                label: format!("GPU {i}"),
                detail: format!("{} · {util:.0}%", truncate(&g.name, 22)),
                series,
                // round 14b (owner 16:51): fixed 0-100 like CPU — a low % must read low.
                y_max: Some(100.0),
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Graph + formatting primitives
// ---------------------------------------------------------------------------

/// One graph series: values (oldest → newest) + line color + optional area fill color.
#[derive(Clone)]
pub struct SparkSeries {
    pub values: Vec<f64>,
    pub color: u32,
    /// Area fill under the line (None = line only).
    pub fill: Option<u32>,
}

/// Map `values` (oldest → newest) into a `w`×`h` box, y-down screen coordinates.
///
/// - x spans the full width: `i / (n-1) * w`; a single sample sits at x=0.
/// - y: `h - v/y_max*h`, clamped to `[0, h]` — overflow draws at the top edge.
/// - `y_max = None` → auto-scale to `max(values) * 1.1`; all-zero data is flat at the bottom.
pub fn spark_points(values: &[f64], w: f32, h: f32, y_max: Option<f64>) -> Vec<(f32, f32)> {
    if values.is_empty() || w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let max = match y_max {
        Some(m) if m > 0.0 => m,
        _ => {
            let m = values.iter().fold(0.0f64, |a, b| a.max(*b));
            (m * 1.1).max(f64::EPSILON)
        }
    };
    // owner round 14 (follow-up): fixed scales inset 1px top/bottom — sidebar cards
    // add py(S4)=4px around the spark, so 1px reads as 5px from the card edge (0% 5px
    // above the card bottom, 100% 5px below the top). Autoscale fills the box (r9).
    let pad = if y_max.map(|m| m > 0.0).unwrap_or(false) {
        1.0f32.min(h * 0.25)
    } else {
        0.0
    };
    let n = values.len();
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = if n > 1 { i as f32 / (n - 1) as f32 * w } else { 0.0 };
            let y = h - pad - (v / max).clamp(0.0, 1.0) as f32 * (h - 2.0 * pad);
            (x, y)
        })
        .collect()
}

/// Round 53 item 3 (owner edge check): decimate `values` with a fixed stride walk,
/// always keeping the newest sample (the last element is retained even when it does
/// not land on the stride grid). `stride <= 1` copies the input unchanged.
fn decimate_with_stride(values: &[f64], stride: usize) -> Vec<f64> {
    if stride <= 1 {
        return values.to_vec();
    }
    let mut v: Vec<f64> = values.iter().step_by(stride).copied().collect();
    let last = values.len() - 1;
    if last % stride != 0 {
        v.push(values[last]);
    }
    v
}

/// Round 53 item 3 (owner edge check): map a full-ring hover index `hi` to its point
/// index in the decimated `pts` array (`n` = ring length, `pts_len` = decimated count).
/// The newest bucket maps to the last point (decimation always keeps it); everything
/// else walks the stride grid; the result is always clamped inside `pts`.
fn hover_dot_idx(hi: usize, n: usize, stride: usize, pts_len: usize) -> usize {
    if pts_len == 0 {
        return 0;
    }
    if stride <= 1 {
        return hi.min(pts_len - 1);
    }
    if hi + 1 == n {
        pts_len - 1
    } else {
        (hi / stride).min(pts_len - 1)
    }
}

/// MiB/GiB/TiB formatting for the stat block.
pub fn fmt_bytes(bytes: u64) -> String {
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gib >= 1024.0 {
        format!("{:.1} TiB", gib / 1024.0)
    } else if gib >= 1.0 {
        format!("{gib:.1} GiB")
    } else {
        format!("{:.0} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Bytes/sec → MiB/s (one decimal), for disk rows.
pub fn fmt_rate_mibs(bps: f64) -> String {
    format!("{:.1} MiB/s", bps / (1024.0 * 1024.0))
}

/// Uptime ms → "Xd HH:MM:SS" (Task Manager format).
pub fn fmt_uptime(ms: u64) -> String {
    let total_s = ms / 1000;
    let (d, rest) = (total_s / 86400, total_s % 86400);
    let (h, rest) = (rest / 3600, rest % 3600);
    let (m, s) = (rest / 60, rest % 60);
    if d > 0 {
        format!("{d}d {h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// MHz → "X.XX GHz".
pub fn fmt_ghz(mhz: f64) -> String {
    format!("{:.2} GHz", mhz / 1000.0)
}

/// Link speed bps → "X Gbps"/"X Mbps"/"—".
pub fn fmt_link_speed(bps: u64) -> String {
    if bps == 0 {
        "—".into()
    } else if bps >= 1_000_000_000 {
        format!("{} Gbps", bps / 1_000_000_000)
    } else {
        format!("{} Mbps", bps / 1_000_000)
    }
}

/// The sparkline canvas: fixed height, full width, paints each series (area fill first,
/// 1.5px line on top). Points are computed inside the paint closure from the element's real
/// bounds — the canvas knows its laid-out width, the builder does not.
/// round 15: hover readout — which graph + sample index + cursor position (window px).
#[derive(Clone, Debug, PartialEq)]
pub struct PerfHover {
    pub key: u64,
    pub idx: usize,
    pub mx: f32,
    pub my: f32,
}

/// Numeric graph-slot keys (`tag << 40 | index << 20 | sub`): the per-frame path stays
/// allocation-free (no format! + HashMap<String> lookup per graph per frame - round 28
/// pass 2). processes.rs decodes them for the hover readout.
pub const GK_CPU_TOTAL: u64 = 1 << 40;
pub const GK_CORE: u64 = 2 << 40;
pub const GK_MEM: u64 = 3 << 40;
pub const GK_DISK: u64 = 4 << 40;
pub const GK_NET: u64 = 5 << 40;
pub const GK_GPU: u64 = 6 << 40;
pub const GK_GPU_DED: u64 = 7 << 40;
pub const GK_GPU_SHARED: u64 = 8 << 40;

/// round 15: graph paint geometry (origin x/y, width, height, sample count), written
/// by the painter each frame and hit-tested by the root mouse handler.
pub type GraphGeom = (f32, f32, f32, f32, usize);

/// Minimum per-core graph width (px) — cells grow with the window, wrap below this.
const MIN_CORE_W: f32 = 140.0;

/// round 15: registry slot for a graph key + this graph's hover index (if hovered).
fn slot_for(
    geoms: &mut std::collections::HashMap<u64, std::rc::Rc<std::cell::RefCell<GraphGeom>>>,
    hover: Option<&PerfHover>,
    key: u64,
) -> (std::rc::Rc<std::cell::RefCell<GraphGeom>>, Option<usize>) {
    let g = geoms.entry(key).or_default().clone();
    let hi = hover.and_then(|h| if h.key == key { Some(h.idx) } else { None });
    (g, hi)
}

fn sparkline(
    series: Vec<SparkSeries>,
    y_max: Option<f64>,
    h: f32,
    geom: std::rc::Rc<std::cell::RefCell<GraphGeom>>,
    hover_idx: Option<usize>,
) -> impl IntoElement {
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let w = bounds.size.width.as_f32();
            let ox = bounds.origin.x.as_f32();
            let oy = bounds.origin.y.as_f32();
            if w <= 0.0 {
                return;
            }
            let n = series.iter().map(|s| s.values.len()).max().unwrap_or(0);
            *geom.borrow_mut() = (ox, oy, w, h, n);
            // Round 53 item 3: decimate long windows (1h–24h) so PathBuilder never
            // receives more points than the canvas has pixel columns.
            let max_pts = (w as usize).max(2);
            let stride = if n > max_pts { n.div_ceil(max_pts) } else { 1 };
            for (si, s) in series.iter().enumerate() {
                let vals: std::borrow::Cow<[f64]> = if stride > 1 {
                    decimate_with_stride(&s.values, stride).into()
                } else {
                    std::borrow::Cow::Borrowed(&s.values)
                };
                let pts = spark_points(&vals, w, h, y_max);
                if pts.is_empty() {
                    continue;
                }
                if let Some(fill) = s.fill {
                    let mut b = PathBuilder::fill();
                    for (i, (x, y)) in pts.iter().enumerate() {
                        let p = point(px(*x + ox), px(*y + oy));
                        if i == 0 {
                            b.move_to(p);
                        } else {
                            b.line_to(p);
                        }
                    }
                    b.line_to(point(px(pts.last().unwrap().0 + ox), px(h + oy)));
                    b.line_to(point(px(pts[0].0 + ox), px(h + oy)));
                    b.close();
                    if let Ok(path) = b.build() {
                        window.paint_path(path, rgb(fill));
                    }
                }
                let mut b = PathBuilder::stroke(px(1.5));
                for (i, (x, y)) in pts.iter().enumerate() {
                    let p = point(px(*x + ox), px(*y + oy));
                    if i == 0 {
                        b.move_to(p);
                    } else {
                        b.line_to(p);
                    }
                }
                if let Ok(path) = b.build() {
                    window.paint_path(path, rgb(s.color));
                }
                // round 15 + round 53 item 3: circle marker at the hovered sample,
                // reusing the FIRST series' computed points (no second spark_points
                // pass); the ring index maps through the same stride.
                if si == 0 {
                    if let Some(hi) = hover_idx {
                        let di = hover_dot_idx(hi, n, stride, pts.len());
                        if let Some(p) = pts.get(di) {
                            let r = 3.0;
                            let mut b = PathBuilder::fill();
                            for k in 0..12 {
                                let a = k as f32 / 12.0 * std::f32::consts::TAU;
                                let pt = point(px(p.0 + ox + a.cos() * r), px(p.1 + oy + a.sin() * r));
                                if k == 0 {
                                    b.move_to(pt);
                                } else {
                                    b.line_to(pt);
                                }
                            }
                            b.close();
                            if let Ok(path) = b.build() {
                                window.paint_path(path, rgb(s.color));
                            }
                        }
                    }
                }
            }
        },
    )
    .w_full()
    .h(px(h))
    .flex_shrink_0()
}

/// Fixed-size mini sparkline for sidebar thumbnails; `y_max` Some = fixed scale (a 6%
/// CPU reads as a blip, 100% pegs), None = autoscale.
pub fn mini_spark(values: Vec<f64>, color: u32, y_max: Option<f64>, w: f32, _h: f32) -> impl IntoElement {
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let bw = bounds.size.width.as_f32();
            let bh = bounds.size.height.as_f32();
            let ox = bounds.origin.x.as_f32();
            let oy = bounds.origin.y.as_f32();
            if bw <= 0.0 || bh <= 0.0 {
                return;
            }
            // owner round 14 follow-up: the legacy 2px center-compress remap is gone —
            // it fought the spark_points inset and lifted low-% lines mid-card. The box
            // now self-stretches to the card content height (see .self_stretch()).
            let pts = spark_points(&values, bw, bh, y_max);
            if pts.is_empty() {
                return;
            }
            let mut b = PathBuilder::stroke(px(1.0));
            for (i, (x, y)) in pts.iter().enumerate() {
                let p = point(px(*x + ox), px(*y + oy));
                if i == 0 {
                    b.move_to(p);
                } else {
                    b.line_to(p);
                }
            }
            if let Ok(path) = b.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w(px(w))
    // owner round 14 follow-up: stretch to the row content height so the box bottom
    // sits at the card inner edge; the 1px inset then reads as ~5px from the card.
    .self_stretch()
    .flex_shrink_0()
}

/// Page header: component title left, device name right (parity: device name top-right).
fn header(theme: Theme, title: &str, device: &str) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(tokens::type_scale::PAGE_TITLE))
                .text_color(rgb(theme.text))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(device.to_string()),
        )
}

/// Graph caption row: left label + right axis max (TM: "% Utilization over 60 seconds" + "100%").
fn caption_row(theme: Theme, left: &str, right: &str) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(
            div()
                // owner round 27b: min-w 0 lets the flex item shrink below content
                // (gpui wraps at word boundaries) instead of overflowing the card.
                .min_w(px(0.))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child(left.to_string()),
        )
        .child(
            div()
                .min_w(px(0.))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child(right.to_string()),
        )
}

/// Dense stat block: inline "label: value" rows in two columns (TM info-column style) —
/// tight and dense so pages stay short enough to avoid scrolling.
fn stat_block(theme: Theme, rows: Vec<(&str, String)>) -> gpui::Div {
    stat_block_tail(theme, rows, None, None, None, 0.0, true)
}

/// stat_block card + an optional third column inside the same card (mem hw stats).
/// With a tail the columns pack at content width inside an inner horizontal scroll
/// wrapper; the optional h-strip rides BELOW that row, inside the card, outside the
/// scroll content (inside the scroll content it would scroll out of sight).
fn stat_block_tail(
    theme: Theme,
    rows: Vec<(&str, String)>,
    tail: Option<gpui::Div>,
    scroll: Option<&ScrollHandle>,
    hstrip: Option<gpui::Div>,
    shift_x: f32,
    split_cols: bool,
) -> gpui::Div {
    let packed = tail.is_some();
    // owner round 20: the net page wants ONE packed column (Link/Send/Receive),
    // mem/disk keep the two-column split.
    let empty: Vec<(&str, String)> = Vec::new();
    let (left, right): (&[(&str, String)], &[(&str, String)]) = if split_cols {
        let half = rows.len().div_ceil(2);
        rows.split_at(half.min(rows.len()))
    } else {
        (&rows, &empty)
    };
    let col = |rs: &[(&str, String)]| {
        let mut d = div().flex().flex_col().gap(px(2.));
        d = if packed {
            d.flex_shrink_0()
        } else {
            d.flex_1().min_w(px(0.))
        };
        d.children(rs.iter().map(|(l, v)| {
            div()
                .flex()
                .gap(px(4.))
                .text_size(px(tokens::type_scale::SECONDARY))
                // owner round 27b: min-w 0 on both cells — without it the flex items
                // refuse to shrink below content and long rows paint over the next
                // column (owner screenshot, narrow window).
                .child(div().min_w(px(0.)).text_color(rgb(theme.text_secondary)).child(format!("{l}:")))
                .child(div().min_w(px(0.)).text_color(rgb(theme.text)).child(v.clone()))
        }))
    };
    let base = div()
        .flex()
        .flex_shrink_0()
        .p(px(tokens::spacing::S8))
        .rounded(px(tokens::radii::R8))
        .bg(rgb(theme.card))
        .border_1()
        .border_color(rgb(theme.line));
    if !packed {
        return base
            .flex()
            .gap(px(tokens::spacing::S16))
            .child(col(left))
            .child(col(right));
    }
    let mut inner = div()
        .flex()
        .flex_shrink_0()
        .gap(px(tokens::spacing::S8))
        .child(col(left))
        .child(col(right));
    if let Some(t) = tail {
        inner = inner.child(t);
    }
    // owner 19:47: same technique as proc_row — state-driven shift; gpui's
    // set_offset never stuck for these handles in the harness.
    if shift_x > 0.0 {
        inner = inner.ml(px(-shift_x));
    }
    let mut rw = div().id("perf-mem-stats-scroll").flex().flex_shrink_0();
    if let Some(sc) = scroll {
        rw = rw.overflow_x_scroll().track_scroll(sc);
    }
    rw = rw.child(inner);
    let mut d = base.flex_col().gap(px(tokens::spacing::S8));
    d = d.child(rw);
    if let Some(s) = hstrip {
        d = d.child(s);
    }
    d
}

/// Big-number stat (TM CPU page style): caption over a large value.
/// A toggle chip (Total / Logical processors): active = accent border + wash. The view
/// attaches the click listener (gpui listeners need `cx` at render time).
pub fn toggle_chip(theme: Theme, label: &str, active: bool, id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(tokens::spacing::S8))
        .py(px(tokens::spacing::S4))
        .rounded(px(tokens::radii::R8))
        .cursor_pointer()
        .text_size(px(tokens::type_scale::CAPTION))
        .text_color(rgb(if active { theme.text } else { theme.text_tertiary }))
        .bg(rgb(if active { theme.wash } else { theme.card }))
        .border_1()
        .border_color(rgb(if active { theme.accent } else { theme.line }))
        .child(label.to_string())
}

const GRAPH_H: f32 = 150.0;
const GRID_H: f32 = 64.0;

/// The Performance page for the selected component. Pure builder; `None` snapshot renders
/// placeholders (first frames / tab just opened). `cpu_view` drives the CPU toggle.
#[allow(clippy::too_many_arguments)]
pub fn page(
    theme: Theme,
    sel: PerfSel,
    snap: Option<&PerfSnapshot>,
    hist: &PerfHist,
    data: Option<&PerfStatics>,
    sensors: &SensorSnapshot,
    cpu_view: CpuView,
    gpu_slots: &[String; 4],
    stats_scroll: &ScrollHandle,
    hover: Option<&PerfHover>,
    geoms: &mut std::collections::HashMap<u64, std::rc::Rc<std::cell::RefCell<GraphGeom>>>,
    hstrip: Option<gpui::Div>,
    mem_shift_x: f32,
    disk_stats_scroll: &ScrollHandle,
    disk_shift_x: f32,
    net_stats_scroll: &ScrollHandle,
    net_shift_x: f32,
) -> impl IntoElement {
    let em = "—".to_string();
    match sel {
        PerfSel::Cpu => {
            let device = data
                .map(|d| d.cpu.model.clone())
                .unwrap_or_else(|| em.clone());
            let mhz = snap
                .and_then(|s| s.cpu_cur_mhz.or_else(|| data.map(|d| d.cpu.base_mhz as f64).filter(|m| *m > 0.0)))
                .unwrap_or(0.0);
            let graph: gpui::AnyElement = match cpu_view {
                CpuView::Total => {
                    let (geom, hi) = slot_for(geoms, hover, GK_CPU_TOTAL);
                    sparkline(
                        vec![SparkSeries {
                            values: hist.cpu.iter().copied().collect(),
                            color: theme.accent,
                            fill: Some(theme.accent_wash),
                        }],
                        Some(100.0),
                        GRAPH_H,
                        geom,
                        hi,
                    )
                    .into_any_element()
                }
                CpuView::PerCore => {
                    // owner round 15: one graph per logical core in wrapping cells —
                    // they grow with the window but never shrink below MIN_CORE_W (the
                    // old w_full cells overflowed the row's right edge, hiding cores).
                    let mut cells: Vec<gpui::AnyElement> = Vec::new();
                    for (i, q) in hist.cpu_cores.iter().enumerate() {
                        let (geom, hi) = slot_for(geoms, hover, GK_CORE | (i as u64) << 20);
                        cells.push(
                            div()
                                .flex_1()
                                .min_w(px(MIN_CORE_W))
                                // owner round 15b: card-style box (mirrors the sidebar
                                // mini-graph cards) so each core reads as its own tile.
                                .rounded(px(tokens::radii::R8))
                                .bg(rgb(theme.card))
                                .border_1()
                                .border_color(rgb(theme.line))
                                .px(px(tokens::spacing::S8))
                                .py(px(tokens::spacing::S4))
                                .child(sparkline(
                                    vec![SparkSeries {
                                        values: q.iter().copied().collect(),
                                        color: theme.accent,
                                        fill: None,
                                    }],
                                    Some(100.0),
                                    GRID_H,
                                    geom,
                                    hi,
                                ))
                                .into_any_element(),
                        );
                    }
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(tokens::spacing::S4))
                        .flex_shrink_0()
                        .children(cells)
                        .into_any_element()
                }
            };
            // owner round 13: compact label/value rows (the memory/disk pattern) instead
            // of big stats + a wide detail card — narrow panes read without scrolling.
            let rows: Vec<(&str, String)> = {
                let mut v: Vec<(&str, String)> = Vec::new();
                if let Some(s) = snap {
                    v.push(("Utilization", format!("{:.0}%", s.cpu_total_pct)));
                    v.push((
                        "Speed",
                        if mhz > 0.0 { fmt_ghz(mhz) } else { em.clone() },
                    ));
                    v.push(("Processes", s.procs.to_string()));
                    v.push(("Threads", s.threads.to_string()));
                    v.push(("Handles", s.handles.to_string()));
                    v.push(("Up time", fmt_uptime(s.uptime_ms)));
                }
                if let Some(d) = data {
                    v.push(("Base speed", fmt_ghz(d.cpu.base_mhz as f64)));
                    v.push(("Sockets", d.cpu.sockets.to_string()));
                    v.push(("Cores", d.cpu.cores.to_string()));
                    v.push(("Logic. processors", d.cpu.logical.to_string()));
                    v.push((
                        "Virtualization",
                        if d.cpu.virtualization {
                            "Enabled".into()
                        } else {
                            "Disabled".into()
                        },
                    ));
                    for c in &d.cpu.caches {
                        v.push((
                            match c.level {
                                1 => "L1 cache",
                                2 => "L2 cache",
                                3 => "L3 cache",
                                l => {
                                    let _ = l;
                                    "Cache"
                                }
                            },
                            fmt_cache(c.size_bytes),
                        ));
                    }
                }
                // 8.3: user-mode sensor bridge (HWiNFO CPU package temp/power). Absent
                // sensors are simply not listed — never a fake 0°C.
                if let Some(r) = sensors.get(SensorKind::CpuPackageTemp) {
                    v.push(("Temperature", r.display()));
                }
                if let Some(r) = sensors.get(SensorKind::CpuPackagePower) {
                    v.push(("Package power", r.display()));
                }
                v
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S8))
                .child(header(theme, "CPU", &device))
                .child(caption_row(theme, "% Utilization", "100%"))
                .child(graph)
                .child(
                    // The scroll box stays as an overflow safety net (the round-12 strip
                    // appears only when something still overflows).
                    div()
                        .id("perf-stats-scroll")
                        .w_full()
                        .overflow_x_scroll()
                        .track_scroll(stats_scroll)
                        .child(if rows.is_empty() {
                            div()
                        } else {
                            stat_block(theme, rows)
                        }),
                )
        }
        PerfSel::Mem => {
            let series = vec![SparkSeries {
                values: hist.mem_used.iter().copied().collect(),
                color: accents::BLUE,
                fill: Some(theme.accent_wash),
            }];
            let y_max = if hist.mem_total > 0 {
                Some(hist.mem_total as f64)
            } else {
                None
            };
            let rows = match snap {
                Some(s) => vec![
                    ("In use", fmt_bytes(s.mem.total.saturating_sub(s.mem.avail))),
                    ("Available", fmt_bytes(s.mem.avail)),
                    (
                        "Committed",
                        format!("{} / {}", fmt_bytes(s.mem.committed), fmt_bytes(s.mem.commit_limit)),
                    ),
                    ("Cached", fmt_bytes(s.mem.cache)),
                    ("Paged pool", fmt_bytes(s.mem.paged_pool)),
                    ("Non-paged pool", fmt_bytes(s.mem.nonpaged_pool)),
                ],
                None => vec![],
            };
            let mem_scale =
                if hist.mem_total > 0 { fmt_bytes(hist.mem_total) } else { String::new() };
            // Installed size comes from the WMI statics; it sits in the header across
            // from the title while the caption row keeps the visible total on the right.
            let hw = data.map(|d| &d.mem_hw);
            let header_dev = match hw.map(|h| h.installed_bytes) {
                Some(b) if b > 0 => fmt_bytes(b),
                _ => String::new(),
            };
            // Composition bar: graph width, chunky height, in-use vs available split
            // with proportional flex-grow weights and distinct colours.
            let comp_bar = match snap {
                Some(s) if s.mem.total > 0 => {
                    let used = s.mem.total.saturating_sub(s.mem.avail);
                    let (wu, wa) = (used as f32, s.mem.avail as f32);
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::spacing::S4))
                        .child(
                            div()
                                .text_size(px(tokens::type_scale::CAPTION))
                                .text_color(rgb(theme.text_tertiary))
                                .child("Memory composition"),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(56.))
                                .flex()
                                .rounded(px(tokens::radii::R8))
                                .border_1()
                                .border_color(rgb(theme.line_strong))
                                .overflow_hidden()
                                .child(div().flex_grow(wu).min_w(px(0.)).bg(rgb(accents::BLUE)))
                                .child(div().flex_grow(wa).min_w(px(0.)).bg(rgb(theme.wash)))
                        )
                }
                _ => div(),
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S8))
                .child(header(theme, "Memory", &header_dev))
                .child(caption_row(theme, "Memory usage", &mem_scale))
                .child({
                    let (geom, hi) = slot_for(geoms, hover, GK_MEM);
                    sparkline(series, y_max, GRAPH_H, geom, hi)
                })
                .child(comp_bar);
            if !rows.is_empty() {
                let hw_col = hw.map(|h| {
                    let reserved =
                        snap.map(|s| h.installed_bytes.saturating_sub(s.mem.total)).unwrap_or(0);
                    let hw_rows: Vec<(&str, String)> = vec![
                        (
                            "Speed:",
                            if h.speed_mts > 0 {
                                format!("{} MT/s", h.speed_mts)
                            } else {
                                em.clone()
                            },
                        ),
                        (
                            "Slots used:",
                            if h.slots_used > 0 {
                                format!("{} of {}", h.slots_used, h.slots_total)
                            } else {
                                em.clone()
                            },
                        ),
                        (
                            "Form factor:",
                            if h.form_factor == "Unknown" {
                                em.clone()
                            } else {
                                h.form_factor.clone()
                            },
                        ),
                        (
                            "Hardware reserved:",
                            if reserved > 0 { fmt_bytes(reserved) } else { em.clone() },
                        ),
                    ];
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::spacing::S8))
                        .children(hw_rows.iter().map(|(l, v)| {
                            div()
                                .flex()
                                .gap(px(4.))
                                .text_size(px(tokens::type_scale::SECONDARY))
                                .child(div().text_color(rgb(theme.text_secondary)).child(l.to_string()))
                                .child(div().text_color(rgb(theme.text)).child(v.clone()))
                        }))
                });
                el = el.child(stat_block_tail(
                    theme,
                    rows,
                    hw_col,
                    Some(stats_scroll),
                    hstrip,
                    mem_shift_x,
                    true,
                ));
            }
            el
        }
        PerfSel::Disk(i) => {
            let info = data.and_then(|d| d.disks.iter().find(|x| x.index == i));
            let live = snap.and_then(|s| s.disk.get(i));
            let vol = live
                .and_then(|d| d.volume)
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            let device = info.map(|x| x.model.clone()).unwrap_or_else(|| em.clone());
            let active: Vec<f64> = hist
                .disks
                .get(i)
                .map(|q| q.iter().map(|t| t[0]).collect())
                .unwrap_or_default();
            let read: Vec<f64> = hist
                .disks
                .get(i)
                .map(|q| q.iter().map(|t| t[1] / (1024.0 * 1024.0)).collect())
                .unwrap_or_default();
            let write: Vec<f64> = hist
                .disks
                .get(i)
                .map(|q| q.iter().map(|t| t[2] / (1024.0 * 1024.0)).collect())
                .unwrap_or_default();
            // Unknown max: autoscale to the running max of the visible window; the caption
            // shows the current scale so the axis is never ambiguous.
            let scale = {
                let mx = read
                    .iter()
                    .fold(0.0f64, |a, b| a.max(*b))
                    .max(write.iter().fold(0.0f64, |a, b| a.max(*b)));
                if mx > 0.0 { format!("{mx:.1} MiB/s") } else { String::new() }
            };
            // owner round 18: TM-parity rows packed left (Active time / Read speed |
            // Average response time / Write speed) + kv column right of Active time
            // (Capacity / Formatted / System disk / Page file / Type).
            let rows = match (info, live) {
                (Some(_), Some(l)) => vec![
                    ("Active time", format!("{:.0}%", l.active_pct)),
                    ("Read speed", fmt_rate_mibs(l.read_bps)),
                    ("Average response time", format!("{:.0} ms", l.resp_ms)),
                    ("Write speed", fmt_rate_mibs(l.write_bps)),
                ],
                _ => vec![],
            };
            let tail = match (info, live) {
                (Some(i), Some(l)) => {
                    let type_label = if i.media.is_empty() {
                        i.bus.clone()
                    } else {
                        format!("{} ({})", i.media, i.bus)
                    };
                    let kv: Vec<(&str, String)> = vec![
                        (
                            "Capacity:",
                            if l.capacity_bytes > 0 { fmt_bytes(l.capacity_bytes) } else { em.clone() },
                        ),
                        (
                            "Formatted:",
                            if i.formatted_bytes > 0 { fmt_bytes(i.formatted_bytes) } else { em.clone() },
                        ),
                        ("System disk:", if i.is_system { "Yes".into() } else { "No".into() }),
                        ("Page file:", if i.has_pagefile { "Yes".into() } else { "No".into() }),
                        ("Type:", type_label),
                    ];
                    Some(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .gap(px(tokens::spacing::S8))
                            .children(kv.iter().map(|(kl, v)| {
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .text_size(px(tokens::type_scale::SECONDARY))
                                    .child(div().text_color(rgb(theme.text_secondary)).child(kl.to_string()))
                                    .child(div().text_color(rgb(theme.text)).child(v.clone()))
                            })),
                    )
                }
                _ => None,
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S8))
                .child(header(theme, &format!("Disk {i}{vol}"), &device))
                .child(caption_row(theme, "Active time", "100%"))
                .child({
                    let (geom, hi) = slot_for(geoms, hover, GK_DISK | (i as u64) << 20);
                    sparkline(
                        vec![SparkSeries { values: active, color: accents::VIOLET, fill: Some(theme.wash) }],
                        Some(100.0),
                        GRID_H + 16.0,
                        geom,
                        hi,
                    )
                })
                .child(caption_row(theme, "Transfer rate", &scale))
                .child({
                    let (geom, hi) = slot_for(geoms, hover, GK_DISK | (i as u64) << 20 | 1);
                    sparkline(
                        vec![
                            SparkSeries { values: read, color: theme.accent, fill: None },
                            SparkSeries { values: write, color: accents::BLUE, fill: None },
                        ],
                        None,
                        GRID_H + 16.0,
                        geom,
                        hi,
                    )
                });
            if !rows.is_empty() {
                el = el.child(stat_block_tail(
                    theme,
                    rows,
                    tail,
                    Some(disk_stats_scroll),
                    hstrip,
                    disk_shift_x,
                    true,
                ));
            }
            el
        }
        PerfSel::Net(i) => {
            let live = snap.and_then(|s| s.net.get(i));
            let device = live.map(|n| n.name.clone()).unwrap_or_else(|| em.clone());
            let rx: Vec<f64> = hist
                .nets
                .get(i)
                .map(|q| q.iter().map(|t| mbps(t[0])).collect())
                .unwrap_or_default();
            let tx: Vec<f64> = hist
                .nets
                .get(i)
                .map(|q| q.iter().map(|t| mbps(t[1])).collect())
                .unwrap_or_default();
            // Unknown max: running-max autoscale; caption shows the current scale.
            let scale = {
                let mx = rx
                    .iter()
                    .fold(0.0f64, |a, b| a.max(*b))
                    .max(tx.iter().fold(0.0f64, |a, b| a.max(*b)));
                if mx > 0.0 { format!("{mx:.1} Mbps") } else { String::new() }
            };
            // owner round 20: packed single column (Link speed / Send / Receive) plus
            // the TM identity kv column right of it (adapter / DNS / type / IPv4 / IPv6).
            // NetInfo lookup by name: the sampler sorts PDH instances, so index order
            // differs from GetIfTable2 order (same match pattern the sampler uses).
            let info = data.and_then(|d| d.nets.iter().find(|x| x.name == device));
            let rows = match (live, info) {
                (Some(n), Some(_)) => vec![
                    ("Link speed", fmt_link_speed(n.speed_bps)),
                    ("Send", format!("{:.1} Mbps", mbps(n.tx_bps))),
                    ("Receive", format!("{:.1} Mbps", mbps(n.rx_bps))),
                ],
                _ => vec![],
            };
            let tail = info.map(|nf| {
                let val = |s: &str| {
                    if s.is_empty() {
                        em.clone()
                    } else {
                        s.to_string()
                    }
                };
                let kv: Vec<(&str, String)> = vec![
                    ("Adapter name:", val(&nf.adapter_name)),
                    ("DNS:", val(&nf.dns_servers)),
                    ("Connection type:", val(&nf.conn_type)),
                    ("IPv4 address:", val(&nf.ipv4)),
                    ("IPv6 address:", val(&nf.ipv6)),
                ];
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::spacing::S8))
                    .children(kv.iter().map(|(kl, v)| {
                        div()
                            .flex()
                            .gap(px(4.))
                            .text_size(px(tokens::type_scale::SECONDARY))
                            .child(div().text_color(rgb(theme.text_secondary)).child(kl.to_string()))
                            .child(div().text_color(rgb(theme.text)).child(v.clone()))
                    }))
            });
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S8))
                .child(header(theme, "Network", &device))
                .child(caption_row(theme, "Throughput", &scale))
                .child({
                    let (geom, hi) = slot_for(geoms, hover, GK_NET | (i as u64) << 20);
                    sparkline(
                        vec![
                            SparkSeries { values: rx, color: theme.accent, fill: None },
                            SparkSeries { values: tx, color: accents::BLUE, fill: None },
                        ],
                        None,
                        GRAPH_H,
                        geom,
                        hi,
                    )
                });
            if !rows.is_empty() {
                el = el.child(stat_block_tail(
                    theme,
                    rows,
                    tail,
                    Some(net_stats_scroll),
                    hstrip,
                    net_shift_x,
                    false,
                ));
            }
            el
        }
        PerfSel::Gpu(i) => {
            let info = data.and_then(|d| d.gpus.get(i));
            let live = snap.and_then(|s| s.gpu.get(i));
            let device = info.map(|g| g.name.clone()).unwrap_or_else(|| em.clone());
            // TM caps shared GPU memory at half of system RAM.
            let shared_total = snap.map(|s| s.mem.total / 2).unwrap_or(0);
            // owner round 25: four graph areas, each selectable from the engine /
            // memory list (chips in processes.rs). owner round 27: half-height cards,
            // two per row, resizing with the window (CPU per-core card pattern), plus
            // a fixed last row with the dedicated/shared memory pair side by side.
            let cell_h = GRAPH_H / 2.0;
            let card = || {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .rounded(px(tokens::radii::R8))
                    .bg(rgb(theme.card))
                    .border_1()
                    .border_color(rgb(theme.line))
                    .px(px(tokens::spacing::S8))
                    .py(px(tokens::spacing::S4))
            };
            let mut grid = div()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S4))
                .flex_shrink_0();
            let mut row: Vec<gpui::AnyElement> = Vec::new();
            for (s, metric) in gpu_slots.iter().enumerate() {
                let is_mem_slot =
                    metric == "Dedicated GPU memory" || metric == "Shared GPU memory";
                let (series, value_txt): (Vec<f64>, String) = if is_mem_slot {
                    let dedicated = metric == "Dedicated GPU memory";
                    let q = if dedicated {
                        hist.gpu_ded.get(i)
                    } else {
                        hist.gpu_shared.get(i)
                    };
                    let cur = live
                        .map(|g| {
                            if dedicated {
                                g.dedicated_bytes
                            } else {
                                g.shared_bytes
                            }
                        })
                        .unwrap_or(0);
                    // owner round 27: show the used/total amount (e.g. 14 GB / 16 GB).
                    let total = if dedicated {
                        info.map(|g| g.dedicated_total_bytes).unwrap_or(0)
                    } else {
                        shared_total
                    };
                    let txt = if total > 0 {
                        format!("{} / {}", fmt_bytes(cur), fmt_bytes(total))
                    } else {
                        fmt_bytes(cur)
                    };
                    (
                        q.map(|q| q.iter().copied().collect()).unwrap_or_default(),
                        txt,
                    )
                } else {
                    let cur = live
                        .and_then(|g| {
                            g.engines
                                .iter()
                                .find(|(l, _)| *l == metric)
                                .map(|(_, v)| *v)
                        })
                        .unwrap_or(0.0);
                    let series = hist
                        .gpu_engines
                        .get(i)
                        .and_then(|es| es.iter().find(|(l, _)| *l == metric))
                        .map(|(_, q)| q.iter().copied().collect())
                        .unwrap_or_default();
                    (series, format!("{:.0}%", cur))
                };
                let (geom, hi) = slot_for(geoms, hover, GK_GPU | (i as u64) << 20 | (s as u64));
                let color = if is_mem_slot {
                    theme.accent
                } else {
                    accents::ORANGE
                };
                row.push(
                    card()
                        .child(caption_row(theme, metric, &value_txt))
                        .child(sparkline(
                            vec![SparkSeries {
                                values: series,
                                color,
                                fill: None,
                            }],
                            if is_mem_slot { None } else { Some(100.0) },
                            cell_h,
                            geom,
                            hi,
                        ))
                        .into_any_element(),
                );
                if row.len() == 2 {
                    grid = grid
                        .child(div().flex().gap(px(tokens::spacing::S4)).flex_shrink_0().children(std::mem::take(&mut row)));
                }
            }
            if !row.is_empty() {
                grid = grid
                    .child(div().flex().gap(px(tokens::spacing::S4)).flex_shrink_0().children(row));
            }
            // owner round 27 item 5: fixed dedicated + shared memory pair, last row.
            let mut mem_cells: Vec<gpui::AnyElement> = Vec::new();
            for (suffix, label, q, cur, total) in [
                (
                    "ded",
                    "Dedicated GPU memory",
                    hist.gpu_ded.get(i),
                    live.map(|g| g.dedicated_bytes).unwrap_or(0),
                    info.map(|g| g.dedicated_total_bytes).unwrap_or(0),
                ),
                (
                    "shared",
                    "Shared GPU memory",
                    hist.gpu_shared.get(i),
                    live.map(|g| g.shared_bytes).unwrap_or(0),
                    shared_total,
                ),
            ] {
                let gkey = if suffix == "ded" {
                    GK_GPU_DED | (i as u64) << 20
                } else {
                    GK_GPU_SHARED | (i as u64) << 20
                };
                let (geom, hi) = slot_for(geoms, hover, gkey);
                let txt = if total > 0 {
                    format!("{} / {}", fmt_bytes(cur), fmt_bytes(total))
                } else {
                    fmt_bytes(cur)
                };
                mem_cells.push(
                    card()
                        .child(caption_row(theme, label, &txt))
                        .child(sparkline(
                            vec![SparkSeries {
                                values: q.map(|q| q.iter().copied().collect()).unwrap_or_default(),
                                color: theme.accent,
                                fill: None,
                            }],
                            None,
                            cell_h,
                            geom,
                            hi,
                        ))
                        .into_any_element(),
                );
            }
            let mem_row = div()
                .flex()
                .gap(px(tokens::spacing::S4))
                .flex_shrink_0()
                .children(mem_cells);
            let rows: Vec<(&str, String)> = match (live, info) {
                (Some(g), Some(info)) => {
                    let mut v: Vec<(&str, String)> = vec![
                        (
                            "Utilization",
                            format!("{:.0}%", g.util_pct),
                        ),
                        (
                            "Dedicated GPU memory",
                            if info.dedicated_total_bytes > 0 {
                                format!(
                                    "{} / {}",
                                    fmt_bytes(g.dedicated_bytes),
                                    fmt_bytes(info.dedicated_total_bytes)
                                )
                            } else {
                                fmt_bytes(g.dedicated_bytes)
                            },
                        ),
                        (
                            "Shared GPU memory",
                            if shared_total > 0 {
                                format!("{} / {}", fmt_bytes(g.shared_bytes), fmt_bytes(shared_total))
                            } else {
                                fmt_bytes(g.shared_bytes)
                            },
                        ),
                        (
                            "GPU memory",
                            {
                                let used = g.dedicated_bytes.saturating_add(g.shared_bytes);
                                let cap = info.dedicated_total_bytes.saturating_add(shared_total);
                                if cap > 0 {
                                    format!("{} / {}", fmt_bytes(used), fmt_bytes(cap))
                                } else {
                                    fmt_bytes(used)
                                }
                            },
                        ),
                    ];
                    if !info.driver_version.is_empty() {
                        v.push(("Driver version", info.driver_version.clone()));
                    }
                    if !info.driver_date.is_empty() {
                        v.push(("Driver date", info.driver_date.clone()));
                    }
                    if g.temp_c >= 0 {
                        v.push(("Temperature", format!("{} °C", g.temp_c)));
                    }
                    // owner round 27 item 4: DX version, physical location, hardware
                    // reserved memory (platform prewarm; hidden until each lands).
                    if !info.dx_version.is_empty() {
                        v.push(("DirectX version", info.dx_version.clone()));
                    }
                    if !info.location.is_empty() {
                        v.push(("Physical location", info.location.clone()));
                    }
                    if let Some(hw) = data
                        .and_then(|d| d.gpus.first())
                        .map(|g| g.hw_reserved_bytes)
                        .filter(|b| *b > 0)
                    {
                        v.push(("Hardware reserved memory", fmt_bytes(hw)));
                    }
                    // 8.3: NVML power/fan (PDH's GPU counters can't see these). Core temp
                    // stays PDH's job; absent sensors are omitted, never faked.
                    if let Some(r) = sensors.get(SensorKind::GpuPower) {
                        v.push(("GPU power", r.display()));
                    }
                    if let Some(r) = sensors.get(SensorKind::FanRpm) {
                        v.push(("Fan speed", r.display()));
                    }
                    v
                }
                _ => vec![],
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S8))
                .child(header(theme, "GPU", &device))
                .child(grid)
                .child(mem_row);
            if !rows.is_empty() {
                el = el.child(stat_block(theme, rows));
            }
            el
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (owner round 9): autoscaled sparks must fill the box at low values —
    /// a fixed 0-100 axis left a many-pixel dead gap above a 6% line.
    #[test]
    fn spark_autoscale_fills_box_at_low_values() {
        let pts = spark_points(&[6.0; 20], 72.0, 30.0, None);
        let ymin = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min);
        assert!(ymin < 30.0 * 0.25, "autoscaled low series must reach near the top, ymin={ymin}");
        // Fixed-axis control: the same series on 0-100 hugs the bottom.
        let pts = spark_points(&[6.0; 20], 72.0, 30.0, Some(100.0));
        // round 14: fixed axis insets 1px — 6% of 100 on h=30 lands at 27.0.
        assert!(pts.iter().all(|p| p.1 > 20.0), "fixed-axis low series stays at bottom");
    }

    #[test]
    fn spark_decimation_walks_stride_and_keeps_newest() {
        // Owner edge check (round 53): the stride walk keeps the newest sample even
        // when it does not land on the grid, and stride 1 copies unchanged.
        let v: Vec<f64> = (0..10).map(|i| i as f64).collect();
        assert_eq!(decimate_with_stride(&v, 3), vec![0.0, 3.0, 6.0, 9.0]);
        let v2: Vec<f64> = (0..11).map(|i| i as f64).collect();
        assert_eq!(decimate_with_stride(&v2, 3), vec![0.0, 3.0, 6.0, 9.0, 10.0]);
        assert_eq!(decimate_with_stride(&v, 1), v);
    }

    #[test]
    fn hover_dot_index_maps_through_stride() {
        // Owner edge check (round 53): n=11, stride=3 -> decimated [0,3,6,9,10] (5 pts).
        // The hover dot must scale by the stride (never index the raw ring into pts)
        // and the newest bucket must map to pts.last().
        assert_eq!(hover_dot_idx(0, 11, 3, 5), 0);
        assert_eq!(hover_dot_idx(9, 11, 3, 5), 3); // ring 9 -> decimated 9
        assert_eq!(hover_dot_idx(10, 11, 3, 5), 4); // newest bucket -> pts.last()
        assert_eq!(hover_dot_idx(5, 11, 1, 11), 5); // stride-1 passthrough
        assert_eq!(hover_dot_idx(99, 11, 3, 5), 4); // defensive clamp
    }

    #[test]
    fn spark_points_empty_and_degenerate() {
        assert!(spark_points(&[], 100.0, 50.0, None).is_empty());
        assert!(spark_points(&[1.0, 2.0], 0.0, 50.0, None).is_empty());
        assert!(spark_points(&[1.0, 2.0], 100.0, 0.0, None).is_empty());
    }

    #[test]
    fn spark_points_single_sample_sits_at_origin_x() {
        let pts = spark_points(&[50.0], 100.0, 40.0, Some(100.0));
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].0, 0.0);
        assert_eq!(pts[0].1, 20.0);
    }

    #[test]
    fn spark_points_span_width_and_flatten_bottom() {
        let pts = spark_points(&[0.0, 50.0, 100.0], 200.0, 40.0, Some(100.0));
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0].0, 0.0);
        assert_eq!(pts[1].0, 100.0);
        assert_eq!(pts[2].0, 200.0);
        assert_eq!(pts[0].1, 39.0); // round 14: 0% sits 1px above the box bottom
        assert_eq!(pts[1].1, 20.0);
        assert_eq!(pts[2].1, 1.0); // round 14: 100% sits 1px from the top
    }

    #[test]
    fn spark_points_clamp_overflow_and_auto_scale() {
        let pts = spark_points(&[100.0, 200.0], 100.0, 10.0, Some(100.0));
        // round 14: h=10 -> pad = min(1, 2.5) = 1; full scale lands at 1.0.
        assert_eq!(pts[0].1, 1.0);
        assert_eq!(pts[1].1, 1.0);
        let pts = spark_points(&[0.0, 10.0], 100.0, 10.0, None);
        assert!(pts[1].1 < 1.0);
        let pts = spark_points(&[0.0, 0.0], 100.0, 10.0, None);
        assert_eq!(pts[0].1, 10.0);
        assert_eq!(pts[1].1, 10.0);
    }

    #[test]
    fn fmt_bands() {
        assert_eq!(fmt_bytes(0), "0 MiB");
        assert_eq!(fmt_bytes(512 * 1024 * 1024), "512 MiB");
        assert_eq!(fmt_bytes(1024 * 1024 * 1024), "1.0 GiB");
        assert_eq!(fmt_bytes(2 * 1024 * 1024 * 1024 * 1024), "2.0 TiB");
        assert_eq!(fmt_rate_mibs(1024.0 * 1024.0), "1.0 MiB/s");
        assert_eq!(fmt_uptime(0), "00:00:00");
        assert_eq!(fmt_uptime(3_600_000 + 61_000), "01:01:01");
        assert_eq!(fmt_uptime(86_400_000 + 1000), "1d 00:00:01");
        assert_eq!(fmt_ghz(4192.0), "4.19 GHz");
        assert_eq!(fmt_link_speed(0), "—");
        assert_eq!(fmt_link_speed(1_000_000_000), "1 Gbps");
        assert_eq!(fmt_link_speed(500_000_000), "500 Mbps");
        assert_eq!(fmt_cache(512 * 1024), "512 KB");
        assert_eq!(fmt_cache(8 * 1024 * 1024), "8.0 MB");
        assert_eq!(fmt_cache(96 * 1024 * 1024), "96.0 MB");
        assert_eq!(fmt_gb((28.7 * 1024.0 * 1024.0 * 1024.0) as u64), "28.7");
    }

    #[test]
    fn rate_pair_adaptive_units() {
        assert_eq!(fmt_rate_pair(0.0, 0.0), "S: 0 Kbps R: 0 Kbps");
        assert_eq!(fmt_rate_pair(2_000_000.0, 0.0), "S: 0 Kbps R: 16 Mbps");
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 4), "abc…");
        // Multi-byte glyphs: char count, not byte count.
        assert_eq!(truncate("网卡测试", 3), "网卡…");
    }

    fn snap_fixture() -> PerfSnapshot {
        PerfSnapshot {
            cpu_total_pct: 42.0,
            cpu_per_core: vec![1.0; 4],
            cpu_cur_mhz: Some(4200.0),
            mem: ngtm_platform::perf_data::MemStats {
                total: 16 * 1024 * 1024 * 1024,
                avail: 4 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            disk: vec![ngtm_platform::perf_data::DiskLive {
                active_pct: 12.0,
                read_bps: 1024.0,
                write_bps: 2048.0,
                resp_ms: 3.0,
                volume: Some('C'),
                capacity_bytes: 500 * 1024 * 1024 * 1024,
            }],
            net: vec![ngtm_platform::perf_data::NetLive {
                name: "Test NIC".into(),
                rx_bps: 8_000_000.0,
                tx_bps: 4_000_000.0,
                speed_bps: 1_000_000_000,
            }],
            gpu: vec![ngtm_platform::perf_data::GpuLive {
                util_pct: 30.0,
                dedicated_bytes: 8 * 1024 * 1024 * 1024,
                shared_bytes: 0,
                engines: vec![("3D", 12.0)],
                temp_c: -1,
            }],
            uptime_ms: 1000,
            procs: 100,
            threads: 2000,
            handles: 88106,
            valid: true,
        }
    }

    #[test]
    fn hist_push_and_cap() {
        let mut h = PerfHist::default();
        let snap = snap_fixture();
        for _ in 0..(DEFAULT_WINDOW + 30) {
            h.push(&snap);
        }
        assert_eq!(h.cpu.len(), DEFAULT_WINDOW);
        assert_eq!(h.cpu_cores.len(), 4);
        assert_eq!(h.cpu_cores[0].len(), DEFAULT_WINDOW);
        assert_eq!(h.mem_used.len(), DEFAULT_WINDOW);
        assert_eq!(h.disks.len(), 1);
        assert_eq!(h.disks[0].len(), DEFAULT_WINDOW);
        assert_eq!(h.nets.len(), 1);
        assert_eq!(h.gpus.len(), 1);
        assert_eq!(h.mem_total, 16 * 1024 * 1024 * 1024);
        assert_eq!(h.cpu[DEFAULT_WINDOW - 1], 42.0);
    }

    #[test]
    fn set_cap_trims_to_window() {
        let mut h = PerfHist::default();
        let snap = snap_fixture();
        for _ in 0..200 {
            h.push(&snap);
        }
        assert_eq!(h.cpu.len(), DEFAULT_WINDOW);
        set_cap(&mut h, 30);
        assert_eq!(h.cpu.len(), 30);
        assert_eq!(h.cpu_cores[0].len(), 30);
        assert_eq!(h.mem_used.len(), 30);
        set_cap(&mut h, 500);
        assert_eq!(h.cpu.len(), 30, "growing the window keeps what exists");
        for _ in 0..100 {
            h.push(&snap);
        }
        assert_eq!(h.cpu.len(), 130);
    }

    #[test]
    fn sidebar_items_without_snapshot() {
        let hist = PerfHist::default();
        let items = sidebar_items(None, None, &hist);
        assert_eq!(items.len(), 2, "CPU + Memory always present");
        assert_eq!(items[0].sel, PerfSel::Cpu);
        assert_eq!(items[1].sel, PerfSel::Mem);
        assert_eq!(items[0].detail, "—");
    }

    #[test]
    fn page_renders_empty_and_populated() {
        let theme = Theme::dark();
        let hist = PerfHist::default();
        let gpu_slots = [
            "3D".to_string(),
            "Video Encode".to_string(),
            "Video Decode".to_string(),
            "Dedicated GPU memory".to_string(),
        ];
        let empty = page(theme, PerfSel::Cpu, None, &hist, None, &SensorSnapshot::empty(), CpuView::Total, &gpu_slots, &ScrollHandle::new(),
            None,
            &mut std::collections::HashMap::new(),
            None,
            0.0,
            &ScrollHandle::new(),
            0.0,
            &ScrollHandle::new(),
            0.0);
        let _ = empty.into_element();
        let percore = page(theme, PerfSel::Cpu, None, &hist, None, &SensorSnapshot::empty(), CpuView::PerCore, &gpu_slots, &ScrollHandle::new(),
            None,
            &mut std::collections::HashMap::new(),
            None,
            0.0,
            &ScrollHandle::new(),
            0.0,
            &ScrollHandle::new(),
            0.0);
        let _ = percore.into_element();
        let snap = snap_fixture();
        let mut h2 = PerfHist::default();
        h2.push(&snap);
        for sel in [
            PerfSel::Cpu,
            PerfSel::Mem,
            PerfSel::Disk(0),
            PerfSel::Net(0),
            PerfSel::Gpu(0),
        ] {
            for view in [CpuView::Total, CpuView::PerCore] {
                let el = page(theme, sel, Some(&snap), &h2, None, &SensorSnapshot::empty(), view, &gpu_slots, &ScrollHandle::new(),
            None,
            &mut std::collections::HashMap::new(),
            None,
            0.0,
            &ScrollHandle::new(),
            0.0,
            &ScrollHandle::new(),
            0.0);
                let _ = el.into_element();
            }
        }
    }

    /// 8.3: a populated sensor snapshot renders on the CPU and GPU pages without panicking;
    /// the wiring is positional, so this smoke-renders every selection with live readings.
    #[test]
    fn page_renders_sensor_rows() {
        use ngtm_core::sensors::{SensorReading, SensorSource, SensorUnit};
        let theme = Theme::dark();
        let hist = PerfHist::default();
        let snap = snap_fixture();
        let mut h2 = PerfHist::default();
        h2.push(&snap);
        let mut sensors = SensorSnapshot::empty();
        sensors.source = SensorSource::Nvml;
        sensors.readings.push(SensorReading::new(
            SensorKind::CpuPackageTemp,
            "CPU Package",
            52.5,
            SensorUnit::Celsius,
        ));
        sensors.readings.push(SensorReading::new(
            SensorKind::GpuPower,
            "GPU 0 Power",
            34.1,
            SensorUnit::Watts,
        ));
        sensors.readings.push(SensorReading::new(SensorKind::FanRpm, "GPU 0 Fan", 33.0, SensorUnit::Rpm));
        let gpu_slots = [
            "3D".to_string(),
            "Video Encode".to_string(),
            "Video Decode".to_string(),
            "Dedicated GPU memory".to_string(),
        ];
        for sel in [PerfSel::Cpu, PerfSel::Gpu(0)] {
            let el = page(theme, sel, Some(&snap), &h2, None, &sensors, CpuView::Total, &gpu_slots, &ScrollHandle::new(),
                None,
                &mut std::collections::HashMap::new(),
                None,
                0.0,
                &ScrollHandle::new(),
                0.0,
                &ScrollHandle::new(),
                0.0);
            let _ = el.into_element();
        }
    }
}