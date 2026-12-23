//! Event marker layer: batched screen-space convex polygons, one mesh for
//! all points — never thousands of individual `Shape::Circle`s.
//!
//! Callers must only feed City/Exact-precision records (the precision
//! rendering contract is enforced upstream in the storage query).
//!
//! Color encodes [`EventKind`], shape encodes the reporting source — see
//! [`crate::MarkerGlyph`].
//!
//! The mesh holds only the markers inside the painter's clip rect, found
//! through a lon/lat bucket index built once per marker set, so a pan or zoom
//! frame rebuilds what is on screen rather than every point. Hover hit tests
//! use the same index.

use std::sync::Arc;

use core_types::EventKind;
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Painter, Pos2, Rect, Shape};
use geo_utils::Affine;

use crate::marker_grid::MarkerGrid;
use crate::{MapStyle, MarkerGlyph, MeshCache, affine_key, visible_world_offsets};

#[derive(Debug, Clone)]
pub struct MarkerInput {
    pub lon: f64,
    pub lat: f64,
    pub kind: EventKind,
    /// 0..1; scales marker size a little (e.g. from article count). Used as
    /// the sizing driver only when `severity` is `None`.
    pub weight: f32,
    /// 0..1 when the source provides one; takes priority over `weight` for
    /// sizing so e.g. a high-fatality ACLED battle reads larger than a
    /// 0-fatality protest. `None` falls back to `weight`.
    pub severity: Option<f32>,
    /// Opacity multiplier in [0, 1] — recency fade during playback (1.0 =
    /// full opacity, the value outside playback so pausing shows full
    /// detail).
    pub alpha: f32,
    /// Outline shape, derived from the record's live source. The second
    /// encoding channel alongside the kind-colored fill.
    pub glyph: MarkerGlyph,
    /// Index back into the caller's point list (for hover/click lookups).
    pub source_index: usize,
    /// A science & tech news record: filled with `MapStyle::marker_science`
    /// instead of the kind's colour.
    pub science_tech: bool,
}

pub struct MarkerLayer {
    points: Vec<MarkerInput>,
    grid: MarkerGrid,
    cache: MeshCache,
}

const BASE_HALF_PX: f32 = 2.5;
const MAX_EXTRA_PX: f32 = 3.0;
/// Culling margin: the largest glyph half-extent plus a pixel, so a marker
/// whose centre sits just off the edge still draws its visible part.
const CULL_MARGIN_PX: f32 = BASE_HALF_PX + MAX_EXTRA_PX + 1.0;

/// Screen half-extent for a marker whose sizing driver (severity, else
/// weight) is `size_t`. Public so the legend can draw its severity ramp at the
/// exact sizes the map uses instead of guessing at them.
pub fn marker_half_px(size_t: f32) -> f32 {
    BASE_HALF_PX + MAX_EXTRA_PX * size_t.clamp(0.0, 1.0)
}

