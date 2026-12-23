//! Polling the async replies once per frame: storage, ingest, tiles, media
//! and the digest worker. Nothing here blocks the UI thread.

use std::sync::mpsc;

use core_types::{BUCKET_SECS, bucket_start_epoch};
use renderer::{HaloLayer, HeatmapLayer, MarkerLayer, TileId};

use crate::digest::DigestMsg;
use crate::ingest::IngestMsg;
use crate::tiles::TileMsg;

use super::{App, Page, Phase, ingest_changed_events};

/// How long the ingest queue must stay empty before landed batches get their
/// refresh. Live lanes finish one to two seconds apart at startup; waiting
/// this long lets them share one refresh, and fresh records showing a
/// moment later is invisible next to their minutes-long cadences.
const INGEST_QUIET: std::time::Duration = std::time::Duration::from_secs(2);

impl App {
    /// Poll every async reply; drive the phase machine.
    pub(super) fn poll_async(&mut self) {
        // 1a. Drain all worker messages: queue live batches and apply status.
        if let Some(rx) = &self.ingest_rx {
            loop {
                match rx.try_recv() {
                    Ok(IngestMsg::Loaded {
                        events,
                        failures,
                        coverage,
                        mentions,
                        origin,
                    }) => {
                        tracing::debug!(origin, events = events.len(), "batch queued for ingest");
                        self.stats.mark("batch_in");
                        // Mentions travel with their batch: they are recorded
                        // only after its events are (step 1b).
                        self.ingest_queue.push_back((events, failures, mentions));
                        // Coverage is recorded independently of ingest: the
                        // ledger says "this window was fetched", whether or not
                        // its rows survived dedup (docs/ROADMAP.md § M9.1 A4).
                        for window in coverage {
                            self.stats.note("coverage");
                            self.store.record_coverage(window);
                        }
                    }
                    Ok(IngestMsg::Status(status)) => {
                        // Upsert this source's line; the app-level online flag
                        // is the aggregate (a credential-less source reporting
                        // offline must not clear it).
                        match self
                            .source_statuses
                            .iter_mut()
                            .find(|s| s.source == status.source)
                        {
                            Some(slot) => *slot = status,
                            None => {
                                self.source_statuses.push(status);
                                self.source_statuses.sort_by_key(|s| s.name);
                            }
                        }
                        self.online = self.source_statuses.iter().any(|s| s.online);
                    }
                    Ok(IngestMsg::Failed(msg)) => {
                        if !matches!(self.phase, Phase::Ready) {
                            self.phase = Phase::Error(msg);
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.ingest_rx = None;
                        break;
                    }
                }
            }
        }

        // 2. Storage ingest finished. A batch only says what it owes (a full
        // refresh, or just the failure log); the refresh itself waits until
        // the queue is empty, so a burst of batches at startup costs one
        // round of metadata and map queries instead of one per batch.
        let mut ingest_landed = false;
        if let Some(reply) = &self.pending_ingest
            && let Some(result) = reply.try_take()
        {
            self.pending_ingest = None;
            ingest_landed = true;
            match result {
                Ok(report) => {
                    self.ingest_report = Some(report);
                    // A batch that changed no event rows (all duplicates)
                    // leaves extent, vocab, histogram and the map unchanged.
                    // Before Ready, keep refreshing: the extent reply is what
                    // leaves the "storing events…" phase.
                    if ingest_changed_events(&report) || !matches!(self.phase, Phase::Ready) {
                        self.ingest_refresh_owed = true;
                    } else if report.failures > 0 {
                        self.ingest_log_owed = true;
                    }
                }
                Err(e) => self.phase = Phase::Error(format!("ingest: {e}")),
            }
        }

        // 1b. One ingest in flight at a time, carrying every batch queued so
        // far: the actor dedups and rescores once for the lot. With nothing
        // left to store, settle what the landed batches owe, once.
        if self.pending_ingest.is_none() && !self.ingest_queue.is_empty() {
            if !matches!(self.phase, Phase::Ready) {
                self.phase = Phase::Loading("storing events…".into());
            }
            let (mut events, mut failures, mut mentions) =
                self.ingest_queue.pop_front().unwrap_or_default();
            for (more_events, more_failures, more_mentions) in self.ingest_queue.drain(..) {
                self.stats.mark("batch_merged");
                events.extend(more_events);
                failures.extend(more_failures);
                mentions.extend(more_mentions);
            }
            self.stats.note("ingest");
            self.pending_ingest = Some(self.store.ingest(events, failures));
            // Queued behind the ingest on the FIFO actor, so the events these
            // mention are stored first, and ahead of the refresh the ingest
            // reply triggers, so that refresh sees them.
            self.store.record_mentions(mentions);
            self.ingest_settle_at = None;
        } else if ingest_landed && self.pending_ingest.is_none() {
            // Before Ready nothing is on screen yet: refresh straight away.
            let quiet = if matches!(self.phase, Phase::Ready) {
                INGEST_QUIET
            } else {
                std::time::Duration::ZERO
            };
            self.ingest_settle_at = Some(std::time::Instant::now() + quiet);
        }
        if self.pending_ingest.is_none()
            && self.ingest_queue.is_empty()
            && self
                .ingest_settle_at
                .is_some_and(|t| std::time::Instant::now() >= t)
        {
            self.ingest_settle_at = None;
            if std::mem::take(&mut self.ingest_refresh_owed) {
                self.ingest_log_owed = false; // the refresh re-reads the log
                self.refresh_metadata();
            } else {
                if std::mem::take(&mut self.ingest_log_owed) {
                    self.stats.note("log");
                    self.pending_log = Some(self.store.ingest_log(20));
                }
                self.follow_now_without_new_data();
            }
        }

        if let Some(reply) = &self.pending_extent
            && let Some(result) = reply.try_take()
        {
            self.pending_extent = None;
            match result {
                Ok(Some((min_ts, max_ts))) => {
                    let start = bucket_start_epoch(min_ts);
                    let end = bucket_start_epoch(max_ts - 1) + BUCKET_SECS;
                    self.extent = Some((start, end));
                    if self.timeline.auto_follow {
                        self.sync_window_to_now();
                    } else {
                        let total = self.total_buckets();
                        let len = self.timeline.len.buckets(total);
                        self.timeline.start_bucket =
                            self.timeline.start_bucket.clamp(0, (total - len).max(0));
                    }
                    self.phase = Phase::Ready;
                    self.dirty = true;
                    self.rebuild_histogram();
                }
                Ok(None) => {
                    self.extent = None;
                    self.timeline.start_bucket = 0;
                    self.window_buckets.clear();
                    self.bucket_count = 0;
                    self.top_movers.clear();
                    self.map.heatmap = HeatmapLayer::empty();
                    self.map.markers = MarkerLayer::new(Vec::new());
                    self.map.spike_halos = HaloLayer::new(Vec::new());
                    self.map.marker_rows.clear();
                    self.histogram_raw.clear();
                    self.timeline_histogram.clear();
                    self.phase = Phase::Ready;
                }
                Err(e) => self.phase = Phase::Error(format!("extent: {e}")),
            }
        }

        if let Some(reply) = &self.pending_log
            && let Some(result) = reply.try_take()
        {
            self.pending_log = None;
            if let Ok(log) = result {
                self.ingest_log = Some(log);
            }
        }

        if let Some(reply) = &self.pending_vocab
            && let Some(result) = reply.try_take()
        {
            self.pending_vocab = None;
            match result {
                Ok(vocab) => self.theme_vocab = Some(vocab),
                Err(e) => tracing::error!("theme vocab: {e}"),
            }
        }

        if let Some(reply) = &self.pending_histogram
            && let Some(result) = reply.try_take()
        {
            self.pending_histogram = None;
            match result {
                Ok(points) => {
                    self.histogram_raw = points;
                    // The stale-cache anchor reads the histogram, which lands
                    // after the extent reply, so re-sync (and re-query if the
                    // window moved) once it is here.
                    self.follow_now_without_new_data();
                    self.rebuild_histogram();
                }
                Err(e) => tracing::error!("timeline histogram query: {e}"),
            }
        }

        if let Some(reply) = &self.pending_export
            && let Some(result) = reply.try_take()
        {
            self.pending_export = None;
            self.export_status = Some(match result {
                Ok(r) => format!("exported {} events → {}", r.events, r.dir.display()),
                Err(e) => format!("export failed: {e}"),
            });
        }

        // 3. Window queries → rebuild layers.
        self.poll_map_queries();
        self.poll_prefetch();
        if let Some(reply) = &self.pending_detail
            && let Some(result) = reply.try_take()
        {
            self.pending_detail = None;
            match result {
                Ok(detail) => self.detail = Some(detail),
                Err(e) => tracing::error!("detail query: {e}"),
            }
        }
        if let Some(reply) = &self.pending_history
            && let Some(result) = reply.try_take()
        {
            self.pending_history = None;
            match result {
                Ok(points) => self.region_history = points,
                Err(e) => tracing::error!("region history query: {e}"),
            }
        }
        if let Some(reply) = &self.pending_ledger
            && let Some(result) = reply.try_take()
        {
            self.pending_ledger = None;
            match result {
                Ok(page) => self.ledger = Some(page),
                Err(e) => tracing::error!("region events query: {e}"),
            }
        }

        // 4. Daily Events: worker results, then the page's storage replies.
        self.poll_digest();
        self.poll_media();
    }

    /// Drain the tile worker and upload any decoded tiles. The only texture
    /// work on the UI thread; bounded to [`crate::tiles::UPLOADS_PER_FRAME`]
    /// uploads so a burst of arrivals cannot spike a frame.
    pub(super) fn poll_tiles(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.tiles_rx else { return };
        let mut uploaded = 0;
        loop {
            if uploaded >= crate::tiles::UPLOADS_PER_FRAME {
                break;
            }
            match rx.try_recv() {
                Ok(TileMsg { tile, image }) => match image {
                    Ok(img) => {
                        let handle = ctx.load_texture(
                            format!("gibs-{}-{}-{}", tile.level, tile.col, tile.row),
                            img,
                            egui::TextureOptions::LINEAR,
                        );
                        self.map.tile_cache.insert(tile, handle);
                        uploaded += 1;
                    }
                    Err(problem) => {
                        tracing::debug!(tile = ?tile, "tile fetch failed: {problem}");
                    }
                },
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.tiles_rx = None;
                    break;
                }
            }
        }
    }

