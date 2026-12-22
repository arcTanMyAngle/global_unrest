//! Keeping the map's window queries (buckets, points, alerts) current with
//! as little storage work as the change needs.
//!
//! A filter edit says what it touched (`on_filters_edited`): layer
//! visibility is read at paint time and needs nothing, the heat metric
//! re-aggregates buckets already held, and only kinds, themes, video and the
//! confidence slider re-query, each just the query it affects. A window move
//! (scrub, playback, a new extent) wants all three. Each query is a
//! [`Slot`]: one request in flight, the newest want fired when it lands.

use std::time::Instant;

use core_types::RegionBucket;
use storage::{AlertCell, EpochWindow, EventPoint};

use super::requery::Slot;
use super::{App, Filters};

#[derive(Default)]
pub struct MapQueries {
    pub buckets: Slot<Vec<RegionBucket>, EpochWindow>,
    pub points: Slot<Vec<EventPoint>, EpochWindow>,
    pub alerts: Slot<Vec<AlertCell>, EpochWindow>,
    /// The window moved under a selected cell: its inspector queries are
    /// owed, fired once the previous set has landed.
    pub region_owed: bool,
}

impl MapQueries {
    pub fn idle(&self) -> bool {
        self.buckets.idle() && self.points.idle() && self.alerts.idle() && !self.region_owed
    }
}

impl App {
    /// The map filter panel changed `filters` (from `before`): do only the
    /// work that change needs.
    pub(crate) fn on_filters_edited(&mut self, before: &Filters) {
        let now = &self.filters;
        let themes = now.themes != before.themes;
        let points = themes
            || now.kinds_for_query() != before.kinds_for_query()
            || now.video_only != before.video_only;
        let confidence = now.min_confidence != before.min_confidence;
        let metric = now.heat_metric != before.heat_metric;
        if themes {
            self.map_queries.buckets.want();
        }
        if points {
            self.map_queries.points.want();
        } else if confidence {
            self.map_queries.points.want_debounced(Instant::now());
        }
        if metric {
            // Same cached buckets, different measure: no storage round-trip.
            self.rebuild_heatmap();
        }
        // Anything else (layer visibility, grid, labels, dimming) is read
        // when the map paints, which this input event already triggers.
    }

    /// Once per frame while Ready: turn a window move into wants, fire every
    /// slot that is due, and schedule a wake-up for a pending debounce.
    pub(super) fn pump_map_queries(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.dirty) {
            self.map_queries.buckets.want();
            self.map_queries.points.want();
            self.map_queries.alerts.want();
            if self.selected_cell.is_some() {
                // The window moved under the existing page, so the old
                // offset no longer points at the same rows.
                self.ledger_offset = 0;
                self.map_queries.region_owed = true;
            }
        }
        let Some(window) = self.current_window() else {
            return;
        };
        let now = Instant::now();
        let themes = (!self.filters.themes.is_empty()).then(|| self.filters.themes.clone());
        if self.map_queries.buckets.ready(now) {
            self.stats.note("buckets");
            let reply = self.store.query_buckets(window, themes.clone());
            self.map_queries.buckets.fired(window, reply);
        }
        if self.map_queries.points.ready(now) {
            self.stats.note("points");
            let reply = self.store.query_points(
                window,
                Some(self.filters.kinds_for_query()),
                themes,
                self.filters.min_confidence,
                self.filters.video_only,
            );
            self.map_queries.points.fired(window, reply);
        }
        if self.map_queries.alerts.ready(now) {
            self.stats.note("alerts");
            let reply = self.store.alert_cells(window);
            self.map_queries.alerts.fired(window, reply);
        }
        if self.map_queries.region_owed
            && self.pending_detail.is_none()
            && self.pending_history.is_none()
            && self.pending_ledger.is_none()
        {
            self.map_queries.region_owed = false;
            if let Some(cell) = self.selected_cell {
                self.stats.note("region");
                self.fire_region_queries(cell, window);
            }
        }
        if let Some(wait) = self.map_queries.points.wake_in(now) {
            ctx.request_repaint_after(wait);
        }
        if let Some(t) = self.ingest_settle_at {
            ctx.request_repaint_after(t.saturating_duration_since(now));
        }
    }

    /// Apply whichever window queries landed. A landed answer is applied even
    /// when a newer one is already wanted: it is at most one step behind,
    /// and showing it keeps the map moving through a drag.
    pub(super) fn poll_map_queries(&mut self) {
        if let Some((_, result)) = self.map_queries.alerts.take() {
            match result {
                Ok(cells) => {
                    self.alert_cells = cells;
                    self.rebuild_alerts();
                }
                Err(e) => tracing::error!("alert cells query: {e}"),
            }
        }
        if let Some((_, result)) = self.map_queries.buckets.take() {
            match result {
                Ok(buckets) => {
                    self.stats.mark("landed_buckets");
                    self.window_buckets = buckets;
                    self.rebuild_heatmap();
                    self.rebuild_halos();
                    self.rebuild_top_movers();
                }
                Err(e) => tracing::error!("bucket query: {e}"),
            }
        }
        if let Some((_, result)) = self.map_queries.points.take() {
            match result {
                Ok(points) => {
                    self.stats.mark("landed_points");
                    self.rebuild_markers(points);
                }
                Err(e) => tracing::error!("point query: {e}"),
            }
        }
    }
}
