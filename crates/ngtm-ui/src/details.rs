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

/// 6.3 Details sub-tabs. Overview = the live sheet; Environment = PEB env block (+CWD);
/// Modules = loaded DLLs. Session state (not persisted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailsTab {
    Overview,
    Environment,
    Modules,
    Threads,
}

impl DetailsTab {
    pub const ALL: [DetailsTab; 4] = [
        DetailsTab::Overview,
        DetailsTab::Environment,
        DetailsTab::Modules,
        DetailsTab::Threads,
    ];
    pub fn label(self) -> &'static str {
        match self {
            DetailsTab::Overview => "Overview",
            DetailsTab::Environment => "Environment",
            DetailsTab::Modules => "Modules",
            DetailsTab::Threads => "Threads",
        }
    }
}

/// One environment entry. `dirs` is Some for ';'-delimited vars (PATH): each directory +
/// whether it still exists on disk (dead entries get flagged, 6.3).
pub struct EnvEntry {
    pub key: String,
    pub value: String,
    pub dirs: Option<Vec<(String, bool)>>,
}

/// On-demand fetch result, cached per pid by the view (processes.rs).
pub struct EnvFetch {
    pub pid: u32,
    pub cwd: Option<String>,
    pub rows: Vec<EnvEntry>,
}

/// Split "KEY=***" on the FIRST '=' (values may contain '=').
pub fn split_env_entry(s: &str) -> (String, String) {
    match s.split_once('=') {
        Some((k, v)) => (k.to_string(), v.to_string()),
        None => (s.to_string(), String::new()),
    }
}

/// Split a ';'-delimited value into trimmed non-empty parts (PATH directories).
pub fn split_path_dirs(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// Build env rows from the platform block. PATH gets dir-split + existence flags via the
/// injected `dir_exists` (injected so this stays pure/testable). Only PATH is split: other
/// ';'-vars (PATHEXT) hold extensions, not directories.
pub fn build_env_rows(block: &[String], dir_exists: &dyn Fn(&str) -> bool) -> Vec<EnvEntry> {
    block
        .iter()
        .map(|s| {
            let (key, value) = split_env_entry(s);
            let dirs = if key.eq_ignore_ascii_case("PATH") {
                Some(
                    split_path_dirs(&value)
                        .into_iter()
                        .map(|d| (d.clone(), dir_exists(&d)))
                        .collect(),
                )
            } else {
                None
            };
            EnvEntry { key, value, dirs }
        })
        .collect()
}

/// Env rows use a wider label column than the overview sheet (keys run long).
const ENV_LABEL_W: f32 = 190.0;

fn caption(theme: Theme, text: String) -> gpui::Div {
    div()
        .text_size(px(tokens::type_scale::SECONDARY))
        .text_color(rgb(theme.text_tertiary))
        .child(text)
}

/// Environment sub-tab: CWD row + one row per entry; PATH renders as a directory list with
/// dead entries flagged in the danger color.
pub fn env_page(
    theme: Theme,
    data: Option<&DetailsData>,
    fetch: Option<&EnvFetch>,
) -> impl IntoElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .px(px(tokens::spacing::S16))
        .py(px(tokens::spacing::S12));
    let Some(d) = data else {
        return col.child(caption(
            theme,
            "Select a process on the Processes page, then open Details.".to_string(),
        ));
    };
    if d.vanished() {
        col = col.child(caption(
            theme,
            "This process is no longer in the process table.".to_string(),
        ));
    }
    let cwd = fetch.and_then(|f| f.cwd.clone());
    col = col.child(field(theme, "Current directory", cwd));
    let Some(fetch) = fetch else {
        return col.child(caption(theme, "Environment unreadable.".to_string()));
    };
    if fetch.rows.is_empty() {
        return col.child(caption(theme, "No environment entries readable.".to_string()));
    }
    for e in &fetch.rows {
        let mut row = div().flex().items_start().mb(px(tokens::spacing::S8));
        row = row.child(
            div()
                .w(px(ENV_LABEL_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .pt(px(2.0))
                .child(e.key.clone()),
        );
        match &e.dirs {
            Some(dirs) => {
                let mut list = div().flex_1().min_w(px(0.)).flex().flex_col();
                for (d, ok) in dirs {
                    let label = if *ok {
                        d.clone()
                    } else {
                        format!("{d}  (missing)")
                    };
                    list = list.child(
                        div()
                            .text_size(px(tokens::type_scale::BODY))
                            .text_color(rgb(if *ok { theme.text } else { theme.danger }))
                            .child(label),
                    );
                }
                row = row.child(list);
            }
            None => {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(tokens::type_scale::BODY))
                        .text_color(rgb(theme.text))
                        .child(e.value.clone()),
                );
            }
        }
        col = col.child(row);
    }
    col
}

