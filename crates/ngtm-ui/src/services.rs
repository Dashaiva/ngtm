//! Services page (chunk 2.6b): the SCM service list, TM-style columns
//! **[Name | PID | Status | Startup type]**, with Start/Stop actions from the toolbar.
//!
//! Data is a one-shot snapshot (`list_services`), re-fetched on page activation and after
//! every action reply (the state changed by definition). Actions run on a dedicated worker
//! thread — `StartService`/`ControlService` can block for seconds on slow services, and the
//! UI thread never waits on SCM.
//!
//! v1 scope (honest deltas from TM, documented for the follow-up pass):
//! - ~~Start/Stop only~~ — **Restart landed 2.8** (stop-then-start with state-poll outcomes,
//!   TM semantics: enabled for Running + Paused).
//! - ~~No context menu yet~~ — **landed 2.c2**: right-click opens the name-keyed menu
//!   (Start/Stop/Restart gated by the row's state, unavailable ones greyed TM-style).
//! - Access-denied results surface the Win32 message in the status bar (the app runs
//!   non-elevated; on-demand UAC is a later chunk — see PLAN 2.6b).
//!
//! Chunk 2.9: full column machinery — sortable headers (three-state cycle), boundary drag
//! strips (double-click = auto-fit), viewport refit, horizontal scrollbar fallback. The
//! shared rules live in [`crate::cols`]; the sort state and resort live on the view.

use std::borrow::Cow;

use gpui::{div, prelude::*, px, rgb, MouseButton, MouseDownEvent};
use ngtm_platform::services::{ServiceInfo, ServiceStartType, ServiceState};

use crate::cols::{self, TabCols};
use crate::processes::ProcessesView;
use crate::tokens::{self, Theme};

/// Initial column widths (px). Name is the flexible column (its `TabCols` entry starts at
/// the 0 sentinel and is derived from the viewport on the first refit) — display names run
/// long ("Windows Management Instrumentation") and the window is resizable.
pub const PID_W: f32 = 64.0;
pub const STATUS_W: f32 = 110.0;
pub const STARTUP_W: f32 = 120.0;
/// Minimum column widths (px) — drag/auto-fit clamps never go below these.
pub const MIN_NAME: f32 = 120.0;
pub const MIN_PID: f32 = 48.0;
pub const MIN_STATUS: f32 = 70.0;
pub const MIN_STARTUP: f32 = 80.0;

/// One rendered service row, precomputed at load (the render stays side-effect free).
/// `Clone` backs the natural-order snapshot (2.9 resorts); `PartialEq`/`Debug` back the
/// unit tests.
#[derive(Clone, PartialEq, Debug)]
pub struct ServiceRow {
    /// SCM key name (e.g. `EventLog`) — what start/stop actions take.
    pub name: String,
    /// Localized display name (TM's Name column).
    pub display_name: String,
    pub state_label: &'static str,
    pub start_type_label: &'static str,
    pub process_id: u32,
    /// Running (or paused) — Stop is offered; Stopped — Start is offered. Pending states
    /// offer neither (the service is mid-transition).
    pub stoppable: bool,
    pub startable: bool,
    /// Restartable (TM semantics: Running or Paused — restart is stop-then-start).
    pub restartable: bool,
    /// Start type Disabled: the row's startup-type cell renders dimmed.
    pub disabled: bool,
    /// 8.5c: true when the binary path looks Microsoft (drives the "Hide Microsoft"
    /// filter; unknown path = not Microsoft = kept).
    pub microsoft: bool,
}

/// State → label + gating, in one place (pure, unit-tested).
fn state_labels(
    state: ServiceState,
) -> (
    &'static str,
    bool /*stoppable*/,
    bool /*startable*/,
    bool /*restartable*/,
) {
    match state {
        ServiceState::Running => ("Running", true, false, true),
        ServiceState::Stopped => ("Stopped", false, true, false),
        ServiceState::Paused => ("Paused", true, false, true),
        ServiceState::StartPending => ("Start pending", false, false, false),
        ServiceState::ContinuePending => ("Continue pending", false, false, false),
        ServiceState::PausePending => ("Pause pending", false, false, false),
        ServiceState::StopPending => ("Stop pending", false, false, false),
        ServiceState::Unknown => ("Unknown", false, false, false),
    }
}

