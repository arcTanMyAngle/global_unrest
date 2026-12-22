//! Spike halos: slowly pulsing rings at the centroid of cells whose
//! `spike_score` clears `analytics::weights::SPIKE_HALO_THRESHOLD` — "what
//! is anomalous *right now*" (docs/VISUALIZATION.md V1 item 2).
//!
//! Deliberately **not** a [`crate::GeoMesh`]/[`crate::MeshCache`] layer: the
//! cell list is small (capped by `SPIKE_HALO_MAX_CELLS`) and the pulse needs
//! to vary every frame, so this draws plain epaint circle strokes each
//! frame — the same cheap-uncached-shape precedent as the basemap's country
//! border polylines.
//!
//! The pulse is the only thing that would otherwise keep an idle window
//! repainting, and every pulse frame re-runs the whole UI, so it animates
//! only while someone is plausibly watching: the caller asks
//! [`halo_repaint_interval`] whether to schedule the next frame, and paints a
//! still ring at [`rest_radius`] when the window is unfocused, hidden, or
//! untouched for [`PULSE_IDLE_SECS`]. [`HaloLayer::paint`] returns how many
//! rings were on screen, so a map panned away from every spike asks for no
//! frames at all.

use std::time::Duration;

use egui::{Painter, Pos2, Rect, Shape, Stroke};
use geo_utils::Affine;

use crate::{MapStyle, visible_world_offsets};

const MIN_RADIUS_PX: f32 = 6.0;
const MAX_RADIUS_PX: f32 = 12.0;
const PULSE_HZ: f64 = 0.5;
const STROKE_WIDTH: f32 = 1.5;
/// Overall ring opacity. Dense clusters of full-white rings drowned the
/// markers they sit on; the ring still reads as "unusual" at this strength.
const RING_STRENGTH: f32 = 0.7;
/// Frame interval while the pulse animates. Each pulse frame repaints the
/// whole UI, so this is the app's idle frame rate while a spike is on
/// screen; at 0.5 Hz with an 8 px swing, about 6.7 fps still reads as a
/// smooth breath.
pub const PULSE_FRAME_INTERVAL: Duration = Duration::from_millis(150);

/// Seconds without pointer movement after which the pulse rests. A window
/// left focused but untouched then stops repainting entirely; moving the
/// pointer repaints on its own and restarts the pulse.
pub const PULSE_IDLE_SECS: f32 = 30.0;

pub struct HaloLayer {
    /// (lon, lat, spike_score) of each halo cell's centre, resolved once
    /// from the H3 cells `analytics::spike_halo_cells` already
    /// filtered/capped, so painting does no H3 work per frame.
    rings: Vec<(f64, f64, f32)>,
}

impl HaloLayer {
    pub fn new(cells: Vec<(u64, f32)>) -> Self {
        let rings = cells
            .into_iter()
            .filter_map(|(cell, score)| {
                let (lon, lat) = geo_utils::cell_center_lonlat(cell).ok()?;
                Some((lon, lat, score))
            })
            .collect();
        Self { rings }
    }

    pub fn is_empty(&self) -> bool {
        self.rings.is_empty()
    }

    /// Paint the rings that fall inside the painter's clip rect and return
    /// how many did. `time_secs` drives the pulse; `None` paints still rings
    /// at [`rest_radius`]. A return of 0 means no halo is on screen, so the
    /// caller should not schedule pulse frames.
    pub fn paint(
        &self,
        painter: &Painter,
        aff: &Affine,
        screen_w: f32,
        style: &MapStyle,
        time_secs: Option<f64>,
    ) -> usize {
        let radius = time_secs.map_or_else(rest_radius, pulse_radius);
        let shapes = ring_shapes(
            &self.rings,
            aff,
            screen_w,
            painter.clip_rect(),
            radius,
            style,
        );
        let drawn = shapes.len();
        painter.extend(shapes);
        drawn
    }
}

/// The ring strokes whose circle can touch `clip`, one per visible world copy.
fn ring_shapes(
    rings: &[(f64, f64, f32)],
    aff: &Affine,
    screen_w: f32,
    clip: Rect,
    radius: f32,
    style: &MapStyle,
) -> Vec<Shape> {
    let reach = clip.expand(MAX_RADIUS_PX + STROKE_WIDTH);
    let mut out = Vec::new();
    for offset in visible_world_offsets(aff, screen_w) {
        for &(lon, lat, score) in rings {
            let (x, y) = aff.apply(lon + offset, lat);
            let center = Pos2::new(x, y);
            if !reach.contains(center) {
                continue;
            }
            let color = style
                .halo_color
                .gamma_multiply(score_alpha(score) as f32 / 255.0 * RING_STRENGTH);
            out.push(Shape::circle_stroke(
                center,
                radius,
                Stroke::new(STROKE_WIDTH, color),
            ));
        }
    }
    out
}

