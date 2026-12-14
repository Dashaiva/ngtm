//! Startup page (chunk 2.6a): what Windows launches at sign-in, TM-style columns
//! (Name / Status / Command). The data is a one-shot snapshot from the platform layer
//! (`list_startup_apps`), re-fetched on every page activation — the registry can change
//! while the app runs, and the call is a handful of keys plus two folder listings.
//!
//! Row derivation lives here as pure, unit-tested functions (`absolute_exe`, `build_rows`):
//! - **exe path** = the command's first token (quoted-aware via the platform's
//!   `split_app_params`; folder entries are bare paths already). Only an *absolute* path
//!   (`X:\…` / `\\…`) that exists qualifies for icon lookup — a relative path would resolve
//!   against the GUI app's CWD (meaningless), and `%var%` commands stay unresolved until
//!   environment expansion lands.
//! - **display name** = the exe's FileDescription when known (TM parity), else the registry
//!   value name / file stem.
//! - **status** = "Disabled" only when the StartupApproved blob says so; everything else is
//!   "Enabled" (no blob = enabled by default, matching the data layer's contract). RunOnce
//!   entries have no approval mechanism and stay "Enabled".
//!
//! Icons: the view's icon worker handles `IconKey::Path` requests; this module only renders
//! whatever the cache holds (reserved slot when absent — same no-jump rule as Processes).
//!
//! Chunk 2.9: full column machinery — sortable headers (three-state cycle), boundary drag
//! strips (double-click = auto-fit), viewport refit, horizontal scrollbar fallback. The
//! shared rules live in [`crate::cols`]; the sort state and resort live on the view.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    div, img, prelude::*, px, rgb, AnyElement, Image, ImageSource, IntoElement,
    MouseButton, MouseDownEvent,
};

use crate::cols::{self, TabCols};
use crate::processes::ProcessesView;
use crate::tokens::{self, Theme};

/// Initial column widths (px). Command is the flexible column (its `TabCols` entry starts
/// at the 0 sentinel and is derived from the viewport on the first refit). The icon slot
/// mirrors the Processes row slot (16px glyph + 6px gap) so the two pages feel like one app.
pub const NAME_W: f32 = 260.0;
pub const STATUS_W: f32 = 90.0;
pub const ICON_SIZE: f32 = 16.0;
pub const ICON_GAP: f32 = 6.0;
/// Minimum column widths (px) — drag/auto-fit clamps never go below these.
pub const MIN_NAME: f32 = 120.0;
pub const MIN_STATUS: f32 = 70.0;
pub const MIN_COMMAND: f32 = 140.0;

/// One rendered startup row, precomputed at load (the render stays side-effect free).
/// `Clone` backs the natural-order snapshot (2.9 resorts); `PartialEq`/`Debug` back the
/// unit tests.
#[derive(Clone, PartialEq, Debug)]
pub struct StartupRow {
    /// Display name: FileDescription when known, else the source name (value name / stem).
    pub name: String,
    /// Raw command line (registry) or file path (folder entry) — rendered dimmed.
    pub command: String,
    /// "Enabled" / "Disabled".
    pub status: &'static str,
    /// True when StartupApproved explicitly disabled the entry (drives the dim styling).
    pub disabled: bool,
    /// Absolute, existing exe path for the icon lookup (lowercased key for the cache).
    pub exe_path: Option<String>,
    /// Which `StartupApproved` subkey governs this entry ("Run"/"Run32"/
    /// "StartupFolder"); empty = RunOnce, no approval mechanism (menu gates on it).
    pub approved_subkey: &'static str,
    /// The `StartupApproved` value name to write (registry value name, or the file
    /// name with extension for folder entries).
    pub value_name: String,
    /// 8.5c: true for the HKLM machine-wide Run key (all-users autostart). Editing it
    /// needs elevation — the menu greys the toggle out for these rows.
    pub machine_wide: bool,
    /// Round 45: the source registry subkey the Run/RunOnce value lives in (empty for
    /// folder entries). Delete targets it.
    pub source_subkey: &'static str,
    /// Round 45: for folder entries, the folder the file lives in (empty for registry
    /// entries). Delete removes `<source_folder>\<value_name>`.
    pub source_folder: String,
}

