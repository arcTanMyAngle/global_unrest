//! Map rendering layers for egui: cached-mesh basemap, heatmap, markers.
//!
//! This is a **layer library**, not a wgpu engine. Geometry is tessellated
//! once into lon/lat space ([`GeoMesh`]) and converted to screen-space
//! `epaint::Mesh` with a cheap affine transform whenever the viewport
//! changes — equirectangular projection is affine in lon/lat, so pan/zoom
//! costs one mul-add per vertex and nothing re-tessellates per frame.
//! Country border strokes are the one deliberate exception (thin polylines,
//! cheap for epaint).

pub mod alerts;
pub mod basemap;
pub mod glyph;
pub mod graticule;
pub mod halo;
pub mod heatmap;
mod marker_grid;
pub mod markers;
pub mod tiles;

pub use alerts::{ALERT_MAX_CELLS, AlertLayer};
pub use basemap::BasemapLayer;
pub use glyph::MarkerGlyph;
pub use graticule::GraticuleLayer;
pub use halo::{HaloLayer, halo_repaint_interval};
pub use heatmap::HeatmapLayer;
pub use markers::{MarkerInput, MarkerLayer, marker_half_px};
pub use tiles::{
    TileId, TileLayer, TileMatrixSet, VISIBLE_TILE_CAP, VisibleTile, select_level_for_viewport,
    visible_tiles,
};

use std::sync::Arc;

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, Pos2};
use geo_utils::Affine;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("geojson: {0}")]
    Geojson(String),
    #[error("geometry: {0}")]
    Geometry(String),
}

/// Dark map style. Heat ramp is a 4-stop sequential thermal ramp (dark →
/// amber → orange → near-white) chosen to stay legible on the dark basemap
/// and to avoid red/green ambiguity.
#[derive(Debug, Clone)]
pub struct MapStyle {
    pub background: Color32,
    pub land_fill: Color32,
    pub border: Color32,
    pub border_width: f32,
    /// Border of the country under the cursor or holding the selected cell —
    /// the top of the border hierarchy (docs/VISUALIZATION.md V3 item 9).
    pub border_emphasis: Color32,
    pub graticule: Color32,
    /// Equator and prime meridian, a step brighter than the rest of the grid
    /// so the two reference lines are findable without labelling them.
    pub graticule_major: Color32,
    /// Country name labels drawn at low zoom.
    pub label_color: Color32,
    /// Wash drawn outside a selected cell so the selection reads as focus.
    /// Deliberately translucent: it must mute the surroundings, never hide
    /// data the user has not chosen to exclude.
    pub focus_dim: Color32,
    pub heat_alpha: u8,
    pub marker_protest: Color32,
    pub marker_conflict: Color32,
    pub marker_disruption: Color32,
    pub marker_other: Color32,
    /// City crime count markers (lime, distinct from protest amber).
    pub marker_crime: Color32,
    pub marker_attention: Color32,
    /// Official alerts. Deliberately close to `alert_outline` so a point and
    /// the shaded alert area it belongs to read as the same signal.
    pub marker_alert: Color32,
    /// Aggregate chatter. Its own hue because it is its own family — never the
    /// attention violet (docs/SIGNAL_MODEL.md).
    pub marker_chatter: Color32,
    /// Science & tech news (`core_types::SCIENCE_TECH_TOPIC`). Its own pink,
    /// never the attention violet: it is shown beside civic attention, not
    /// as part of it.
    pub marker_science: Color32,
    /// Spike-halo ring color — near-white/achromatic so it reads as a
    /// system overlay ("this is anomalous"), distinct from the hued kind
    /// palette and the heat ramp.
    pub halo_color: Color32,
    /// Fill opacity of the NOAA weather-alert overlay. Lower than
    /// `heat_alpha`: the alert layer sits *on top* of the heatmap and must
    /// tint it, not replace it.
    pub alert_alpha: u8,
    /// Dashed outline of an alert cell. Pale ice-blue — the light end of the
    /// alert ramp, so the outline and its fill obviously belong together.
    pub alert_outline: Color32,
    /// Translucent dark wash painted over the tile imagery layer, *under*
    /// every data layer, so photographic terrain stays context and never
    /// competes with the heat ramp or markers for the same attention
    /// (docs/BASEMAP.md §7). Only applied when tiles actually draw.
    pub tile_scrim: Color32,
}

