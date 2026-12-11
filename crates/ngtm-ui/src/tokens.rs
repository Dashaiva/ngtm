//! NGTM design tokens — the single source of truth for colors and sizes.
//!
//! Rules (docs/design-tokens.md): **no literal color/size outside this module**; every size goes
//! through the scales below; every color through the light+dark palettes. Values are
//! clean-room, re-derived from observation of the reference design language.
//!
//! Toolkit-agnostic on purpose (egui-fallback scaffolding, owner decision 2026-12-10): colors are
//! plain `0xRRGGBB` u32 and sizes are plain `f64`, so every token carries over verbatim to any
//! widget toolkit (gpui `rgb()`/`px()`, egui `Color32`/`fe` — both map directly).

/// Opaque sRGB color as `0xRRGGBB`.
pub type Color = u32;

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

/// All color roles for one theme. Interaction states are **colors, never opacity**
/// (under Mica/Acrylic a faded control lets the desktop show through).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    // Surfaces (darkest → lightest stacking in dark mode).
    /// Window frame / backdrop.
    pub window: Color,
    /// The list "paper" sheet.
    pub sheet: Color,
    /// Raised cards.
    pub card: Color,
    /// Floating surfaces: menus, dropdowns, flyouts, dialogs, toasts.
    pub overlay: Color,
    /// Veil behind popups (composited with widget opacity by the caller).
    pub scrim: Color,
    // Text roles.
    pub text: Color,
    pub text_secondary: Color,
    /// Captions, hints, column headers.
    pub text_tertiary: Color,
    pub text_disabled: Color,
    // Lines.
    /// Hairline dividers / card edges at rest.
    pub line: Color,
    /// Outlined controls.
    pub line_strong: Color,
    // Accent + interaction.
    pub accent: Color,
    /// Under-pointer fill for accent-surface controls (primary buttons). Colors, never
    /// opacity (Mica/Acrylic rule): dark theme lightens, light theme deepens.
    pub accent_hover: Color,
    /// Accent wash on the current surface (selected row, progress track).
    pub accent_wash: Color,
    /// Under-pointer wash.
    pub wash: Color,
    /// Pressed / arrow-key row / on-toggle wash.
    pub wash_strong: Color,
    /// Text drawn on the accent.
    pub on_accent: Color,
    // Destructive.
    pub danger: Color,
    /// Danger surface behind warning boxes (always with an icon).
    pub danger_surface: Color,
}

impl Theme {
    /// Dark-first charcoal theme (the default look).
    pub fn dark() -> Theme {
        Theme {
            window: 0x18181C,
            sheet: 0x1F1F24,
            card: 0x26262C,
            overlay: 0x2A2A31,
            scrim: 0x000000,
            text: 0xE8E8EA,
            text_secondary: 0x9A9AA2,
            text_tertiary: 0x6E6E76,
            text_disabled: 0x55555C,
            line: 0x2C2C33,
            line_strong: 0x3C3C45,
            accent: accents::DEFAULT,
            accent_hover: 0xEA9A55,
            accent_wash: 0x3A2E22,
            wash: 0x2A2A31,
            wash_strong: 0x34343D,
            on_accent: 0x201409,
            danger: 0xE5484D,
            danger_surface: 0x3B1D20,
        }
    }

    /// Light theme.
    pub fn light() -> Theme {
        Theme {
            window: 0xF3F3F5,
            sheet: 0xFFFFFF,
            card: 0xFAFAFB,
            overlay: 0xFFFFFF,
            scrim: 0x000000,
            text: 0x1B1B1F,
            text_secondary: 0x5C5C66,
            text_tertiary: 0x8A8A93,
            text_disabled: 0xB4B4BC,
            line: 0xE2E2E6,
            line_strong: 0xC9C9D0,
            accent: accents::DEFAULT_LIGHT,
            accent_hover: 0xB25C12,
            accent_wash: 0xF5E3D3,
            wash: 0xEDEDEE,
            wash_strong: 0xE0E0E3,
            on_accent: 0xFFFFFF,
            danger: 0xC42B30,
            danger_surface: 0xFBE4E5,
        }
    }