/// Start-type → label (pure, unit-tested).
fn start_type_label(start_type: ServiceStartType) -> &'static str {
    match start_type {
        ServiceStartType::Automatic => "Automatic",
        ServiceStartType::Manual => "Manual",
        ServiceStartType::Disabled => "Disabled",
        ServiceStartType::Boot => "Boot",
        ServiceStartType::System => "System",
        ServiceStartType::Unknown => "Unknown",
    }
}

/// Derive the rendered rows from the platform snapshot (pure).
pub fn build_rows(services: &[ServiceInfo]) -> Vec<ServiceRow> {
    services
        .iter()
        .map(|s| {
            let (state_label, stoppable, startable, restartable) = state_labels(s.state);
            ServiceRow {
                name: s.name.clone(),
                display_name: s.display_name.clone(),
                state_label,
                start_type_label: start_type_label(s.start_type),
                process_id: s.process_id,
                stoppable,
                startable,
                restartable,
                disabled: s.start_type == ServiceStartType::Disabled,
                microsoft: ngtm_platform::services::is_microsoft_path(s.image_path.as_deref()),
            }
        })
        .collect()
}

/// Toolbar gating for the selected row: `(start_enabled, stop_enabled, restart_enabled)`.
/// No selection → all off (disabled-look, same rule as End task).
pub fn action_gating(row: Option<&ServiceRow>) -> (bool, bool, bool) {
    match row {
        Some(r) => (r.startable, r.stoppable, r.restartable),
        None => (false, false, false),
    }
}

// ---------------------------------------------------------------------------
// Chunk 2.9: column machinery (shared rules in `crate::cols`).
// ---------------------------------------------------------------------------

/// Sortable columns of the services list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Pid,
    Status,
    StartType,
}

/// Strip chrome: side pads + one boundary strip per column (including after the last,
/// matching the header's handle-per-column layout).
pub fn chrome() -> f32 {
    cols::LEFT_PAD + cols::RIGHT_PAD + cols::COL_GAP * 4.0
}

/// Initial column state: designed widths, Name flexible.
pub fn initial_cols() -> TabCols<4> {
    TabCols::new(
        [0.0, PID_W, STATUS_W, STARTUP_W],
        [MIN_NAME, MIN_PID, MIN_STATUS, MIN_STARTUP],
        0,
    )
}

