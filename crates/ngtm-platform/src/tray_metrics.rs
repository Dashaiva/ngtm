//! 8.4a Customizable multi-tray metric icons — pure model + code-drawn pixels.
//!
//! The shell thread spawns optional SECONDARY tray icons (CPU %, RAM %, GPU temp, CPU temp,
//! net rate) beside the brand icon. Each is a code-drawn GDI bitmap (rounded charcoal tile +
//! a vertical fill bar scaled to the metric) — no font rendering, so the glyph stays legible
//! at the 16 px the notification area actually paints. The exact value lives in the tooltip
//! (NIM_MODIFY). Icons survive `explorer.exe` restarts via the `TaskbarCreated` atom message.
//!
//! Values cross the thread boundary packed into ONE `PostMessageW` (wParam = low 32 bits,
//! lParam = high 16 bits): see [`pack`]/[`unpack`]. `u8::MAX`/`u16::MAX` are the "n/a"
//! sentinels — an unknown metric draws an empty bar and tips "n/a", never a fake zero.

/// The five metric slots, in tray-uID order (uID = 2 + slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    CpuPct,
    RamPct,
    GpuTemp,
    CpuTemp,
    Net,
}

pub const METRIC_COUNT: usize = 5;
/// Tray uIDs: 1 = brand icon, 2..6 = metric icons (slot index + 2).
pub fn metric_uid(kind: MetricKind) -> u32 {
    2 + kind as u32
}

impl MetricKind {
    pub const ALL: [MetricKind; METRIC_COUNT] = [
        MetricKind::CpuPct,
        MetricKind::RamPct,
        MetricKind::GpuTemp,
        MetricKind::CpuTemp,
        MetricKind::Net,
    ];

    /// Short menu label ("CPU", "RAM", "GPU temp", "CPU temp", "Net").
    pub fn label(&self) -> &'static str {
        match self {
            MetricKind::CpuPct => "CPU",
            MetricKind::RamPct => "RAM",
            MetricKind::GpuTemp => "GPU temp",
            MetricKind::CpuTemp => "CPU temp",
            MetricKind::Net => "Net",
        }
    }

    /// Full tooltip text for a value set. `None` components tip "n/a".
    pub fn tip(&self, v: &TrayMetricValues) -> String {
        match self {
            MetricKind::CpuPct => match v.cpu_pct {
                N_A_U8 => "CPU: n/a".into(),
                p => format!("CPU: {p}%"),
            },
            MetricKind::RamPct => match v.ram_pct {
                N_A_U8 => "RAM: n/a".into(),
                p => format!("RAM: {p}%"),
            },
            MetricKind::GpuTemp => match v.gpu_temp {
                N_A_U8 => "GPU temp: n/a".into(),
                t => format!("GPU: {t}\u{b0}C"),
            },
            MetricKind::CpuTemp => match v.cpu_temp {
                N_A_U8 => "CPU temp: n/a".into(),
                t => format!("CPU temp: {t}\u{b0}C"),
            },
            MetricKind::Net => match v.net_mbps {
                N_A_U16 => "Net: n/a".into(),
                m => format!("Net: {m} Mbps"),
            },
        }
    }
}

pub const N_A_U8: u8 = u8::MAX;
pub const N_A_U16: u16 = u16::MAX;

/// One packed metric snapshot. Sentinels: [`N_A_U8`]/[`N_A_U16`] = unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayMetricValues {
    pub cpu_pct: u8,
    pub ram_pct: u8,
    pub gpu_temp: u8,
    pub cpu_temp: u8,
    pub net_mbps: u16,
}

impl Default for TrayMetricValues {
    fn default() -> Self {
        Self {
            cpu_pct: N_A_U8,
            ram_pct: N_A_U8,
            gpu_temp: N_A_U8,
            cpu_temp: N_A_U8,
            net_mbps: N_A_U16,
        }
    }
}

/// Pack into the 48-bit wire format: bits 0..8 cpu, 8..16 ram, 16..24 gpu temp,
/// 24..32 cpu temp, 32..48 net Mbps. Returns (low32, high16).
pub fn pack(v: &TrayMetricValues) -> (u32, u16) {
    let low = (v.cpu_pct as u32)
        | ((v.ram_pct as u32) << 8)
        | ((v.gpu_temp as u32) << 16)
        | ((v.cpu_temp as u32) << 24);
    (low, v.net_mbps)
}

