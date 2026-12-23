//! Rebuilding the cached map layers (heatmap, divergence, halos, alerts,
//! markers) and the top-movers list from the latest query results. These run
//! when a query lands, never per frame.

use core_types::{LocationRole, SignalFamily};
use renderer::{HaloLayer, HeatmapLayer, MarkerInput, MarkerLayer};
use storage::EventPoint;

use super::{App, HeatMetric};

/// Marker size input, normalized *within* the record's own family.
///
/// Volume is measured in articles, records, alerts or posts depending on
/// family (docs/SIGNAL_MODEL.md), so a single shared saturation point would
/// draw an 80-post chatter rollup the size of an 80-article news story. The
/// saturation points below are per family and deliberately far apart.
fn marker_weight(family: SignalFamily, volume: u32) -> f32 {
    let saturation: f32 = match family {
        SignalFamily::MediaAttention => 80.0,
        SignalFamily::Chatter => 400.0,
        SignalFamily::RecordedEvent | SignalFamily::OfficialAlert => 8.0,
        SignalFamily::Measurement => 8.0,
    };
    ((volume as f32) + 1.0).ln() / (saturation + 1.0).ln()
}

/// Recency-fade floor during playback (docs/VISUALIZATION.md V1 item 4:
/// "oldest ≈ 35%").
const FADE_FLOOR_ALPHA: f32 = 0.35;

/// Playback recency-fade opacity: a point at the window end (`age_secs`
/// `<= 0`) is fully opaque; one at the window start (`age_secs >=
/// window_span_secs`) is `floor`; linear in between. Clamped so a point
/// racing a window change (outside `[0, window_span_secs]`) still yields a
/// sane alpha rather than an out-of-range one.
fn fade_alpha(age_secs: i64, window_span_secs: i64, floor: f32) -> f32 {
    if window_span_secs <= 0 {
        return 1.0;
    }
    let t = (age_secs as f32 / window_span_secs as f32).clamp(0.0, 1.0);
    1.0 - t * (1.0 - floor)
}

impl App {
    /// Heatmap display resolution for a zoom level: res-3 cells shrink to a
    /// few pixels at world zoom, so roll up to coarser H3 parents (derived
    /// via `geo_utils::cell_parent`; only res 3 is ever stored).
    pub(super) fn heat_resolution(deg_per_px: f64) -> u8 {
        if deg_per_px >= 0.25 {
            1
        } else if deg_per_px >= 0.08 {
            2
        } else {
            core_types::H3_RESOLUTION
        }
    }

    pub(super) fn rebuild_heatmap(&mut self) {
        let buckets = &self.window_buckets;
        self.bucket_count = buckets.len();
        let deg_per_px = self.map.viewport.as_ref().map_or(0.225, |v| v.deg_per_px);
        self.heat_res = Self::heat_resolution(deg_per_px);
        if self.filters.heat_metric == HeatMetric::Divergence {
            self.rebuild_divergence();
            return;
        }
        let mut per_cell: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        for b in buckets {
            let Ok(cell) = geo_utils::cell_parent(b.h3_cell, self.heat_res) else {
                continue; // cells were validated at ingest
            };
            let entry = per_cell.entry(cell).or_insert(0);
            match self.filters.heat_metric {
                HeatMetric::Attention => *entry += u64::from(b.attention_count),
                HeatMetric::Events => *entry += u64::from(b.event_count),
                // Distinct counts sum across neither buckets nor child
                // cells; show the peak 6 h diversity instead.
                HeatMetric::Diversity => *entry = (*entry).max(u64::from(b.distinct_outlets)),
                HeatMetric::Divergence => unreachable!("handled above"),
            }
        }
        per_cell.retain(|_, v| *v > 0);
        let max = per_cell.values().copied().max().unwrap_or(0);
        if max == 0 {
            self.map.heatmap = HeatmapLayer::empty();
            return;
        }
        let denom = ((max + 1) as f32).ln();
        let cells: Vec<(u64, f32)> = per_cell
            .into_iter()
            .map(|(cell, v)| (cell, ((v + 1) as f32).ln() / denom))
            .collect();
        self.map.heatmap = HeatmapLayer::from_cells(&cells, &self.map.style);
    }

    /// Attention ↔ unrest divergence heat (docs/VISUALIZATION.md V2 item 5).
    ///
    /// The rollup to the display resolution happens *before* ranking, so the
    /// ranks describe the cells actually on screen — ranking res-3 cells and
    /// then painting res-1 parents would show a distribution the viewer
    /// cannot see. Same cached `window_buckets`, no extra storage query.
    fn rebuild_divergence(&mut self) {
        let mut per_cell: std::collections::HashMap<u64, analytics::CellComponents> =
            std::collections::HashMap::new();
        for b in &self.window_buckets {
            let Ok(cell) = geo_utils::cell_parent(b.h3_cell, self.heat_res) else {
                continue; // cells were validated at ingest
            };
            per_cell
                .entry(cell)
                .or_insert_with(|| analytics::CellComponents::new(cell))
                .absorb(b);
        }
        if per_cell.is_empty() {
            self.map.heatmap = HeatmapLayer::empty();
            return;
        }
        let components: Vec<analytics::CellComponents> = per_cell.into_values().collect();
        let cells = analytics::divergence_ranks(&components);
        self.map.heatmap = HeatmapLayer::from_divergence(&cells, &self.map.style);
    }

