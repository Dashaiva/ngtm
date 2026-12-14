//! App settings (3.1): theme mode + accent — model, persistence, resolution.
//!
//! Persistence is a tiny key=value file at `%APPDATA%\NGTM\settings.ini` (no serde: the
//! format is three short lines, hand-parsed, and the crate stays dependency-light).
//! Missing or corrupt files fall back to defaults — settings never fail the app (R6).
//!
//! `ThemeMode::System` resolves through `ngtm_platform::apps_use_light_mode()` at
//! resolution time (startup + every settings change + dialog open), so flipping the
//! Windows mode takes effect the next time the app touches the setting; the resolved
//! theme is cached in the view between resolutions.

use std::path::{Path, PathBuf};

use crate::tokens::{self, Theme};

/// Which base theme to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Charcoal dark (the default look).
    #[default]
    Dark,
    /// Light.
    Light,
    /// Follow the Windows app mode (Settings > Personalize > Colors).
    System,
}

impl ThemeMode {
    /// Parse from the persisted token (case-insensitive); unknown → [`ThemeMode::default`].
    pub fn parse(s: &str) -> ThemeMode {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "system" => ThemeMode::System,
            _ => ThemeMode::Dark,
        }
    }

    /// The persisted token.
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::System => "system",
        }
    }
}

/// Row-density variant (3.1b): scales the list row heights. Base keeps the
/// owner-approved default geometry (32px rows / 26px section headers).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Density {
    /// Tight rows (28px) — more list visible.
    Compact,
    /// The default (32px rows).
    #[default]
    Base,
    /// Roomy rows (38px).
    Comfortable,
}

impl Density {
    /// Parse from the persisted token (case-insensitive); unknown → [`Density::default`].
    pub fn parse(s: &str) -> Density {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Density::Compact,
            "comfortable" => Density::Comfortable,
            _ => Density::Base,
        }
    }

    /// The persisted token.
    pub fn as_str(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Base => "base",
            Density::Comfortable => "comfortable",
        }
    }

    /// Data-row height (px).
    pub fn row_h(self) -> f32 {
        match self {
            Density::Compact => tokens::density::TIGHT,
            Density::Base => tokens::density::BASE,
            Density::Comfortable => tokens::density::COMFORTABLE,
        }
    }

    /// Section-header height (px) — 6px shorter than a data row, the contract the default
    /// geometry already uses (26 vs 32).
    pub fn header_h(self) -> f32 {
        self.row_h() - 6.0
    }
}

/// Whether the left nav rail shows labels (3.2: owner ask 2026-12-11 — TM-style
/// collapsible sidebar). Icon-only when collapsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NavStyle {
    /// Full rail with labels (the default).
    #[default]
    Expanded,
    /// Icon-only rail.
    Collapsed,
}

impl NavStyle {
    /// Parse from the persisted token (case-insensitive); unknown → [`NavStyle::default`].
    pub fn parse(s: &str) -> NavStyle {
        match s.trim().to_ascii_lowercase().as_str() {
            "collapsed" => NavStyle::Collapsed,
            _ => NavStyle::Expanded,
        }
    }

    /// The persisted token.
    pub fn as_str(self) -> &'static str {
        match self {
            NavStyle::Expanded => "expanded",
            NavStyle::Collapsed => "collapsed",
        }
    }
}

/// Processes-page view mode (5.2: owner roadmap). Grouped is the TM-style app grouping
/// (default); Flat is a Details-style PID list; Tree is the full parent-child nesting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// TM-style: Apps groups + Background (the default).
    #[default]
    Grouped,
    /// Flat process list, no grouping, no headers.
    Flat,
    /// Full process tree (parent-child nesting, depth indent).
    Tree,
}

impl ViewMode {
    /// Parse from the persisted token (case-insensitive); unknown → default.
    pub fn parse(s: &str) -> ViewMode {
        match s.trim().to_ascii_lowercase().as_str() {
            "flat" => ViewMode::Flat,
            "tree" => ViewMode::Tree,
            _ => ViewMode::Grouped,
        }
    }

