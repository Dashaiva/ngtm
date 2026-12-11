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
//! v1 is source-ordered with fixed columns (no sort/resize yet — the list is short; TM
//! parity first, interaction parity later).

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    div, img, prelude::*, px, rgb, AnyElement, Image, ImageSource, IntoElement,
};

use crate::tokens::{self, Theme};

/// Fixed column widths (v1: no sort/resize). The icon slot mirrors the Processes row slot
/// (16px glyph + 6px gap) so the two pages feel like one app.
pub const NAME_W: f32 = 260.0;
pub const STATUS_W: f32 = 90.0;
pub const ICON_SIZE: f32 = 16.0;
pub const ICON_GAP: f32 = 6.0;

/// One rendered startup row, precomputed at load (the render stays side-effect free).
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
            }
        })
        .collect()
}

/// The lowercased cache key for a row's exe (matches the view's `startup_icons` keys).
pub fn icon_key(row: &StartupRow) -> Option<String> {
    row.exe_path.clone()
}

/// The Startup page: header row + one row per entry. Empty list renders a caption, never a
/// blank mystery. Icons come from the shared worker cache (`None` = reserved empty slot).
pub fn page(
    theme: Theme,
    rows: &[StartupRow],
    icons: &HashMap<String, Option<Arc<Image>>>,
) -> impl IntoElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        // Header row: caption labels aligned with the row columns (icon slot spacer first).
        .child(
            div()
                .flex()
                .items_center()
                .px(px(tokens::spacing::S16))
                .pb(px(tokens::spacing::S8))
                .child(div().w(px(ICON_SIZE)).mr(px(ICON_GAP)).flex_shrink_0())
                .child(
                    div()
                        .w(px(NAME_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Name"),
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
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child("Command"),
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
        col = col.child(
            div()
                .id(("startup-row", idx))
                .w_full()
                .h(px(tokens::density::BASE))
                .flex_shrink_0()
                .flex()
                .items_center()
                .px(px(tokens::spacing::S16))
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(
                    div()
                        .w(px(ICON_SIZE))
                        .h(px(ICON_SIZE))
                        .mr(px(ICON_GAP))
                        .flex_shrink_0()
                        .child(icon_slot),
                )
                .child(
                    div()
                        .w(px(NAME_W))
                        .flex_shrink_0()
                        .truncate()
                        .text_size(px(tokens::type_scale::BODY))
                        .text_color(rgb(name_color))
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .w(px(STATUS_W))
                        .flex_shrink_0()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(if row.disabled {
                            theme.text_disabled
                        } else {
                            theme.text_secondary
                        }))
                        .child(row.status),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text_secondary))
                        .child(row.command.clone()),
                ),
        );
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
}