    /// Rank the window's cells for the top-movers panel and build each row's
    /// sparkline series — both from the cached `window_buckets`, so the panel
    /// costs one sort plus one scan per ranked row and no storage round-trip.
    pub(super) fn rebuild_top_movers(&mut self) {
        let movers =
            analytics::top_movers(&self.window_buckets, analytics::weights::TOP_MOVERS_LIMIT);
        let Some(window) = self.current_window() else {
            self.top_movers = movers.into_iter().map(|m| (m, Vec::new())).collect();
            return;
        };
        self.top_movers = movers
            .into_iter()
            .map(|m| {
                let series = analytics::cell_series(&self.window_buckets, m.h3_cell, window);
                (m, series)
            })
            .collect();
    }

    /// Cells worth a spike halo, derived from the already-cached
    /// `window_buckets` — no extra storage round-trip (mirrors
    /// `rebuild_heatmap`, which shares the same dependency).
    pub(super) fn rebuild_halos(&mut self) {
        let cells = analytics::spike_halo_cells(
            &self.window_buckets,
            analytics::weights::SPIKE_HALO_THRESHOLD,
            analytics::weights::SPIKE_HALO_MAX_CELLS,
        );
        self.map.spike_halos = HaloLayer::new(cells);
    }

    /// NOAA weather-alert overlay (docs/VISUALIZATION.md V3 item 8), rolled up
    /// to the heatmap's display resolution so alert cells register with the
    /// regions shaded underneath them.
    ///
    /// Peak severity wins a rollup, matching how `spike_halo_cells` and the
    /// divergence layer both summarize a parent cell: a coarse cell that
    /// contains a severe alert is a cell with a severe alert in it, and
    /// averaging would dilute exactly the case the layer exists to show.
    pub(super) fn rebuild_alerts(&mut self) {
        let mut per_cell: std::collections::HashMap<u64, f32> = std::collections::HashMap::new();
        for a in &self.alert_cells {
            let Ok(cell) = geo_utils::cell_parent(a.h3_cell, self.heat_res) else {
                continue; // cells were validated at ingest
            };
            let slot = per_cell.entry(cell).or_insert(0.0);
            *slot = slot.max(a.severity);
        }
        let mut cells: Vec<(u64, f32)> = per_cell.into_iter().collect();
        // Most severe first, then by cell id so the truncation below is
        // deterministic across runs (a `HashMap` hands them over in any order).
        cells.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        cells.truncate(renderer::ALERT_MAX_CELLS);
        self.map.alerts = renderer::AlertLayer::new(&cells, &self.map.style);
    }

    pub(super) fn rebuild_markers(&mut self, mut points: Vec<EventPoint>) {
        // Publisher-origin coordinates are a statement about the outlet, not
        // about the place. Drawing one as a point on the map asserts something
        // the record does not say, so it is dropped from the spatial layer
        // entirely until the GDELT geography question is settled
        // (docs/SIGNAL_MODEL.md, docs/ROADMAP.md § M9). Dropped before the
        // marker inputs are built so `source_index` keeps indexing the rows
        // the inspector actually holds.
        let before = points.len();
        points.retain(|p| p.location_role != LocationRole::PublisherOrigin);
        let quarantined = before - points.len();
        // Recency fade only applies during playback — pausing always shows
        // full detail (docs/VISUALIZATION.md V1 item 4).
        let fade_window = self
            .timeline
            .playing
            .then(|| self.current_window())
            .flatten();
        let inputs: Vec<MarkerInput> = points
            .iter()
            .enumerate()
            .map(|(i, p)| MarkerInput {
                lon: p.lon,
                lat: p.lat,
                kind: p.kind,
                weight: marker_weight(p.family, p.volume_count),
                severity: p.severity,
                alpha: fade_window.map_or(1.0, |(ws, we)| {
                    fade_alpha(we - p.ts_epoch_s, we - ws, FADE_FLOOR_ALPHA)
                }),
                glyph: renderer::MarkerGlyph::for_source(p.source),
                source_index: i,
                science_tech: p.science_tech,
            })
            .collect();
        // Point markers are the sparsest layer on the map and the easiest to
        // mistake for a rendering fault when a window happens to hold only
        // coarse-precision records. Log the count so "no markers" can be told
        // apart from "markers not drawing" without a rebuild.
        tracing::info!(
            markers = inputs.len(),
            rows = points.len(),
            quarantined,
            "marker layer rebuilt"
        );
        self.map.markers = MarkerLayer::new(inputs);
        self.map.marker_rows = points;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_alpha_is_full_at_window_end_and_floor_at_window_start() {
        assert_eq!(fade_alpha(0, 86_400, FADE_FLOOR_ALPHA), 1.0);
        assert!((fade_alpha(86_400, 86_400, FADE_FLOOR_ALPHA) - FADE_FLOOR_ALPHA).abs() < 1e-6);
    }

    #[test]
    fn fade_alpha_is_linear_at_the_midpoint() {
        let mid = fade_alpha(43_200, 86_400, FADE_FLOOR_ALPHA);
        assert!((mid - (1.0 + FADE_FLOOR_ALPHA) / 2.0).abs() < 1e-6);
    }

    #[test]
    fn fade_alpha_clamps_outside_the_window() {
        assert_eq!(fade_alpha(-100, 86_400, FADE_FLOOR_ALPHA), 1.0);
        assert!((fade_alpha(200_000, 86_400, FADE_FLOOR_ALPHA) - FADE_FLOOR_ALPHA).abs() < 1e-6);
    }

    #[test]
    fn fade_alpha_degenerate_window_is_full_opacity() {
        assert_eq!(fade_alpha(0, 0, FADE_FLOOR_ALPHA), 1.0);
    }
}
