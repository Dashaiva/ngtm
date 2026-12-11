//! Services page (chunk 2.6b): the SCM service list, TM-style columns
//! **[Name | PID | Status | Startup type]**, with Start/Stop actions from the toolbar.
//!
//! Data is a one-shot snapshot (`list_services`), re-fetched on page activation and after
//! every action reply (the state changed by definition). Actions run on a dedicated worker
//! thread — `StartService`/`ControlService` can block for seconds on slow services, and the
//! UI thread never waits on SCM.
//!
//! v1 scope (honest deltas from TM, documented for the follow-up pass):
//! - Start/Stop only — **Restart** needs a stop-then-start state machine with polling; it
//!   lands with the interaction follow-up, not half-built tonight.
//! - No context menu yet (the existing menu is pid-keyed); toolbar buttons carry the actions.
//! - Fixed columns, SCM enumeration order (alphabetical by key — TM's default sort).
//! - Access-denied results surface the Win32 message in the status bar (the app runs
//!   non-elevated; on-demand UAC is a later chunk — see PLAN 2.6b).

use gpui::{div, prelude::*, px, rgb, IntoElement};
use ngtm_platform::services::{ServiceInfo, ServiceStartType, ServiceState};

use crate::processes::ProcessesView;
use crate::tokens::{self, Theme};

/// Fixed column widths (PID / Status / Startup type). Name flexes — display names run long
/// ("Windows Management Instrumentation") and the window is resizable.
pub const PID_W: f32 = 64.0;
pub const STATUS_W: f32 = 110.0;
pub const STARTUP_W: f32 = 120.0;

/// One rendered service row, precomputed at load (the render stays side-effect free).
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

/// The Services page: header + one row per service. Selection highlights with the same
/// accent wash as Processes rows; every row carries an id (hover invalidation rule).
pub fn page(
    theme: Theme,
    rows: &[ServiceRow],
    selected: Option<&str>,
    cx: &mut gpui::Context<ProcessesView>,
) -> impl IntoElement {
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
                        .child("Name"),
                )
                .child(
                    div()
                        .w(px(PID_W))
                        .flex_shrink_0()
                        .text_right()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("PID"),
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
                        .w(px(STARTUP_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Startup type"),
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
        let mut row_div = div()
            .id(("svc-row", idx))
            .w_full()
            .h(px(tokens::density::BASE))
            .flex_shrink_0()
            .flex()
            .items_center()
            .px(px(tokens::spacing::S16))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)));
        if is_selected {
            row_div = row_div.bg(rgb(theme.accent_wash));
        }
        let name = row.name.clone();
        row_div = row_div
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.select_service(name.clone(), cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(tokens::type_scale::BODY))
                    .text_color(rgb(theme.text))
                    .child(row.display_name.clone()),
            )
            .child(
                div()
                    .w(px(PID_W))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(if row.process_id > 0 {
                        row.process_id.to_string()
                    } else {
                        "—".to_string()
                    }),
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
                    .w(px(STARTUP_W))
                    .flex_shrink_0()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(if row.disabled {
                        theme.text_disabled
                    } else {
                        theme.text_secondary
                    }))
                    .child(row.start_type_label),
            );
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
}