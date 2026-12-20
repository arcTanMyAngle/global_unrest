//! Marker glyphs: the *shape* channel of the marker encoding.
//!
//! Markers carry two independent channels. Fill **color** stays the
//! [`core_types::EventKind`] palette (unchanged since M1); **shape** encodes
//! which live source reported the record. Before this, a Bluesky and a
//! Telegram observation were pixel-identical violet diamonds — both are
//! `NewsAttention` — so no screenshot could attribute a marker to its feed,
//! the gap every GUI verification round has had to close with a database
//! query instead (docs/VISUALIZATION.md V3 item 8).
//!
//! The unit corner sets are **equal-area on purpose**: marker size encodes
//! severity, so a triangle and a diamond at the same severity must read as the
//! same size. Sizing by half-extent instead would make shape leak into the
//! size channel and quietly corrupt the severity reading.

use core_types::SourceId;

/// Every glyph below is normalized to an area of 2 — the area of the original
/// half-extent-1 diamond, so marker sizing is unchanged by the shape channel.
/// `every_glyph_has_the_same_area` pins it.
///
/// Half-side of an equal-area square: `(2s)^2 = 2`, so `s = 1/sqrt(2)`.
const SQ: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Circumradius of an equal-area equilateral triangle:
/// `(3*sqrt(3)/4) * R^2 = 2`.
const TRI_R: f32 = 1.240_807;
/// `TRI_R * cos(30°)` and `TRI_R * sin(30°)` — the two base vertices.
const TRI_X: f32 = 1.074_57;
const TRI_Y: f32 = 0.620_403;

/// Circumradius of an equal-area regular pentagon: its area is
/// `(5/2) R^2 sin(72°)`, so `R = sqrt(2A / (5 sin 72°))` for area A = 2.
const PENT_R: f32 = 0.917_153;
/// `PENT_R * sin(72°)` and `PENT_R * cos(72°)` — the upper-side vertices.
const PENT_X1: f32 = 0.872_264;
const PENT_Y1: f32 = 0.283_416;
/// `PENT_R * sin(36°)` and `PENT_R * cos(36°)` — the lower vertices.
const PENT_X2: f32 = 0.539_089;
const PENT_Y2: f32 = 0.741_992;

/// Circumradius of an equal-area regular hexagon: its area is
/// `(3*sqrt(3)/2) R^2`, so `R = sqrt(4 / (3*sqrt(3)))` for area 2.
const HEX_R: f32 = 0.877383;
/// `HEX_R / 2` and `HEX_R * cos(30°)` — the flat-top corner offsets.
const HEX_X: f32 = 0.438691;
const HEX_Y: f32 = 0.759836;

/// Marker outline shape, one per live source that can produce point markers.
///
/// Sources that are structurally region-only (NOAA, IODA — Admin1/Country
/// precision, never City/Exact) have no glyph of their own: they can never
/// reach the marker layer under the precision rendering contract. They map to
/// [`MarkerGlyph::Diamond`] only so the mapping is total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerGlyph {
    /// Curated event data (ACLED).
    Diamond,
    /// Machine-coded news events (GDELT Events).
    Square,
    /// Bluesky aggregate chatter.
    TriangleUp,
    /// Telegram aggregate chatter.
    TriangleDown,
    /// Curated conflict events (UCDP GED) — same family as ACLED's diamond,
    /// so a distinct shape the legend can tell apart.
    Pentagon,
    /// City police-recorded crime counts (open city portals).
    Hexagon,
}

impl MarkerGlyph {
    pub fn for_source(source: SourceId) -> Self {
        match source {
            SourceId::Acled => Self::Diamond,
            SourceId::Gdelt => Self::Square,
            SourceId::Bluesky => Self::TriangleUp,
            SourceId::Telegram => Self::TriangleDown,
            SourceId::Ucdp => Self::Pentagon,
            SourceId::CityCrime => Self::Hexagon,
            // Region-only sources (and fixtures, which never enter the desktop
            // runtime) never render as points; see the type-level note.
            SourceId::Noaa | SourceId::Ioda | SourceId::Wikipedia | SourceId::Fixtures => {
                Self::Diamond
            }
        }
    }

