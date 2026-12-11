//! Shared column machinery (chunk 2.9): the sort-cycle / width / refit / drag rules that
//! the Processes page implements inline (see `processes.rs`, design-language.md §5), shared
//! by the tabular Startup / Services / Users tabs so every list page behaves identically
//! (owner request 2026-12-11: "all the work we did on the columns, sorting, resizing, etc.
//! need to be implemented on all of the tabs").
//!
//! The geometry here is pure data math — unit-tested headlessly. The div builders are
//! styling only; the mouse listeners live with each page module, because the sort state and
//! the row resort belong to the view.

use gpui::{div, prelude::*, px, rgb};

use crate::tokens::{self, Theme};

/// Boundary-strip width between columns (px) — mirrors the Processes page's `COL_GAP`
/// (owner request 2026-12-11: a generous grab target, +2px on either side of the boundary
/// makes the col-resize cursor easier to hit). The strip is invisible, so widening it only
/// adds whitespace between columns.
pub const COL_GAP: f32 = 7.0;
/// Column-strip side pads (px). Tab pages keep their historical S16 pad; the Processes
/// page uses its own tighter 12px pads (its row chrome predates the shared module).
pub const LEFT_PAD: f32 = tokens::spacing::S16;
pub const RIGHT_PAD: f32 = tokens::spacing::S16;
/// Breathing room added to the widest content when double-click auto-fits a column, so
/// the longest label doesn't sit flush against the boundary strip.
pub const AUTOFIT_BUFFER: f32 = 4.0;

/// Three-state sort cycle (owner spec 2026-12-11): **up → down → default**. First click on
/// a column sorts ascending; re-click flips to descending; a third click returns to the
/// natural (unsorted) order. Clicking a different column starts it at up. `bool` is
/// "descending".
pub fn cycle<C: PartialEq>(current: Option<(C, bool)>, col: C) -> Option<(C, bool)> {
    match current {
        None => Some((col, false)),
        Some((c, desc)) if c == col => {
            if desc {
                None
            } else {
                Some((col, true))
            }
        }
        Some(_) => Some((col, false)),
    }
}

/// Sort caret suffix for a header label (`""` / `" ▲"` / `" ▼"`).
pub fn caret(active: Option<bool>) -> &'static str {
    match active {
        Some(false) => " ▲",
        Some(true) => " ▼",
        None => "",
    }
}

/// Total horizontal width of the column strip (columns + chrome). Header and rows share it
/// exactly. `chrome` is the page's pads + boundary strips + any fixed slots (e.g. the
/// Startup icon slot) — see each page module's `chrome()`.
pub fn content_w(w: &[f32], chrome: f32) -> f32 {
    w.iter().sum::<f32>() + chrome
}

/// Horizontal overflow beyond the viewport (0 = everything fits).
pub fn overflow_x(w: &[f32], chrome: f32, viewport_w: f32) -> f32 {
    (content_w(w, chrome) - viewport_w).max(0.0)
}

/// Widest column `idx` may grow to: the viewport minus chrome and the minimum widths of
/// every other column — i.e. a column can expand until all the others sit at their
/// minimum. Viewport-relative, so it can never contradict the viewport-driven initial
/// width of the flexible column.
pub fn max_col_w(
    _w: &[f32],
    min: &[f32],
    idx: usize,
    chrome: f32,
    viewport_w: f32,
) -> f32 {
    let others_min: f32 = min
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != idx)
        .map(|(_, &m)| m)
        .sum();
    (viewport_w - chrome - others_min).max(min[idx])
}

/// Refit the columns to a new viewport width (owner UX request 2026-12-11): when the window
/// narrows, columns compress to fit instead of overflowing behind the horizontal scrollbar;
/// when it widens, the flexible column absorbs the extra room.
///
/// The flex column shrinks/grows first, down to its minimum. Only if it bottoms out does the
/// deficit squeeze the other columns — proportional to each column's headroom above its
/// minimum, so no column can be squeezed below its minimum. If even all-minimums overflow
/// the viewport, the horizontal scrollbar is the fallback.
pub fn refit(w: &mut [f32], min: &[f32], flex: usize, chrome: f32, viewport_w: f32) {
    let others: f32 = w
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != flex)
        .map(|(_, &x)| x)
        .sum();
    let room = viewport_w - chrome - others;
    if room >= min[flex] {
        w[flex] = room;
        return;
    }
    // The flex column is at its minimum; squeeze the others by headroom share.
    w[flex] = min[flex];
    let remaining = chrome + min[flex] + others - viewport_w;
    if remaining <= 0.0 {
        return;
    }
    let headroom: f32 = w
        .iter()
        .zip(min.iter())
        .enumerate()
        .filter(|(j, _)| *j != flex)
        .map(|(_, (&x, &m))| (x - m).max(0.0))
        .sum();
    if headroom > 0.0 {
        // Each column gives up its share of headroom; cut <= headroom guarantees no column
        // lands below its minimum, and the total drops by exactly `cut`.
        let cut = remaining.min(headroom);
        for (j, (x, m)) in w.iter_mut().zip(min.iter()).enumerate() {
            if j != flex {
                *x -= cut * (*x - m).max(0.0) / headroom;
            }
        }
    }
}