impl Default for MapStyle {
    fn default() -> Self {
        Self {
            background: Color32::from_rgb(11, 14, 20),
            land_fill: Color32::from_rgb(30, 36, 46),
            border: Color32::from_rgb(58, 68, 82),
            border_width: 0.6,
            border_emphasis: Color32::from_rgb(150, 166, 190),
            graticule: Color32::from_rgb(38, 45, 58),
            graticule_major: Color32::from_rgb(58, 68, 84),
            label_color: Color32::from_rgb(126, 137, 156),
            focus_dim: Color32::from_rgba_unmultiplied(6, 8, 13, 130),
            heat_alpha: 110,
            marker_protest: Color32::from_rgb(255, 196, 61),
            marker_conflict: Color32::from_rgb(255, 92, 92),
            marker_disruption: Color32::from_rgb(96, 176, 255),
            marker_other: Color32::from_rgb(158, 158, 170),
            marker_crime: Color32::from_rgb(200, 214, 72),
            marker_attention: Color32::from_rgb(186, 130, 255),
            marker_alert: Color32::from_rgb(120, 208, 236),
            marker_chatter: Color32::from_rgb(104, 206, 168),
            marker_science: Color32::from_rgb(240, 110, 210),
            halo_color: Color32::from_rgb(240, 240, 250),
            alert_alpha: 80,
            alert_outline: Color32::from_rgb(176, 232, 255),
            tile_scrim: Color32::from_rgba_premultiplied(11, 14, 20, 115),
        }
    }
}

impl MapStyle {
    pub fn marker_color(&self, kind: core_types::EventKind) -> Color32 {
        use core_types::EventKind::*;
        match kind {
            Protest => self.marker_protest,
            Conflict => self.marker_conflict,
            Disruption => self.marker_disruption,
            Crime => self.marker_crime,
            NewsAttention => self.marker_attention,
            Alert => self.marker_alert,
            Chatter => self.marker_chatter,
            // Declared but not rendered as its own lane yet — see
            // docs/SIGNAL_MODEL.md.
            Measurement => self.marker_other,
            Other => self.marker_other,
        }
    }

    /// A point's fill: [`Self::marker_science`] for a science & tech news
    /// record, its kind's colour otherwise.
    pub fn point_color(&self, kind: core_types::EventKind, science_tech: bool) -> Color32 {
        if science_tech {
            self.marker_science
        } else {
            self.marker_color(kind)
        }
    }
}

/// Sequential thermal ramp for heat intensity t ∈ [0, 1].
pub fn heat_color(t: f32) -> Color32 {
    const STOPS: [(f32, [u8; 3]); 4] = [
        (0.0, [40, 32, 72]),    // deep indigo
        (0.35, [140, 62, 92]),  // plum
        (0.7, [235, 132, 52]),  // orange
        (1.0, [252, 232, 164]), // pale amber
    ];
    let t = t.clamp(0.0, 1.0);
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * f) as u8;
            return Color32::from_rgb(lerp(c0[0], c1[0]), lerp(c0[1], c1[1]), lerp(c0[2], c1[2]));
        }
    }
    Color32::from_rgb(252, 232, 164)
}