/// Does this path qualify for icon lookup? Absolute only (`X:\` or `\\server\`): a relative
/// path would resolve against the GUI app's CWD, which means nothing here.
fn absolute_exe(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        Some(path.to_string())
    } else if path.starts_with("\\\\") {
        Some(path.to_string())
    } else {
        None
    }
}

/// Derive the rendered rows from the platform snapshot (pure apart from the friendly-name
/// cache read — both are cheap, side-effect-light lookups).
pub fn build_rows(apps: &[ngtm_platform::startup::StartupApp]) -> Vec<StartupRow> {
    apps.iter()
        .map(|a| {
            // First token of the command line (quoted-aware); folder entries are bare paths.
            let first = ngtm_platform::launch::split_app_params(&a.command).0;
            // Icon + friendly name both need an existing absolute file.
            let exe_path = absolute_exe(&first)
                .filter(|p| std::path::Path::new(p).exists())
                .map(|p| p.to_lowercase());
            let name = exe_path
                .as_deref()
                .and_then(ngtm_platform::friendly_name_for_path)
                .unwrap_or_else(|| a.name.clone());
            let disabled = a.enabled == Some(false);
            StartupRow {
                name,
                command: a.command.clone(),
                status: if disabled { "Disabled" } else { "Enabled" },
                disabled,
                exe_path,
                approved_subkey: a.approved_subkey,
                value_name: a.value_name.clone(),
                machine_wide: a.machine_wide,
                source_subkey: a.source_subkey,
                source_folder: a.source_folder.clone(),
            }
        })
        .collect()
}

/// The lowercased cache key for a row's exe (matches the view's `startup_icons` keys).
pub fn icon_key(row: &StartupRow) -> Option<String> {
    row.exe_path.clone()
}

// ---------------------------------------------------------------------------
// Chunk 2.9: column machinery (shared rules in `crate::cols`).
// ---------------------------------------------------------------------------

/// Sortable columns of the startup list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Status,
    Command,
}

/// Strip chrome: side pads + one boundary strip per column (including after the last,
/// matching the header's handle-per-column layout) + the reserved icon slot.
pub fn chrome() -> f32 {
    cols::LEFT_PAD + cols::RIGHT_PAD + cols::COL_GAP * 3.0 + ICON_SIZE + ICON_GAP
}

/// Initial column state: designed widths, Command flexible.
pub fn initial_cols() -> TabCols<3> {
    TabCols::new(
        [NAME_W, STATUS_W, 0.0],
        [MIN_NAME, MIN_STATUS, MIN_COMMAND],
        2,
    )
}

/// Re-order rows in place by the spec (`None` = natural order, no change — the view resets
/// from the natural snapshot before calling). Stable sort: ties keep the platform's
/// enumeration order, so repeated sorts are deterministic.
pub fn resort(rows: &mut [StartupRow], spec: Option<(SortCol, bool)>) {
    let Some((col, desc)) = spec else { return };
    rows.sort_by(|a, b| {
        let o = match col {
            SortCol::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortCol::Status => a.status.cmp(b.status),
            SortCol::Command => a.command.to_lowercase().cmp(&b.command.to_lowercase()),
        };
        if desc {
            o.reverse()
        } else {
            o
        }
    });
}

