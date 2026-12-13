//! Details page (chunk 2.6c): the selected process's property sheet, TM-style field list
//! **[label | value]**. The sheet is **live**: it re-snapshots on every nav activation and,
//! while the page is open with a selection, on every sampler frame (`apply_frame`) — the
//! per-tick fields (CPU time, memory, threads, parent) tick with the list. The on-demand
//! extras (command line, handle count, exe path) refresh on the same cadence. A process
//! that exits while the sheet is open degrades to the vanished sheet (R6); switching away
//! and back re-snapshots immediately.
//!
//! Cost note: the live path is two single-pid platform reads at sampler rate (~1 Hz visible,
//! 5 s hidden) — inside the idle budget. The Processes page remains the always-live surface.

use gpui::{div, prelude::*, px, rgb, IntoElement};
use ngtm_core::ProcCounters;
use ngtm_platform::ProcessDetails;

use crate::processes::fmt_mem;
use crate::tokens::{self, Theme};

/// Label column width (px). Values flex; long command lines wrap.
pub const LABEL_W: f32 = 150.0;

/// Everything the Details sheet shows for one process. `name: None` means the process is
/// no longer in the per-tick table (the sheet then renders the pid header + a caption +
/// em-dashes — R6: a vanished selection never fails the page).
pub struct DetailsData {
    pub pid: u32,
    /// Friendly display name when known, else the raw exe name.
    pub name: Option<String>,
    pub ppid: Option<u32>,
    /// Parent's display name when the parent is still in the table.
    pub ppid_name: Option<String>,
    pub command_line: Option<String>,
    pub path: Option<String>,
    /// TM "Status": "Running" / "Not responding" (window-probe), None when unprobeable.
    pub status: Option<String>,
    /// TM "User name": DOMAIN\account from the process token.
    pub user: Option<String>,
    /// Live CPU share from the last sampler frame (None until the first frame lands).
    pub cpu_percent: Option<f64>,
    /// User + kernel CPU time in 100 ns ticks (the snapshot's unit).
    pub cpu_ticks: Option<u64>,
    pub working_set: Option<u64>,
    pub private_bytes: Option<u64>,
    pub handles: Option<u32>,
    pub threads: Option<u32>,
}

impl DetailsData {
    /// Merge the per-tick row (when the process is still in the table) with the on-demand
    /// extras. Pure — the caller does the platform reads.
    pub fn from_parts(
        pid: u32,
        row: Option<&ProcCounters>,
        details: &ProcessDetails,
        path: Option<String>,
        ppid_name: Option<String>,
        status: Option<String>,
        cpu_percent: Option<f64>,
    ) -> Self {
        Self {
            pid,
            name: row.map(|r| r.display_name().to_string()),
            ppid: row.map(|r| r.ppid),
            ppid_name,
            command_line: details.command_line.clone(),
            path,
            status,
            user: details.user.clone(),
            cpu_percent,
            cpu_ticks: row.map(|r| r.user_ticks.saturating_add(r.kernel_ticks)),
            working_set: row.map(|r| r.working_set),
            private_bytes: details.private_bytes,
            handles: details.handle_count,
            threads: row.map(|r| r.threads),
        }
    }

    /// True when the process left the table between selection and snapshot (no row to merge).
    pub fn vanished(&self) -> bool {
        self.name.is_none()
    }
}

/// CPU time (100 ns ticks) → human string: under a minute "12.3s", above "H:MM:SS".
/// Pure + unit-tested (the only formatting rule the page owns; memory reuses `fmt_mem`).
pub fn format_cpu_time(ticks: u64) -> String {
    let secs = ticks as f64 / 10_000_000.0;
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = ticks / 10_000_000;
        format!("{}:{:02}:{:02}", total / 3600, (total % 3600) / 60, total % 60)
    }
}

