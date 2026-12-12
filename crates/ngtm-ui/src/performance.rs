//! Performance page (parity build): per-component sidebar + resource pages, TM-style.
//!
//! Sidebar: CPU / Memory / Disk 0..n / real NICs / GPUs — each clickable, each showing its
//! own live value; the selected component gets a page with a graph + stat fields (device
//! name top-right, per the parity inventory). Data comes from [`ngtm_platform::perf_data`]
//! (PDH counters + static device info), sampled once per frame while this tab is active;
//! [`PerfHist`] retains ≤120 samples (~2 min) per component.
//!
//! The scaling math stays pure and unit-tested; widgets only paint what it returns. Units:
//! CPU percent, disk MiB/s, network Mbps (megabits, matching the Processes net column),
//! memory bytes. Empty history renders em-dashes / flat graphs — never a panic (R6).

use gpui::{
    canvas, div, point, prelude::*, px, rgb, Bounds, IntoElement, PathBuilder, Pixels, Window,
};
use ngtm_platform::perf_data::{PerfData, PerfSnapshot};
use std::collections::VecDeque;

use crate::tokens::{self, accents, Theme};

/// Retained history depth per component (~2 min at the 1 Hz visible tick).
pub const HIST_CAP: usize = 120;

/// Sidebar selection. `Disk`/`Net`/`Gpu` carry the component index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PerfSel {
    Cpu,
    Mem,
    Disk(usize),
    Net(usize),
    Gpu(usize),
}

/// Per-component rolling history, pushed once per frame while the tab is active.
#[derive(Default)]
pub struct PerfHist {
    pub cpu: VecDeque<f64>,
    pub mem_used: VecDeque<f64>,
    pub mem_total: u64,
    /// Indexed by physical-disk number: `[active_pct, read_bps, write_bps]`.
    pub disks: Vec<VecDeque<[f64; 3]>>,
    /// Parallel to the snapshot's PDH-ordered NIC list: `[rx_bps, tx_bps]`.
    pub nets: Vec<VecDeque<[f64; 2]>>,
    pub gpus: Vec<VecDeque<f64>>,
}

fn push_cap<T: Copy>(v: &mut VecDeque<T>, x: T, cap: usize) {
    if v.len() >= cap {
        v.pop_front();
    }
    v.push_back(x);
}

impl PerfHist {
    pub fn push(&mut self, s: &PerfSnapshot) {
        push_cap(&mut self.cpu, s.cpu_total_pct, HIST_CAP);
        let used = s.mem.total.saturating_sub(s.mem.avail.min(s.mem.total));
        push_cap(&mut self.mem_used, used as f64, HIST_CAP);
        self.mem_total = s.mem.total;
        while self.disks.len() < s.disk.len() {
            self.disks.push(VecDeque::new());
        }
        for (i, d) in s.disk.iter().enumerate() {
            push_cap(&mut self.disks[i], [d.active_pct, d.read_bps, d.write_bps], HIST_CAP);
        }
        while self.nets.len() < s.net.len() {
            self.nets.push(VecDeque::new());
        }
        for (i, n) in s.net.iter().enumerate() {
            push_cap(&mut self.nets[i], [n.rx_bps, n.tx_bps], HIST_CAP);
        }
        while self.gpus.len() < s.gpu.len() {
            self.gpus.push(VecDeque::new());
        }
        for (i, g) in s.gpu.iter().enumerate() {
            push_cap(&mut self.gpus[i], g.util_pct, HIST_CAP);
        }
    }
}

/// One sidebar row: selection, label, live value (None → em-dash placeholder).
pub type SidebarItem = (PerfSel, String, Option<String>);

fn em(s: &str) -> String {
    s.to_string()
}

fn mbps(bps: f64) -> f64 {
    bps * 8.0 / 1_000_000.0
}