/// Diverging ramp for attention ↔ unrest divergence d ∈ [-1, 1]
/// (docs/VISUALIZATION.md V2 item 5), with a desaturated midpoint so a cell
/// with nothing to say never draws the eye.
///
/// **Negative** (events outrun attention, under-covered) runs to teal, a hue
/// used nowhere else in the app; **positive** (attention outruns events) runs
/// to the violet of `MapStyle::marker_attention`, tying the "media" end of
/// this ramp to the color attention already carries elsewhere. Neither end
/// reuses the sequential heat ramp's indigo→amber, so the two heat modes are
/// never confusable at a glance.
pub fn divergence_color(d: f32) -> Color32 {
    const STOPS: [(f32, [u8; 3]); 5] = [
        (-1.0, [34, 190, 178]), // teal — events outrun attention
        (-0.5, [40, 122, 130]),
        (0.0, [92, 96, 110]), // neutral slate
        (0.5, [136, 96, 190]),
        (1.0, [186, 130, 255]), // violet — attention outruns events
    ];
    let d = d.clamp(-1.0, 1.0);
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if d <= t1 {
            let f = if t1 > t0 { (d - t0) / (t1 - t0) } else { 0.0 };
            let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * f) as u8;
            return Color32::from_rgb(lerp(c0[0], c1[0]), lerp(c0[1], c1[1]), lerp(c0[2], c1[2]));
        }
    }
    Color32::from_rgb(186, 130, 255)
}

/// Severity tint for a NOAA/NWS weather alert, s ∈ [0, 1]
/// (docs/VISUALIZATION.md V3 item 8).
///
/// A single cool hue that only varies in lightness, anchored on the blue this
/// app already gives `EventKind::Disruption`. Weather must not read as unrest,
/// so it deliberately shares no part of the sequential heat ramp
/// (indigo→amber) or the divergence ramp (teal→violet), and it changes
/// lightness rather than hue so severity reads as intensity rather than as a
/// different category of thing.
pub fn alert_color(severity: f32) -> Color32 {
    // The dark end is a saturated navy rather than a slate-blue: slate sits
    // close enough to the divergence ramp's dark-teal shoulder to be
    // confusable (a unit test pins the separation).
    const STOPS: [(f32, [u8; 3]); 3] = [
        (0.0, [28, 58, 132]), // navy — an alert carrying no severity claim
        (0.5, [56, 130, 224]),
        (1.0, [176, 232, 255]), // pale ice
    ];
    let s = severity.clamp(0.0, 1.0);
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if s <= t1 {
            let f = if t1 > t0 { (s - t0) / (t1 - t0) } else { 0.0 };
            let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * f) as u8;
            return Color32::from_rgb(lerp(c0[0], c1[0]), lerp(c0[1], c1[1]), lerp(c0[2], c1[2]));
        }
    }
    Color32::from_rgb(176, 232, 255)
}

/// Fill for a cell the divergence layer has no comparison to make about (one
/// channel has no records there). The neutral midpoint hue, dimmed — it
/// states "nothing claimed here" without claiming balance, and without
/// inventing a third hue the eye would read as a direction.
pub const DIVERGENCE_NO_DATA_DIM: f32 = 0.35;

