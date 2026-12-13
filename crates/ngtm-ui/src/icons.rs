//! Hand-drawn glyph geometry (design-language.md §4) — clean-room by construction: we draw
//! the paths ourselves on a 16px optical grid, 1px stroke weight. gpui 0.3 has no fluent
//! `svg()` helper; the primitive is `canvas` + `window.paint_path` (the pattern gpui's own
//! painting examples use). Monochrome glyphs — the color is passed per use, never baked in.
//!
//! Filled forms are the exception, not the rule: [`IconName::Run`] (play triangle) and
//! [`IconName::Startup`] (bolt) read better as fills at 16px; everything else is 1px stroke.

use gpui::{
    canvas, point, px, rgb, Bounds, IntoElement, Path, PathBuilder, Pixels, Styled, Window,
};

/// Semantic icon names — one per nav section / toolbar action that needs a glyph.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconName {
    /// Processes page: three list rows.
    Processes,
    /// Performance page: line-chart zigzag.
    Performance,
    /// Startup page: bolt (filled).
    Startup,
    /// Services page: ring + radial teeth (gear).
    Services,
    /// Details page: info circle.
    Details,
    /// Users page: person bust.
    Users,
    /// Ports page: connection hub — center node with three radiating links (sockets).
    Ports,
    /// Run new task: play triangle (filled).
    Run,
    /// End task: X.
    EndTask,
    /// Generic app window — the default glyph for rows whose exe icon isn't
    /// extractable (protected/system processes), so every row shows an icon
    /// (owner ask 2026-12-11).
    GenericApp,
    /// Nav rail toggle (collapsible sidebar, owner ask 2026-12-11): three stacked bars —
    /// the same affordance Task Manager uses for its nav.
    NavToggle,
}

impl IconName {
    /// Every glyph in the set — the builder test walks this list.
    pub const ALL: [IconName; 11] = [
        IconName::Processes,
        IconName::Performance,
        IconName::Ports,
        IconName::Startup,
        IconName::Services,
        IconName::Details,
        IconName::Users,
        IconName::Run,
        IconName::EndTask,
        IconName::GenericApp,
        IconName::NavToggle,
    ];
}

/// Build one glyph: a 16×16 grid scaled by `size / 16`, offset by `(ox, oy)` (the element's
/// origin in window coordinates — paths are built in place, no post-transform needed).
/// Returns `None` only if the path fails to tessellate (it never does for these forms; the
/// caller then paints nothing rather than panicking — R6 spirit).
pub fn build_path(name: IconName, size: f32, ox: f32, oy: f32) -> Option<Path> {
    let s = size / 16.0;
    let p = |x: f32, y: f32| point(px(x * s + ox), px(y * s + oy));
    let mut b = match name {
        IconName::Run | IconName::Startup => PathBuilder::fill(),
        _ => PathBuilder::stroke(px(1.0)),
    };
    match name {
        IconName::Processes => {
            // Three list rows.
            for y in [4.0f32, 8.0, 12.0] {
                b.move_to(p(2.5, y));
                b.line_to(p(13.5, y));
            }
        }
        IconName::Performance => {
            // Line-chart zigzag.
            b.move_to(p(2.0, 12.5));
            b.line_to(p(6.0, 7.0));
            b.line_to(p(9.0, 9.5));
            b.line_to(p(14.0, 3.5));
        }
        IconName::Startup => {
            // Filled bolt.
            let pts = [
                p(9.0, 1.0),
                p(3.5, 9.5),
                p(7.0, 9.5),
                p(6.0, 15.0),
                p(12.5, 6.0),
                p(9.0, 6.0),
            ];
            b.add_polygon(&pts, true);
        }
        IconName::Services => {
            // Gear: ring (two half arcs) + 8 radial teeth.
            circle_arcs(&mut b, &p, 8.0, 8.0, 4.2);
            for deg in [0f32, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0] {
                let rad = deg.to_radians();
                let (cos, sin) = (rad.cos(), rad.sin());
                b.move_to(p(8.0 + 5.8 * cos, 8.0 + 5.8 * sin));
                b.line_to(p(8.0 + 7.4 * cos, 8.0 + 7.4 * sin));
            }
        }
        IconName::Details => {
            // Info circle: ring + stem + dot.
            circle_arcs(&mut b, &p, 8.0, 8.0, 6.0);
            b.move_to(p(8.0, 7.5));
            b.line_to(p(8.0, 11.5));
            circle_arcs(&mut b, &p, 8.0, 4.8, 0.9);
        }
        IconName::Users => {
            // Person bust: head ring + shoulder curve.
            circle_arcs(&mut b, &p, 8.0, 5.2, 2.6);
            b.move_to(p(3.2, 13.8));
            b.cubic_bezier_to(p(12.8, 13.8), p(4.5, 10.3), p(11.5, 10.3));
        }
        IconName::Ports => {
            // Connection hub: center ring + three radiating spokes with endpoint nodes.
            circle_arcs(&mut b, &p, 8.0, 8.0, 2.0);
            for deg in [210f32, 330.0, 90.0] {
                let rad = deg.to_radians();
                let (cos, sin) = (rad.cos(), rad.sin());
                b.move_to(p(8.0 + 2.6 * cos, 8.0 + 2.6 * sin));
                b.line_to(p(8.0 + 6.0 * cos, 8.0 + 6.0 * sin));
                circle_arcs(&mut b, &p, 8.0 + 6.8 * cos, 8.0 + 6.8 * sin, 1.0);
            }
        }
        IconName::Run => {
            // Filled play triangle.
            let pts = [p(5.5, 3.5), p(12.5, 8.0), p(5.5, 12.5)];
            b.add_polygon(&pts, true);
        }
        IconName::EndTask => {
            // X.
            b.move_to(p(4.5, 4.5));
            b.line_to(p(11.5, 11.5));
            b.move_to(p(11.5, 4.5));
            b.line_to(p(4.5, 11.5));
        }
        IconName::GenericApp => {
            // Generic app window: frame + title-bar divider.
            b.move_to(p(2.5, 3.5));
            b.line_to(p(13.5, 3.5));
            b.line_to(p(13.5, 12.5));
            b.line_to(p(2.5, 12.5));
            b.line_to(p(2.5, 3.5));
            b.move_to(p(2.5, 6.5));
            b.line_to(p(13.5, 6.5));
        }
        IconName::NavToggle => {
            // Three stacked bars (hamburger) — the nav-rail toggle affordance.
            for y in [4.0f32, 8.0, 12.0] {
                b.move_to(p(2.5, y));
                b.line_to(p(13.5, y));
            }
        }
    }
    b.build().ok()
}