/// One label/value field row. `None` values render an em-dash in the tertiary color (the
/// R6 convention — a missing field degrades, it never breaks the sheet).
fn field(theme: Theme, label: &'static str, value: Option<String>) -> gpui::Div {
    let (text, color) = match value {
        Some(v) if !v.is_empty() => (v, theme.text),
        _ => ("—".to_string(), theme.text_tertiary),
    };
    div()
        .flex()
        .items_start()
        .mb(px(tokens::spacing::S8))
        .child(
            div()
                .w(px(LABEL_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .pt(px(2.0))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(color))
                .child(text),
        )
}

/// The Details page: header (name + pid) then the field list. `None` = no process selected
/// (caption); `Some(vanished)` = pid header + caption + em-dashes.
pub fn page(theme: Theme, data: Option<&DetailsData>) -> impl IntoElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .px(px(tokens::spacing::S16))
        .py(px(tokens::spacing::S12));

    let Some(d) = data else {
        return col.child(
            div()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_tertiary))
                .child("Select a process on the Processes page, then open Details."),
        );
    };

    // Header: name (or pid when the process vanished) + "#pid" suffix.
    let header = match &d.name {
        Some(name) => format!("{name}  #{}", d.pid),
        None => format!("Process #{}", d.pid),
    };
    col = col.child(
        div()
            .mb(px(tokens::spacing::S12))
            .text_size(px(tokens::type_scale::BODY))
            .text_color(rgb(theme.text))
            .child(header),
    );

    if d.vanished() {
        col = col.child(
            div()
                .mb(px(tokens::spacing::S12))
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_tertiary))
                .child("This process is no longer in the process table."),
        );
    }

    let parent = match (d.ppid, d.ppid_name.as_deref()) {
        (Some(ppid), Some(name)) => Some(format!("{name} (#{ppid})")),
        (Some(ppid), None) => Some(format!("#{ppid}")),
        (None, _) => None,
    };
    let mem_ws = d.working_set.map(|b| fmt_mem(b as f64 / (1024.0 * 1024.0)));
    let mem_priv = d.private_bytes.map(|b| fmt_mem(b as f64 / (1024.0 * 1024.0)));
    let cpu = d.cpu_ticks.map(format_cpu_time);
    let handles = d.handles.map(|h| h.to_string());
    let threads = d.threads.map(|t| t.to_string());

    col
        .child(field(theme, "Status", d.status.clone()))
        .child(field(theme, "User name", d.user.clone()))
        .child(field(theme, "Command line", d.command_line.clone()))
        .child(field(theme, "Path", d.path.clone()))
        .child(field(theme, "Parent", parent))
        .child(field(theme, "CPU", d.cpu_percent.map(|c| format!("{c:.1}%"))))
        .child(field(theme, "CPU time", cpu))
        .child(field(theme, "Memory (working set)", mem_ws))
        .child(field(theme, "Memory (private)", mem_priv))
        .child(field(theme, "Handles", handles))
        .child(field(theme, "Threads", threads))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_time_formatting() {
        assert_eq!(format_cpu_time(0), "0.0s");
        assert_eq!(format_cpu_time(12_300_000), "1.2s"); // 1.23 s
        assert_eq!(format_cpu_time(599_000_000), "59.9s"); // 59.9 s
        assert_eq!(format_cpu_time(600_000_000), "0:01:00"); // exactly a minute
        assert_eq!(format_cpu_time(3_661_000_000), "0:06:06"); // 366.1 s
        assert_eq!(format_cpu_time(36_000_000_000), "1:00:00"); // an hour
    }

    fn sample_row(pid: u32) -> ProcCounters {
        ProcCounters {
            pid,
            ppid: pid + 1,
            name: "test.exe".to_string(),
            friendly_name: Some("Test App".to_string()),
            threads: 7,
            user_ticks: 1_000_000,
            kernel_ticks: 2_000_000,
            read_bytes: 0,
            write_bytes: 0,
            working_set: 10 * 1024 * 1024,
            create_time: 0,
            visible: false,
        }
    }

    #[test]
    fn from_parts_merges_row_and_extras() {
        let row = sample_row(100);
        let details = ProcessDetails {
            command_line: Some("test.exe --flag".to_string()),
            handle_count: Some(42),
            private_bytes: Some(4 * 1024 * 1024),
            user: Some("DESKTOP\\joel".to_string()),
        };
        let d = DetailsData::from_parts(
            100,
            Some(&row),
            &details,
            Some("C:\\test.exe".to_string()),
            Some("Parent App".to_string()),
            Some("Running".to_string()),
            Some(2.5),
        );
        assert!(!d.vanished());
        assert_eq!(d.name.as_deref(), Some("Test App"), "friendly name wins");
        assert_eq!(d.cpu_ticks, Some(3_000_000), "user + kernel saturating");
        assert_eq!(d.handles, Some(42));
        assert_eq!(d.private_bytes, Some(4 * 1024 * 1024), "private bytes come from extras");
        assert_eq!(d.threads, Some(7));
        assert_eq!(d.command_line.as_deref(), Some("test.exe --flag"));
        assert_eq!(d.path.as_deref(), Some("C:\\test.exe"));
        assert_eq!(d.status.as_deref(), Some("Running"));
        assert_eq!(d.user.as_deref(), Some("DESKTOP\\joel"), "user rides the extras");
        assert_eq!(d.cpu_percent, Some(2.5));
    }

    #[test]
    fn from_parts_without_row_is_vanished() {
        let details = ProcessDetails::default();
        let d = DetailsData::from_parts(999, None, &details, None, None, None, None);
        assert!(d.vanished());
        assert!(d.name.is_none() && d.cpu_ticks.is_none() && d.threads.is_none());
        // Extras still carry through when readable (e.g. the process exited mid-read).
        assert!(d.command_line.is_none());
    }
}