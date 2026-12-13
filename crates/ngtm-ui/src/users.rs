//! Users page (chunk 2.7a): one row per terminal-services session —
//! **[User | Session | Status | Processes | CPU | Mem]**, TM-style.
//!
//! Data is an activation-time snapshot: `list_sessions()` (wtsapi32) plus a one-shot
//! pid→session map (`session_of_pid` per process — the ~0.5 ms/call cost that was rejected
//! for the per-tick path in the 1.5c review is fine once per page activation). Per-session
//! CPU/Mem aggregate the processes mapped to that session, using the same per-pid CPU map
//! the Processes page computes per frame (`last_cpu_map`) and the same formatters.
//!
//! Honest v1 deltas: rows are **per session**, not TM's per-user expandable trees (a typical
//! desktop box has one console session; multi-session users stack as separate rows);
//! processes whose session isn't in the enumeration (e.g. session 0 services) are not
//! counted anywhere — the Sessions column is the scope.
//!
//! Chunk 2.9: full column machinery — sortable headers (three-state cycle), boundary drag
//! strips (double-click = auto-fit), viewport refit, horizontal scrollbar fallback. The
//! shared rules live in [`crate::cols`]; the sort state and resort live on the view.

use std::borrow::Cow;
use std::collections::HashMap;

use gpui::{div, prelude::*, px, rgb, MouseButton, MouseDownEvent};
use ngtm_core::ProcCounters;
use ngtm_platform::users::SessionInfo;

use crate::cols::{self, TabCols};
use crate::processes::ProcessesView;
use crate::tokens::{self, Theme};

/// Initial column widths (px). User is the flexible column (its `TabCols` entry starts at
/// the 0 sentinel and is derived from the viewport on the first refit) — the rest are
/// short, stable labels.
pub const SESSION_W: f32 = 140.0;
pub const STATUS_W: f32 = 110.0;
pub const PROCS_W: f32 = 90.0;
pub const CPU_W: f32 = 80.0;
pub const MEM_W: f32 = 90.0;
/// Minimum column widths (px) — drag/auto-fit clamps never go below these.
pub const MIN_USER: f32 = 120.0;
pub const MIN_SESSION: f32 = 90.0;
pub const MIN_STATUS: f32 = 80.0;
pub const MIN_PROCS: f32 = 70.0;
pub const MIN_CPU: f32 = 56.0;
pub const MIN_MEM: f32 = 64.0;

/// Fallback when a session has no assigned user (session 0 class listings, locked screens).
pub const NO_USER: &str = "(no user)";

/// One rendered session row, precomputed at load (render stays side-effect free).
/// `Clone` backs the natural-order snapshot (2.9 resorts); `PartialEq`/`Debug` back the
/// unit tests.
#[derive(Clone, PartialEq, Debug)]
pub struct UserRow {
    /// Session id — what the menu's Disconnect/Sign-off actions take.
    pub session_id: u32,
    /// User name, or [`NO_USER`] when unassigned.
    pub user: String,
    /// Session name (`Console`, `RDP-Tcp#0`, …).
    pub session: String,
    pub state_label: &'static str,
    /// Active/Connected render bright; everything else secondary/tertiary.
    pub state_bright: bool,
    pub proc_count: usize,
    pub cpu: f64,
    pub mem_mib: f64,
}

/// Session state → label + brightness, in one place (pure, unit-tested).
fn state_labels(state: ngtm_platform::users::SessionState) -> (&'static str, bool) {
    use ngtm_platform::users::SessionState as S;
    match state {
        S::Active => ("Active", true),
        S::Connected => ("Connected", true),
        S::Disconnected => ("Disconnected", false),
        S::Listen => ("Listen", false),
        S::Down => ("Down", false),
        S::Idle => ("Idle", false),
        S::Unknown => ("Unknown", false),
    }
}