    /// Base theme for a mode flag: `true` → light, `false` → dark.
    pub fn dark_or(light: bool) -> Theme {
        if light {
            Theme::light()
        } else {
            Theme::dark()
        }
    }

    /// Replace the accent family (accent, hover, wash, on-accent text) with `accent` (3.1).
    ///
    /// The default orange is returned **verbatim** — the owner-approved look must not shift.
    /// The other six accents are derived by the color-math rules above:
    /// - dark: accent as-is; hover lightened toward white (15%); wash = accent over the
    ///   sheet at 14% (reproduces the tuned orange wash almost exactly);
    /// - light: accent deepened toward black (12%, the DEFAULT_LIGHT contrast intent);
    ///   hover deepened further (18% more); wash = accent over the sheet at 16%;
    /// - on-accent text flips by the final accent's luminance.
    pub fn with_accent(self, accent: Color, light: bool) -> Theme {
        if accent == accents::ORANGE {
            return self;
        }
        let mut t = self;
        if light {
            let deep = mix(accent, 0x000000, 0.12);
            t.accent = deep;
            t.accent_hover = mix(deep, 0x000000, 0.18);
            t.accent_wash = mix(self.sheet, accent, 0.16);
            t.on_accent = on_accent_for(deep);
        } else {
            t.accent = accent;
            t.accent_hover = mix(accent, 0xFFFFFF, 0.15);
            t.accent_wash = mix(self.sheet, accent, 0.14);
            t.on_accent = on_accent_for(accent);
        }
        t
    }
}

/// Accent ("signal") set: selection, primary buttons, checks, links, progress.
pub mod accents {
    use super::Color;

    /// Default warm orange.
    pub const ORANGE: Color = 0xE08A3C;
    pub const BLUE: Color = 0x4C8DD6;
    pub const VIOLET: Color = 0x8E6BD6;
    pub const PURPLE: Color = 0xB45BC9;
    pub const PINK: Color = 0xD65C8E;
    pub const RED: Color = 0xE5484D;
    pub const AMBER: Color = 0xD9A514;

    /// The full offered set.
    pub const ALL: [Color; 7] = [ORANGE, BLUE, VIOLET, PURPLE, PINK, RED, AMBER];

    pub const DEFAULT: Color = ORANGE;
    /// Slightly deepened default for light surfaces (contrast).
    pub const DEFAULT_LIGHT: Color = 0xC96A1B;
}

// ---------------------------------------------------------------------------
// Color math (3.1) — per-channel mixing + luminance, used to derive the accent
// family (accent / hover / wash / on-accent text) for the six non-default accents.
// The default orange keeps its hand-tuned values verbatim (owner-approved look);
// everything else is derived by these rules. Clean-room by construction.
// ---------------------------------------------------------------------------

/// Per-channel linear mix: `t = 0` → `a`, `t = 1` → `b`.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let ch = |sh: u32| -> u32 {
        let av = (a >> sh) & 0xFF;
        let bv = (b >> sh) & 0xFF;
        (av as f32 + (bv as f32 - av as f32) * t).round() as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Relative luminance (Rec. 601 luma, 0..1) — the on-accent text polarity rule.
pub fn luminance(c: Color) -> f32 {
    let r = ((c >> 16) & 0xFF) as f32;
    let g = ((c >> 8) & 0xFF) as f32;
    let b = (c & 0xFF) as f32;
    (0.299 * r + 0.587 * g + 0.114 * b) / 255.0
}

/// Text drawn on an accent surface: near-black for bright accents, white for dark ones.
fn on_accent_for(accent: Color) -> Color {
    if luminance(accent) > 0.55 {
        0x201409
    } else {
        0xFFFFFF
    }
}

// ---------------------------------------------------------------------------
// Utilization heat ramp (owner spec 2026-12-11): text tint for process-row values and
// header totals, keyed to % of total utilization. Anchors: 0-5% = idle (the theme's
// muted text tone — the owner's "black", rendered per-theme so it stays legible in dark
// mode), 25% = green, 50% = orange, 100%+ = red; linear blends between anchors (the
// 25-50 range the spec left open is a green→orange blend). Values clamp to [0, 100].
// ---------------------------------------------------------------------------