/// Modules sub-tab: header strip + one row per loaded module (name | full path).
pub fn modules_page(
    theme: Theme,
    data: Option<&DetailsData>,
    fetch: Option<&(u32, Vec<ngtm_platform::ModuleInfo>)>,
) -> impl IntoElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .px(px(tokens::spacing::S16))
        .py(px(tokens::spacing::S12));
    let Some(d) = data else {
        return col.child(caption(
            theme,
            "Select a process on the Processes page, then open Details.".to_string(),
        ));
    };
    if d.vanished() {
        col = col.child(caption(
            theme,
            "This process is no longer in the process table.".to_string(),
        ));
    }
    let Some((_, mods)) = fetch else {
        return col.child(caption(theme, "Module list unavailable.".to_string()));
    };
    if mods.is_empty() {
        return col.child(caption(theme, "No modules readable.".to_string()));
    }
    // Header strip (labels only, same convention as the list headers).
    let head = div()
        .flex()
        .items_center()
        .mb(px(tokens::spacing::S8))
        .child(
            div()
                .w(px(ENV_LABEL_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Module"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Path"),
        );
    col = col.child(head);
    for m in mods {
        col = col.child(
            div()
                .flex()
                .items_start()
                .mb(px(tokens::spacing::S4))
                .child(
                    div()
                        .w(px(ENV_LABEL_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::BODY))
                        .text_color(rgb(theme.text))
                        .child(m.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text_tertiary))
                        .child(m.path.clone()),
                ),
        );
    }
    col
}

/// Map a GetThreadPriority value to its conventional name; anything else renders raw.
pub fn priority_label(p: i32) -> String {
    match p {
        15 => "Time critical".to_string(),
        2 => "Highest".to_string(),
        1 => "Above normal".to_string(),
        0 => "Normal".to_string(),
        -1 => "Below normal".to_string(),
        -2 => "Lowest".to_string(),
        -15 => "Idle".to_string(),
        other => other.to_string(),
    }
}