impl MarkerLayer {
    pub fn new(points: Vec<MarkerInput>) -> Self {
        let grid = MarkerGrid::new(points.iter().map(|p| (p.lon, p.lat)));
        Self {
            points,
            grid,
            cache: MeshCache::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn paint(&mut self, painter: &Painter, aff: &Affine, screen_w: f32, style: &MapStyle) {
        if self.points.is_empty() {
            return;
        }
        let offsets = visible_world_offsets(aff, screen_w);
        let clip = painter.clip_rect();
        let mut key = affine_key(aff);
        key ^= offsets.len() as u64;
        for v in [clip.min.x, clip.min.y, clip.max.x, clip.max.y] {
            key = (key ^ u64::from(v.to_bits())).wrapping_mul(0x0000_0100_0000_01b3);
        }
        let (points, grid) = (&self.points, &self.grid);
        let meshes = self.cache.get_or_build(key, || {
            offsets
                .iter()
                .map(|&off| {
                    let visible = visible_indices(points, grid, aff, off, clip);
                    build_mesh(
                        visible.iter().map(|&i| &points[i as usize]),
                        aff,
                        off,
                        style,
                    )
                })
                .collect()
        });
        for mesh in meshes {
            painter.add(Shape::mesh(Arc::clone(mesh)));
        }
    }

    /// Nearest marker within `radius_px` of a screen position, if any; on a
    /// tie the earlier point wins. Only the index buckets around `pos` are
    /// searched, so a hover costs the same at 100 points or 100k.
    pub fn hit_test(
        &self,
        aff: &Affine,
        screen_w: f32,
        pos: Pos2,
        radius_px: f32,
    ) -> Option<&MarkerInput> {
        let mut best: Option<(f32, usize)> = None;
        let r = f64::from(radius_px);
        for offset in visible_world_offsets(aff, screen_w) {
            let (lon, lat) = unproject(aff, pos.x, pos.y, offset);
            let (rlon, rlat) = (r / aff.a.abs(), r / aff.c.abs());
            let lon_box = (lon - rlon, lon + rlon);
            let lat_box = (lat - rlat, lat + rlat);
            self.grid.for_each_candidate(lon_box, lat_box, |i| {
                let p = &self.points[i];
                let (x, y) = aff.apply(p.lon + offset, p.lat);
                let d2 = (x - pos.x).powi(2) + (y - pos.y).powi(2);
                let better = best.is_none_or(|(bd2, bi)| d2 < bd2 || (d2 == bd2 && i < bi));
                if d2 <= radius_px * radius_px && better {
                    best = Some((d2, i));
                }
            });
        }
        best.map(|(_, i)| &self.points[i])
    }
}

/// Lon/lat of a screen position in the world copy shifted by `lon_offset`.
fn unproject(aff: &Affine, x: f32, y: f32, lon_offset: f64) -> (f64, f64) {
    (
        (f64::from(x) - aff.b) / aff.a - lon_offset,
        (f64::from(y) - aff.d) / aff.c,
    )
}

/// Indices, in input order, of the points whose marker can touch `clip` in
/// the world copy at `lon_offset`. Input order is the paint order, so
/// culling never changes which overlapping marker is on top.
fn visible_indices(
    points: &[MarkerInput],
    grid: &MarkerGrid,
    aff: &Affine,
    lon_offset: f64,
    clip: Rect,
) -> Vec<u32> {
    let m = CULL_MARGIN_PX;
    let (lon_a, lat_a) = unproject(aff, clip.min.x - m, clip.min.y - m, lon_offset);
    let (lon_b, lat_b) = unproject(aff, clip.max.x + m, clip.max.y + m, lon_offset);
    let lon = (lon_a.min(lon_b), lon_a.max(lon_b));
    let lat = (lat_a.min(lat_b), lat_a.max(lat_b));
    let inside =
        |p: &MarkerInput| (lon.0..=lon.1).contains(&p.lon) && (lat.0..=lat.1).contains(&p.lat);
    // Zoomed out, most buckets are on screen: one in-order pass beats a
    // bucket walk plus a sort.
    if MarkerGrid::span(lon, lat) * 2 > MarkerGrid::bucket_count() {
        return (0..points.len() as u32)
            .filter(|&i| inside(&points[i as usize]))
            .collect();
    }
    let mut out = Vec::new();
    grid.for_each_candidate(lon, lat, |i| {
        if inside(&points[i]) {
            out.push(i as u32);
        }
    });
    out.sort_unstable();
    out
}

/// One convex glyph polygon per point, fan-triangulated from its first corner
/// and batched into a single mesh.
fn build_mesh<'a>(
    points: impl IntoIterator<Item = &'a MarkerInput>,
    aff: &Affine,
    lon_offset: f64,
    style: &MapStyle,
) -> Mesh {
    let points = points.into_iter();
    let mut mesh = Mesh::default();
    let n = points.size_hint().0;
    mesh.vertices.reserve(n * 4);
    mesh.indices.reserve(n * 6);
    for p in points {
        let (x, y) = aff.apply(p.lon + lon_offset, p.lat);
        let half = marker_half_px(p.severity.unwrap_or(p.weight));
        let color = style
            .point_color(p.kind, p.science_tech)
            .gamma_multiply(p.alpha);
        let corners = p.glyph.unit_corners();
        let base = mesh.vertices.len() as u32;
        mesh.vertices.extend(corners.iter().map(|c| Vertex {
            pos: Pos2::new(x + c[0] * half, y + c[1] * half),
            uv: WHITE_UV,
            color,
        }));
        for i in 1..corners.len() as u32 - 1 {
            mesh.indices
                .extend_from_slice(&[base, base + i, base + i + 1]);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_utils::MapViewport;

    fn layer() -> MarkerLayer {
        MarkerLayer::new(vec![
            MarkerInput {
                lon: 2.35,
                lat: 48.85,
                kind: EventKind::Protest,
                weight: 0.5,
                severity: None,
                alpha: 1.0,
                glyph: MarkerGlyph::Diamond,
                source_index: 0,
                science_tech: false,
            },
            MarkerInput {
                lon: 36.82,
                lat: -1.29,
                kind: EventKind::Conflict,
                weight: 1.0,
                severity: None,
                alpha: 1.0,
                glyph: MarkerGlyph::Diamond,
                source_index: 1,
                science_tech: false,
            },
        ])
    }

    #[test]
    fn builds_one_quad_per_point() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let mesh = build_mesh(&layer().points, &vp.affine(), 0.0, &MapStyle::default());
        assert_eq!(mesh.vertices.len(), 8);
        assert_eq!(mesh.indices.len(), 12);
    }

    /// A 3-corner glyph must fan into exactly one triangle — the loop bound
    /// off by one here would either drop the glyph or index out of the mesh.
    #[test]
    fn triangle_glyphs_emit_one_triangle_and_stay_in_bounds() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let points = vec![
            MarkerInput {
                glyph: MarkerGlyph::TriangleUp,
                ..layer().points[0].clone()
            },
            MarkerInput {
                glyph: MarkerGlyph::TriangleDown,
                ..layer().points[1].clone()
            },
        ];
        let mesh = build_mesh(&points, &vp.affine(), 0.0, &MapStyle::default());
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.indices.len(), 6);
        assert!(
            mesh.indices
                .iter()
                .all(|&i| (i as usize) < mesh.vertices.len())
        );
    }