fn truncate(s: &str, max_chars: usize) -> String {
    // chars (not bytes): wide adapter names must not cut mid-glyph.
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// Sidebar rows in display order: CPU, Memory, disks (static list order), PDH NICs, GPUs.
/// Live values come from the latest snapshot; labels from the static device info + the
/// snapshot's PDH instance names.
pub fn sidebar_items(snap: Option<&PerfSnapshot>, data: Option<&PerfData>) -> Vec<SidebarItem> {
    let mut out = Vec::new();
    let (cpu_pct, mem, disk, net, gpu) = match snap {
        Some(s) => (
            Some(s.cpu_total_pct),
            Some(&s.mem),
            Some(s.disk.as_slice()),
            Some(s.net.as_slice()),
            Some(s.gpu.as_slice()),
        ),
        None => (None, None, None, None, None),
    };
    out.push((PerfSel::Cpu, "CPU".into(), cpu_pct.map(|p| format!("{p:.0}%"))));
    out.push((
        PerfSel::Mem,
        "Memory".into(),
        mem.map(|m| {
            if m.total == 0 {
                em("—")
            } else {
                let used = m.total.saturating_sub(m.avail);
                format!("{:.0}%", used as f64 / m.total as f64 * 100.0)
            }
        }),
    ));
    if let Some(data) = data {
        for d in &data.disks {
            let vol = disk
                .and_then(|ds| ds.get(d.index))
                .and_then(|dd| dd.volume)
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            let act = disk
                .and_then(|ds| ds.get(d.index))
                .map(|dd| format!("{:.0}%", dd.active_pct));
            out.push((PerfSel::Disk(d.index), format!("Disk {}{vol}", d.index), act));
        }
    }
    if let Some(nets) = net {
        for (i, n) in nets.iter().enumerate() {
            out.push((
                PerfSel::Net(i),
                truncate(&n.name, 24),
                Some(format!("↓{:.0} ↑{:.0} Mbps", mbps(n.rx_bps), mbps(n.tx_bps))),
            ));
        }
    }
    if let (Some(data), Some(gpus)) = (data, gpu) {
        for (i, g) in data.gpus.iter().enumerate() {
            let util = gpus.get(i).map(|g| format!("{:.0}%", g.util_pct));
            out.push((PerfSel::Gpu(i), truncate(&g.name, 24), util));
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
    let n = values.len();
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = if n > 1 { i as f32 / (n - 1) as f32 * w } else { 0.0 };
            let y = h - (v / max).clamp(0.0, 1.0) as f32 * h;
            (x, y)
        })
        .collect()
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
fn sparkline(series: Vec<SparkSeries>, y_max: Option<f64>, h: f32) -> impl IntoElement {
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let w = bounds.size.width.as_f32();
            let ox = bounds.origin.x.as_f32();
            let oy = bounds.origin.y.as_f32();
            if w <= 0.0 {
                return;
            }
            for s in &series {
                let pts = spark_points(&s.values, w, h, y_max);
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
            }
        },
    )
    .w_full()
    .h(px(h))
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

/// One stat row: label left (secondary), value right (primary), TM-style spacing.
fn stat_row(theme: Theme, label: &str, value: &str) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text))
                .child(value.to_string()),
        )
}

fn stat_block(theme: Theme, rows: Vec<(&str, String)>) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(tokens::spacing::S8))
        .flex_shrink_0()
        .p(px(tokens::spacing::S12))
        .rounded(px(tokens::radii::R8))
        .bg(rgb(theme.card))
        .border_1()
        .border_color(rgb(theme.line))
        .children(rows.into_iter().map(|(l, v)| stat_row(theme, l, &v)))
}

const GRAPH_H: f32 = 150.0;