const HEAT_GREEN: Color = 0x3FB950;
const HEAT_ORANGE: Color = 0xD29922;
const HEAT_RED: Color = 0xF85149;

/// Heat-ramp text color for a utilization percentage (clamped; >100 reads solid red).
pub fn util_color(t: &Theme, pct: f64) -> Color {
    let pct = (pct as f32).clamp(0.0, 100.0);
    let idle = t.text_secondary;
    if pct <= 5.0 {
        idle
    } else if pct <= 25.0 {
        mix(idle, HEAT_GREEN, (pct - 5.0) / 20.0)
    } else if pct <= 50.0 {
        mix(HEAT_GREEN, HEAT_ORANGE, (pct - 25.0) / 25.0)
    } else {
        mix(HEAT_ORANGE, HEAT_RED, (pct - 50.0) / 50.0)
    }
}

// ---------------------------------------------------------------------------
// Sizes (f32 — gpui px() and egui both use f32 natively)
// ---------------------------------------------------------------------------

/// Spacing scale (multiples of 4, plus the 2 px micro step).
pub mod spacing {
    pub const S2: f32 = 2.0;
    pub const S4: f32 = 4.0;
    pub const S8: f32 = 8.0;
    pub const S12: f32 = 12.0;
    pub const S16: f32 = 16.0;
    pub const S20: f32 = 20.0;
    pub const S24: f32 = 24.0;
    pub const S32: f32 = 32.0;
}

/// Control heights.
pub mod heights {
    /// Dialog buttons, text boxes, top-bar icon buttons.
    pub const CTRL_LG: f32 = 32.0;
    /// Menu/dropdown rows, segments.
    pub const CTRL_MD: f32 = 30.0;
    /// Settings/bar buttons, toggles.
    pub const CTRL_SM: f32 = 26.0;
    /// Subtle/icon buttons.
    pub const CTRL_XS: f32 = 24.0;
}

/// Row heights by density variant.
pub mod density {
    pub const COMPACT: f32 = 26.0;
    pub const TIGHT: f32 = 28.0;
    pub const BASE: f32 = 32.0;
    pub const COMFORTABLE: f32 = 38.0;
}

/// Radii. Inner corners follow outer (e.g. menu r_12 − inset ⇒ row r_8).
pub mod radii {
    /// Controls ≤ 24 px.
    pub const R4: f32 = 4.0;
    /// Rows / menu rows / cards, 26–32 px controls.
    pub const R8: f32 = 8.0;
    /// Floating surfaces: menus, dropdowns, flyouts, dialogs, toasts.
    pub const R12: f32 = 12.0;
    /// Pills, progress bars.
    pub const FULL: f32 = 9999.0;
}

/// Icon sizes.
pub mod icons {
    pub const SM: f32 = 12.0;
    pub const BASE: f32 = 16.0;
    pub const TITLE: f32 = 20.0;
    /// Empty states.
    pub const EMPTY: f32 = 32.0;
    /// Hero previews.
    pub const HERO: f32 = 96.0;
}

/// Type roles — text takes its role, not a raw size. (Semibold is applied by widgets.)
pub mod type_scale {
    pub const PAGE_TITLE: f32 = 24.0;
    pub const WINDOW_TITLE: f32 = 20.0;
    pub const BODY: f32 = 14.0;
    pub const SECONDARY: f32 = 13.0;
    pub const CAPTION: f32 = 12.0;
    /// Oversized hero wordmark (bootstrap/empty states).
    pub const HERO_WORDMARK: f32 = 44.0;
}