    /// Two sources whose markers share a kind (both chatter feeds are
    /// `NewsAttention`) must still differ geometrically — that difference is
    /// the only thing a screenshot can use to tell them apart.
    #[test]
    fn different_glyphs_produce_different_geometry_at_the_same_point() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let style = MapStyle::default();
        let at = |glyph| {
            vec![MarkerInput {
                lon: 0.0,
                lat: 0.0,
                kind: EventKind::NewsAttention,
                weight: 0.5,
                severity: None,
                alpha: 1.0,
                glyph,
                source_index: 0,
                science_tech: false,
            }]
        };
        let up = build_mesh(&at(MarkerGlyph::TriangleUp), &vp.affine(), 0.0, &style);
        let down = build_mesh(&at(MarkerGlyph::TriangleDown), &vp.affine(), 0.0, &style);
        let ys = |m: &Mesh| m.vertices.iter().map(|v| v.pos.y).collect::<Vec<_>>();
        assert_ne!(ys(&up), ys(&down));
        // ...while the color channel still says only "news attention".
        assert_eq!(up.vertices[0].color, down.vertices[0].color);
    }

    #[test]
    fn severity_overrides_weight_for_sizing_when_present() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let aff = vp.affine();
        let style = MapStyle::default();
        let low_weight_high_severity = vec![MarkerInput {
            lon: 0.0,
            lat: 0.0,
            kind: EventKind::Conflict,
            weight: 0.0, // would be near-base size without severity
            severity: Some(1.0),
            alpha: 1.0,
            glyph: MarkerGlyph::Diamond,
            source_index: 0,
            science_tech: false,
        }];
        let base_size_no_severity = vec![MarkerInput {
            lon: 0.0,
            lat: 0.0,
            kind: EventKind::Conflict,
            weight: 0.0,
            severity: None,
            alpha: 1.0,
            glyph: MarkerGlyph::Diamond,
            source_index: 0,
            science_tech: false,
        }];
        let big = build_mesh(&low_weight_high_severity, &aff, 0.0, &style);
        let small = build_mesh(&base_size_no_severity, &aff, 0.0, &style);
        // Half-extent is (vertex.x - center.x) on the +x vertex (index 1).
        let half_big = big.vertices[1].pos.x - big.vertices[3].pos.x;
        let half_small = small.vertices[1].pos.x - small.vertices[3].pos.x;
        assert!(
            half_big > half_small,
            "severity 1.0 must render larger than weight 0.0 with no severity"
        );
    }

    #[test]
    fn alpha_fades_marker_opacity() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let aff = vp.affine();
        let style = MapStyle::default();
        let faded = vec![MarkerInput {
            lon: 0.0,
            lat: 0.0,
            kind: EventKind::Conflict,
            weight: 0.5,
            severity: None,
            alpha: 0.35,
            glyph: MarkerGlyph::Diamond,
            source_index: 0,
            science_tech: false,
        }];
        let full = vec![MarkerInput {
            alpha: 1.0,
            ..faded[0].clone()
        }];
        let faded_mesh = build_mesh(&faded, &aff, 0.0, &style);
        let full_mesh = build_mesh(&full, &aff, 0.0, &style);
        assert!(
            faded_mesh.vertices[0].color.a() < full_mesh.vertices[0].color.a(),
            "a faded marker must be more transparent than a full-opacity one"
        );
    }

    #[test]
    fn hit_test_finds_nearest_and_respects_radius() {
        let vp = MapViewport::fit_world(1000.0, 500.0);
        let aff = vp.affine();
        let l = layer();
        let (x, y) = aff.apply(2.35, 48.85);
        let hit = l
            .hit_test(&aff, 1000.0, Pos2::new(x + 2.0, y), 6.0)
            .unwrap();
        assert_eq!(hit.source_index, 0);
        assert!(
            l.hit_test(&aff, 1000.0, Pos2::new(x + 50.0, y), 6.0)
                .is_none()
        );
    }

    /// Deterministic scatter over the whole globe, with every glyph.
    fn scatter(n: usize) -> Vec<MarkerInput> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..n)
            .map(|i| MarkerInput {
                lon: next() * 360.0 - 180.0,
                lat: next() * 170.0 - 85.0,
                kind: EventKind::Protest,
                weight: 0.5,
                severity: None,
                alpha: 1.0,
                glyph: MarkerGlyph::ALL[i % MarkerGlyph::ALL.len()],
                source_index: i,
                science_tech: false,
            })
            .collect()
    }

    /// Zoomed in, the mesh holds exactly the markers that can touch the
    /// clip rect, in input order; zoomed out it holds them all.
    #[test]
    fn culling_keeps_exactly_the_on_screen_markers_in_paint_order() {
        let points = scatter(5_000);
        let l = MarkerLayer::new(points.clone());
        let clip = Rect::from_min_size(Pos2::new(40.0, 30.0), egui::vec2(800.0, 500.0));
        let mut zoomed = MapViewport::fit_world(800.0, 500.0);
        zoomed.center_lon = 30.0;
        zoomed.center_lat = 10.0;
        zoomed.deg_per_px = 0.05;
        let mut aff = zoomed.affine();
        aff.b += 40.0;
        aff.d += 30.0;
        let m = CULL_MARGIN_PX;
        let on_screen: Vec<u32> = points
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let (x, y) = aff.apply(p.lon, p.lat);
                x >= clip.min.x - m - 0.01
                    && x <= clip.max.x + m + 0.01
                    && y >= clip.min.y - m - 0.01
                    && y <= clip.max.y + m + 0.01
            })
            .map(|(i, _)| i as u32)
            .collect();
        let got = visible_indices(&l.points, &l.grid, &aff, 0.0, clip);
        assert!(
            !got.is_empty() && got.len() < points.len() / 10,
            "{}",
            got.len()
        );
        assert_eq!(got, on_screen);

        let world = MapViewport::fit_world(800.0, 500.0).affine();
        let all = visible_indices(&l.points, &l.grid, &world, 0.0, Rect::EVERYTHING);
        assert_eq!(all.len(), points.len());
    }

    /// The bucket-index hit test must agree with a brute-force nearest scan.
    #[test]
    fn grid_hit_test_matches_linear_scan() {
        let points = scatter(20_000);
        let l = MarkerLayer::new(points.clone());
        let mut vp = MapViewport::fit_world(1000.0, 500.0);
        vp.deg_per_px = 0.05;
        vp.center_lon = 170.0; // near the antimeridian: two world copies
        let aff = vp.affine();
        for k in 0..200 {
            let pos = Pos2::new((k * 37 % 1000) as f32, (k * 53 % 500) as f32);
            let mut best: Option<(f32, usize)> = None;
            for offset in visible_world_offsets(&aff, 1000.0) {
                for (i, p) in points.iter().enumerate() {
                    let (x, y) = aff.apply(p.lon + offset, p.lat);
                    let d2 = (x - pos.x).powi(2) + (y - pos.y).powi(2);
                    if d2 <= 36.0 && best.is_none_or(|(bd2, _)| d2 < bd2) {
                        best = Some((d2, i));
                    }
                }
            }
            let got = l.hit_test(&aff, 1000.0, pos, 6.0).map(|p| p.source_index);
            assert_eq!(got, best.map(|(_, i)| i), "at {pos:?}");
        }
    }

    #[test]
    fn perf_smoke_mesh_build_under_budget_for_10k_points() {
        // M1 acceptance: cached-mesh rebuild for 10k points must be cheap
        // (it happens on viewport change, not per frame). Generous budget
        // to avoid CI flakes; catches accidental per-point pathologies.
        // 12k rather than 10k so the points split evenly across all six glyphs.
        let points: Vec<MarkerInput> = (0..12_000)
            .map(|i| MarkerInput {
                lon: (i % 360) as f64 - 180.0,
                lat: ((i * 7) % 170) as f64 - 85.0,
                kind: EventKind::Protest,
                weight: 0.5,
                severity: None,
                alpha: 1.0,
                glyph: MarkerGlyph::ALL[i % MarkerGlyph::ALL.len()],
                source_index: i,
                science_tech: false,
            })
            .collect();
        let vp = MapViewport::fit_world(1600.0, 900.0);
        let start = std::time::Instant::now();
        let mesh = build_mesh(&points, &vp.affine(), 0.0, &MapStyle::default());
        let elapsed = start.elapsed();
        // 2000 points per glyph; the two quads contribute 4 vertices each,
        // the two triangles 3, the pentagon 5, and the hexagon 6, so
        // 2000 * (4 + 4 + 3 + 3 + 5 + 6).
        assert_eq!(mesh.vertices.len(), 50_000);
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "10k-point mesh build took {elapsed:?} (budget 100ms)"
        );
    }
}
