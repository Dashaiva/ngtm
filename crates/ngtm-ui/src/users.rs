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

use std::collections::HashMap;

use gpui::{div, prelude::*, px, rgb, IntoElement};
use ngtm_core::ProcCounters;
use ngtm_platform::users::SessionInfo;

use crate::tokens::{self, Theme};

/// Fixed column widths (px). User flexes — the rest are short, stable labels.
pub const SESSION_W: f32 = 140.0;
pub const STATUS_W: f32 = 110.0;
pub const PROCS_W: f32 = 90.0;
pub const CPU_W: f32 = 80.0;
pub const MEM_W: f32 = 90.0;

/// Fallback when a session has no assigned user (session 0 class listings, locked screens).
pub const NO_USER: &str = "(no user)";

/// One rendered session row, precomputed at load (render stays side-effect free).
pub struct UserRow {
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

/// The Users page: header + one row per session. Same row pattern as the other pages
/// (id-bearing rows for hover invalidation; no selection in v1 — no page actions yet).
pub fn page(theme: Theme, rows: &[UserRow]) -> impl IntoElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .px(px(tokens::spacing::S16))
                .pb(px(tokens::spacing::S8))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("User"),
                )
                .child(
                    div()
                        .w(px(SESSION_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Session"),
                )
                .child(
                    div()
                        .w(px(STATUS_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Status"),
                )
                .child(
                    div()
                        .w(px(PROCS_W))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Processes"),
                )
                .child(
                    div()
                        .w(px(CPU_W))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("CPU"),
                )
                .child(
                    div()
                        .w(px(MEM_W))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Mem"),
                ),
        )
        .child(div().w_full().h(px(1.0)).bg(rgb(theme.line)));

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
        let row_div = div()
            .id(("user-row", idx))
            .w_full()
            .h(px(tokens::density::BASE))
            .flex_shrink_0()
            .flex()
            .items_center()
            .px(px(tokens::spacing::S16))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(tokens::type_scale::BODY))
                    .text_color(rgb(theme.text))
                    .child(row.user.clone()),
            )
            .child(
                div()
                    .w(px(SESSION_W))
                    .flex_shrink_0()
                    .truncate()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(row.session.clone()),
            )
            .child(
                div()
                    .w(px(STATUS_W))
                    .flex_shrink_0()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(state_color))
                    .child(row.state_label),
            )
            .child(
                div()
                    .w(px(PROCS_W))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(row.proc_count.to_string()),
            )
            .child(
                div()
                    .w(px(CPU_W))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(format!("{:.1}%", row.cpu)),
            )
            .child(
                div()
                    .w(px(MEM_W))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(crate::processes::fmt_mem(row.mem_mib)),
            );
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
            private_bytes: 0,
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
}