    /// Corner offsets in glyph-local units, y **screen-down**, wound
    /// consistently so a triangle fan from vertex 0 is valid (every glyph
    /// is convex).
    pub fn unit_corners(self) -> &'static [[f32; 2]] {
        match self {
            Self::Diamond => &[[0.0, -1.0], [1.0, 0.0], [0.0, 1.0], [-1.0, 0.0]],
            Self::Square => &[[-SQ, -SQ], [SQ, -SQ], [SQ, SQ], [-SQ, SQ]],
            Self::TriangleUp => &[[0.0, -TRI_R], [TRI_X, TRI_Y], [-TRI_X, TRI_Y]],
            Self::TriangleDown => &[[0.0, TRI_R], [-TRI_X, -TRI_Y], [TRI_X, -TRI_Y]],
            Self::Pentagon => &[
                [0.0, -PENT_R],
                [PENT_X1, -PENT_Y1],
                [PENT_X2, PENT_Y2],
                [-PENT_X2, PENT_Y2],
                [-PENT_X1, -PENT_Y1],
            ],
            // Flat-top, so it never reads as a diamond at marker size.
            Self::Hexagon => &[
                [-HEX_X, -HEX_Y],
                [HEX_X, -HEX_Y],
                [HEX_R, 0.0],
                [HEX_X, HEX_Y],
                [-HEX_X, HEX_Y],
                [-HEX_R, 0.0],
            ],
        }
    }

    /// Which feed this shape stands for, for the legend.
    pub fn source_label(self) -> &'static str {
        match self {
            Self::Diamond => "ACLED (curated conflict/protest events)",
            Self::Square => "GDELT (machine-coded news events)",
            Self::TriangleUp => "Bluesky (aggregate chatter)",
            Self::TriangleDown => "Telegram (aggregate chatter)",
            Self::Pentagon => "UCDP GED (curated conflict events)",
            Self::Hexagon => "City crime (police-recorded daily counts)",
        }
    }

    /// Every glyph, in legend order.
    pub const ALL: [Self; 6] = [
        Self::Diamond,
        Self::Square,
        Self::TriangleUp,
        Self::TriangleDown,
        Self::Pentagon,
        Self::Hexagon,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The area every glyph is normalized to; see the constants above.
    const UNIT_AREA: f32 = 2.0;

    fn shoelace(corners: &[[f32; 2]]) -> f32 {
        let n = corners.len();
        let mut sum = 0.0;
        for i in 0..n {
            let (a, b) = (corners[i], corners[(i + 1) % n]);
            sum += a[0] * b[1] - b[0] * a[1];
        }
        (sum / 2.0).abs()
    }

    /// Size is the severity channel. If shapes had different areas, severity
    /// would be unreadable across sources.
    #[test]
    fn every_glyph_has_the_same_area() {
        for g in MarkerGlyph::ALL {
            let a = shoelace(g.unit_corners());
            assert!(
                (a - UNIT_AREA).abs() < 1e-4,
                "{g:?} area {a} != {UNIT_AREA}"
            );
        }
    }

    #[test]
    fn corners_are_convex_and_fannable() {
        for g in MarkerGlyph::ALL {
            let c = g.unit_corners();
            assert!(c.len() >= 3, "{g:?} needs at least a triangle");
            let n = c.len();
            // Every cross product of consecutive edges must share one sign.
            let mut signs = c.iter().enumerate().map(|(i, _)| {
                let (p, q, r) = (c[i], c[(i + 1) % n], c[(i + 2) % n]);
                let (ux, uy) = (q[0] - p[0], q[1] - p[1]);
                let (vx, vy) = (r[0] - q[0], r[1] - q[1]);
                (ux * vy - uy * vx).signum()
            });
            let first = signs.next().unwrap();
            assert!(signs.all(|s| s == first), "{g:?} is not convex");
        }
    }

    #[test]
    fn the_two_chatter_sources_get_different_shapes() {
        // The whole point of the shape channel: a screenshot must be able to
        // tell these two apart, and neither may collide with an event source.
        let bs = MarkerGlyph::for_source(SourceId::Bluesky);
        let tg = MarkerGlyph::for_source(SourceId::Telegram);
        assert_ne!(bs, tg);
        for other in [
            SourceId::Acled,
            SourceId::Gdelt,
            SourceId::Ucdp,
            SourceId::CityCrime,
        ] {
            let o = MarkerGlyph::for_source(other);
            assert_ne!(o, bs);
            assert_ne!(o, tg);
        }
    }

    #[test]
    fn the_two_curated_conflict_sources_get_different_shapes() {
        // ACLED and UCDP are the same family; their shapes must still be
        // tellable apart in a screenshot.
        assert_ne!(
            MarkerGlyph::for_source(SourceId::Acled),
            MarkerGlyph::for_source(SourceId::Ucdp)
        );
    }

    #[test]
    fn every_point_source_gets_its_own_shape() {
        let point_sources = [
            SourceId::Acled,
            SourceId::Gdelt,
            SourceId::Bluesky,
            SourceId::Telegram,
            SourceId::Ucdp,
            SourceId::CityCrime,
        ];
        for (i, a) in point_sources.iter().enumerate() {
            for b in &point_sources[i + 1..] {
                assert_ne!(
                    MarkerGlyph::for_source(*a),
                    MarkerGlyph::for_source(*b),
                    "{a:?} and {b:?} share a shape"
                );
            }
        }
    }
}