/// The Performance page for the selected component. Pure builder; `None` snapshot renders
/// placeholders (first frames / tab just opened).
pub fn page(
    theme: Theme,
    sel: PerfSel,
    snap: Option<&PerfSnapshot>,
    hist: &PerfHist,
    data: Option<&PerfData>,
) -> impl IntoElement {
    let em = "—".to_string();
    match sel {
        PerfSel::Cpu => {
            let device = data
                .map(|d| d.cpu.model.clone())
                .unwrap_or_else(|| em.clone());
            let series = vec![SparkSeries {
                values: hist.cpu.iter().copied().collect(),
                color: theme.accent,
                fill: Some(theme.accent_wash),
            }];
            let speed = snap
                .and_then(|s| {
                    s.cpu_cur_mhz.or_else(|| {
                        data.map(|d| d.cpu.base_mhz as f64).filter(|m| *m > 0.0)
                    })
                })
                .map(fmt_ghz)
                .unwrap_or_else(|| em.clone());
            let rows = match (snap, data) {
                (Some(s), Some(d)) => vec![
                    ("Speed", speed),
                    ("Processes", s.procs.to_string()),
                    ("Threads", s.threads.to_string()),
                    ("Up time", fmt_uptime(s.uptime_ms)),
                    ("Base speed", fmt_ghz(d.cpu.base_mhz as f64)),
                    ("Sockets", d.cpu.sockets.to_string()),
                    ("Cores", d.cpu.cores.to_string()),
                    ("Logical processors", d.cpu.logical.to_string()),
                ],
                _ => vec![("Speed", speed)],
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S12))
                .child(header(theme, "CPU", &device))
                .child(sparkline(series, Some(100.0), GRAPH_H))
                .child(stat_block(theme, rows))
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
                    ("Total", fmt_bytes(s.mem.total)),
                ],
                None => vec![],
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S12))
                .child(header(theme, "Memory", ""))
                .child(sparkline(series, y_max, GRAPH_H));
            if !rows.is_empty() {
                el = el.child(stat_block(theme, rows));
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
            let rows = match (info, live) {
                (Some(info), Some(l)) => vec![
                    ("Type", info.bus.clone()),
                    (
                        "Capacity",
                        if l.capacity_bytes > 0 { fmt_bytes(l.capacity_bytes) } else { em.clone() },
                    ),
                    (
                        "Volume",
                        l.volume.map(|c| c.to_string()).unwrap_or_else(|| em.clone()),
                    ),
                    ("Active time", format!("{:.0}%", l.active_pct)),
                    ("Read", fmt_rate_mibs(l.read_bps)),
                    ("Write", fmt_rate_mibs(l.write_bps)),
                ],
                _ => vec![],
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S12))
                .child(header(theme, &format!("Disk {i}{vol}"), &device))
                .child(
                    div()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .flex_shrink_0()
                        .child("Active time"),
                )
                .child(sparkline(
                    vec![SparkSeries { values: active, color: accents::VIOLET, fill: Some(theme.wash) }],
                    Some(100.0),
                    GRAPH_H,
                ))
                .child(
                    div()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .flex_shrink_0()
                        .child("Transfer rate"),
                )
                .child(sparkline(
                    vec![
                        SparkSeries { values: read, color: theme.accent, fill: None },
                        SparkSeries { values: write, color: accents::BLUE, fill: None },
                    ],
                    None,
                    GRAPH_H,
                ));
            if !rows.is_empty() {
                el = el.child(stat_block(theme, rows));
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
            let rows = match live {
                Some(n) => vec![
                    ("Link speed", fmt_link_speed(n.speed_bps)),
                    ("Receive", format!("{:.1} Mbps", mbps(n.rx_bps))),
                    ("Send", format!("{:.1} Mbps", mbps(n.tx_bps))),
                ],
                None => vec![],
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S12))
                .child(header(theme, "Network", &device))
                .child(sparkline(
                    vec![
                        SparkSeries { values: rx, color: theme.accent, fill: None },
                        SparkSeries { values: tx, color: accents::BLUE, fill: None },
                    ],
                    None,
                    GRAPH_H,
                ));
            if !rows.is_empty() {
                el = el.child(stat_block(theme, rows));
            }
            el
        }
        PerfSel::Gpu(i) => {
            let info = data.and_then(|d| d.gpus.get(i));
            let live = snap.and_then(|s| s.gpu.get(i));
            let device = info.map(|g| g.name.clone()).unwrap_or_else(|| em.clone());
            let util: Vec<f64> = hist
                .gpus
                .get(i)
                .map(|q| q.iter().copied().collect())
                .unwrap_or_default();
            let rows = match live {
                Some(g) => vec![
                    ("Utilization", format!("{:.0}%", g.util_pct)),
                    ("Dedicated GPU memory", fmt_bytes(g.dedicated_bytes)),
                    ("Shared GPU memory", fmt_bytes(g.shared_bytes)),
                ],
                None => vec![],
            };
            let mut el = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S12))
                .child(header(theme, "GPU", &device))
                .child(sparkline(
                    vec![SparkSeries { values: util, color: accents::ORANGE, fill: Some(theme.wash) }],
                    Some(100.0),
                    GRAPH_H,
                ));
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
        assert_eq!(pts[0].1, 40.0);
        assert_eq!(pts[1].1, 20.0);
        assert_eq!(pts[2].1, 0.0);
    }

    #[test]
    fn spark_points_clamp_overflow_and_auto_scale() {
        let pts = spark_points(&[100.0, 200.0], 100.0, 10.0, Some(100.0));
        assert_eq!(pts[0].1, 0.0);
        assert_eq!(pts[1].1, 0.0);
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
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 4), "abc…");
        // Multi-byte glyphs: char count, not byte count.
        assert_eq!(truncate("网卡测试", 3), "网卡…");
    }

    #[test]
    fn hist_push_and_cap() {
        let mut h = PerfHist::default();
        let snap = PerfSnapshot {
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
            }],
            uptime_ms: 1000,
            procs: 100,
            threads: 2000,
        };
        for _ in 0..(HIST_CAP + 30) {
            h.push(&snap);
        }
        assert_eq!(h.cpu.len(), HIST_CAP);
        assert_eq!(h.mem_used.len(), HIST_CAP);
        assert_eq!(h.disks.len(), 1);
        assert_eq!(h.disks[0].len(), HIST_CAP);
        assert_eq!(h.nets.len(), 1);
        assert_eq!(h.gpus.len(), 1);
        assert_eq!(h.mem_total, 16 * 1024 * 1024 * 1024);
        assert_eq!(h.cpu[HIST_CAP - 1], 42.0);
    }

    #[test]
    fn sidebar_items_without_snapshot() {
        let items = sidebar_items(None, None);
        assert_eq!(items.len(), 2, "CPU + Memory always present");
        assert_eq!(items[0].0, PerfSel::Cpu);
        assert_eq!(items[1].0, PerfSel::Mem);
        assert!(items[0].2.is_none());
    }

    #[test]
    fn page_renders_empty_and_populated() {
        let theme = Theme::dark();
        let hist = PerfHist::default();
        let empty = page(theme, PerfSel::Cpu, None, &hist, None);
        let _ = empty.into_element();
        let snap = PerfSnapshot::default();
        let mut h2 = PerfHist::default();
        h2.push(&snap);
        for sel in [
            PerfSel::Cpu,
            PerfSel::Mem,
            PerfSel::Disk(0),
            PerfSel::Net(0),
            PerfSel::Gpu(0),
        ] {
            let el = page(theme, sel, Some(&snap), &h2, None);
            let _ = el.into_element();
        }
    }
}