    /// The persisted token.
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Grouped => "grouped",
            ViewMode::Flat => "flat",
            ViewMode::Tree => "tree",
        }
    }

    /// The three modes, toolbar order.
    pub const ALL: [ViewMode; 3] = [ViewMode::Grouped, ViewMode::Flat, ViewMode::Tree];

    /// Settings/toolbar label.
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Grouped => "Grouped",
            ViewMode::Flat => "Flat",
            ViewMode::Tree => "Tree",
        }
    }
}

/// A remappable action in the main window (3.2). The set is fixed so bindings,
/// dispatch, and the settings UI stay in sync. Dialog/menu editing keys are fixed
/// and never remapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    /// End the selected task (tree-aware for apps). Default: Delete.
    EndTask,
    /// Open the "Run new task" dialog. Default: unassigned.
    RunNewTask,
    /// Focus and clear the search query. Default: Ctrl+F.
    FocusSearch,
    /// Toggle efficiency mode on the selection. Default: unassigned.
    Efficiency,
    /// Freeze/unfreeze the process list order (5.1). Default: F5.
    FreezeList,
    /// Select all filtered process rows (5.3). Default: Ctrl+A.
    SelectAll,
}

impl Action {
    pub const COUNT: usize = 6;
    pub const ALL: [Action; Self::COUNT] = [
        Action::EndTask,
        Action::RunNewTask,
        Action::FocusSearch,
        Action::Efficiency,
        Action::FreezeList,
        Action::SelectAll,
    ];

    /// Persistence token — the ini key is `key_<id>`.
    pub fn id(self) -> &'static str {
        match self {
            Self::EndTask => "end_task",
            Self::RunNewTask => "run_new_task",
            Self::FocusSearch => "focus_search",
            Self::Efficiency => "efficiency",
            Self::FreezeList => "freeze_list",
            Self::SelectAll => "select_all",
        }
    }

    /// Human-readable label (settings UI).
    pub fn label(self) -> &'static str {
        match self {
            Self::EndTask => "End task",
            Self::RunNewTask => "Run new task",
            Self::FocusSearch => "Focus search",
            Self::Efficiency => "Efficiency mode",
            Self::FreezeList => "Freeze list",
            Self::SelectAll => "Select all",
        }
    }

    /// The default binding as a chord string; `None` = unassigned.
    pub fn default_binding(self) -> Option<&'static str> {
        match self {
            Self::EndTask => Some("delete"),
            Self::FocusSearch => Some("ctrl+f"),
            Self::FreezeList => Some("f5"),
            Self::SelectAll => Some("ctrl+a"),
            Self::RunNewTask => None,
            Self::Efficiency => None,
        }
    }
}

/// A serialized keystroke: modifier flags + a key token. The key is gpui's
/// lowercase key name for special keys (`delete`, `f3`, `enter`, `up`, ...) or the
/// character for printable keys (`a`, `1`). Round-trips through [`KeyChord::parse`]
/// / [`KeyChord::format`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

impl KeyChord {
    /// Parse `ctrl+alt+shift+<key>` (modifiers optional, in any order; the key is
    /// the first non-modifier token). Empty/invalid input -> `None` (unassigned).
    pub fn parse(s: &str) -> Option<KeyChord> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut key: Option<String> = None;
        for tok in s.split('+') {
            let t = tok.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            match t.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                _ => {
                    if key.is_none() {
                        key = Some(t);
                    }
                }
            }
        }
        let key = key?;
        if key.is_empty() {
            return None;
        }
        Some(KeyChord { ctrl, alt, shift, key })
    }

    /// The serialized form (parse round-trips it).
    pub fn format(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("ctrl+");
        }
        if self.alt {
            out.push_str("alt+");
        }
        if self.shift {
            out.push_str("shift+");
        }
        out.push_str(&self.key);
        out
    }

    /// Match against a normalized incoming keystroke (gpui `key` lowercased + the
    /// three modifier flags). `platform`/`function` are not bound.
    pub fn matches(&self, key: &str, ctrl: bool, alt: bool, shift: bool) -> bool {
        self.key == key.to_ascii_lowercase() && self.ctrl == ctrl && self.alt == alt && self.shift == shift
    }
}