    /// Send the worker the tiles this frame's map still lacks. Runs *after*
    /// the map has painted (so `TileLayer.visible` is fresh) and is a
    /// replacement, not a queue: the worker drops anything not in it.
    pub(super) fn request_tiles(&mut self, ctx: &egui::Context) {
        let active = self.filters.show_tiles
            && self.online
            && self.tiles_handle.available()
            && self.page == Page::Map
            && ctx.input(|i| i.focused);
        let missing: Vec<TileId> = if active {
            self.map
                .tiles
                .visible
                .iter()
                .map(|v| v.id)
                .filter(|id| !self.map.tile_cache.contains(id))
                .collect()
        } else {
            Vec::new()
        };
        if missing == self.tiles_last_requested {
            return;
        }
        self.tiles_last_requested = missing.clone();
        self.tiles_handle.set_visible(missing);
    }

    /// Drain the media worker. Nothing here touches storage - a search's
    /// results live in `self.media` until the next search replaces them.
    ///
    /// Messages arrive per provider and out of order, so every one is folded
    /// in rather than assigned: [`MediaSession::apply`] drops anything from a
    /// superseded search and re-merges what is left.
    fn poll_media(&mut self) {
        let Some(rx) = &self.media_rx else { return };
        let window = crate::media_page::window_label(self.media_window_hours);
        loop {
            match rx.try_recv() {
                Ok(msg) => {
                    self.media.apply(msg, window);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // The worker thread is gone; nothing further will arrive,
                    // so stop showing a spinner for a search nobody is running.
                    self.media_rx = None;
                    self.media.searching = false;
                    break;
                }
            }
        }
    }