/// Inverse of [`pack`].
pub fn unpack(low: u32, high: u16) -> TrayMetricValues {
    TrayMetricValues {
        cpu_pct: (low & 0xFF) as u8,
        ram_pct: ((low >> 8) & 0xFF) as u8,
        gpu_temp: ((low >> 16) & 0xFF) as u8,
        cpu_temp: ((low >> 24) & 0xFF) as u8,
        net_mbps: high,
    }
}

/// Fill fraction (0.0..=1.0) for a kind given a value set; `None` = n/a (empty bar).
pub fn fraction(kind: MetricKind, v: &TrayMetricValues) -> Option<f64> {
    let f = match kind {
        MetricKind::CpuPct => v.cpu_pct,
        MetricKind::RamPct => v.ram_pct,
        MetricKind::GpuTemp => v.gpu_temp,
        MetricKind::CpuTemp => v.cpu_temp,
        MetricKind::Net => {
            if v.net_mbps == N_A_U16 {
                return None;
            }
            // Net bar saturates at 1000 Mbps (1 Gbps-class wire).
            return Some((v.net_mbps as f64 / 1000.0).clamp(0.0, 1.0));
        }
    };
    if f == N_A_U8 {
        return None;
    }
    Some((f as f64 / 100.0).clamp(0.0, 1.0))
}

/// Bar geometry shared by the RGBA painter and the mask: the fill bar occupies the tile
/// inset by `pad` px horizontally and `pad_bottom` from the bottom. Pure + unit-tested.
pub fn bar_rect(size: usize) -> (f64, f64, f64, f64) {
    let s = size as f64;
    let pad = s * 0.25; // x inset each side
    let pad_top = s * 0.30;
    let pad_bottom = s * 0.18;
    (pad, pad_top, s - pad, s - pad_bottom) // x0, y0, x1, y1
}

/// Top-down RGBA for a metric icon: charcoal rounded tile + accent vertical fill bar
/// (bottom-up) scaled to `frac`. `None` frac draws the empty bar outline only. Pure —
/// mirrors the brand `tray_icon_rgba` pattern (no GDI in the math).
pub fn metric_icon_rgba(size: usize, frac: Option<f64>) -> Vec<u8> {
    let s = size as f64;
    let r = s * 0.22; // corner radius (matches brand tile)
    let (bx0, by0, bx1, by1) = bar_rect(size);
    let fill_top = if let Some(f) = frac {
        by1 - (by1 - by0) * f.clamp(0.0, 1.0)
    } else {
        f64::INFINITY
    };
    let mut buf = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let fx = x as f64 + 0.5;
            let fy = y as f64 + 0.5;
            let i = (y * size + x) * 4;
            // Tile: rounded rect, charcoal.
            let nx = fx.clamp(r, s - r);
            let ny = fy.clamp(r, s - r);
            let dx = fx - nx;
            let dy = fy - ny;
            if dx * dx + dy * dy > r * r {
                continue; // transparent corner
            }
            let mut rgba = [0x18u8, 0x18, 0x1C, 0xFF];
            let in_bar_x = fx >= bx0 && fx <= bx1;
            if in_bar_x {
                if fy >= fill_top && fy <= by1 {
                    rgba = [0xE0u8, 0x8A, 0x3C, 0xFF]; // accent fill
                } else if fy >= by0 && fy <= by1 && frac.is_none() {
                    // Empty metric: draw a faint bar outline so the slot reads as "idle".
                    let edge = (fx - bx0).abs() < 1.0 || (fx - bx1).abs() < 1.0 || (fy - by0).abs() < 1.0;
                    if edge {
                        rgba = [0x4A, 0x4A, 0x52, 0xFF];
                    }
                }
            }
            buf[i] = rgba[0];
            buf[i + 1] = rgba[1];
            buf[i + 2] = rgba[2];
            buf[i + 3] = rgba[3];
        }
    }
    buf
}

