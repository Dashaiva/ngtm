//! Performance page (chunk 2.5): sparkline graphs from the sampler's ring buffer —
//! CPU %, memory, disk, network. TM-style stacked cards: big current value + a line graph
//! of the retained history (≤120 samples ≈ 2 minutes at the 1 Hz visible tick).
//!
//! Data flow: the frame pump repaints on every sampler frame; while this page is active the
//! view pulls `Sampler::history_snapshot()` per render (a brief lock on the shared ring
//! buffer — same pattern the Processes page uses for frames).
//!
//! The scaling math is pure and unit-tested below; the widgets only paint what it returns.
//! Units follow the data layer: CPU percent, disk **MiB/s**, network **Mb/s** (megabits —
//! the core's net counters are bits-based), memory bytes.

use gpui::{
    canvas, div, point, prelude::*, px, rgb, Bounds, IntoElement, PathBuilder, Pixels, Window,
};
use ngtm_core::HistorySample;

use crate::tokens::{self, accents, Theme};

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
/// - x spans the full width: `i / (n-1) * w`; a single sample sits at x=0 (a lone point has
///   no span to stretch across).
/// - y: `h - v/y_max*h`, clamped to `[0, h]` — overflow draws at the top edge, never outside.
/// - `y_max = None` → auto-scale to `max(values) * 1.1` (10% headroom so peaks don't kiss the
///   top edge); all-zero/empty data collapses to a flat bottom line (y = h).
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

/// MiB/GiB formatting for memory cards: whole MiB under 1 GiB, one decimal above.
pub fn fmt_bytes(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib < 1024.0 {
        format!("{mib:.0} MiB")
    } else {
        format!("{:.1} GiB", mib / 1024.0)
    }
}

/// The current-value headline for a card: `Some(text)` or None when history is empty
/// (the caller renders an em-dash placeholder).
fn latest(history: &[HistorySample]) -> Option<&HistorySample> {
    history.last()
}

/// One metric card: title (caption), big value, sub-caption, and the sparkline canvas.
/// Fixed-height rows keep the stack predictable; the card itself never shrinks (taffy rule).
#[allow(clippy::too_many_arguments)]
fn card(
    theme: Theme,
    title: &str,
    value: String,
    sub: String,
    series: Vec<SparkSeries>,
    y_max: Option<f64>,
) -> gpui::Stateful<gpui::Div> {
    let graph_h = 48.0;
    div()
        .id(format!("perf-card-{title}"))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(tokens::spacing::S4))
        .p(px(tokens::spacing::S12))
        .rounded(px(tokens::radii::R8))
        .bg(rgb(theme.card))
        .border_1()
        .border_color(rgb(theme.line))
        // Title + value on one row (value right-aligned), sub-caption under the title.
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(px(tokens::type_scale::WINDOW_TITLE))
                        .text_color(rgb(theme.text))
                        .child(value),
                ),
        )
        .child(
            div()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(sub),
        )
        .child(sparkline(series, y_max, graph_h))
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
                // Area fill: the polyline closed down to the bottom edge.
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
                // Line on top.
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