/// The user's persisted preferences.
#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub theme_mode: ThemeMode,
    /// One of [`tokens::accents::ALL`]; anything else persists as the default.
    pub accent: tokens::Color,
    /// List row density (3.1b).
    pub density: Density,
    /// Left nav rail style (3.2: owner ask 2026-12-11).
    pub nav: NavStyle,
    /// Layout editor (3.2b): whether the toolbar shows the "Run new task" button.
    pub show_run_button: bool,
    /// Layout editor (3.2b): whether the toolbar shows the "End task" button.
    pub show_end_button: bool,
    /// Freeze-list state (5.1): row order locked; numbers still update in place.
    pub freeze_list: bool,
    /// Processes-page view mode (5.2).
    pub view_mode: ViewMode,
    /// 6.4b: Microsoft symbol-server resolution for stack snapshots (OFF by default —
    /// remote downloads are opt-in). No settings-dialog row exists for it (the dialog's
    /// hardcoded test geometry forbids new rows); toggle it from the Threads tab chip or
    /// by hand in settings.ini.
    pub symbols_enabled: bool,
    /// 6.4b: symbol cache dir; empty = the platform default (%LOCALAPPDATA%\NGTM\symbols).
    pub symbol_cache_dir: String,
    /// 8.4a: enabled secondary tray-metric icons (bitmask; bit i = tray_metrics::MetricKind
    /// in slot order: CPU%, RAM%, GPU temp, CPU temp, Net). 0 = brand icon only.
    pub tray_metrics: u8,
    /// 8.4b: detached mini-graph window (borderless, always-on-top CPU sparkline).
    pub mini_open: bool,
    /// 8.4b: mini-window layered opacity percent (clamped 10..=100 at use).
    pub mini_opacity: u8,
    /// 8.4b: persisted mini-window position (dragged when click-through is off).
    pub mini_x: i32,
    pub mini_y: i32,
    /// 8.4b: mouse events pass through the mini window (WS_EX_TRANSPARENT).
    pub mini_clickthrough: bool,
    /// Round 46: hover tooltips on toolbar controls (on by default).
    pub tooltips: bool,
    /// Round 46: register the exe in HKCU Run so Windows launches it at logon.
    pub start_with_windows: bool,
    /// Round 46: minimize the window on launch instead of showing it.
    pub start_minimized: bool,
    /// Round 47: minimize button hides the window to the tray instead of the taskbar.
    pub minimize_to_tray: bool,
    /// Remappable shortcuts (3.2), indexed by [`Action`] as usize; `None` = unassigned.
    pub bindings: [Option<KeyChord>; Action::COUNT],
}

impl Default for Settings {
    fn default() -> Settings {
        let mut bindings: [Option<KeyChord>; Action::COUNT] = std::array::from_fn(|_| None);
        for action in Action::ALL {
            bindings[action as usize] = Action::default_binding(action).and_then(KeyChord::parse);
        }
        Settings {
            theme_mode: ThemeMode::Dark,
            accent: tokens::accents::DEFAULT,
            density: Density::Base,
            nav: NavStyle::Expanded,
            show_run_button: true,
            show_end_button: true,
            freeze_list: false,
            view_mode: ViewMode::Grouped,
            symbols_enabled: false,
            symbol_cache_dir: String::new(),
            tray_metrics: 0,
            mini_open: false,
            mini_opacity: 85,
            mini_x: 100,
            mini_y: 100,
            mini_clickthrough: false,
            tooltips: true,
            start_with_windows: false,
            start_minimized: false,
            minimize_to_tray: false,
            bindings,
        }
    }
}