/// Derive the rendered rows from the platform snapshot (pure). Aggregates per session:
/// process count, CPU sum (from the per-pid map), working-set sum.
pub fn build_rows(
    sessions: &[SessionInfo],
    procs: &[ProcCounters],
    cpu_map: &HashMap<u32, f64>,
    sid_map: &HashMap<u32, u32>,
) -> Vec<UserRow> {
    sessions
        .iter()
        .map(|s| {
            let mut proc_count = 0usize;
            let mut cpu = 0.0f64;
            let mut mem_mib = 0.0f64;
            for p in procs {
                if sid_map.get(&p.pid).copied() == Some(s.id) {
                    proc_count += 1;
                    cpu += cpu_map.get(&p.pid).copied().unwrap_or(0.0);
                    mem_mib += p.mem_mib();
                }
            }
            let (state_label, state_bright) = state_labels(s.state);
            UserRow {
                session_id: s.id,
                user: s.user.clone().unwrap_or_else(|| NO_USER.to_string()),
                session: s.name.clone(),
                state_label,
                state_bright,
                proc_count,
                cpu,
                mem_mib,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Chunk 2.9: column machinery (shared rules in `crate::cols`).
// ---------------------------------------------------------------------------

/// Sortable columns of the users list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    User,
    Session,
    Status,
    Procs,
    Cpu,
    Mem,
}

/// Strip chrome: side pads + one boundary strip per column (including after the last,
/// matching the header's handle-per-column layout).
pub fn chrome() -> f32 {
    cols::LEFT_PAD + cols::RIGHT_PAD + cols::COL_GAP * 6.0
}

/// Initial column state: designed widths, User flexible.
pub fn initial_cols() -> TabCols<6> {
    TabCols::new(
        [0.0, SESSION_W, STATUS_W, PROCS_W, CPU_W, MEM_W],
        [MIN_USER, MIN_SESSION, MIN_STATUS, MIN_PROCS, MIN_CPU, MIN_MEM],
        0,
    )
}

/// Re-order rows in place by the spec (`None` = natural order, no change — the view resets
/// from the natural snapshot before calling). Stable sort: ties keep the enumeration
/// order, so repeated sorts are deterministic.
pub fn resort(rows: &mut [UserRow], spec: Option<(SortCol, bool)>) {
    let Some((col, desc)) = spec else { return };
    rows.sort_by(|a, b| {
        let o = match col {
            SortCol::User => a.user.to_lowercase().cmp(&b.user.to_lowercase()),
            SortCol::Session => a.session.to_lowercase().cmp(&b.session.to_lowercase()),
            SortCol::Status => a.state_label.cmp(b.state_label),
            SortCol::Procs => a.proc_count.cmp(&b.proc_count),
            SortCol::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal),
            SortCol::Mem => a.mem_mib.partial_cmp(&b.mem_mib).unwrap_or(std::cmp::Ordering::Equal),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}

/// The CPU cell's rendered text — shared by the row renderer and the auto-fit measurement.
fn cpu_text(cpu: f64) -> String {
    format!("{:.1}%", cpu)
}

/// The Mem cell's rendered text — shared by the row renderer and the auto-fit measurement.
fn mem_text(mem_mib: f64) -> String {
    crate::processes::fmt_mem(mem_mib)
}

/// Smallest width at which column `idx` shows every row's content in full: the widest
/// content (measured text + [`cols::AUTOFIT_BUFFER`]), floored at the column minimum. The
/// measure fn is injected so the fit math is unit-testable headlessly.
pub fn auto_fit_width<F: Fn(&str, f32) -> f32>(
    rows: &[UserRow],
    idx: usize,
    measure: F,
) -> f32 {
    let mins = [MIN_USER, MIN_SESSION, MIN_STATUS, MIN_PROCS, MIN_CPU, MIN_MEM];
    let mut widest = mins[idx.min(5)];
    for row in rows {
        let (text, size) = match idx {
            0 => (Cow::Borrowed(row.user.as_str()), tokens::type_scale::BODY),
            1 => (Cow::Borrowed(row.session.as_str()), tokens::type_scale::SECONDARY),
            2 => (Cow::Borrowed(row.state_label), tokens::type_scale::SECONDARY),
            3 => (Cow::Owned(row.proc_count.to_string()), tokens::type_scale::SECONDARY),
            4 => (Cow::Owned(cpu_text(row.cpu)), tokens::type_scale::SECONDARY),
            _ => (Cow::Owned(mem_text(row.mem_mib)), tokens::type_scale::SECONDARY),
        };
        let w = measure(&text, size) + cols::AUTOFIT_BUFFER;
        if w > widest {
            widest = w;
        }
    }
    widest
}

/// The sortable header strip: cells sized from `cols`, boundary drag strips between them,
/// shifted by `scroll_x` and clipped at the viewport (same strip pattern as Processes).
pub fn header(
    theme: Theme,
    cols: &TabCols<6>,
    sort: Option<(SortCol, bool)>,
    cx: &mut gpui::Context<ProcessesView>,
) -> gpui::Div {
    let act = |col: SortCol| -> Option<bool> {
        match sort {
            Some((c, desc)) if c == col => Some(desc),
            _ => None,
        }
    };
    let mut inner = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .ml(px(-cols.scroll_x));
    inner = inner.child(div().w(px(cols::LEFT_PAD)).flex_shrink_0());
    inner = inner.child(
        cols::header_cell(
            "user-hdr-user",
            "User",
            cols.w[0],
            act(SortCol::User),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::User);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(0, cx));
    inner = inner.child(
        cols::header_cell(
            "user-hdr-session",
            "Session",
            cols.w[1],
            act(SortCol::Session),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::Session);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(1, cx));
    inner = inner.child(
        cols::header_cell(
            "user-hdr-status",
            "Status",
            cols.w[2],
            act(SortCol::Status),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::Status);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(2, cx));
    inner = inner.child(
        cols::header_cell(
            "user-hdr-procs",
            "Processes",
            cols.w[3],
            act(SortCol::Procs),
            true,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::Procs);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(3, cx));
    inner = inner.child(
        cols::header_cell(
            "user-hdr-cpu",
            "CPU",
            cols.w[4],
            act(SortCol::Cpu),
            true,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::Cpu);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(4, cx));
    inner = inner.child(
        cols::header_cell(
            "user-hdr-mem",
            "Mem",
            cols.w[5],
            act(SortCol::Mem),
            true,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_users_sort(SortCol::Mem);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(5, cx));
    inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());
    div().w_full().overflow_hidden().flex().child(inner)
}

/// Boundary drag strip for a Users column: single-click arms the resize drag (the
/// full-window catcher in `render` applies it), double-click auto-fits the column.
fn col_handle(idx: usize, cx: &mut gpui::Context<ProcessesView>) -> gpui::Div {
    cols::col_handle().on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            if event.click_count >= 2 {
                this.col_drag = None;
                this.auto_fit_users(idx, window, cx);
                return;
            }
            this.col_drag = Some(cols::ColDrag {
                handle: idx,
                start_x: event.position.x.as_f32(),
                start_w: this.users_cols.w[idx],
            });
            cx.notify();
        }),
    )
}

/// One row per session: full-width hover wash with the fixed-width column strip inside,
/// shifted by `scroll_x`. Same row pattern as the other pages (id-bearing rows for hover
/// invalidation; no selection in v1 — no page actions yet).
pub fn rows(theme: Theme, rows: &[UserRow], cols: &TabCols<6>, density: crate::settings::Density, menu_open: bool, cx: &mut gpui::Context<ProcessesView>) -> gpui::Div {
    let mut col = div().w_full().flex().flex_col();

    if rows.is_empty() {
        return col.child(
            div()
                .px(px(tokens::spacing::S16))
                .py(px(tokens::spacing::S16))
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_tertiary))
                .child("No user sessions found"),
        );
    }

    for (idx, row) in rows.iter().enumerate() {
        let state_color = if row.state_bright {
            theme.text
        } else {
            theme.text_secondary
        };
        let mut inner = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .ml(px(-cols.scroll_x));
        inner = inner.child(div().w(px(cols::LEFT_PAD)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[0]))
                .flex_shrink_0()
                .truncate()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text))
                .child(row.user.clone()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[1]))
                .flex_shrink_0()
                .truncate()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(row.session.clone()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[2]))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(state_color))
                .child(row.state_label),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[3]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(row.proc_count.to_string()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[4]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(cpu_text(row.cpu)),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[5]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(mem_text(row.mem_mib)),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());

        let mut row_div = div()
            .id(("user-row", idx))
            .w_full()
            .h(px(density.row_h()))
            .flex_shrink_0()
            .flex()
            .items_center();
        // Round 36 (owner visual pass): no hover wash on rows while a menu is open —
        // only the menu items highlight (same guard as the Ports page, round 33).
        if !menu_open {
            row_div = row_div.hover(|d| d.bg(rgb(theme.wash)));
        }
        row_div = row_div
            .on_mouse_down(MouseButton::Right, cx.listener(
                move |this, event: &MouseDownEvent, _, cx| {
                    this.user_menu_at(idx, event.position.x.as_f32(), event.position.y.as_f32());
                    cx.notify();
                },
            ))
            .child(inner);
        col = col.child(row_div);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;
    use ngtm_platform::users::SessionState;

    fn session(id: u32, name: &str, state: SessionState, user: Option<&str>) -> SessionInfo {
        SessionInfo {
            id,
            name: name.to_string(),
            state,
            user: user.map(|u| u.to_string()),
        }
    }

    fn proc(pid: u32, mem_mib: f64) -> ProcCounters {
        ProcCounters {
            pid,
            ppid: 0,
            name: format!("p{pid}"),
            friendly_name: None,
            threads: 1,
            user_ticks: 0,
            kernel_ticks: 0,
            read_bytes: 0,
            write_bytes: 0,
            working_set: (mem_mib * 1024.0 * 1024.0) as u64,
            create_time: 0,
            visible: false,
        }
    }

    #[test]
    fn state_labels_and_brightness() {
        assert_eq!(state_labels(SessionState::Active), ("Active", true));
        assert_eq!(state_labels(SessionState::Connected), ("Connected", true));
        assert_eq!(state_labels(SessionState::Disconnected), ("Disconnected", false));
        assert_eq!(state_labels(SessionState::Unknown), ("Unknown", false));
    }

    #[test]
    fn build_rows_aggregates_per_session() {
        let sessions = vec![
            session(1, "Console", SessionState::Active, Some("joel")),
            session(2, "RDP-Tcp#0", SessionState::Disconnected, None),
        ];
        let procs = vec![proc(10, 2.0), proc(11, 3.5), proc(12, 1.0)];
        let mut cpu_map = HashMap::new();
        cpu_map.insert(10, 1.5);
        cpu_map.insert(11, 2.5);
        cpu_map.insert(12, 0.5);
        let mut sid_map = HashMap::new();
        sid_map.insert(10, 1);
        sid_map.insert(11, 1);
        sid_map.insert(12, 99); // a session that isn't enumerated -> counted nowhere
        let rows = build_rows(&sessions, &procs, &cpu_map, &sid_map);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].user, "joel");
        assert_eq!(rows[0].proc_count, 2, "procs 10+11 map to session 1");
        assert!((rows[0].cpu - 4.0).abs() < 1e-9);
        assert!((rows[0].mem_mib - 5.5).abs() < 1e-9);
        assert_eq!(rows[1].user, NO_USER, "unassigned session falls back");
        assert_eq!(rows[1].proc_count, 0, "no procs map to session 2");
        assert!((rows[1].cpu).abs() < 1e-9);
    }

    #[test]
    fn build_rows_empty_sessions() {
        let rows = build_rows(&[], &[], &HashMap::new(), &HashMap::new());
        assert!(rows.is_empty());
    }

    // --- chunk 2.9: column machinery ---

    fn row(user: &str, session_name: &str, state: &'static str, bright: bool, procs: usize, cpu: f64, mem: f64) -> UserRow {
        UserRow {
            session_id: 0,
            user: user.to_string(),
            session: session_name.to_string(),
            state_label: state,
            state_bright: bright,
            proc_count: procs,
            cpu,
            mem_mib: mem,
        }
    }

    fn sample() -> Vec<UserRow> {
        vec![
            row("zedo", "Console", "Active", true, 12, 3.5, 1024.0),
            row("Ada", "RDP-Tcp#0", "Disconnected", false, 3, 0.1, 512.0),
            row("joel", "Console", "Active", true, 45, 12.0, 256.0),
        ]
    }

    #[test]
    fn resort_user_session_status() {
        let mut rows = sample();
        // User: case-insensitive ascending — Ada < joel < zedo.
        resort(&mut rows, Some((SortCol::User, false)));
        assert_eq!(rows[0].user, "Ada");
        assert_eq!(rows[2].user, "zedo");
        resort(&mut rows, Some((SortCol::User, true)));
        assert_eq!(rows[0].user, "zedo");
        // Session: "Console" ties keep source order (stable), RDP sorts after.
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Session, false)));
        assert_eq!(rows[0].session, "Console");
        assert_eq!(rows[1].session, "Console", "stable: ties keep enumeration order");
        assert_eq!(rows[2].session, "RDP-Tcp#0");
        // Status: "Active" < "Disconnected".
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Status, true)));
        assert_eq!(rows[0].state_label, "Disconnected", "descending puts Disconnected first");
        // None leaves the order untouched.
        let before = rows.clone();
        resort(&mut rows, None);
        assert_eq!(rows, before);
    }

    #[test]
    fn resort_numeric_columns() {
        let mut rows = sample();
        // Processes ascending: 3 < 12 < 45.
        resort(&mut rows, Some((SortCol::Procs, false)));
        assert_eq!(rows[0].proc_count, 3);
        assert_eq!(rows[2].proc_count, 45);
        // CPU descending: 12.0 first.
        resort(&mut rows, Some((SortCol::Cpu, true)));
        assert!((rows[0].cpu - 12.0).abs() < 1e-9);
        // Mem ascending: 256 first.
        resort(&mut rows, Some((SortCol::Mem, false)));
        assert!((rows[0].mem_mib - 256.0).abs() < 1e-9);
        assert!((rows[2].mem_mib - 1024.0).abs() < 1e-9);
    }

    #[test]
    fn auto_fit_width_tracks_widest_content() {
        let rows = sample();
        // Deterministic fake measure: 10px per character.
        let measure = |text: &str, _size: f32| -> f32 { text.chars().count() as f32 * 10.0 };
        // User: "(no user)" fallback isn't in the sample; longest is "joel"/"zedo" (4 = 40)
        // → below the 120px minimum, so the minimum stands.
        let w = auto_fit_width(&rows, 0, measure);
        assert_eq!(w, MIN_USER);
        // Session: "RDP-Tcp#0" (9 = 90) beats the 90px minimum? equal content → min + buffer.
        let w = auto_fit_width(&rows, 1, measure);
        assert_eq!(w, 9.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // Status: "Disconnected" (12 = 120) beats the 80px minimum.
        let w = auto_fit_width(&rows, 2, measure);
        assert_eq!(w, 12.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // Processes: "45" (2 = 20) below the 70px minimum.
        let w = auto_fit_width(&rows, 3, measure);
        assert_eq!(w, MIN_PROCS);
        // Empty list: every minimum stands.
        let mins = [MIN_USER, MIN_SESSION, MIN_STATUS, MIN_PROCS, MIN_CPU, MIN_MEM];
        for idx in 0..6 {
            assert_eq!(auto_fit_width(&[], idx, measure), mins[idx]);
        }
    }

    #[test]
    fn cell_text_formatters() {
        assert_eq!(cpu_text(3.456), "3.5%");
        assert_eq!(mem_text(0.0), "0M");
        // Mem format matches the Processes column (shared formatter).
        assert_eq!(mem_text(1024.0), crate::processes::fmt_mem(1024.0));
    }

    #[test]
    fn initial_cols_and_chrome() {
        let cols = initial_cols();
        assert_eq!(cols.flex, 0, "User is the flexible column");
        assert_eq!(cols.w[0], 0.0, "flex sentinel until the first refit");
        // chrome = 16 + 16 + 6*7 = 74
        assert_eq!(chrome(), 74.0);
    }
}