    /// Drain the digest worker and its storage replies. Split out of
    /// `poll_async` only for length; it runs on the same per-frame schedule
    /// and blocks on nothing.
    fn poll_digest(&mut self) {
        if let Some(rx) = &self.digest_rx {
            loop {
                match rx.try_recv() {
                    Ok(DigestMsg::Written(digest)) => {
                        self.digest_generating = None;
                        // Cache first, unconditionally: a paid call must never
                        // be lost just because the user has moved to another
                        // day while it was in flight.
                        self.pending_digest_store =
                            Some(self.store.store_digest((*digest).clone()));
                        // The day list carries the "already written" mark, so
                        // it is now one row out of date.
                        self.pending_digest_days =
                            Some(self.store.digest_days(crate::daily_events::DAY_LIMIT));
                        if self.digest_day == Some(digest.day_utc) {
                            self.digest = Some(*digest);
                        }
                    }
                    Ok(DigestMsg::Failed { day, message }) => {
                        self.digest_generating = None;
                        if self.digest_day == Some(day) {
                            self.digest_error = Some(message);
                        } else {
                            tracing::warn!(day = %day.key(), "digest generation failed: {message}");
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.digest_rx = None;
                        break;
                    }
                }
            }
        }

        if let Some(reply) = &self.pending_digest_days
            && let Some(result) = reply.try_take()
        {
            self.pending_digest_days = None;
            match result {
                Ok(days) => {
                    self.digest_days = days;
                    self.digest_days_loaded = true;
                }
                Err(e) => tracing::error!("digest day list: {e}"),
            }
        }
        if let Some(reply) = &self.pending_digest_load
            && let Some(result) = reply.try_take()
        {
            self.pending_digest_load = None;
            match result {
                Ok(cached) => self.digest = cached,
                Err(e) => self.digest_error = Some(format!("reading the cached digest: {e}")),
            }
        }
        if let Some(reply) = &self.pending_digest_facts
            && let Some(result) = reply.try_take()
        {
            self.pending_digest_facts = None;
            match result {
                Ok(facts) => {
                    self.digest_generating = Some(facts.day_utc);
                    self.digest_handle.generate(facts);
                }
                Err(e) => self.digest_error = Some(format!("reading the day's records: {e}")),
            }
        }
        if let Some(reply) = &self.pending_digest_store
            && let Some(result) = reply.try_take()
        {
            self.pending_digest_store = None;
            if let Err(e) = result {
                tracing::error!("caching the digest: {e}");
            }
        }
    }
}