/// Ring radius at `time_secs`, oscillating between `MIN_RADIUS_PX` and
/// `MAX_RADIUS_PX` at `PULSE_HZ`.
pub fn pulse_radius(time_secs: f64) -> f32 {
    let phase = (time_secs * PULSE_HZ * std::f64::consts::TAU).sin() as f32 * 0.5 + 0.5;
    MIN_RADIUS_PX + (MAX_RADIUS_PX - MIN_RADIUS_PX) * phase
}

/// Still ring radius, midway through the pulse, for when it is not animating.
pub fn rest_radius() -> f32 {
    (MIN_RADIUS_PX + MAX_RADIUS_PX) * 0.5
}

/// How soon to repaint for the pulse: only while the window is focused, not
/// hidden (minimized or occluded), and the pointer moved within
/// [`PULSE_IDLE_SECS`] (`idle_secs` is the time since it last did). `None`
/// means request no repaint, so an idle app goes fully idle; a focus change
/// or pointer movement repaints on its own and restarts the pulse.
pub fn halo_repaint_interval(focused: bool, hidden: bool, idle_secs: f32) -> Option<Duration> {
    (focused && !hidden && idle_secs < PULSE_IDLE_SECS).then_some(PULSE_FRAME_INTERVAL)
}

/// Ring opacity proportional to spike score (already `>= threshold`, i.e.
/// well above neutral); never fully transparent so a halo at the threshold
/// is still visible.
pub fn score_alpha(score: f32) -> u8 {
    (score.clamp(0.0, 1.0) * 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_radius_stays_within_bounds() {
        for i in 0..40 {
            let t = f64::from(i) * 0.1;
            let r = pulse_radius(t);
            assert!((MIN_RADIUS_PX..=MAX_RADIUS_PX).contains(&r), "t={t} r={r}");
        }
    }

    #[test]
    fn pulse_radius_is_periodic() {
        let period = 1.0 / PULSE_HZ;
        let a = pulse_radius(1.23);
        let b = pulse_radius(1.23 + period);
        assert!((a - b).abs() < 1e-4);
    }

    #[test]
    fn rest_radius_is_mid_pulse() {
        let r = rest_radius();
        assert!((MIN_RADIUS_PX..=MAX_RADIUS_PX).contains(&r));
        assert!(
            (r - pulse_radius(0.0)).abs() < 1e-4,
            "rest = pulse at phase 0"
        );
    }

    #[test]
    fn halo_repaints_only_when_focused_visible_and_recently_used() {
        assert_eq!(
            halo_repaint_interval(true, false, 0.0),
            Some(PULSE_FRAME_INTERVAL)
        );
        assert_eq!(halo_repaint_interval(false, false, 0.0), None);
        assert_eq!(halo_repaint_interval(true, true, 0.0), None);
        assert_eq!(halo_repaint_interval(false, true, 0.0), None);
        assert_eq!(halo_repaint_interval(true, false, PULSE_IDLE_SECS), None);
        // egui reports "never moved" as infinity.
        assert_eq!(halo_repaint_interval(true, false, f32::INFINITY), None);
    }

    #[test]
    fn only_on_screen_rings_are_drawn() {
        let cell = |lat: f64, lon: f64| geo_utils::cell_for_latlon(lat, lon, 4).unwrap();
        let layer = HaloLayer::new(vec![(cell(48.85, 2.35), 0.9), (cell(-33.9, 151.2), 0.9)]);
        let style = MapStyle::default();
        let mut vp = geo_utils::MapViewport::fit_world(800.0, 400.0);
        let world = vp.affine();
        let all = ring_shapes(&layer.rings, &world, 800.0, Rect::EVERYTHING, 9.0, &style);
        assert_eq!(all.len(), 2);
        // Zoomed onto Paris: Sydney is off screen and must not draw.
        vp.center_lon = 2.35;
        vp.center_lat = 48.85;
        vp.deg_per_px = 0.02;
        let clip = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 400.0));
        let paris = ring_shapes(&layer.rings, &vp.affine(), 800.0, clip, 9.0, &style);
        assert_eq!(paris.len(), 1);
        // Panned to the open Pacific: nothing on screen, so no pulse frames.
        vp.center_lon = -140.0;
        vp.center_lat = 0.0;
        let none = ring_shapes(&layer.rings, &vp.affine(), 800.0, clip, 9.0, &style);
        assert!(none.is_empty());
    }

    #[test]
    fn score_alpha_scales_with_score_and_clamps() {
        assert_eq!(score_alpha(0.0), 0);
        assert_eq!(score_alpha(1.0), 255);
        assert_eq!(score_alpha(2.0), 255, "scores above 1.0 must clamp");
        let mid = score_alpha(0.8);
        assert!(mid > 190 && mid < 210, "got {mid}");
    }

    #[test]
    fn layer_reports_empty() {
        assert!(HaloLayer::new(Vec::new()).is_empty());
        let paris = geo_utils::cell_for_latlon(48.85, 2.35, 4).unwrap();
        assert!(!HaloLayer::new(vec![(paris, 0.9)]).is_empty());
        // A cell id H3 cannot resolve has no centre to ring.
        assert!(HaloLayer::new(vec![(1, 0.9)]).is_empty());
    }
}