/// A full circle as two SVG-style half arcs (sweep=1 = clockwise in screen coords: first
/// half goes under, second comes back over). Shared by gear ring / info ring / head.
fn circle_arcs<F>(b: &mut PathBuilder, p: F, cx: f32, cy: f32, r: f32)
where
    F: Fn(f32, f32) -> gpui::Point<Pixels>,
{
    let radii = point(px(r), px(r));
    b.move_to(p(cx + r, cy));
    b.arc_to(radii, px(0.0), false, true, p(cx - r, cy));
    b.arc_to(radii, px(0.0), false, true, p(cx + r, cy));
}

/// The icon element: a `size`×`size` canvas painting the glyph in `color` (a `0xRRGGBB`
/// token value). Fixed-size and shrink-proof (taffy rule: explicit px that must not move
/// gets `flex_shrink_0`).
pub fn icon(name: IconName, size: f32, color: u32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            if let Some(path) = build_path(
                name,
                size,
                bounds.origin.x.as_f32(),
                bounds.origin.y.as_f32(),
            ) {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .w(px(size))
    .h(px(size))
    .flex_shrink_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_builds_at_common_sizes() {
        for name in IconName::ALL {
            for size in [12.0f32, 16.0, 20.0, 24.0] {
                assert!(
                    build_path(name, size, 0.0, 0.0).is_some(),
                    "{name:?} failed to build at {size}px"
                );
            }
        }
    }

    #[test]
    fn offset_translates_the_geometry() {
        // Same glyph at two origins must produce different paths (the offset is baked in,
        // not applied post-hoc — a regression here would paint every icon at 0,0).
        // gpui::Path derives Debug but not PartialEq — compare the derived rendering.
        let a = build_path(IconName::EndTask, 16.0, 0.0, 0.0).expect("build");
        let b = build_path(IconName::EndTask, 16.0, 100.0, 50.0).expect("build");
        assert_ne!(
            format!("{a:?}"),
            format!("{b:?}"),
            "offset must shift the built path"
        );
    }

    #[test]
    fn glyphs_have_real_geometry() {
        // Every glyph must contribute curves — an empty path would mean a match arm
        // silently did nothing (the builder would still "succeed").
        for name in IconName::ALL {
            let path = build_path(name, 16.0, 0.0, 0.0).expect("build");
            let dbg = format!("{path:?}");
            assert!(
                !dbg.contains("curves: []"),
                "{name:?} produced an empty path: {dbg}"
            );
        }
    }
}