/// Window defaults.
pub mod window {
    pub const DEFAULT_W: f32 = 960.0;
    pub const DEFAULT_H: f32 = 620.0;
    pub const MIN_W: f32 = 640.0;
    pub const MIN_H: f32 = 420.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_set_is_complete_and_distinct() {
        assert_eq!(accents::ALL.len(), 7);
        assert_eq!(accents::DEFAULT, accents::ORANGE);
        let mut sorted = accents::ALL.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 7, "accent colors must be distinct");
    }

    #[test]
    fn color_math_basics() {
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.0), 0x000000);
        assert_eq!(mix(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.5), 0x808080);
        // Out-of-range t clamps instead of wrapping.
        assert_eq!(mix(0x102030, 0x405060, -1.0), 0x102030);
        assert_eq!(mix(0x102030, 0x405060, 2.0), 0x405060);
        // Luminance ordering: white > mid > black.
        assert!(luminance(0xFFFFFF) > luminance(0x808080));
        assert!(luminance(0x808080) > luminance(0x000000));
        // The tuned dark wash is (nearly) the orange-over-sheet mix — the derivation
        // rule reproduces the owner-approved default rather than drifting from it.
        let derived = mix(Theme::dark().sheet, accents::ORANGE, 0.14);
        let tuned = Theme::dark().accent_wash;
        for sh in [16u32, 8, 0] {
            let (d, t) = ((derived >> sh) & 0xFF, (tuned >> sh) & 0xFF);
            assert!((d as i32 - t as i32).abs() <= 6, "channel drift {d:#X} vs {t:#X}");
        }
    }

    #[test]
    fn with_accent_keeps_default_verbatim_and_derives_the_rest() {
        // Default orange: both modes return the tuned theme byte-for-byte.
        assert_eq!(Theme::dark().with_accent(accents::ORANGE, false), Theme::dark());
        assert_eq!(Theme::light().with_accent(accents::ORANGE, true), Theme::light());
        // Every offered accent produces a valid, distinct family in both modes.
        for light in [false, true] {
            let base = if light { Theme::light() } else { Theme::dark() };
            let mut seen = std::collections::HashSet::new();
            for a in accents::ALL {
                let t = base.with_accent(a, light);
                assert!(t.accent <= 0x00FF_FFFF, "accent {a:#X} out of range");
                assert!(t.accent_hover <= 0x00FF_FFFF);
                assert!(t.accent_wash <= 0x00FF_FFFF);
                assert!(seen.insert(t.accent), "accent families must stay distinct");
                // On-accent text polarity follows the final accent's luminance.
                let expect = if luminance(t.accent) > 0.55 { 0x201409 } else { 0xFFFFFF };
                assert_eq!(t.on_accent, expect, "on-accent polarity for {a:#X}");
            }
        }
    }

    #[test]
    fn dark_and_light_themes_differ_sensibly() {
        let d = Theme::dark();
        let l = Theme::light();
        assert_ne!(d.window, l.window);
        // The sheet is the "paper" — the brightest surface in both themes; the window frame
        // sits darker (dark) or gray-behind-white (light).
        assert!(d.window < d.sheet, "dark window must be darker than sheet");
        assert!(l.window < l.sheet, "light window frame must be darker than the white sheet");
        // Text polarity flips.
        assert!(d.text > d.text_disabled, "dark body brighter than disabled");
        assert!(l.text < l.text_disabled, "light body darker than disabled");
    }

    #[test]
    fn all_tokens_are_valid_rgb() {
        for t in [Theme::dark(), Theme::light()] {
            for c in [
                t.window, t.sheet, t.card, t.overlay, t.scrim, t.text, t.text_secondary,
                t.text_tertiary, t.text_disabled, t.line, t.line_strong, t.accent, t.accent_hover,
                t.accent_wash, t.wash, t.wash_strong, t.on_accent, t.danger, t.danger_surface,
            ] {
                assert!(c <= 0x00FF_FFFF, "token {c:#X} out of RGB range");
            }
        }
    }

    #[test]
    fn scale_invariants() {
        // Heights descend; density ascends.
        assert!(heights::CTRL_LG > heights::CTRL_MD);
        assert!(heights::CTRL_MD > heights::CTRL_SM);
        assert!(heights::CTRL_SM > heights::CTRL_XS);
        assert!(density::COMPACT < density::TIGHT);
        assert!(density::TIGHT < density::BASE);
        assert!(density::BASE < density::COMFORTABLE);
        assert!(radii::R4 < radii::R8 && radii::R8 < radii::R12 && radii::R12 < radii::FULL);
        // Spacing is a multiple of 2 everywhere.
        for s in [
            spacing::S2, spacing::S4, spacing::S8, spacing::S12, spacing::S16, spacing::S20,
            spacing::S24, spacing::S32,
        ] {
            assert!((s % 2.0).abs() < f32::EPSILON, "{s} not a multiple of 2");
        }
    }
}