impl Settings {
    /// Resolve the concrete theme for this mode + accent. System mode reads the Windows
    /// app mode; an unreadable registry degrades to dark (R6).
    pub fn resolve_theme(&self) -> Theme {
        let light = match self.theme_mode {
            ThemeMode::Dark => false,
            ThemeMode::Light => true,
            ThemeMode::System => ngtm_platform::apps_use_light_mode().unwrap_or(false),
        };
        Theme::dark_or(light).with_accent(self.accent, light)
    }

    /// The file format: `key=value` lines, `#` comments allowed, unknown keys ignored.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let k = key.trim().to_ascii_lowercase();
            if let Some(action_id) = k.strip_prefix("key_") {
                if let Some(action) = Action::ALL.iter().find(|a| a.id() == action_id) {
                    s.bindings[*action as usize] = KeyChord::parse(value);
                }
                continue;
            }
            match k.as_str() {
                "theme_mode" => s.theme_mode = ThemeMode::parse(value),
                "density" => s.density = Density::parse(value),
                "nav" => s.nav = NavStyle::parse(value),
                "show_run_task" => s.show_run_button = parse_bool(value, true),
                "show_end_task" => s.show_end_button = parse_bool(value, true),
                "freeze_list" => s.freeze_list = parse_bool(value, false),
                "view_mode" => s.view_mode = ViewMode::parse(value),
                "symbols" => s.symbols_enabled = parse_bool(value, false),
                "symbol_cache_dir" => s.symbol_cache_dir = value.trim().to_string(),
                "tray_metrics" => {
                    // Lenient: a non-numeric value keeps the default (0 = off).
                    if let Ok(m) = value.trim().parse::<u8>() {
                        s.tray_metrics = m & 0x1F;
                    }
                }
                "mini_open" => s.mini_open = parse_bool(value, false),
                "mini_opacity" => {
                    // Parse wide, then clamp: out-of-range values (e.g. 500) must clamp,
                    // not fall back to the default via a u8 overflow.
                    if let Ok(o) = value.trim().parse::<u32>() {
                        s.mini_opacity = o.clamp(10, 100) as u8;
                    }
                }
                "mini_x" => {
                    if let Ok(x) = value.trim().parse::<i32>() {
                        s.mini_x = x;
                    }
                }
                "mini_y" => {
                    if let Ok(y) = value.trim().parse::<i32>() {
                        s.mini_y = y;
                    }
                }
                "mini_clickthrough" => s.mini_clickthrough = parse_bool(value, false),
                "tooltips" => s.tooltips = parse_bool(value, true),
                "start_with_windows" => s.start_with_windows = parse_bool(value, false),
                "start_minimized" => s.start_minimized = parse_bool(value, false),
                "minimize_to_tray" => s.minimize_to_tray = parse_bool(value, false),
                "accent" => {
                    if let Some(color) = parse_hex(value) {
                        if tokens::accents::ALL.contains(&color) {
                            s.accent = color;
                        }
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// The serialized form (round-trips through [`Settings::parse`]).
    pub fn to_string_form(&self) -> String {
        let mut out = format!(
            "# NGTM settings — hand-edited is fine; unknown values fall back to defaults.\ntheme_mode={}\naccent={:06x}\ndensity={}\nnav={}\nshow_run_task={}\nshow_end_task={}\nfreeze_list={}\nview_mode={}\nsymbols={}\nsymbol_cache_dir={}\ntray_metrics={}\n",
            self.theme_mode.as_str(),
            self.accent,
            self.density.as_str(),
            self.nav.as_str(),
            self.show_run_button,
            self.show_end_button,
            self.freeze_list,
            self.view_mode.as_str(),
            self.symbols_enabled,
            self.symbol_cache_dir,
            self.tray_metrics
        );
        out.push_str(&format!(
            "mini_open={}\nmini_opacity={}\nmini_x={}\nmini_y={}\nmini_clickthrough={}\n",
            self.mini_open,
            self.mini_opacity.clamp(10, 100),
            self.mini_x,
            self.mini_y,
            self.mini_clickthrough
        ));
        out.push_str(&format!(
            "tooltips={}\nstart_with_windows={}\nstart_minimized={}\nminimize_to_tray={}\n",
            self.tooltips, self.start_with_windows, self.start_minimized, self.minimize_to_tray
        ));
        for action in Action::ALL {
            let chord = self.bindings[action as usize]
                .as_ref()
                .map(|c| c.format())
                .unwrap_or_default();
            out.push_str(&format!("key_{}={}\n", action.id(), chord));
        }
        out
    }
}

/// Lenient boolean for the ini: `1/true/yes/on` → true, `0/false/no/off` → false;
/// anything else (including empty and unknown garbage) keeps the fallback — a bad
/// value must never hide a toolbar button.
fn parse_bool(value: &str, fallback: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => fallback,
    }
}

/// Parse `rrggbb` (with or without `0x`); anything else → `None`.
fn parse_hex(s: &str) -> Option<tokens::Color> {
    let s = s.trim();
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// The default settings file location (`%APPDATA%\NGTM\settings.ini`); `None` when
/// APPDATA is unavailable (callers fall back to defaults).
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| Path::new(&dir).join("NGTM").join("settings.ini"))
}

/// Load settings from `path`; missing file or unreadable → defaults (R6).
pub fn load(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .map(|text| Settings::parse(&text))
        .unwrap_or_default()
}

/// Save settings to `path` (parent dirs created). Errors are the caller's to ignore —
/// a failed save never blocks the UI.
pub fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, settings.to_string_form())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_dark_orange_base() {
        let s = Settings::default();
        assert_eq!(s.theme_mode, ThemeMode::Dark);
        assert_eq!(s.accent, tokens::accents::DEFAULT);
        assert_eq!(s.density, Density::Base);
        assert_eq!(s.nav, NavStyle::Expanded);
    }

    #[test]
    fn nav_style_round_trips_and_degrades() {
        for nav in [NavStyle::Expanded, NavStyle::Collapsed] {
            assert_eq!(NavStyle::parse(nav.as_str()), nav);
        }
        assert_eq!(NavStyle::parse("side"), NavStyle::Expanded, "unknown -> default");
        let s = Settings { nav: NavStyle::Collapsed, ..Settings::default() };
        assert_eq!(Settings::parse(&s.to_string_form()), s);
    }

    #[test]
    fn density_heights_keep_the_default_contract() {
        // Base reproduces the owner-approved geometry exactly: 32px rows, 26px headers.
        assert_eq!(Density::Base.row_h(), tokens::density::BASE);
        assert_eq!(Density::Base.header_h(), tokens::density::COMPACT);
        // Variants stay ordered, and every header sits 6px under its row.
        assert!(Density::Compact.row_h() < Density::Base.row_h());
        assert!(Density::Base.row_h() < Density::Comfortable.row_h());
        for d in [Density::Compact, Density::Base, Density::Comfortable] {
            assert!((d.row_h() - d.header_h() - 6.0).abs() < f32::EPSILON);
        }
        // Parse round-trips; unknown -> Base.
        for d in [Density::Compact, Density::Base, Density::Comfortable] {
            assert_eq!(Density::parse(d.as_str()), d);
        }
        assert_eq!(Density::parse("spacious"), Density::Base);
    }

    #[test]
    fn round_trip_every_mode_accent_and_density() {
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            for accent in tokens::accents::ALL {
                for density in [Density::Compact, Density::Base, Density::Comfortable] {
                    for nav in [NavStyle::Expanded, NavStyle::Collapsed] {
                        let s = Settings { theme_mode: mode, accent, density, nav, ..Settings::default() };
                        let parsed = Settings::parse(&s.to_string_form());
                        assert_eq!(parsed, s, "round trip {mode:?}/{accent:#X}/{density:?}/{nav:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn parse_is_lenient_about_garbage() {
        // Unknown keys, comments, blank lines, case, whitespace: all tolerated.
        let text = "\n# comment\nTHEME_MODE = Light \n\naccent=4C8DD6\njunk_line\n";
        let s = Settings::parse(text);
        assert_eq!(s.theme_mode, ThemeMode::Light);
        assert_eq!(s.accent, tokens::accents::BLUE);
        // Unknown accent value → default, not a panic or a bad color.
        let s2 = Settings::parse("accent=123456\n");
        assert_eq!(s2.accent, tokens::accents::DEFAULT);
        // Unknown mode token → default.
        let s3 = Settings::parse("theme_mode=sepia\n");
        assert_eq!(s3.theme_mode, ThemeMode::Dark);
        // Density: unknown token -> Base; known token round-trips.
        assert_eq!(Settings::parse("density=\n").density, Density::Base);
        assert_eq!(Settings::parse("density=comfortable\n").density, Density::Comfortable);
        // Nav: unknown token -> Expanded; known token round-trips.
        assert_eq!(Settings::parse("nav=\n").nav, NavStyle::Expanded);
        assert_eq!(Settings::parse("nav=collapsed\n").nav, NavStyle::Collapsed);
        // 0x-prefixed hex parses too.
        let s4 = Settings::parse("accent=0xE5484D\n");
        assert_eq!(s4.accent, tokens::accents::RED);
    }

    #[test]
    fn load_missing_file_is_defaults() {
        let dir = std::env::temp_dir().join(format!("ngtm-settings-test-{}", std::process::id()));
        let path = dir.join("no-such-file.ini");
        let _ = std::fs::remove_file(&path);
        assert_eq!(load(&path), Settings::default());
        // A corrupt file (binary garbage) also degrades to defaults.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, [0xFF, 0xFE, 0xFD]).unwrap();
        assert_eq!(load(&path), Settings::default(), "invalid utf-8 → defaults");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_then_load_round_trips_on_disk() {
        let dir = std::env::temp_dir().join(format!("ngtm-settings-io-{}", std::process::id()));
        let path = dir.join("nested").join("settings.ini");
        let s = Settings {
            theme_mode: ThemeMode::System,
            accent: tokens::accents::VIOLET,
            density: Density::Compact,
            nav: NavStyle::Collapsed,
            ..Settings::default()
        };
        save(&path, &s).expect("save");
        assert_eq!(load(&path), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_theme_covers_every_combination() {
        // Default accent: the resolved theme is the tuned base theme, byte-for-byte.
        let dark = Settings { theme_mode: ThemeMode::Dark, accent: tokens::accents::ORANGE, density: Density::Base, nav: NavStyle::Expanded, ..Settings::default() }.resolve_theme();
        assert_eq!(dark, Theme::dark());
        let light = Settings { theme_mode: ThemeMode::Light, accent: tokens::accents::ORANGE, density: Density::Base, nav: NavStyle::Expanded, ..Settings::default() }.resolve_theme();
        assert_eq!(light, Theme::light());
        // Non-default accents: derived families stay valid and separable from the wash.
        for accent in tokens::accents::ALL {
            if accent == tokens::accents::ORANGE {
                continue;
            }
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let t = Settings { theme_mode: mode, accent, density: Density::Base, nav: NavStyle::Expanded, ..Settings::default() }.resolve_theme();
                assert_ne!(t.accent, t.accent_wash, "accent/wash separable {mode:?}/{accent:#X}");
                assert_ne!(t.accent, t.accent_hover, "accent/hover separable {mode:?}/{accent:#X}");
            }
        }
        // System mode resolves to SOME valid theme (the registry value is machine state).
        let t = Settings { theme_mode: ThemeMode::System, accent: tokens::accents::BLUE, density: Density::Base, nav: NavStyle::Expanded, ..Settings::default() }.resolve_theme();
        assert!(t.window <= 0x00FF_FFFF);
    }

    #[test]
    fn defaults_bind_end_task_and_search_only() {
        let s = Settings::default();
        assert_eq!(s.bindings[Action::EndTask as usize], KeyChord::parse("delete"));
        assert_eq!(s.bindings[Action::FocusSearch as usize], KeyChord::parse("ctrl+f"));
        assert_eq!(s.bindings[Action::RunNewTask as usize], None);
        assert_eq!(s.bindings[Action::Efficiency as usize], None);
        // 5.1: Freeze list defaults to F5.
        assert_eq!(s.bindings[Action::FreezeList as usize], KeyChord::parse("f5"));
    }

    #[test]
    fn freeze_list_state_round_trips_and_degrades() {
        let s = Settings::default();
        assert!(!s.freeze_list, "default: unfrozen");
        let frozen = Settings { freeze_list: true, ..Settings::default() };
        assert_eq!(Settings::parse(&frozen.to_string_form()), frozen);
        // Lenient: garbage keeps the default.
        assert!(!Settings::parse("freeze_list=maybe\n").freeze_list);
        assert!(Settings::parse("freeze_list=1\n").freeze_list);
    }

    #[test]
    fn symbols_opt_in_round_trips_and_degrades() {
        // Default: symbol server OFF, cache dir empty (platform default at use time).
        let s = Settings::default();
        assert!(!s.symbols_enabled);
        assert!(s.symbol_cache_dir.is_empty());
        // Enabled + custom dir round-trips.
        let on = Settings {
            symbols_enabled: true,
            symbol_cache_dir: r"D:\ngtm-sym".to_string(),
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&on.to_string_form()), on);
        // Lenient: garbage keeps the OFF default.
        assert!(!Settings::parse("symbols=maybe\n").symbols_enabled);
        assert!(Settings::parse("symbols=1\n").symbols_enabled);
        assert_eq!(Settings::parse("symbol_cache_dir=\n").symbol_cache_dir, "");
    }

    #[test]
    fn tray_metrics_round_trips_and_degrades() {
        // Default: no metric icons.
        assert_eq!(Settings::default().tray_metrics, 0);
        // A mask round-trips.
        let on = Settings { tray_metrics: 0b10101, ..Settings::default() };
        assert_eq!(Settings::parse(&on.to_string_form()), on);
        // Bits above the five slots are masked off; garbage keeps the default.
        assert_eq!(Settings::parse("tray_metrics=255\n").tray_metrics, 31); // 255 & 0x1F
        assert_eq!(Settings::parse("tray_metrics=abc\n").tray_metrics, 0);
        assert_eq!(Settings::parse("tray_metrics=\n").tray_metrics, 0);
    }

    #[test]
    fn mini_window_settings_round_trip_and_degrade() {
        // Defaults: closed, 85% opacity, 100,100, no click-through.
        let d = Settings::default();
        assert!(!d.mini_open);
        assert_eq!(d.mini_opacity, 85);
        assert!(!d.mini_clickthrough);
        let on = Settings {
            mini_open: true,
            mini_opacity: 40,
            mini_x: 320,
            mini_y: -15,
            mini_clickthrough: true,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&on.to_string_form()), on);
        // Lenient: garbage keeps defaults; opacity clamps into 10..=100.
        assert_eq!(Settings::parse("mini_opacity=5\n").mini_opacity, 10);
        assert_eq!(Settings::parse("mini_opacity=500\n").mini_opacity, 100);
        assert_eq!(Settings::parse("mini_opacity=zz\n").mini_opacity, 85);
        assert_eq!(Settings::parse("mini_x=notan\n").mini_x, 100);
        assert_eq!(Settings::parse("mini_open=maybe\n").mini_open, false);
    }

    #[test]
    fn round46_settings_round_trip_and_degrade() {
        // Defaults: tooltips ON, autostart OFF, start-minimized OFF.
        let d = Settings::default();
        assert!(d.tooltips && !d.start_with_windows && !d.start_minimized && !d.minimize_to_tray);
        // All flipped round-trips.
        let on = Settings {
            tooltips: false,
            start_with_windows: true,
            start_minimized: true,
            minimize_to_tray: true,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&on.to_string_form()), on);
        // Lenient: garbage keeps the defaults (tooltips ON is the safe default).
        let g = Settings::parse("tooltips=maybe\nstart_with_windows=zzz\n");
        assert!(g.tooltips);
        assert!(!g.start_with_windows);
    }

    #[test]
    fn chord_parse_format_round_trip_and_match() {
        // Plain special key.
        let c = KeyChord::parse("delete").unwrap();
        assert_eq!(c.format(), "delete");
        assert!(c.matches("delete", false, false, false));
        assert!(!c.matches("delete", true, false, false), "ctrl+delete != delete");
        // Modifier chord, case-insensitive key, "control" alias.
        let c = KeyChord::parse("CTRL+Shift+F").unwrap();
        assert_eq!(c.format(), "ctrl+shift+f");
        assert!(c.matches("f", true, false, true));
        assert!(c.matches("F", true, false, true), "incoming key is lowercased to match");
        // Empty / modifier-only -> None (unassigned).
        assert_eq!(KeyChord::parse(""), None);
        assert_eq!(KeyChord::parse("ctrl+"), None);
        // "control" alias normalizes to ctrl.
        assert!(KeyChord::parse("control+a").unwrap().ctrl);
    }

    #[test]
    fn layout_toggles_round_trip_and_degrade() {
        // Default: both toolbar buttons visible.
        let s = Settings::default();
        assert!(s.show_run_button && s.show_end_button);
        // Both hidden round-trips.
        let hidden = Settings { show_run_button: false, show_end_button: false, ..Settings::default() };
        assert_eq!(Settings::parse(&hidden.to_string_form()), hidden);
        // Mixed round-trips.
        let mixed = Settings { show_end_button: false, ..Settings::default() };
        assert_eq!(Settings::parse(&mixed.to_string_form()), mixed);
        // Lenient parse: explicit tokens flip; garbage keeps the visible default.
        assert!(!Settings::parse("show_run_task=0\n").show_run_button);
        assert!(!Settings::parse("SHOW_END_TASK = FALSE \n").show_end_button);
        assert!(Settings::parse("show_run_task=maybe\n").show_run_button);
        assert!(Settings::parse("show_end_task=\n").show_end_button, "empty keeps default");
    }

    #[test]
    fn bindings_round_trip_through_the_ini() {
        let mut s = Settings::default();
        s.bindings[Action::EndTask as usize] = KeyChord::parse("ctrl+delete");
        s.bindings[Action::RunNewTask as usize] = KeyChord::parse("f2");
        s.bindings[Action::FocusSearch as usize] = None; // explicitly unassigned
        let parsed = Settings::parse(&s.to_string_form());
        assert_eq!(parsed, s);
        // An explicit empty value unassigns; a MISSING line keeps the default.
        let unassigned = Settings::parse("key_end_task=\n");
        assert_eq!(unassigned.bindings[Action::EndTask as usize], None);
        let missing = Settings::parse("theme_mode=light\n");
        assert_eq!(missing.bindings[Action::EndTask as usize], KeyChord::parse("delete"), "missing line keeps default");
        // Unknown action ids are ignored (lenient).
        let junk = Settings::parse("key_nope=delete\n");
        assert_eq!(junk.bindings, Settings::default().bindings);
    }
}