/// Smallest width at which column `idx` shows every row's content in full: the widest
/// content (measured text + [`cols::AUTOFIT_BUFFER`]), floored at the column minimum. The
/// measure fn is injected so the fit math is unit-testable headlessly — the test platform's
/// `NoopTextSystem` can't shape text.
pub fn auto_fit_width<F: Fn(&str, f32) -> f32>(
    rows: &[StartupRow],
    idx: usize,
    measure: F,
) -> f32 {
    let mins = [MIN_NAME, MIN_STATUS, MIN_COMMAND];
    let mut widest = mins[idx.min(2)];
    for row in rows {
        let (text, size) = match idx {
            0 => (row.name.as_str(), tokens::type_scale::BODY),
            1 => (row.status, tokens::type_scale::SECONDARY),
            _ => (row.command.as_str(), tokens::type_scale::SECONDARY),
        };
        let w = measure(text, size) + cols::AUTOFIT_BUFFER;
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
    cols: &TabCols<3>,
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
    // Icon-slot spacer: aligns the Name column under the rows' reserved icon slot.
    inner = inner
        .child(div().w(px(ICON_SIZE)).mr(px(ICON_GAP)).flex_shrink_0());
    inner = inner.child(
        cols::header_cell(
            "startup-hdr-name",
            "Name",
            cols.w[0],
            act(SortCol::Name),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_startup_sort(SortCol::Name);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(0, cx));
    inner = inner.child(
        cols::header_cell(
            "startup-hdr-status",
            "Status",
            cols.w[1],
            act(SortCol::Status),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_startup_sort(SortCol::Status);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(1, cx));
    inner = inner.child(
        cols::header_cell(
            "startup-hdr-command",
            "Command",
            cols.w[2],
            act(SortCol::Command),
            false,
            theme,
        )
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.toggle_startup_sort(SortCol::Command);
            cx.notify();
        })),
    );
    inner = inner.child(col_handle(2, cx));
    inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());
    div().w_full().overflow_hidden().flex().child(inner)
}

/// Boundary drag strip for a Startup column: single-click arms the resize drag (the
/// full-window catcher in `render` applies it), double-click auto-fits the column.
fn col_handle(idx: usize, cx: &mut gpui::Context<ProcessesView>) -> gpui::Div {
    cols::col_handle().on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            if event.click_count >= 2 {
                // Double-click: auto-fit this column; don't arm a drag (and clear any stale
                // one so a held mouse can't immediately override the fit).
                this.col_drag = None;
                this.auto_fit_startup(idx, window, cx);
                return;
            }
            this.col_drag = Some(cols::ColDrag {
                handle: idx,
                start_x: event.position.x.as_f32(),
                start_w: this.startup_cols.w[idx],
            });
            cx.notify();
        }),
    )
}