/// Snapshot of the geometry at column-resize start, so the drag math doesn't depend on
/// mid-drag relayouts. `handle` is the index of the column being resized (the one to the
/// strip's left).
#[derive(Clone, Copy)]
pub struct ColDrag {
    pub handle: usize,
    pub start_x: f32,
    pub start_w: f32,
}

/// Per-tab column state: widths, minimums, the flexible column, and the refit/scroll
/// tracking. The Processes page keeps its own inline copy (its row chrome — caret zone,
/// tree indent — is special); the tab pages all use this.
pub struct TabCols<const N: usize> {
    /// Current column widths (px). The flex column's entry starts at a `0` sentinel and is
    /// derived from the viewport on the first refit (same rule as the Processes Name).
    pub w: [f32; N],
    /// Minimum widths (px) — drag/autofit clamps never go below these.
    pub min: [f32; N],
    /// Index of the flexible column (absorbs viewport slack, then deficit).
    pub flex: usize,
    /// Viewport width the widths were last refit against (0 = uninitialized).
    pub last_viewport: f32,
    /// Horizontal scroll offset of the column strip (0 while columns fit the viewport).
    pub scroll_x: f32,
}

impl<const N: usize> TabCols<N> {
    /// `w` carries the designed initial widths; pass `0` for the flexible column's entry.
    pub fn new(w: [f32; N], min: [f32; N], flex: usize) -> Self {
        Self {
            w,
            min,
            flex,
            last_viewport: 0.0,
            scroll_x: 0.0,
        }
    }

    /// First frame (flex sentinel) or the viewport changed since the last refit.
    pub fn needs_refit(&self, viewport_w: f32) -> bool {
        viewport_w > 0.0 && (self.w[self.flex] <= 0.0 || viewport_w != self.last_viewport)
    }

    /// Refit to `viewport_w` and record it (drives the resize hook).
    pub fn refit_to(&mut self, chrome: f32, viewport_w: f32) {
        refit(&mut self.w, &self.min, self.flex, chrome, viewport_w);
        self.last_viewport = viewport_w;
    }

    pub fn content_w(&self, chrome: f32) -> f32 {
        content_w(&self.w, chrome)
    }

    pub fn overflow_x(&self, chrome: f32, viewport_w: f32) -> f32 {
        overflow_x(&self.w, chrome, viewport_w)
    }

    /// Clamp the scroll offset whenever columns shrink back into view (or the page changes).
    pub fn clamp_scroll_x(&mut self, chrome: f32, viewport_w: f32) {
        let ov = self.overflow_x(chrome, viewport_w);
        self.scroll_x = self.scroll_x.clamp(0.0, ov);
    }

    pub fn max_col_w(&self, idx: usize, chrome: f32, viewport_w: f32) -> f32 {
        max_col_w(&self.w, &self.min, idx, chrome, viewport_w)
    }
}

/// Styled sortable header cell: label + caret when active, hover wash, caption type. The
/// caller attaches the click listener (sort state lives on the view, per tab). `align_right`
/// matches the column's cell alignment (numeric columns right).
pub fn header_cell(
    id: &str,
    label: &str,
    w: f32,
    active_desc: Option<bool>,
    align_right: bool,
    theme: Theme,
) -> gpui::Stateful<gpui::Div> {
    let caret = caret(active_desc);
    let mut cell = div()
        .id(id.to_string())
        .w(px(w))
        .flex_shrink_0()
        .h(px(tokens::heights::CTRL_XS))
        .flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(tokens::type_scale::CAPTION))
        .text_color(rgb(if active_desc.is_some() {
            theme.text_secondary
        } else {
            theme.text_tertiary
        }))
        .hover(|d| d.bg(rgb(theme.wash)))
        .child(format!("{label}{caret}"));
    if align_right {
        cell = cell.text_right();
    }
    cell
}