/// Threads sub-tab (6.4a): one row per thread (TID / start / priority / state / CPU delta
/// since the tab-open baseline) plus the wait-chain analysis when it has been run. Rows
/// whose thread is part of a kernel-flagged cycle get the danger wash (deadlock highlight).
/// Pure rendering: the caller supplies the snapshot, the CPU baseline, and the chains.
pub fn threads_page(
    theme: Theme,
    data: Option<&DetailsData>,
    threads: Option<&(u32, Vec<ngtm_platform::ThreadInfo>)>,
    base: &std::collections::HashMap<u32, u64>,
    chains: Option<&(u32, Vec<ngtm_platform::WaitChain>)>,
) -> impl IntoElement {
    const TID_W: f32 = 80.0;
    const START_W: f32 = 150.0;
    const PRIO_W: f32 = 120.0;
    const STATE_W: f32 = 110.0;
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .px(px(tokens::spacing::S16))
        .py(px(tokens::spacing::S12));
    let Some(d) = data else {
        return col.child(caption(
            theme,
            "Select a process on the Processes page, then open Details.".to_string(),
        ));
    };
    if d.vanished() {
        col = col.child(caption(
            theme,
            "This process is no longer in the process table.".to_string(),
        ));
    }
    let Some((_, list)) = threads else {
        return col.child(caption(theme, "Thread list unavailable.".to_string()));
    };
    if list.is_empty() {
        return col.child(caption(theme, "No threads readable.".to_string()));
    }
    // Threads whose wait chain the kernel flagged as a cycle (deadlock rows).
    let cycle_tids: Vec<u32> = chains
        .map(|(_, cs)| {
            cs.iter()
                .filter(|c| c.cycle)
                .map(|c| c.tid)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let head = div()
        .flex()
        .items_center()
        .mb(px(tokens::spacing::S8))
        .child(
            div()
                .w(px(TID_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("TID"),
        )
        .child(
            div()
                .w(px(START_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Start"),
        )
        .child(
            div()
                .w(px(PRIO_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Priority"),
        )
        .child(
            div()
                .w(px(STATE_W))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("State"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("CPU (since open)"),
        );
    col = col.child(head);
    for t in list {
        let in_cycle = cycle_tids.contains(&t.tid);
        let baseline = base.get(&t.tid).copied().unwrap_or(t.cpu_ticks);
        let delta = t.cpu_ticks.saturating_sub(baseline);
        let mut row = div().flex().items_center().mb(px(tokens::spacing::S4));
        if in_cycle {
            row = row.bg(rgb(theme.danger_surface));
        }
        col = col.child(
            row
                .child(
                    div()
                        .w(px(TID_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::BODY))
                        .text_color(rgb(if in_cycle { theme.danger } else { theme.text }))
                        .child(t.tid.to_string()),
                )
                .child(
                    div()
                        .w(px(START_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text_tertiary))
                        .child(format!("{:#018x}", t.start_address)),
                )
                .child(
                    div()
                        .w(px(PRIO_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text))
                        .child(priority_label(t.priority)),
                )
                .child(
                    div()
                        .w(px(STATE_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(if t.terminated {
                            theme.text_tertiary
                        } else {
                            theme.text
                        }))
                        .child(if t.terminated { "Terminated" } else { "Running" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text))
                        .child(format_cpu_time(delta)),
                ),
        );
    }
    // Wait-chain analysis section (rendered once "Analyze Wait Chain" was pressed).
    if let Some((_, cs)) = chains {
        col = col.child(
            div()
                .mt(px(tokens::spacing::S12))
                .mb(px(tokens::spacing::S8))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Wait chains"),
        );
        if cs.is_empty() {
            col = col.child(caption(theme, "No wait chains reported.".to_string()));
        }
        for c in cs {
            let mut parts: Vec<String> = vec![format!("TID {}", c.tid)];
            for n in &c.nodes {
                match n.type_name {
                    "Thread" => parts.push(format!("Thread (pid {}, tid {})", n.pid, n.tid)),
                    _ => match &n.object_name {
                        Some(name) => parts.push(format!("{} {}", n.type_name, name)),
                        None => parts.push(n.type_name.to_string()),
                    },
                }
            }
            let line = parts.join(" \u{2192} ");
            let mut row = div().flex().items_center().mb(px(tokens::spacing::S4));
            if c.cycle {
                row = row.bg(rgb(theme.danger_surface));
            }
            col = col.child(
                row
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(tokens::type_scale::SECONDARY))
                            .text_color(rgb(if c.cycle { theme.danger } else { theme.text }))
                            .child(line),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(tokens::type_scale::SECONDARY))
                            .text_color(rgb(theme.danger))
                            .child(if c.cycle { "\u{26a0} deadlock" } else { "" }),
                    ),
            );
        }
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_label_maps_conventional_values() {
        assert_eq!(priority_label(0), "Normal");
        assert_eq!(priority_label(2), "Highest");
        assert_eq!(priority_label(-2), "Lowest");
        assert_eq!(priority_label(7), "7");
    }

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

    #[test]
    fn split_env_entry_takes_first_equals() {
        assert_eq!(split_env_entry("A=B=C"), ("A".into(), "B=C".into()));
        assert_eq!(split_env_entry("NOEQ"), ("NOEQ".into(), String::new()));
        assert_eq!(split_env_entry("K="), ("K".into(), String::new()));
    }

    #[test]
    fn split_path_dirs_trims_and_drops_empties() {
        assert_eq!(split_path_dirs("a;b;;c "), vec!["a".to_string(), "b".into(), "c".into()]);
        assert!(split_path_dirs("").is_empty());
        assert!(split_path_dirs(";;;").is_empty());
    }

    #[test]
    fn build_env_rows_splits_only_path() {
        let block: Vec<String> = vec![
            "PATH=C:\\one;C:\\two;C:\\gone".into(),
            "PATHEXT=.EXE;.COM".into(),
            "PLAIN=value".into(),
        ];
        // Synthetic existence: only C:\one exists.
        let exists = |d: &str| d == "C:\\one";
        let rows = build_env_rows(&block, &exists);
        assert_eq!(rows.len(), 3);
        let path = &rows[0];
        assert_eq!(path.key, "PATH");
        let dirs = path.dirs.as_ref().expect("PATH is dir-split");
        assert_eq!(dirs.len(), 3);
        assert!(dirs[0].1, "C:\\one exists");
        assert!(!dirs[2].1, "C:\\gone flagged dead");
        assert!(rows[1].dirs.is_none(), "PATHEXT is not split");
        assert!(rows[2].dirs.is_none());
    }
}