/// One row per startup entry: full-width hover wash with the fixed-width column strip
/// inside, shifted by `scroll_x` (chunk 2.9 — same strip pattern as the Processes rows).
pub fn rows(
    theme: Theme,
    rows: &[StartupRow],
    selected: Option<usize>,
    icons: &HashMap<String, Option<Arc<Image>>>,
    cols: &TabCols<3>,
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
                .child("No startup apps found"),
        );
    }

    for (idx, row) in rows.iter().enumerate() {
        // Icon slot: reserved for every row (same no-jump rule as Processes rows).
        let icon_slot: AnyElement = match row
            .exe_path
            .as_deref()
            .and_then(|k| icons.get(k))
            .and_then(|o| o.as_ref())
        {
            Some(image) => img(ImageSource::Image(Arc::clone(image)))
                .w(px(ICON_SIZE))
                .h(px(ICON_SIZE))
                .into_any_element(),
            None => div().into_any_element(),
        };
        let name_color = if row.disabled {
            theme.text_disabled
        } else {
            theme.text
        };
        let mut inner = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .ml(px(-cols.scroll_x));
        inner = inner.child(div().w(px(cols::LEFT_PAD)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(ICON_SIZE))
                .h(px(ICON_SIZE))
                .mr(px(ICON_GAP))
                .flex_shrink_0()
                .child(icon_slot),
        );
        inner = inner.child(
            div()
                .w(px(cols.w[0]))
                .flex_shrink_0()
                .truncate()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(name_color))
                .child(row.name.clone()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[1]))
                .flex_shrink_0()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if row.disabled {
                    theme.text_disabled
                } else {
                    theme.text_secondary
                }))
                .child(row.status),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(cols.w[2]))
                .flex_shrink_0()
                .truncate()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(row.command.clone()),
        );
        inner = inner.child(div().w(px(cols::COL_GAP)).flex_shrink_0());
        inner = inner.child(div().w(px(cols::RIGHT_PAD)).flex_shrink_0());

        // Round 47 (owner): left-click selects the row — the Startup toolbar buttons
        // (Enable/Disable/Delete/Open file location) act on the selection, gated the
        // same way as the right-click menu.
        let is_sel = selected == Some(idx);
        let mut row_div = div()
            .id(("startup-row", idx))
            .w_full()
            .h(px(density.row_h()))
            .flex_shrink_0()
            .flex()
            .items_center();
        if is_sel {
            row_div = row_div.bg(rgb(theme.accent_wash));
        }
        // Round 36 (owner visual pass): no hover wash on rows while a menu is open —
        // only the menu items highlight (same guard as the Ports page, round 33).
        if !menu_open && !is_sel {
            row_div = row_div.hover(|d| d.bg(rgb(theme.wash)));
        }
        row_div = row_div
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.startup_sel = Some(idx);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(
                move |this, event: &MouseDownEvent, _, cx| {
                    this.startup_menu_at(idx, event.position.x.as_f32(), event.position.y.as_f32());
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
    use ngtm_platform::startup::{StartupApp, StartupLocation};

    fn app(name: &str, command: &str, enabled: Option<bool>) -> StartupApp {
        StartupApp {
            name: name.to_string(),
            command: command.to_string(),
            location: StartupLocation::RegistryRun,
            enabled,
            approved_subkey: "Run",
            value_name: name.to_string(),
            machine_wide: false,
            source_subkey: "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            source_folder: String::new(),
        }
    }

    #[test]
    fn absolute_exe_rules() {
        assert_eq!(absolute_exe(r"C:\Program Files\App\app.exe").as_deref(), Some(r"C:\Program Files\App\app.exe"));
        assert_eq!(absolute_exe(r"\\server\share\app.exe").as_deref(), Some(r"\\server\share\app.exe"));
        // Relative, unexpanded %var%, empty, and drive-without-root all stay out.
        assert_eq!(absolute_exe(r"relative\app.exe"), None);
        assert_eq!(absolute_exe(r"%ProgramFiles%\App\app.exe"), None);
        assert_eq!(absolute_exe(""), None);
        assert_eq!(absolute_exe("C:app.exe"), None);
        assert_eq!(absolute_exe("C:/mixed/separators.exe"), None, "only backslash root qualifies");
    }

    #[test]
    fn build_rows_status_and_names() {
        let apps = vec![
            app("OneDrive", r"C:\Windows\does-not-exist\OneDrive.exe", Some(true)),
            app("Spotify", r"C:\Windows\System32\calc.exe --flag", Some(false)),
            app("Legacy", "legacy-command", None),
        ];
        let rows = build_rows(&apps);
        assert_eq!(rows.len(), 3);
        // Explicitly disabled entry.
        assert_eq!(rows[1].status, "Disabled");
        assert!(rows[1].disabled);
        // Enabled + unknown (no blob = enabled by default).
        assert_eq!(rows[0].status, "Enabled");
        assert!(!rows[0].disabled);
        assert_eq!(rows[2].status, "Enabled");
        // Nonexistent path: no icon key, name falls back to the source name.
        assert_eq!(rows[0].exe_path, None);
        assert_eq!(rows[0].name, "OneDrive");
        // Relative/unparseable command: same fallback.
        assert_eq!(rows[2].exe_path, None);
        assert_eq!(rows[2].name, "Legacy");
    }

    #[test]
    fn build_rows_uses_a_real_existing_exe() {
        // This test process's own exe exists and is absolute: the row must pick it up as the
        // icon key (lowercased) even when no FileDescription is known (name = source name).
        let exe = std::env::current_exe().expect("test exe path");
        let exe_w = exe.to_string_lossy().to_string();
        let apps = vec![app("SelfTest", &exe_w, Some(true))];
        let rows = build_rows(&apps);
        assert_eq!(rows[0].exe_path, Some(exe_w.to_lowercase()));
        // Friendly name wins when the platform knows one; otherwise the source name stands.
        if let Some(friendly) = ngtm_platform::friendly_name_for_path(&exe_w) {
            assert_eq!(rows[0].name, friendly);
        } else {
            assert_eq!(rows[0].name, "SelfTest");
        }
    }

    #[test]
    fn icon_key_matches_row_exe_path() {
        let apps = vec![app("X", r"C:\Windows\does-not-exist\x.exe", Some(true))];
        let rows = build_rows(&apps);
        assert_eq!(icon_key(&rows[0]), None);
    }

    // --- chunk 2.9: column machinery ---

    fn row(name: &str, command: &str, disabled: bool) -> StartupRow {
        StartupRow {
            name: name.to_string(),
            command: command.to_string(),
            status: if disabled { "Disabled" } else { "Enabled" },
            disabled,
            exe_path: None,
            approved_subkey: "Run",
            value_name: name.to_string(),
            machine_wide: false,
            source_subkey: "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            source_folder: String::new(),
        }
    }

    fn sample() -> Vec<StartupRow> {
        vec![
            row("Zedo", r"C:\z\zedo.exe", false),
            row("Adobe Acrobat Reader DC", r"C:\a\adobe.exe", true),
            row("Mid", r"C:\m\mid.exe", false),
        ]
    }

    #[test]
    fn resort_name_ascending_and_descending() {
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Name, false)));
        assert_eq!(rows[0].name, "Adobe Acrobat Reader DC", "case-insensitive ascending");
        assert_eq!(rows[2].name, "Zedo");
        resort(&mut rows, Some((SortCol::Name, true)));
        assert_eq!(rows[0].name, "Zedo", "descending flips");
        assert_eq!(rows[2].name, "Adobe Acrobat Reader DC");
    }

    #[test]
    fn resort_status_and_command_and_none() {
        let mut rows = sample();
        resort(&mut rows, Some((SortCol::Status, false)));
        // "Disabled" sorts before "Enabled" (alphabetical), stable within ties.
        assert_eq!(rows[0].status, "Disabled");
        assert_eq!(rows[1].name, "Zedo", "stable: enabled ties keep source order");
        assert_eq!(rows[2].name, "Mid");
        resort(&mut rows, Some((SortCol::Command, true)));
        // Descending by lowercased command: z > m > a.
        assert_eq!(rows[0].name, "Zedo");
        assert_eq!(rows[2].name, "Adobe Acrobat Reader DC");
        // None leaves the order untouched (the view resets from natural first).
        let before = rows.clone();
        resort(&mut rows, None);
        assert_eq!(rows, before);
    }

    #[test]
    fn auto_fit_width_tracks_widest_content() {
        let rows = sample();
        // Deterministic fake measure: 10px per character.
        let measure = |text: &str, _size: f32| -> f32 { text.len() as f32 * 10.0 };
        // Name column: widest is "Adobe Acrobat Reader DC" (23 chars = 230) + buffer —
        // above the 120px minimum, so the content wins.
        let w = auto_fit_width(&rows, 0, measure);
        assert_eq!(w, 23.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // Status column: "Disabled" (8 chars = 80) beats the 70px minimum.
        let w = auto_fit_width(&rows, 1, measure);
        assert_eq!(w, 8.0 * 10.0 + cols::AUTOFIT_BUFFER);
        // Command column: the longest command wins (over the 140px minimum).
        let longest = rows.iter().map(|r| r.command.len()).max().unwrap();
        let w = auto_fit_width(&rows, 2, measure);
        assert_eq!(w, longest as f32 * 10.0 + cols::AUTOFIT_BUFFER);
        // Empty list: the minimum stands.
        let w = auto_fit_width(&[], 0, measure);
        assert_eq!(w, MIN_NAME);
        // Short content: the minimum floors the fit (never below).
        let tiny = vec![row("Ok", "c:\\ok.exe", false)];
        let w = auto_fit_width(&tiny, 0, measure);
        assert_eq!(w, MIN_NAME);
    }

    #[test]
    fn initial_cols_and_chrome() {
        let cols = initial_cols();
        assert_eq!(cols.flex, 2, "Command is the flexible column");
        assert_eq!(cols.w[2], 0.0, "flex sentinel until the first refit");
        // chrome = 16 + 16 + 3*7 + 16 + 6 = 75
        assert_eq!(chrome(), 75.0);
    }
}