/// Re-order rows in place by the spec (`None` = natural order, no change — the view resets
/// from the natural snapshot before calling). Stable sort: ties keep the SCM enumeration
/// order (alphabetical by key), so repeated sorts are deterministic.
pub fn resort(rows: &mut [ServiceRow], spec: Option<(SortCol, bool)>) {
    let Some((col, desc)) = spec else { return };
    rows.sort_by(|a, b| {
        let o = match col {
            SortCol::Name => a
                .display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase()),
            SortCol::Pid => a.process_id.cmp(&b.process_id),
            SortCol::Status => a.state_label.cmp(b.state_label),
            SortCol::StartType => a.start_type_label.cmp(b.start_type_label),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}

/// The PID cell's rendered text (—" for services without a process). Shared by the row
/// renderer and the auto-fit measurement so both agree.
fn pid_text(pid: u32) -> String {
    if pid > 0 {
        pid.to_string()
    } else {
        "—".to_string()
    }
}

/// Smallest width at which column `idx` shows every row's content in full: the widest
/// content (measured text + [`cols::AUTOFIT_BUFFER`]), floored at the column minimum. The
/// measure fn is injected so the fit math is unit-testable headlessly.
pub fn auto_fit_width<F: Fn(&str, f32) -> f32>(
    rows: &[ServiceRow],
    idx: usize,
    measure: F,
) -> f32 {
    let mins = [MIN_NAME, MIN_PID, MIN_STATUS, MIN_STARTUP];
    let mut widest = mins[idx.min(3)];
    for row in rows {
        let (text, size) = match idx {
            0 => (Cow::Borrowed(row.display_name.as_str()), tokens::type_scale::BODY),
            1 => (Cow::Owned(pid_text(row.process_id)), tokens::type_scale::SECONDARY),
            2 => (Cow::Borrowed(row.state_label), tokens::type_scale::SECONDARY),
            _ => (Cow::Borrowed(row.start_type_label), tokens::type_scale::SECONDARY),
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
    cols: &TabCols<4>,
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
            "svc-hdr-name",
            "Name",
            cols.w[0],
            act(SortCol::Name),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_services_sort(SortCol::Name);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(0, cx));
    inner = inner.child(
        cols::header_cell(
            "svc-hdr-pid",
            "PID",
            cols.w[1],
            act(SortCol::Pid),
            true,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_services_sort(SortCol::Pid);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(1, cx));
    inner = inner.child(
        cols::header_cell(
            "svc-hdr-status",
            "Status",
            cols.w[2],
            act(SortCol::Status),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_services_sort(SortCol::Status);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(2, cx));
    inner = inner.child(
        cols::header_cell(
            "svc-hdr-startup",
            "Startup type",
            cols.w[3],
            act(SortCol::StartType),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_services_sort(SortCol::StartType);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(3, cx));
    inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());
    div().w_full().overflow_hidden().flex().child(inner)
}

/// Boundary drag strip for a Services column: single-click arms the resize drag (the
/// full-window catcher in `render` applies it), double-click auto-fits the column.
fn col_handle(idx: usize, cx: &mut gpui::Context<ProcessesView>) -> gpui::Div {
    cols::col_handle().on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            if event.click_count >= 2 {
                this.col_drag = None;
                this.auto_fit_services(idx, window, cx);
                return;
            }
            this.col_drag = Some(cols::ColDrag {
                handle: idx,
                start_x: event.position.x.as_f32(),
                start_w: this.services_cols.w[idx],
            });
            cx.notify();
        }),
    )
}

/// One row per service: full-width wash background (hover/selection spans the whole list)
/// with the fixed-width column strip inside, shifted by `scroll_x`. Rows select on click;
/// right-click (2.c2) opens the name-keyed service menu; Start/Stop/Restart live in the
/// toolbar and the menu.
pub fn rows(
    theme: Theme,
    rows: &[ServiceRow],
    selected: Option<&str>,
    cols: &TabCols<4>,
    density: crate::settings::Density,
    menu_open: bool,
    cx: &mut gpui::Context<ProcessesView>,
) -> gpui::Div {
    let mut col = div().w_full().flex().flex_col();

    if rows.is_empty() {
        return col.child(
            div()
                .px(px(tokens::spacing::S16))
                .py(px(tokens::spacing::S16))
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_tertiary))
                .child("No services found"),
        );
    }

    for (idx, row) in rows.iter().enumerate() {
        let is_selected = selected == Some(row.name.as_str());
        let state_color = match row.state_label {
            "Running" => theme.text,
            "Stopped" => theme.text_secondary,
            _ => theme.text_tertiary,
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
                .child(row.display_name.clone()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[1]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(pid_text(row.process_id)),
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
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if row.disabled {
                    theme.text_disabled
                } else {
                    theme.text_secondary
                }))
                .child(row.start_type_label),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());

        let name = row.name.clone();
        // Right-click (2.c2): select the row + open the name-keyed service menu at the
        // cursor — Start/Stop/Restart gated by this row's state (TM behavior).
        let rname = name.clone();
        let rdisplay = row.display_name.clone();
        let rpid = row.process_id;
        let rgating = (row.stoppable, row.startable, row.restartable);
        let mut row_div = div()
            .id(("svc-row", idx))
            .w_full()
            .h(px(density.row_h()))
            .flex_shrink_0()
            .flex()
            .items_center()
            .cursor_pointer()
            .child(inner);
        // Round 36 (owner visual pass): no hover wash on rows while a menu is open —
        // only the menu items highlight (same guard as the Ports page, round 33).
        if !menu_open {
            row_div = row_div.hover(|d| d.bg(rgb(theme.wash)));
        }
        if is_selected {
            row_div = row_div.bg(rgb(theme.accent_wash));
        }
        // gpui 0.3: Div has no fluent on_click (that's Stateful-only); row clicks use the
        // InteractiveElement mouse-down hook.
        row_div = row_div.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.select_service(name.clone(), cx);
        }));
        row_div = row_div.on_mouse_down(MouseButton::Right, cx.listener(
            move |this, event: &MouseDownEvent, _, cx| {
                this.open_service_menu(
                    rname.clone(),
                    rdisplay.clone(),
                    rpid,
                    rgating.0,
                    rgating.1,
                    rgating.2,
                    event.position.x.as_f32(),
                    event.position.y.as_f32(),
                    cx,
                );
            },
        ));
        col = col.child(row_div);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(
        name: &str,
        state: ServiceState,
        start_type: ServiceStartType,
        pid: u32,
    ) -> ServiceInfo {
        ServiceInfo {
            name: name.to_string(),
            display_name: format!("{name} Display"),
            state,
            start_type,
            service_type: ngtm_platform::services::ServiceType::Win32ShareProcess,
            process_id: pid,
            image_path: None,
        }
    }

    #[test]
    fn state_labels_and_gating() {
        assert_eq!(state_labels(ServiceState::Running).0, "Running");
        assert_eq!(state_labels(ServiceState::Stopped).0, "Stopped");
        // Running: stoppable + restartable, not startable. Stopped: startable only.
        // Paused: stoppable + restartable. Pending/unknown: nothing.
        assert_eq!(state_labels(ServiceState::Running).1, true);
        assert_eq!(state_labels(ServiceState::Running).2, false);
        assert_eq!(state_labels(ServiceState::Running).3, true);
        assert_eq!(state_labels(ServiceState::Stopped).1, false);
        assert_eq!(state_labels(ServiceState::Stopped).2, true);
        assert_eq!(state_labels(ServiceState::Stopped).3, false);
        assert_eq!(state_labels(ServiceState::Paused).1, true);
        assert_eq!(state_labels(ServiceState::Paused).3, true);
        // Pending + unknown states offer nothing (mid-transition).
        for st in [
            ServiceState::StartPending,
            ServiceState::ContinuePending,
            ServiceState::PausePending,
            ServiceState::StopPending,
            ServiceState::Unknown,
        ] {
            let (_, stoppable, startable, restartable) = state_labels(st);
            assert!(
                !stoppable && !startable && !restartable,
                "{st:?} must offer no actions"
            );
        }
    }

    #[test]
    fn start_type_labels() {
        assert_eq!(start_type_label(ServiceStartType::Automatic), "Automatic");
        assert_eq!(start_type_label(ServiceStartType::Manual), "Manual");
        assert_eq!(start_type_label(ServiceStartType::Disabled), "Disabled");
        assert_eq!(start_type_label(ServiceStartType::Boot), "Boot");
        assert_eq!(start_type_label(ServiceStartType::System), "System");
        assert_eq!(start_type_label(ServiceStartType::Unknown), "Unknown");
    }

    #[test]
    fn build_rows_maps_and_flags() {
        let svcs = vec![
            info("EventLog", ServiceState::Running, ServiceStartType::Automatic, 1234),
            info("SpSS", ServiceState::Stopped, ServiceStartType::Disabled, 0),
        ];
        let rows = build_rows(&svcs);
        assert_eq!(rows[0].display_name, "EventLog Display");
        assert_eq!(rows[0].state_label, "Running");
        assert_eq!(rows[0].process_id, 1234);
        assert!(rows[0].stoppable && !rows[0].startable && rows[0].restartable && !rows[0].disabled);
        assert_eq!(rows[1].state_label, "Stopped");
        assert!(!rows[1].stoppable && rows[1].startable && !rows[1].restartable);
        assert!(rows[1].disabled, "Disabled start type must flag the row");
    }

    #[test]
    fn action_gating_matrix() {
        let running = build_rows(&[info("A", ServiceState::Running, ServiceStartType::Manual, 1)]);
        let stopped = build_rows(&[info("B", ServiceState::Stopped, ServiceStartType::Manual, 0)]);
        let paused = build_rows(&[info("C", ServiceState::Paused, ServiceStartType::Manual, 1)]);
        assert_eq!(action_gating(Some(&running[0])), (false, true, true));
        assert_eq!(action_gating(Some(&stopped[0])), (true, false, false));
        assert_eq!(action_gating(Some(&paused[0])), (false, true, true));
        assert_eq!(action_gating(None), (false, false, false), "no selection → all off");
    }

    // --- chunk 2.9: column machinery ---

    fn svc(name: &str, display: &str, state: ServiceState, start: ServiceStartType, pid: u32) -> ServiceRow {
        build_rows(&[info(name, state, start, pid)])
            .into_iter()
            .next()
            .map(|mut r| {
                r.display_name = display.to_string();
                r
            })
            .unwrap()
    }

    fn sample() -> Vec<ServiceRow> {
        vec![
            svc("EventLog", "Zedo Service", ServiceState::Running, ServiceStartType::Automatic, 100),
            svc("SpSS", "Windows Search", ServiceState::Running, ServiceStartType::Manual, 0),
            svc("WSearch", "Adobe Acrobat Update", ServiceState::Stopped, ServiceStartType::Disabled, 0),
        ]
    }

    #[test]
    fn resort_name_pid_status_starttype() {
        let mut rows = sample();
        // Name: display name, case-insensitive ascending.
        resort(&mut rows, Some((SortCol::Name, false)));
        assert_eq!(rows[0].display_name, "Adobe Acrobat Update");
        assert_eq!(rows[2].display_name, "Zedo Service");
        resort(&mut rows, Some((SortCol::Name, true)));
        assert_eq!(rows[0].display_name, "Zedo Service");
        // PID ascending: 0 (not running) sorts before 100; the pid-0 ties keep SCM order.
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Pid, false)));
        assert_eq!(rows[0].process_id, 0);
        assert_eq!(rows[1].name, "WSearch", "stable: pid-0 ties keep SCM order");
        assert_eq!(rows[2].process_id, 100);
        // PID descending: the running service leads.
        resort(&mut rows, Some((SortCol::Pid, true)));
        assert_eq!(rows[0].process_id, 100);
        // Status: "Running" < "Stopped" alphabetically.
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Status, false)));
        assert_eq!(rows[0].state_label, "Running");
        assert_eq!(rows[2].state_label, "Stopped");
        // Start type: Automatic < Disabled < Manual alphabetically; descending puts
        // Manual first.
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::StartType, true)));
        assert_eq!(rows[0].start_type_label, "Manual");
        assert_eq!(rows[1].start_type_label, "Disabled");
        assert_eq!(rows[2].start_type_label, "Automatic");
        // None leaves the order untouched.
        let before = rows.clone();
        resort(&mut rows, None);
        assert_eq!(rows, before);
    }

    #[test]
    fn auto_fit_width_tracks_widest_content() {
        let rows = sample();
        // Deterministic fake measure: 10px per character.
        let measure = |text: &str, _size: f32| -> f32 { text.chars().count() as f32 * 10.0 };
        // Name: "Adobe Acrobat Update" (20 chars = 200) beats the 120px minimum.
        let w = auto_fit_width(&rows, 0, measure);
        assert_eq!(w, 20.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // PID: "100" (3 chars = 30) is below the 48px minimum → the minimum stands.
        let w = auto_fit_width(&rows, 1, measure);
        assert_eq!(w, MIN_PID);
        // Status: "Running"/"Stopped" — "Stopped" (7 = 70) beats the 70px min? equal → min.
        // "Start pending" would be longer; our sample's longest is "Stopped" (70) == MIN_STATUS.
        let w = auto_fit_width(&rows, 2, measure);
        assert!(w >= MIN_STATUS);
        // Start type: "Automatic" (9 = 90) beats the 80px minimum.
        let w = auto_fit_width(&rows, 3, measure);
        assert_eq!(w, 9.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // Empty list: every minimum stands.
        for idx in 0..4 {
            assert_eq!(auto_fit_width(&[], idx, measure), [MIN_NAME, MIN_PID, MIN_STATUS, MIN_STARTUP][idx]);
        }
    }

    #[test]
    fn pid_text_renders_em_dash_for_zero() {
        assert_eq!(pid_text(0), "—");
        assert_eq!(pid_text(42), "42");
    }

    #[test]
    fn initial_cols_and_chrome() {
        let cols = initial_cols();
        assert_eq!(cols.flex, 0, "Name is the flexible column");
        assert_eq!(cols.w[0], 0.0, "flex sentinel until the first refit");
        // chrome = 16 + 16 + 4*7 = 60
        assert_eq!(chrome(), 60.0);
    }
}