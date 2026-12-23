//! Keeping the map's window queries (buckets, points, alerts) current with
//! as little storage work as the change needs.
//!
//! A filter edit says what it touched (`on_filters_edited`): layer
//! visibility is read at paint time and needs nothing, the heat metric
//! re-aggregates buckets already held, and only kinds, themes, video and the
//! confidence slider re-query, each just the query it affects. A window move
//! (scrub, playback, a new extent) wants all three. Each query is a
//! [`Slot`]: one request in flight, the newest want fired when it lands.
//!
//! Region buckets for the whole timeline reach (7 days by default) are
//! fetched once per ingest into a [`BucketCache`], and every window inside it
//! (a scrub, a playback step, an arrow key) is sliced locally.

use std::time::Instant;

use core_types::{BUCKET_SECS, RegionBucket, bucket_start_epoch};
use storage::{AlertCell, EpochWindow, EventPoint};

use super::requery::Slot;
use super::{App, Filters, RECENT_REACH_BUCKETS};

/// A reach at most this long (28 days) is fetched whole and sliced locally.
/// The `Recent` reach is 7 days back, but its tail is the data's own tail,
/// which future-dated NOAA alert onsets can push days past now; a `Full`
/// reach over a long history falls back to one query per window.
const PRECACHE_MAX_BUCKETS: i64 = 4 * RECENT_REACH_BUCKETS;

/// What a bucket request asked for.
pub enum BucketKey {
    /// One window, applied as it lands.
    Window,
    /// The whole reach, kept to slice windows from. `generation` ties it to
    /// the data it was read from, so an answer that crosses an ingest is
    /// not cached.
    Reach {
        range: EpochWindow,
        themes: Vec<String>,
        generation: u64,
    },
}

/// Region buckets for a whole timeline reach, sorted by bucket start.
pub struct BucketCache {
    range: EpochWindow,
    themes: Vec<String>,
    rows: Vec<RegionBucket>,
}

impl BucketCache {
    fn new(range: EpochWindow, themes: Vec<String>, mut rows: Vec<RegionBucket>) -> Self {
        rows.sort_unstable_by_key(|b| (b.bucket_start, b.h3_cell));
        Self {
            range,
            themes,
            rows,
        }
    }

    fn covers(&self, window: EpochWindow, themes: &[String]) -> bool {
        self.themes == themes
            && bucket_start_epoch(window.0) >= self.range.0
            && window.1 <= self.range.1
    }

    /// The window's buckets, exactly what a window query returns (the
    /// bucket the window start falls in onward), in (bucket, cell) order.
    fn slice(&self, window: EpochWindow) -> Vec<RegionBucket> {
        let from = bucket_start_epoch(window.0);
        let lo = self.rows.partition_point(|b| b.bucket_start < from);
        let hi = self.rows.partition_point(|b| b.bucket_start < window.1);
        self.rows[lo..hi].to_vec()
    }
}

#[derive(Default)]
pub struct MapQueries {
    pub buckets: Slot<Vec<RegionBucket>, BucketKey>,
    /// The reach's buckets, while still current.
    bucket_cache: Option<BucketCache>,
    /// Bumped whenever stored data may have changed.
    generation: u64,
    pub points: Slot<Vec<EventPoint>, EpochWindow>,
    pub alerts: Slot<Vec<AlertCell>, EpochWindow>,
    /// The window moved under a selected cell: its inspector queries are
    /// owed, fired once the previous set has landed.
    pub region_owed: bool,
    /// Since when nothing has been wanted or in flight, for the read-ahead.
    quiet_since: Option<Instant>,
}

/// The window must rest this long before the top movers are read ahead,
/// so stepping through time with the arrow keys never queues read-aheads
/// in front of the next step's own queries.
const PREFETCH_REST: std::time::Duration = std::time::Duration::from_millis(600);

impl MapQueries {
    /// Stored data changed: drop the cached reach.
    pub fn invalidate(&mut self) {
        self.bucket_cache = None;
        self.generation = self.generation.wrapping_add(1);
    }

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
            || now.science_markers != before.science_markers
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
            if self.place.selected.is_some() {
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
            self.fire_or_slice_buckets(window, themes.clone());
        }
        if self.map_queries.points.ready(now) {
            self.stats.note("points");
            let reply = self.store.query_points(
                window,
                Some(self.filters.kinds_for_query()),
                themes,
                self.filters.min_confidence,
                self.filters.video_only,
                self.filters.science_markers,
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
            if self.place.selected.is_some() {
                self.stats.note("region");
                self.fire_region_queries(window);
            }
        }
        // Read ahead only once the map itself has rested with nothing left
        // to fetch, so a scrub, playback or arrow-stepping never pays for it.
        if self.map_queries.idle() && self.pending_detail.is_none() {
            let since = *self.map_queries.quiet_since.get_or_insert(now);
            let rested = now.saturating_duration_since(since);
            if rested >= PREFETCH_REST {
                self.prefetch_movers();
            } else {
                ctx.request_repaint_after(PREFETCH_REST - rested);
            }
        } else {
            self.map_queries.quiet_since = None;
        }
        if let Some(wait) = self.map_queries.points.wake_in(now) {
            ctx.request_repaint_after(wait);
        }
        if let Some(t) = self.ingest_settle_at {
            ctx.request_repaint_after(t.saturating_duration_since(now));
        }
    }