/// Column-boundary drag strip (cursor: col-resize). The caller attaches the mouse listener
/// (drag arming + double-click auto-fit). Dragging a strip resizes the column to its left;
/// the columns right of it shift over (Task-Manager semantics — owner spec 2026-12-11).
pub fn col_handle() -> gpui::Div {
    div()
        .w(px(COL_GAP))
        .flex_shrink_0()
        .h(px(tokens::heights::CTRL_XS))
        .cursor_col_resize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_up_down_default() {
        // Owner spec 2026-12-11: up → down → default; a different column starts at up.
        let c1 = cycle(None, "a");
        assert_eq!(c1, Some(("a", false)), "first click sorts ascending");
        let c2 = cycle(c1, "a");
        assert_eq!(c2, Some(("a", true)), "re-click flips to descending");
        let c3 = cycle(c2, "a");
        assert_eq!(c3, None, "third click returns to natural order");
        // From default, a different column starts at up.
        let d1 = cycle(Some(("a", true)), "b");
        assert_eq!(d1, Some(("b", false)));
    }

    #[test]
    fn caret_suffixes() {
        assert_eq!(caret(None), "");
        assert_eq!(caret(Some(false)), " ▲");
        assert_eq!(caret(Some(true)), " ▼");
    }

    #[test]
    fn content_and_overflow() {
        let w = [100.0, 80.0, 60.0];
        // chrome = pads (16+16) + 3 strips (7 each) = 53
        let chrome = LEFT_PAD + RIGHT_PAD + COL_GAP * 3.0;
        assert_eq!(chrome, 53.0);
        assert_eq!(content_w(&w, chrome), 293.0);
        assert_eq!(overflow_x(&w, chrome, 400.0), 0.0, "fits → no overflow");
        assert_eq!(overflow_x(&w, chrome, 200.0), 93.0);
    }

    #[test]
    fn max_col_w_floors_at_min() {
        let w = [100.0, 80.0];
        let min = [40.0, 60.0];
        let chrome = 30.0;
        // viewport 200: others_min = 60 → 200 - 30 - 60 = 110 for col 0.
        assert_eq!(max_col_w(&w, &min, 0, chrome, 200.0), 110.0);
        // Tiny viewport: the floor keeps min <= max (clamp crash guard).
        assert_eq!(max_col_w(&w, &min, 1, chrome, 50.0), 60.0);
    }

    #[test]
    fn refit_flex_absorbs_slack() {
        let mut w = [100.0, 80.0, 80.0];
        let min = [40.0, 40.0, 40.0];
        let chrome = 20.0;
        // viewport 300: others = 160 → flex gets 300 - 20 - 160 = 120; total fits exactly.
        refit(&mut w, &min, 0, chrome, 300.0);
        assert_eq!(w, [120.0, 80.0, 80.0]);
        // Widening gives the flex column all the extra room.
        refit(&mut w, &min, 0, chrome, 400.0);
        assert_eq!(w, [220.0, 80.0, 80.0]);
    }

    #[test]
    fn refit_squeezes_by_headroom_when_flex_bottoms_out() {
        let mut w = [100.0, 80.0, 80.0];
        let min = [40.0, 40.0, 40.0];
        let chrome = 20.0;
        // viewport 180: flex room = 0 < min → flex = 40; remaining = 40; headroom = 80
        // (two columns 40 above min each) → each gives up 20.
        refit(&mut w, &min, 0, chrome, 180.0);
        assert_eq!(w, [40.0, 60.0, 60.0]);
        let total: f32 = w.iter().sum::<f32>() + chrome;
        assert!((total - 180.0).abs() < 1e-4, "squeeze lands exactly on the viewport");
        // Extreme deficit: everyone sits at min (overflow → horizontal scrollbar fallback).
        refit(&mut w, &min, 0, chrome, 100.0);
        assert_eq!(w, [40.0, 40.0, 40.0]);
    }

    #[test]
    fn refit_with_nonzero_flex_index() {
        // The Startup page's flex column is the LAST one (Command) — the squeeze math must
        // skip the flex column, not assume index 0.
        let mut w = [260.0, 90.0, 0.0];
        let min = [120.0, 70.0, 140.0];
        let chrome = 75.0;
        // Wide viewport: flex absorbs everything.
        refit(&mut w, &min, 2, chrome, 700.0);
        assert_eq!(w[2], 700.0 - chrome - 260.0 - 90.0);
        // Narrow: flex bottoms out at min, then Name/Status squeeze by headroom share.
        refit(&mut w, &min, 2, chrome, 400.0);
        assert_eq!(w[2], 140.0, "flex at its minimum");
        // remaining = 75 + 140 + (120+90 squeezed...) — recompute from current widths:
        // after the first narrow refit the fixed columns may already be at min; just assert
        // the invariants: no column below min, flex at min.
        for (x, m) in w.iter().zip(min.iter()) {
            assert!(*x >= *m - 1e-4, "no column below its minimum");
        }
    }

    #[test]
    fn tab_cols_refit_hook_and_scroll_clamp() {
        let mut cols = TabCols::new([200.0, 100.0, 0.0], [100.0, 50.0, 60.0], 2);
        // First frame: flex sentinel (0) triggers the refit even at a stale viewport.
        assert!(cols.needs_refit(500.0));
        cols.refit_to(40.0, 500.0);
        assert_eq!(cols.w[2], 500.0 - 40.0 - 300.0);
        assert_eq!(cols.last_viewport, 500.0);
        // Same viewport → no refit (manual widths survive).
        assert!(!cols.needs_refit(500.0));
        // Zero viewport never refits (minimized window guard).
        assert!(!cols.needs_refit(0.0));
        // Scroll clamps to the overflow.
        cols.scroll_x = 9999.0;
        cols.clamp_scroll_x(40.0, 500.0);
        assert_eq!(cols.scroll_x, 0.0, "columns fit → offset clamps to 0");
    }
}