/// The Performance page: CPU / Memory / Disk / Network cards, stacked, newest sample last.
/// Empty history (first seconds of uptime) renders em-dash headlines and empty graphs —
/// never a panic, never a divide-by-zero (R6 spirit).
pub fn page(theme: Theme, history: &[HistorySample], num_cpus: usize) -> impl IntoElement {
    let em = "—".to_string();
    let last = latest(history);

    let cpu_values: Vec<f64> = history.iter().map(|s| s.cpu_pct).collect();
    let mem_used: Vec<f64> = history.iter().map(|s| s.mem_used_bytes as f64).collect();
    let disk_values: Vec<f64> = history.iter().map(|s| s.disk_mbps).collect();
    let rx_values: Vec<f64> = history.iter().map(|s| s.net_rx_mbps).collect();
    let tx_values: Vec<f64> = history.iter().map(|s| s.net_tx_mbps).collect();

    let cpu = card(
        theme,
        "CPU",
        last.map(|s| format!("{:.0}%", s.cpu_pct)).unwrap_or_else(|| em.clone()),
        format!("{num_cpus} logical processors"),
        vec![SparkSeries {
            values: cpu_values,
            color: theme.accent,
            fill: Some(theme.accent_wash),
        }],
        Some(100.0),
    );

    let mem = match last {
        Some(s) if s.mem_total_bytes > 0 => {
            let pct = s.mem_used_bytes as f64 / s.mem_total_bytes as f64 * 100.0;
            card(
                theme,
                "Memory",
                format!("{} / {}", fmt_bytes(s.mem_used_bytes), fmt_bytes(s.mem_total_bytes)),
                format!("{pct:.0}% used"),
                vec![SparkSeries {
                    values: mem_used,
                    color: accents::BLUE,
                    fill: Some(theme.accent_wash),
                }],
                Some(s.mem_total_bytes as f64),
            )
        }
        _ => card(
            theme,
            "Memory",
            em.clone(),
            "waiting for the first sample".to_string(),
            vec![SparkSeries { values: mem_used, color: accents::BLUE, fill: None }],
            None,
        ),
    };

    let disk = card(
        theme,
        "Disk",
        last.map(|s| format!("{:.1} MiB/s", s.disk_mbps)).unwrap_or_else(|| em.clone()),
        "Sum of per-process I/O".to_string(),
        vec![SparkSeries {
            values: disk_values,
            color: accents::VIOLET,
            fill: Some(theme.wash),
        }],
        None,
    );

    // Network: two lines (Rx accent / Tx blue), no fills — overlapping areas would muddy.
    let net_max = rx_values
        .iter()
        .chain(tx_values.iter())
        .fold(0.0f64, |a, b| a.max(*b));
    let net = card(
        theme,
        "Network",
        last
            .map(|s| format!("↓ {:.1} · ↑ {:.1} Mbps", s.net_rx_mbps, s.net_tx_mbps))
            .unwrap_or_else(|| em.clone()),
        format!("Receive / transmit · peak {net_max:.1} Mbps"),
        vec![
            SparkSeries { values: rx_values, color: theme.accent, fill: None },
            SparkSeries { values: tx_values, color: accents::BLUE, fill: None },
        ],
        if net_max > 0.0 { Some(net_max * 1.1) } else { None },
    );

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(tokens::spacing::S12))
        .child(cpu)
        .child(mem)
        .child(disk)
        .child(net)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spark_points_empty_and_degenerate() {
        assert!(spark_points(&[], 100.0, 50.0, None).is_empty());
        // Zero-size box yields nothing rather than NaNs.
        assert!(spark_points(&[1.0, 2.0], 0.0, 50.0, None).is_empty());
        assert!(spark_points(&[1.0, 2.0], 100.0, 0.0, None).is_empty());
    }

    #[test]
    fn spark_points_single_sample_sits_at_origin_x() {
        let pts = spark_points(&[50.0], 100.0, 40.0, Some(100.0));
        assert_eq!(pts.len(), 1);
        let (x, y) = pts[0];
        assert_eq!(x, 0.0, "lone point has no span to stretch across");
        assert_eq!(y, 20.0, "50/100 of a 40px box, y-down");
    }

    #[test]
    fn spark_points_span_width_and_flatten_bottom() {
        let pts = spark_points(&[0.0, 50.0, 100.0], 200.0, 40.0, Some(100.0));
        assert_eq!(pts.len(), 3);
        assert_eq!(pts[0].0, 0.0);
        assert_eq!(pts[1].0, 100.0);
        assert_eq!(pts[2].0, 200.0);
        // y-down: 0 → bottom (40), 100 → top (0), 50 → middle (20).
        assert_eq!(pts[0].1, 40.0);
        assert_eq!(pts[1].1, 20.0);
        assert_eq!(pts[2].1, 0.0);
    }

    #[test]
    fn spark_points_clamp_overflow_and_auto_scale() {
        // Explicit max: values above it clamp to the top edge, never below zero.
        let pts = spark_points(&[100.0, 200.0], 100.0, 10.0, Some(100.0));
        assert_eq!(pts[0].1, 0.0);
        assert_eq!(pts[1].1, 0.0, "2× max clamps to the top edge");
        // Auto: peak maps to ~91% height (10% headroom), zero data is flat at the bottom.
        let pts = spark_points(&[0.0, 10.0], 100.0, 10.0, None);
        assert!(pts[1].1 < 1.0, "peak sits near the top: {}", pts[1].1);
        let pts = spark_points(&[0.0, 0.0], 100.0, 10.0, None);
        assert_eq!(pts[0].1, 10.0, "all-zero data is a flat bottom line");
        assert_eq!(pts[1].1, 10.0);
    }

    #[test]
    fn fmt_bytes_bands() {
        assert_eq!(fmt_bytes(0), "0 MiB");
        assert_eq!(fmt_bytes(512 * 1024 * 1024), "512 MiB");
        assert_eq!(fmt_bytes(1024 * 1024 * 1024), "1.0 GiB");
        assert_eq!(fmt_bytes(1536 * 1024 * 1024), "1.5 GiB");
    }

    #[test]
    fn page_renders_with_empty_and_populated_history() {
        // Pure-builder smoke: the page element tree must build for both states (render is
        // exercised headlessly in processes.rs tests via the nav switch).
        let theme = Theme::dark();
        let empty = page(theme, &[], 8);
        let _ = empty.into_element();
        let hist = vec![
            HistorySample {
                cpu_pct: 12.0,
                mem_used_bytes: 8 * 1024 * 1024 * 1024,
                mem_total_bytes: 32 * 1024 * 1024 * 1024,
                net_rx_mbps: 1.5,
                net_tx_mbps: 0.3,
                net_phys_rx_mbps: 1.4,
                net_phys_tx_mbps: 0.2,
                disk_mbps: 4.2,
            };
            5
        ];
        let full = page(theme, &hist, 8);
        let _ = full.into_element();
    }
}