    /// Answer the bucket want from the cached reach when it covers the
    /// window; otherwise fetch the reach (short enough) or just the window.
    fn fire_or_slice_buckets(&mut self, window: EpochWindow, themes: Option<Vec<String>>) {
        let theme_list = themes.clone().unwrap_or_default();
        if let Some(cache) = &self.map_queries.bucket_cache
            && cache.covers(window, &theme_list)
        {
            self.window_buckets = cache.slice(window);
            self.map_queries.buckets.satisfied();
            self.stats.mark("buckets_sliced");
            self.rebuild_bucket_layers();
            return;
        }
        let reach = self
            .timeline_extent()
            .filter(|(s, e)| (e - s) / BUCKET_SECS <= PRECACHE_MAX_BUCKETS);
        match reach {
            Some(range) => {
                self.stats.note("buckets_reach");
                let reply = self.store.query_buckets(range, themes);
                let key = BucketKey::Reach {
                    range,
                    themes: theme_list,
                    generation: self.map_queries.generation,
                };
                self.map_queries.buckets.fired(key, reply);
            }
            None => {
                self.stats.note("buckets");
                let reply = self.store.query_buckets(window, themes);
                self.map_queries.buckets.fired(BucketKey::Window, reply);
            }
        }
    }

    fn rebuild_bucket_layers(&mut self) {
        self.rebuild_heatmap();
        self.rebuild_halos();
        self.rebuild_top_movers();
    }

    /// Apply whichever window queries landed. A landed answer is applied even
    /// when a newer one is already wanted: it is at most one step behind,
    /// and showing it keeps the map moving through a drag.
    pub(super) fn poll_map_queries(&mut self) {
        if let Some((_, result, took)) = self.map_queries.alerts.take() {
            self.stats.latency("alerts", took);
            match result {
                Ok(cells) => {
                    self.alert_cells = cells;
                    self.rebuild_alerts();
                }
                Err(e) => tracing::error!("alert cells query: {e}"),
            }
        }
        if let Some((key, result, took)) = self.map_queries.buckets.take() {
            self.stats.latency("buckets", took);
            match (key, result) {
                (BucketKey::Window, Ok(buckets)) => {
                    self.stats.mark("landed_buckets");
                    self.window_buckets = buckets;
                    self.rebuild_bucket_layers();
                }
                (
                    BucketKey::Reach {
                        range,
                        themes,
                        generation,
                    },
                    Ok(rows),
                ) => {
                    self.stats.mark("landed_buckets");
                    if generation == self.map_queries.generation {
                        tracing::info!(
                            rows = rows.len(),
                            kib = rows.len() * std::mem::size_of::<RegionBucket>() / 1024,
                            "timeline buckets cached"
                        );
                        self.map_queries.bucket_cache = Some(BucketCache::new(range, themes, rows));
                    }
                    // Slice the current window from it on the next pump
                    // (this frame), or refetch if it went stale meanwhile.
                    self.map_queries.buckets.want();
                }
                (_, Err(e)) => tracing::error!("bucket query: {e}"),
            }
        }
        if let Some((_, result, took)) = self.map_queries.points.take() {
            self.stats.latency("points", took);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(cell: u64, bucket: i64) -> RegionBucket {
        RegionBucket {
            h3_cell: cell,
            bucket_start: bucket * BUCKET_SECS,
            event_count: 1,
            attention_count: 0,
            article_count: 0,
            source_count: 1,
            distinct_outlets: 1,
            attention_score: 0.0,
            unrest_score: 0.0,
            spike_score: 0.0,
            combined_score: 0.0,
            baseline: 0.0,
            spike_cold_start: true,
        }
    }

    /// A slice must hold exactly the rows a window query would return: from
    /// the bucket the window start falls in, up to (not including) its end.
    #[test]
    fn slice_matches_what_a_window_query_returns() {
        // Storage order (cell, bucket), as the reach query hands it over.
        let rows: Vec<RegionBucket> = [7u64, 3]
            .iter()
            .flat_map(|&c| (0..10).map(move |b| bucket(c, b)))
            .collect();
        let cache = BucketCache::new((0, 10 * BUCKET_SECS), Vec::new(), rows.clone());
        let window = (2 * BUCKET_SECS + 60, 5 * BUCKET_SECS);
        let mut want: Vec<RegionBucket> = rows
            .into_iter()
            .filter(|b| b.bucket_start >= 2 * BUCKET_SECS && b.bucket_start < window.1)
            .collect();
        want.sort_by_key(|b| (b.bucket_start, b.h3_cell));
        assert_eq!(cache.slice(window), want);
        assert_eq!(cache.slice(window).len(), 6);
    }

    #[test]
    fn cache_covers_only_its_reach_and_theme_set() {
        let cache = BucketCache::new((0, 10 * BUCKET_SECS), vec!["flood".into()], Vec::new());
        let inside = (BUCKET_SECS, 4 * BUCKET_SECS);
        assert!(cache.covers(inside, &["flood".to_string()]));
        assert!(!cache.covers(inside, &[]));
        assert!(!cache.covers((BUCKET_SECS, 11 * BUCKET_SECS), &["flood".to_string()]));
    }
}