/// Stable key for an affine transform, used to invalidate cached meshes.
pub fn affine_key(aff: &Affine) -> u64 {
    let mut h = core_types::fnv1a64(&aff.a.to_bits().to_le_bytes());
    for v in [aff.b, aff.c, aff.d] {
        h ^= core_types::fnv1a64(&v.to_bits().to_le_bytes());
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// World-copy longitude offsets (in degrees) whose 360°-wide world strip
/// intersects the visible lon range. Lets panning across ±180° show the
/// wrapped copy. Clamped to ±2 copies as a safety valve.
pub fn visible_world_offsets(aff: &Affine, screen_w: f32) -> Vec<f64> {
    let lon_at = |x: f64| (x - aff.b) / aff.a;
    let (l0, l1) = (lon_at(0.0), lon_at(f64::from(screen_w)));
    // Shrink by an epsilon so a viewport whose edge lands exactly on ±180°
    // doesn't pull in a zero-width world copy.
    const EPS: f64 = 1e-9;
    let (lon_min, lon_max) = (l0.min(l1) + EPS, l0.max(l1) - EPS);
    let k_min = (((lon_min + 180.0) / 360.0).floor() as i32).clamp(-2, 2);
    let k_max = (((lon_max.max(lon_min) + 180.0) / 360.0).floor() as i32).clamp(-2, 2);
    (k_min..=k_max).map(|k| f64::from(k) * 360.0).collect()
}

/// Geometry tessellated once in lon/lat space. Producing a screen-space
/// mesh is one affine mul-add per vertex.
#[derive(Default, Clone)]
pub struct GeoMesh {
    /// (lon, lat) per vertex.
    pub positions: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// Per-vertex color.
    pub colors: Vec<Color32>,
}

impl GeoMesh {
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Append a triangulated polygon with a uniform color.
    pub fn push_polygon(&mut self, vertices: &[[f32; 2]], indices: &[u32], color: Color32) {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(vertices);
        self.colors
            .extend(std::iter::repeat_n(color, vertices.len()));
        self.indices.extend(indices.iter().map(|i| i + base));
    }

    /// Build the screen-space mesh for one world-copy offset (degrees).
    pub fn to_mesh(&self, aff: &Affine, lon_offset: f64) -> Mesh {
        let vertices = self
            .positions
            .iter()
            .zip(&self.colors)
            .map(|(p, &color)| {
                let (x, y) = aff.apply(f64::from(p[0]) + lon_offset, f64::from(p[1]));
                Vertex {
                    pos: Pos2::new(x, y),
                    uv: WHITE_UV,
                    color,
                }
            })
            .collect();
        Mesh {
            indices: self.indices.clone(),
            vertices,
            ..Default::default()
        }
    }
}

/// Per-layer cache of screen-space meshes, invalidated when the affine (or
/// the layer's own data version) changes.
///
/// Meshes are held behind [`Arc`] so a cached frame paints with a refcount
/// bump (`Shape::mesh(Arc::clone(m))`) rather than deep-copying every vertex
/// and index buffer into the painter each frame.
pub struct MeshCache {
    key: u64,
    meshes: Vec<Arc<Mesh>>,
}

impl Default for MeshCache {
    fn default() -> Self {
        Self {
            key: u64::MAX,
            meshes: Vec::new(),
        }
    }
}

impl MeshCache {
    /// Rebuild via `build` when `key` changed; otherwise reuse.
    pub fn get_or_build(&mut self, key: u64, build: impl FnOnce() -> Vec<Mesh>) -> &[Arc<Mesh>] {
        if self.key != key {
            self.meshes = build().into_iter().map(Arc::new).collect();
            self.key = key;
        }
        &self.meshes
    }

    pub fn invalidate(&mut self) {
        self.key = u64::MAX;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heat_color_endpoints_and_monotone_red() {
        let lo = heat_color(0.0);
        let hi = heat_color(1.0);
        assert_eq!((lo.r(), lo.g(), lo.b()), (40, 32, 72));
        assert_eq!((hi.r(), hi.g(), hi.b()), (252, 232, 164));
        // Red channel rises monotonically along the ramp.
        let mut last = 0u8;
        for i in 0..=10 {
            let c = heat_color(i as f32 / 10.0);
            assert!(c.r() >= last, "red channel must not decrease");
            last = c.r();
        }
    }

    /// Weather must not read as unrest: the alert ramp has to stay clear of
    /// both heat ramps at every point, or a severe storm looks like a spike in
    /// conflict reporting.
    #[test]
    fn alert_ramp_is_monotone_and_never_collides_with_the_heat_ramps() {
        let dist = |a: Color32, b: Color32| {
            (i32::from(a.r()) - i32::from(b.r())).abs()
                + (i32::from(a.g()) - i32::from(b.g())).abs()
                + (i32::from(a.b()) - i32::from(b.b())).abs()
        };
        let mut last = 0u8;
        for i in 0..=10 {
            let s = i as f32 / 10.0;
            let c = alert_color(s);
            assert!(c.b() >= last, "alert ramp must brighten monotonically");
            last = c.b();
            // Cool, never warm — the heat ramp's whole top half is warm.
            assert!(c.b() > c.r(), "alert tint went warm at s={s}");
            for j in 0..=10 {
                let t = j as f32 / 10.0;
                assert!(dist(c, heat_color(t)) > 60, "alert {s} ~ heat {t}");
                assert!(
                    dist(c, divergence_color(t * 2.0 - 1.0)) > 60,
                    "alert {s} ~ divergence {t}"
                );
            }
        }
    }

    #[test]
    fn geo_mesh_offsets_indices_when_appending() {
        let mut gm = GeoMesh::default();
        let quad = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let idx = [0, 1, 2, 0, 2, 3];
        gm.push_polygon(&quad, &idx, Color32::RED);
        gm.push_polygon(&quad, &idx, Color32::GREEN);
        assert_eq!(gm.vertex_count(), 8);
        assert_eq!(gm.indices.len(), 12);
        assert_eq!(gm.indices[6], 4, "second polygon indices must be offset");
        assert!(gm.indices.iter().all(|&i| (i as usize) < gm.vertex_count()));
    }

    #[test]
    fn to_mesh_applies_affine() {
        let mut gm = GeoMesh::default();
        gm.push_polygon(
            &[[10.0, 20.0], [11.0, 20.0], [11.0, 21.0]],
            &[0, 1, 2],
            Color32::WHITE,
        );
        // x = 2*lon + 100; y = -2*lat + 500.
        let aff = Affine {
            a: 2.0,
            b: 100.0,
            c: -2.0,
            d: 500.0,
        };
        let mesh = gm.to_mesh(&aff, 0.0);
        assert_eq!(mesh.vertices[0].pos, Pos2::new(120.0, 460.0));
        // World copy shifted +360°: x moves by 2*360 = 720 px.
        let wrapped = gm.to_mesh(&aff, 360.0);
        assert_eq!(wrapped.vertices[0].pos, Pos2::new(840.0, 460.0));
    }

    #[test]
    fn world_offsets_cover_antimeridian_view() {
        // 1000 px screen, 0.1°/px, centered at 179° → lon range 129°..229°.
        let vp = geo_utils::MapViewport {
            center_lon: 179.0,
            center_lat: 0.0,
            deg_per_px: 0.1,
            screen_w: 1000.0,
            screen_h: 600.0,
        };
        let offsets = visible_world_offsets(&vp.affine(), vp.screen_w);
        // Base world plus the +360 copy (for lons past 180).
        assert_eq!(offsets, vec![0.0, 360.0]);

        let centered = geo_utils::MapViewport::fit_world(1000.0, 600.0);
        assert_eq!(
            visible_world_offsets(&centered.affine(), centered.screen_w),
            vec![0.0]
        );
    }

    #[test]
    fn mesh_cache_rebuilds_only_on_key_change() {
        let mut cache = MeshCache::default();
        let mut builds = 0;
        for key in [1u64, 1, 1, 2] {
            cache.get_or_build(key, || {
                builds += 1;
                vec![Mesh::default()]
            });
        }
        assert_eq!(builds, 2);
    }

    #[test]
    fn mesh_cache_hit_shares_meshes_without_copying() {
        let mut cache = MeshCache::default();
        let first = Arc::clone(&cache.get_or_build(7, || vec![Mesh::default()])[0]);
        let shape = egui::Shape::mesh(Arc::clone(&cache.get_or_build(7, Vec::new)[0]));
        let egui::Shape::Mesh(painted) = shape else {
            panic!("expected a mesh shape");
        };
        assert!(Arc::ptr_eq(&first, &painted));
    }
}