/// 1-bit AND mask matching [`metric_icon_rgba`]'s tile shape (1 = transparent corner).
pub fn metric_icon_mask(size: usize) -> Vec<u8> {
    let s = size as f64;
    let r = s * 0.22; // must match metric_icon_rgba's corner radius
    let stride = (size + 31) / 32 * 4;
    let mut mask = vec![0u8; stride * size];
    for y in 0..size {
        for x in 0..size {
            let fx = x as f64 + 0.5;
            let fy = y as f64 + 0.5;
            let nx = fx.clamp(r, s - r);
            let ny = fy.clamp(r, s - r);
            let dx = fx - nx;
            let dy = fy - ny;
            if dx * dx + dy * dy > r * r {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack_round_trips_with_sentinels() {
        let v = TrayMetricValues {
            cpu_pct: 42,
            ram_pct: 61,
            gpu_temp: 45,
            cpu_temp: N_A_U8,
            net_mbps: 123,
        };
        let (low, high) = pack(&v);
        assert_eq!(unpack(low, high), v);
        // All sentinels survive.
        let d = TrayMetricValues::default();
        assert_eq!(unpack(pack(&d).0, pack(&d).1), d);
        // Full-scale values too.
        let full = TrayMetricValues {
            cpu_pct: 100,
            ram_pct: 254,
            gpu_temp: 200,
            cpu_temp: 99,
            net_mbps: 60000,
        };
        assert_eq!(unpack(pack(&full).0, pack(&full).1), full);
    }

    #[test]
    fn fraction_bounds_and_sentinels() {
        let v = TrayMetricValues {
            cpu_pct: 0,
            ram_pct: 100,
            gpu_temp: N_A_U8,
            cpu_temp: 50,
            net_mbps: N_A_U16,
        };
        assert_eq!(fraction(MetricKind::CpuPct, &v), Some(0.0));
        assert_eq!(fraction(MetricKind::RamPct, &v), Some(1.0));
        assert_eq!(fraction(MetricKind::GpuTemp, &v), None, "n/a -> None");
        assert_eq!(fraction(MetricKind::Net, &v), None, "n/a -> None");
        assert_eq!(fraction(MetricKind::CpuTemp, &v), Some(0.5));
        // Net saturates at 1000 Mbps; over-scale clamps.
        let big = TrayMetricValues { net_mbps: 5000, ..TrayMetricValues::default() };
        assert_eq!(fraction(MetricKind::Net, &big), Some(1.0));
        let half = TrayMetricValues { net_mbps: 500, ..TrayMetricValues::default() };
        assert_eq!(fraction(MetricKind::Net, &half), Some(0.5));
    }

    #[test]
    fn tips_format_and_na() {
        let v = TrayMetricValues {
            cpu_pct: 42,
            ram_pct: 61,
            gpu_temp: 45,
            cpu_temp: N_A_U8,
            net_mbps: 12,
        };
        assert_eq!(MetricKind::CpuPct.tip(&v), "CPU: 42%");
        assert_eq!(MetricKind::RamPct.tip(&v), "RAM: 61%");
        assert_eq!(MetricKind::GpuTemp.tip(&v), "GPU: 45\u{b0}C");
        assert_eq!(MetricKind::CpuTemp.tip(&v), "CPU temp: n/a");
        assert_eq!(MetricKind::Net.tip(&v), "Net: 12 Mbps");
    }

    #[test]
    fn icon_pixels_have_tile_and_fill() {
        let full = metric_icon_rgba(32, Some(1.0));
        assert_eq!(full.len(), 32 * 32 * 4);
        // Corner pixel transparent (rounded tile).
        assert_eq!(full[3], 0, "top-left corner must be transparent");
        // Center of the bar region is accent fill at frac 1 (bar spans y 9.6..26.24).
        let i = ((20 * 32) + 16) * 4;
        assert_eq!(&full[i..i + 4], &[0xE0, 0x8A, 0x3C, 0xFF], "full bar paints accent");
        // Frac 0: that pixel falls back to tile charcoal.
        let empty = metric_icon_rgba(32, Some(0.0));
        assert_eq!(empty[i], 0x18, "empty bar shows tile, not fill");
        // None frac: tile present, no accent anywhere.
        let none = metric_icon_rgba(32, None);
        assert!(!none.chunks(4).any(|px| px[0] == 0xE0 && px[1] == 0x8A && px[2] == 0x3C),
            "n/a icon must not paint the accent fill");
        // OOB frac clamps (defensive).
        let over = metric_icon_rgba(32, Some(3.0));
        assert_eq!(&over[i..i + 4], &[0xE0, 0x8A, 0x3C, 0xFF], "frac clamps to 1");
    }

    #[test]
    fn uids_are_distinct_and_offset_from_brand() {
        let uids: Vec<u32> = MetricKind::ALL.iter().map(|k| metric_uid(*k)).collect();
        assert_eq!(uids, vec![2, 3, 4, 5, 6]);
    }

    #[test]
    fn mask_matches_tile_corners() {
        let mask = metric_icon_mask(32);
        let stride = (32 + 31) / 32 * 4; // 32
        // Top-left corner transparent (bit set).
        assert_ne!(mask[0] & 0x80, 0, "corner must be transparent");
        // Center opaque.
        assert_eq!(mask[16 * stride + 16 / 8] & 0x80, 0, "interior opaque");
    }
}