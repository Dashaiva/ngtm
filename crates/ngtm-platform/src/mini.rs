//! 8.4b Detached click-through mini-graph — pure model + pixel painter.
//!
//! The shell thread pops the CPU sparkline out into a compact borderless always-on-top
//! window. This module holds the data ring (60 samples, 1 Hz from the UI frame pump) and a
//! pure RGBA painter (charcoal tile + accent polyline + faint baseline grid) — the GDI
//! blit lives in shell.rs. Pure + unit-tested; no Win32 here.

/// Mini-window client area (px).
pub const MINI_W: usize = 220;
pub const MINI_H: usize = 80;
/// Ring capacity (samples; ~1 minute at 1 Hz).
pub const MINI_SAMPLES: usize = 60;

/// Colors (plain bytes so the painter stays token-free): same charcoal/accent as the
/// tray icons + a faint grid line.
const MINI_BG: [u8; 4] = [0x18, 0x18, 0x1C, 0xFF];
const MINI_ACCENT: [u8; 4] = [0xE0, 0x8A, 0x3C, 0xFF];
const MINI_GRID: [u8; 4] = [0x33, 0x33, 0x3C, 0xFF];

/// Fixed-capacity ring of CPU% samples (0..=100). `push` overwrites the oldest when full;
/// `ordered` yields oldest→newest for painting.
#[derive(Debug, Clone)]
pub struct MiniRing {
    slots: [f32; MINI_SAMPLES],
    head: usize, // next write index
    count: usize,
}

impl Default for MiniRing {
    fn default() -> Self {
        Self { slots: [0.0; MINI_SAMPLES], head: 0, count: 0 }
    }
}

impl MiniRing {
    pub fn push(&mut self, v: f32) {
        self.slots[self.head] = v.clamp(0.0, 100.0);
        self.head = (self.head + 1) % MINI_SAMPLES;
        self.count = (self.count + 1).min(MINI_SAMPLES);
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Oldest→newest snapshot (copies; 60 floats — trivial at 1 Hz paint cadence).
    pub fn ordered(&self) -> Vec<f32> {
        if self.count < MINI_SAMPLES {
            return self.slots[..self.count].to_vec();
        }
        // Wrapped: oldest is at `head`, wrapping around to head-1.
        (0..MINI_SAMPLES)
            .map(|i| self.slots[(self.head + i) % MINI_SAMPLES])
            .collect()
    }
}

/// Paint the ring into a `MINI_W*MINI_H*4` RGBA buffer: charcoal tile, faint horizontal
/// grid at 25/50/75%, accent polyline (x spans the painted sample width, right-aligned so
/// the newest sample sits at the right edge while filling).
pub fn mini_graph_rgba(ring: &MiniRing) -> Vec<u8> {
    let w = MINI_W;
    let h = MINI_H;
    let mut buf = vec![0u8; w * h * 4];
    // Background + grid.
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let c = if y * 4 == h || y * 2 == h || y * 4 == h * 3 {
                // grid rows: h/4, h/2, 3h/4 (h=80 -> 20,40,60)
                MINI_GRID
            } else {
                MINI_BG
            };
            buf[i..i + 4].copy_from_slice(&c);
        }
    }
    let n = ring.len();
    if n == 0 {
        return buf;
    }    // Polyline points: sample i (0=oldest) at x = w - n + i (right-aligned), y = h-1 - v/100*(h-1).
    let ordered = ring.ordered();
    let n = ordered.len();
    let pts: Vec<(usize, usize)> = ordered
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = (w + i).saturating_sub(n);
            let y = (h as f32 - 1.0 - v.max(0.0).min(100.0) / 100.0 * (h as f32 - 1.0)) as usize;
            (x.min(w - 1), y.min(h - 1))
        })
        .collect();
    // Bresenham-ish: step x, interpolate y between consecutive points (2px thick).
    for pair in pts.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let steps = (x1.abs_diff(x0)).max(1);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let x = (x0 as f32 + (x1 as f32 - x0 as f32) * t).round() as usize;
            let y = (y0 as f32 + (y1 as f32 - y0 as f32) * t).round() as usize;
            for dy in 0..2usize {
                let yy = (y + dy).min(h - 1);
                let i = (yy * w + x.min(w - 1)) * 4;
                buf[i..i + 4].copy_from_slice(&MINI_ACCENT);
            }
        }
    }
    // Single-point ring (n == 1): paint one dot.
    if n == 1 {
        let (x, y) = pts[0];
        let i = (y * w + x) * 4;
        buf[i..i + 4].copy_from_slice(&MINI_ACCENT);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_push_order_and_wrap() {
        let mut r = MiniRing::default();
        assert!(r.is_empty());
        for i in 0..MINI_SAMPLES {
            r.push(i as f32);
        }
        assert_eq!(r.len(), MINI_SAMPLES);
        let v: Vec<f32> = r.ordered();
        assert_eq!(v.len(), MINI_SAMPLES);
        assert_eq!(v[0], 0.0, "first push is oldest");
        assert_eq!(v[MINI_SAMPLES - 1], (MINI_SAMPLES - 1) as f32);
        // Overwrite: one more push evicts the oldest (0.0), oldest becomes 1.0.
        r.push(101.0); // clamps to 100
        let v2: Vec<f32> = r.ordered();
        assert_eq!(v2[0], 1.0);
        assert_eq!(*v2.last().unwrap(), 100.0, "clamp to 100");
    }

    #[test]
    fn ring_partial_fill_is_ordered() {
        let mut r = MiniRing::default();
        r.push(10.0);
        r.push(20.0);
        r.push(30.0);
        let v: Vec<f32> = r.ordered();
        assert_eq!(v, vec![10.0, 20.0, 30.0]);
    }

    #[test]
    fn painter_renders_grid_and_line() {
        let mut r = MiniRing::default();
        for i in 0..60 {
            r.push(50.0 + (i as f32) * 0.5);
        }
        let buf = mini_graph_rgba(&r);
        assert_eq!(buf.len(), MINI_W * MINI_H * 4);
        // A grid row exists (y=20 is h/4): the pixel there is the grid color (line may
        // cross it; check a far-left column where the line sits lower for these values).
        let grid_i = (20 * MINI_W + 2) * 4;
        assert_eq!(&buf[grid_i..grid_i + 4], &MINI_GRID);
        // The accent line is painted somewhere (newest sample ~79.5% -> upper area).
        assert!(
            buf.chunks(4).any(|px| px[0] == 0xE0 && px[1] == 0x8A && px[2] == 0x3C),
            "accent polyline must be visible"
        );
    }

    #[test]
    fn painter_empty_renders_background_only() {
        let r = MiniRing::default();
        let buf = mini_graph_rgba(&r);
        assert!(!buf.chunks(4).any(|px| px[0] == 0xE0), "no accent on empty ring");
    }
}