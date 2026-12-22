//! App state machine: ingest → storage → queries → layers → panels.
//!
//! The UI thread never blocks: every storage call returns a `Reply` that is
//! polled once per frame, and the storage actor requests a repaint whenever
//! a reply lands.

use std::sync::mpsc;

use core_types::{
    BUCKET_SECS, GeoTemporalEvent, IngestFailure, RegionBucket, SignalFamily, SourceId,
    bucket_start_epoch,
};
use daily_digest::{DayDigest, DayKey, DigestFacts};
use geo_utils::CountryIndex;
use renderer::{BasemapLayer, MapStyle, TileId};
use storage::{
    DigestDay, EpochWindow, ExportReport, IngestLogRow, IngestReport, RegionDetail,
    RegionEventsPage, RegionHistoryPoint, Reply, SettingsDb, StorageHandle, TimelineHistogramPoint,
};

use crate::digest::{DigestHandle, DigestMsg};
use crate::ingest::{self, IngestHandle, IngestMsg, SourceStatus};
use crate::map_view::{MapView, PinnedMarker};
use crate::media::{MediaHandle, MediaMsg, MediaSession};
use crate::tiles::TileMsg;
use crate::video::VideoPlayer;

mod bench;
mod filters;
mod layers;
mod map_queries;
mod poll;
mod prefetch;
mod requery;
mod stale_window;
mod state;
mod stats;

pub use state::{
    Filters, HISTOGRAM_STACK_KINDS, HeatMetric, HistogramBucket, Page, Phase, Timeline,
    TimelineRange, WindowLen,
};

/// Natural Earth 1:110m countries (public domain; attribution in README).
pub const NE_COUNTRIES: &str =
    include_str!("../../../../assets/natural_earth/ne_110m_admin_0_countries.geojson");

/// Settings key holding the sources the user has switched off. `SettingsDb` is
/// a schemaless key/value store, so a new key needs no migration; the `_v1`
/// suffix is how this repo retires a value shape instead.
const DISABLED_SOURCES_KEY: &str = "disabled_sources_v1";

/// One normalized batch awaiting ingest (events + normalization failures).
type Batch = (Vec<GeoTemporalEvent>, Vec<IngestFailure>);

/// Buckets of reach `TimelineRange::Recent` keeps: 7 days of 6h buckets.
const RECENT_REACH_BUCKETS: i64 = 7 * 4;

pub struct App {
    pub store: StorageHandle,
    pub settings: SettingsDb,
    pub map: MapView,
    pub countries: CountryIndex,
    data_dir: std::path::PathBuf,

    pub page: Page,

    pending_export: Option<Reply<ExportReport>>,
    /// Human-readable outcome of the last Parquet export, for the status UI.
    pub export_status: Option<String>,

    pub phase: Phase,
    ingest_rx: Option<mpsc::Receiver<IngestMsg>>,
    ingest_handle: IngestHandle,
    /// Batches waiting to be handed to the storage actor (one live ingest in
    /// flight at a time).
    ingest_queue: std::collections::VecDeque<Batch>,
    /// Live online mode (all live sources); drives the ingest worker.
    pub online: bool,
    /// Latest per-source live status lines for the UI (ordered by name).
    pub source_statuses: Vec<SourceStatus>,
    /// Events-table retention cap in days (`None` = keep everything). Applied to
    /// the storage actor; persisted in settings.
    pub retention_days: Option<u32>,
    pending_ingest: Option<Reply<IngestReport>>,
    /// A landed batch changed rows (or startup is not Ready yet): refresh
    /// metadata and the map once the ingest queue is empty.
    ingest_refresh_owed: bool,
    /// A landed batch logged failures only: re-read the log once the queue
    /// is empty.
    ingest_log_owed: bool,
    /// When the owed refresh runs, once the queue has stayed empty.
    ingest_settle_at: Option<std::time::Instant>,
    pub ingest_report: Option<IngestReport>,
    pending_log: Option<Reply<(u64, Vec<IngestLogRow>)>>,
    pub ingest_log: Option<(u64, Vec<IngestLogRow>)>,
    pub show_log_window: bool,
    /// "How to read this map" (docs/VISUALIZATION.md V3 item 10). Opens once
    /// on first run and on `?` thereafter.
    pub show_how_to_read: bool,
    /// Sources the user has switched off in Settings. Persisted, and replayed
    /// to the ingest worker at startup; a source absent here is enabled.
    /// Storing the *off* set rather than the on set means a source added in a
    /// later release starts enabled instead of silently dark.
    pub disabled_sources: Vec<SourceId>,

    pending_extent: Option<Reply<Option<EpochWindow>>>,
    /// Bucket-aligned data extent `[start, end)`.
    pub extent: Option<EpochWindow>,

    pending_vocab: Option<Reply<Vec<(String, u32)>>>,
    /// Distinct themes with usage counts, most-used first (from the data).
    pub theme_vocab: Option<Vec<(String, u32)>>,

    pending_histogram: Option<Reply<Vec<TimelineHistogramPoint>>>,
    /// Raw full-extent histogram rows, kept so a late-arriving `extent`
    /// change can re-align the dense array without a fresh query.
    histogram_raw: Vec<TimelineHistogramPoint>,
    /// Dense, bucket-index-aligned histogram for the timeline strip.
    pub timeline_histogram: Vec<HistogramBucket>,

    pub timeline: Timeline,
    pub filters: Filters,
    last_saved_filters: Filters,
    /// When `filters` first differed from `last_saved_filters`; drives the
    /// `FILTER_SAVE_DEBOUNCE` write. `None` while they match.
    filters_dirty_since: Option<std::time::Instant>,
    dirty: bool,

    /// The window queries behind the map layers (`map_queries.rs`).
    map_queries: map_queries::MapQueries,
    /// Top movers' region detail, read ahead of a click (`prefetch.rs`).
    detail_prefetch: prefetch::DetailPrefetch,
    /// NOAA alert cells in the current window, kept at storage resolution so
    /// the overlay can re-roll to a different H3 parent on zoom without a new
    /// query — the same contract `window_buckets` has for the heatmap.
    alert_cells: Vec<storage::AlertCell>,
    pub bucket_count: usize,
    /// Buckets of the current window, kept so the heatmap can re-aggregate
    /// at a different H3 rollup resolution when the zoom crosses a threshold
    /// without re-querying storage.
    window_buckets: Vec<RegionBucket>,
    /// H3 resolution the heatmap layer was last built at.
    heat_res: u8,
    /// Ranked spike regions in the current window (docs/VISUALIZATION.md V2
    /// item 6), each with its dense per-bucket series for the row sparkline.
    /// Both come from the cached `window_buckets` on every rebuild — this
    /// panel never issues a storage query.
    pub top_movers: Vec<(analytics::Mover, Vec<u32>)>,

    pub selected_cell: Option<u64>,
    pub selected_label: Option<String>,
    /// A marker the user clicked on the map, pinned as a source/outlet popup
    /// over the point (UI/UX item 1b). Cleared when a click lands elsewhere.
    pub pinned_marker: Option<PinnedMarker>,
    pending_detail: Option<Reply<RegionDetail>>,
    pub detail: Option<RegionDetail>,

    // --- region inspector, V2 item 7 (docs/VISUALIZATION.md) ---
    pending_history: Option<Reply<Vec<RegionHistoryPoint>>>,
    /// The selected cell's trailing bucket history, with the span it covers
    /// so absent buckets can be drawn as gaps rather than closed up.
    pub region_history: Vec<RegionHistoryPoint>,
    pub history_span: Option<EpochWindow>,
    pending_ledger: Option<Reply<RegionEventsPage>>,
    pub ledger: Option<RegionEventsPage>,
    /// Row offset of the ledger page being viewed. Reset whenever the
    /// selection or the window changes — a page number means nothing against
    /// a different result set.
    pub ledger_offset: usize,

    // --- Daily Events page (crate::daily_events) ---
    digest_rx: Option<mpsc::Receiver<DigestMsg>>,
    pub digest_handle: DigestHandle,
    pending_digest_days: Option<Reply<Vec<DigestDay>>>,
    /// Days with data, newest first, each tagged with whether a digest is
    /// cached. Empty until the page is first opened — the query is not worth
    /// running for a session that never leaves the map.
    pub digest_days: Vec<DigestDay>,
    /// Whether the day list has been fetched at least once, so an empty
    /// database is not mistaken for "not loaded yet" and re-queried forever.
    digest_days_loaded: bool,
    /// The day the page is showing.
    pub digest_day: Option<DayKey>,
    pending_digest_load: Option<Reply<Option<DayDigest>>>,
    /// The digest on screen. Always belongs to `digest_day` — cleared on
    /// every day change so a slow load can never leave one day's prose under
    /// another day's heading.
    pub digest: Option<DayDigest>,
    pending_digest_facts: Option<Reply<DigestFacts>>,
    pending_digest_store: Option<Reply<()>>,
    /// The day an API call is currently in flight for, if any. A day
    /// rather than a bool so switching days mid-generation shows the spinner
    /// on the day it belongs to.
    pub digest_generating: Option<DayKey>,
    pub digest_error: Option<String>,

    // --- Media page (crate::media_page) ---
    // Every field here is session-scoped by design: results stay in process
    // memory until the next search replaces them or the app exits. None of it
    // reaches storage (docs/SAFETY_AND_PRIVACY.md, "On-demand media lookup").
    media_rx: Option<mpsc::Receiver<MediaMsg>>,
    pub media_handle: MediaHandle,
    pub media_place: String,
    pub media_topic: String,
    pub media_window_hours: i64,
    /// Results, per-provider progress, and the selected clip for the search on
    /// screen. Its own type because the providers now answer independently and
    /// out of order, so which message belongs to which search - and what that
    /// does to the list and the selection - is a rule worth testing without an
    /// egui context. See `crate::media::MediaSession`.
    pub media: MediaSession,
    /// Owns the child webview for the whole session — built lazily on first
    /// play, then reused.
    pub media_player: VideoPlayer,

    // --- Basemap imagery (crate::tiles) ---
    // Session-only resident textures: the worker fetches and decodes, the UI
    // thread only uploads (docs/BASEMAP.md §6). No disk, no storage.
    tiles_rx: Option<mpsc::Receiver<TileMsg>>,
    pub tiles_handle: crate::tiles::TilesHandle,
    /// The wanted-tile set last sent to the worker, so a stable view sends
    /// nothing and a pan sends a replacement exactly when the set changes.
    tiles_last_requested: Vec<TileId>,
    /// Settings → Set up keys: unsaved drafts and the last save outcome.
    pub keys: crate::credentials::KeyEditor,
    /// Scripted input and self-screenshots for UI verification; inert unless
    /// `LES_UI_SNAPSHOT_DIR` is set (src/ui_snapshot.rs).
    snapshotter: crate::ui_snapshot::Snapshotter,
    /// The anchored popover for the selected region is showing. Cleared by
    /// Esc, its close button, or a click on another layer.
    pub region_popover: bool,
    /// Timeline strip folded down to its control bar.
    pub timeline_collapsed: bool,
    /// The typed custom-range row under the timeline controls is showing.
    pub custom_range_open: bool,
    /// Storage queries issued and run (`stats.rs`).
    stats: stats::QueryStats,
    /// `LES_QUERY_BENCH` scripted run, if requested (`bench.rs`).
    bench: Option<bench::Bench>,
}

/// Where the desktop keeps its databases and logs: `LES_DATA_DIR`, else the
/// per-user local data directory (`%LOCALAPPDATA%\LiveEarthSignals\...`).
pub fn data_dir() -> std::path::PathBuf {
    match std::env::var("LES_DATA_DIR") {
        Ok(d) => std::path::PathBuf::from(d),
        Err(_) => directories::ProjectDirs::from("org", "LiveEarthSignals", "live-earth-signals")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("var")),
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
        crate::style::apply_theme(&cc.egui_ctx);

        let style = MapStyle::default();
        let basemap = BasemapLayer::from_geojson_str(NE_COUNTRIES, &style)
            .map_err(|e| anyhow::anyhow!("basemap: {e}"))?;
        let countries = CountryIndex::from_geojson_str(NE_COUNTRIES)
            .map_err(|e| anyhow::anyhow!("country index: {e}"))?;

        let data_dir = data_dir();
        tracing::info!(dir = %data_dir.display(), "data directory");

        let ctx = cc.egui_ctx.clone();
        let stats = stats::QueryStats::default();
        let executed = stats.executed_counter();
        let store = StorageHandle::open(
            Some(data_dir.join("signals.duckdb")),
            Box::new(move || {
                executed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ctx.request_repaint();
            }),
        )?;
        let settings = SettingsDb::open(&data_dir.join("settings.sqlite"))?;
        // Do not carry fixture-era theme selections into the live-only UI.
        // Subsequent live selections persist under this new key normally.
        let filters: Filters = settings.get("filters_live_v1")?.unwrap_or_default();
        // First run (or a first run after the text was revised): open the
        // reading guide before the user has drawn any conclusion from the map.
        let how_to_read_seen: bool = settings
            .get(crate::how_to_read::SEEN_KEY)?
            .unwrap_or(Some(false))
            .unwrap_or(false);

        // Retention: env override wins, else the saved setting, else unbounded.
        let retention_days: Option<u32> = match std::env::var("LES_RETENTION_DAYS") {
            Ok(s) => s.trim().parse::<u32>().ok().filter(|d| *d > 0),
            Err(_) => settings.get("retention_days")?.flatten(),
        };
        store.set_retention(retention_days);

        // Sources the user switched off previously. Unknown ids decode as an
        // error rather than a silent partial list, so a decode failure falls
        // back to "everything on" and says so.
        let disabled_sources: Vec<SourceId> = match settings.get(DISABLED_SOURCES_KEY) {
            Ok(v) => v.unwrap_or_default(),
            Err(e) => {
                tracing::warn!("reading disabled sources: {e}");
                Vec::new()
            }
        };

        // Migrate the legacy mixed database in place: only fixture-attributed
        // rows/logs are removed, preserving every real record. Finish before
        // opening the window so synthetic data can never flash on screen or
        // survive an early close.
        let removed = store.purge_source(SourceId::Fixtures).wait()?;
        if removed > 0 {
            tracing::info!(removed, "legacy synthetic events removed");
        }
        // ACLED is a worker-only source now; the desktop no longer fetches
        // it, so rows an older build stored would sit on the map un-refreshed
        // and un-credited. Drop them the same way.
        let removed = store.purge_source(SourceId::Acled).wait()?;
        if removed > 0 {
            tracing::info!(removed, "legacy ACLED events removed");
        }

        let ctx = cc.egui_ctx.clone();
        let (ingest_rx, ingest_handle) = ingest::spawn(move || ctx.request_repaint());
        let ctx = cc.egui_ctx.clone();
        let (digest_rx, digest_handle) = crate::digest::spawn(move || ctx.request_repaint());
        let ctx = cc.egui_ctx.clone();
        let (media_rx, media_handle) = crate::media::spawn(move || ctx.request_repaint());
        let ctx = cc.egui_ctx.clone();
        let (tiles_rx, tiles_handle) = crate::tiles::spawn(move || ctx.request_repaint());
        let phase = Phase::Loading("loading live data…".into());

        let mut app = Self {
            store,
            settings,
            map: MapView::new(basemap, style),
            countries,
            data_dir,
            page: Page::Map,
            pending_export: None,
            export_status: None,
            phase,
            ingest_rx: Some(ingest_rx),
            ingest_handle,
            ingest_queue: std::collections::VecDeque::new(),
            online: false,
            source_statuses: Vec::new(),
            retention_days,
            pending_ingest: None,
            ingest_refresh_owed: false,
            ingest_log_owed: false,
            ingest_settle_at: None,
            ingest_report: None,
            pending_log: None,
            ingest_log: None,
            show_log_window: false,
            show_how_to_read: !how_to_read_seen,
            disabled_sources,
            pending_extent: None,
            extent: None,
            pending_vocab: None,
            theme_vocab: None,
            pending_histogram: None,
            histogram_raw: Vec::new(),
            timeline_histogram: Vec::new(),
            timeline: Timeline {
                len: WindowLen::D1,
                start_bucket: 0,
                range: TimelineRange::Recent,
                playing: false,
                accum: 0.0,
                auto_follow: true,
                custom_start_input: String::new(),
                custom_end_input: String::new(),
                custom_range_error: None,
            },
            last_saved_filters: filters.clone(),
            filters_dirty_since: None,
            filters,
            dirty: false,
            map_queries: map_queries::MapQueries::default(),
            detail_prefetch: prefetch::DetailPrefetch::default(),
            alert_cells: Vec::new(),
            bucket_count: 0,
            window_buckets: Vec::new(),
            heat_res: core_types::H3_RESOLUTION,
            top_movers: Vec::new(),
            selected_cell: None,
            selected_label: None,
            pinned_marker: None,
            pending_history: None,
            region_history: Vec::new(),
            history_span: None,
            pending_ledger: None,
            ledger: None,
            ledger_offset: 0,
            pending_detail: None,
            detail: None,
            digest_rx: Some(digest_rx),
            digest_handle,
            pending_digest_days: None,
            digest_days: Vec::new(),
            digest_days_loaded: false,
            digest_day: None,
            pending_digest_load: None,
            digest: None,
            pending_digest_facts: None,
            pending_digest_store: None,
            digest_generating: None,
            digest_error: None,
            media_rx: Some(media_rx),
            media_handle,
            media_place: String::new(),
            media_topic: String::new(),
            media_window_hours: crate::media_page::WINDOWS[0].1,
            media: MediaSession::default(),
            media_player: VideoPlayer::new(),
            tiles_rx: Some(tiles_rx),
            tiles_handle,
            tiles_last_requested: Vec::new(),
            keys: crate::credentials::KeyEditor::default(),
            snapshotter: crate::ui_snapshot::Snapshotter::from_env(),
            region_popover: false,
            timeline_collapsed: false,
            custom_range_open: false,
            stats,
            bench: bench::Bench::from_env(),
        };
        app.refresh_metadata();

        // Replay the saved off-switches before going online, so a disabled
        // source never gets one startup fetch in before the toggle lands.
        for source in app.disabled_sources.clone() {
            app.ingest_handle.set_source_enabled(source, false);
        }

        // Live updates are the desktop default. LES_ONLINE=0 remains a useful
        // explicit pause for testing cached real data without network access.
        let online = std::env::var("LES_ONLINE")
            .map(|v| !matches!(v.trim(), "0" | "false" | "no"))
            .unwrap_or(true);
        app.set_online(online);
        Ok(app)
    }

    /// Raw storage-extent bucket count. Timeline UI must use
    /// [`Self::timeline_total_buckets`] instead, so a UCDP-long history
    /// cannot drag the strip back years when the reach is `Recent`.
    pub fn total_buckets(&self) -> i64 {
        self.extent
            .map(|(s, e)| ((e - s) / BUCKET_SECS).max(1))
            .unwrap_or(0)
    }

    /// The extent the timeline is allowed to span. With
    /// [`TimelineRange::Recent`] this is the raw extent clamped to the last
    /// 7 days relative to wall-clock now, so the strip, scrub, playback, and
    /// the map window all stop 7 days back by default. `Full` returns the raw
    /// extent unchanged (UCDP's older record included).
    pub fn timeline_extent(&self) -> Option<EpochWindow> {
        let (start, end) = self.extent?;
        match self.timeline.range {
            TimelineRange::Recent => Some(clamp_recent_extent(
                (start, end),
                chrono::Utc::now().timestamp(),
            )),
            TimelineRange::Full => Some((start, end)),
        }
    }

    /// Bucket count of the timeline's reachable extent.
    pub fn timeline_total_buckets(&self) -> i64 {
        self.timeline_extent()
            .map(|(s, e)| ((e - s) / BUCKET_SECS).max(1))
            .unwrap_or(0)
    }

    /// Switch the timeline reach (`TimelineRange`). Re-anchors the window at
    /// now while still auto-following, otherwise re-clamps it into the new
    /// reach, then rebuilds the strip and re-fires the window queries.
    pub fn set_timeline_range(&mut self, range: TimelineRange) {
        if self.timeline.range == range {
            return;
        }
        self.timeline.range = range;
        if self.timeline.auto_follow {
            self.sync_window_to_now();
        } else {
            let total = self.timeline_total_buckets();
            let len = self.timeline.len.buckets(total);
            self.timeline.start_bucket = self.timeline.start_bucket.clamp(0, (total - len).max(0));
        }
        self.rebuild_histogram();
        self.mark_dirty();
    }

    /// Reposition the window to track wall-clock "now" and mark auto-follow
    /// on. Called at startup, after every extent refresh while still
    /// auto-following, on a window-length change while still auto-following,
    /// and by the explicit "now" control. No-op with no extent yet.
    ///
    /// When nothing stored is recent enough to fall inside that window (a
    /// stale cache at launch), the window ends at the newest data instead
    /// and the map says so (`stale_window`), rather than opening empty.
    pub fn sync_window_to_now(&mut self) {
        self.map.stale_notice = None;
        let Some(extent) = self.timeline_extent() else {
            return;
        };
        let len = self.timeline.len.buckets(self.timeline_total_buckets());
        let now = chrono::Utc::now().timestamp();
        let anchor = stale_window::stale_anchor_end(&self.histogram_raw, self.extent, now, len);
        let start = stale_window::follow_start_bucket(extent, len, now, anchor);
        // The histogram-arrival re-sync has no caller that re-queries, so a
        // moved window marks itself dirty.
        if start != self.timeline.start_bucket {
            self.timeline.start_bucket = start;
            self.dirty = true;
        }
        if let Some(end) = anchor {
            self.map.stale_notice = Some(stale_window::notice(self.current_window(), end));
        }
    }

    /// Apply the timeline panel's typed start/end inputs as the window.
    /// A typed range is an explicit "look anywhere", so it opens the reach to
    /// [`TimelineRange::Full`] (a date in 2025 must actually be reachable),
    /// takes the window off auto-follow, and clears any prior error. On
    /// failure it leaves the window untouched and records the error.
    pub fn apply_custom_range(&mut self) {
        let Some(extent) = self.extent else { return };
        match parse_custom_range(
            &self.timeline.custom_start_input,
            &self.timeline.custom_end_input,
            extent,
        ) {
            Ok((start_bucket, len_buckets)) => {
                self.timeline.range = TimelineRange::Full;
                self.timeline.start_bucket = start_bucket;
                self.timeline.len = WindowLen::Custom(len_buckets);
                self.timeline.auto_follow = false;
                self.timeline.custom_range_error = None;
                self.rebuild_histogram();
                self.mark_dirty();
            }
            Err(msg) => self.timeline.custom_range_error = Some(msg.to_string()),
        }
    }

    pub fn current_window(&self) -> Option<EpochWindow> {
        let (start, _) = self.timeline_extent()?;
        let len = self.timeline.len.buckets(self.timeline_total_buckets());
        let ws = start + self.timeline.start_bucket * BUCKET_SECS;
        Some((ws, ws + len * BUCKET_SECS))
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Toggle live GDELT online mode and tell the ingest worker.
    pub fn set_online(&mut self, on: bool) {
        self.online = on;
        self.ingest_handle.set_online(on);
    }

    /// Switch one live source on or off: tell the ingest worker and persist.
    /// This is not the global online pause — a source switched off here stays
    /// off across a pause/resume cycle and across restarts.
    pub fn set_source_enabled(&mut self, source: SourceId, on: bool) {
        let was_off = self.disabled_sources.contains(&source);
        if was_off != on {
            return;
        }
        if on {
            self.disabled_sources.retain(|s| *s != source);
        } else {
            self.disabled_sources.push(source);
        }
        self.ingest_handle.set_source_enabled(source, on);
        if let Err(e) = self
            .settings
            .set(DISABLED_SOURCES_KEY, &self.disabled_sources)
        {
            tracing::warn!("saving disabled sources: {e}");
        }
    }

    /// Request an immediate live fetch (manual refresh; only acts when online).
    pub fn fetch_now(&self) {
        self.ingest_handle.fetch_now();
    }

    /// Change the events retention cap: apply to storage and persist. The next
    /// ingest prunes to the new window.
    pub fn set_retention(&mut self, days: Option<u32>) {
        if self.retention_days == days {
            return;
        }
        self.retention_days = days;
        self.store.set_retention(days);
        if let Err(e) = self.settings.set("retention_days", &days) {
            tracing::warn!("saving retention: {e}");
        }
    }

    /// Kick off a Parquet session export into a fresh timestamped directory
    /// under the app data dir (the M4 handoff layout).
    pub fn start_export(&mut self) {
        if self.pending_export.is_some() {
            return;
        }
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let dir = self
            .data_dir
            .join("exports")
            .join(format!("session-{stamp}"));
        self.export_status = Some("exporting…".into());
        self.pending_export = Some(self.store.export_parquet(dir));
    }

    /// Fire the two cell-scoped inspector queries (docs/VISUALIZATION.md V2
    /// item 7). Both go through `Reply<T>` like every other query — the UI
    /// thread polls them per frame and never blocks on storage.
    fn fire_region_queries(&mut self, cell: u64, window: EpochWindow) {
        self.pending_detail = Some(self.store.region_detail(cell, window));
        // History ends at the window end, so scrubbing back in time shows the
        // baseline as it stood then rather than as it stands now.
        let span_start =
            window.1 - i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * SECS_PER_DAY;
        self.history_span = Some((span_start, window.1));
        self.pending_history = Some(self.store.region_history(cell, window.1));
        self.pending_ledger =
            Some(
                self.store
                    .region_events(cell, window, self.ledger_offset, LEDGER_PAGE_SIZE),
            );
    }

    /// Jump the ledger to a new page offset and re-query just that page.
    /// Record that the reading guide has been dismissed, so it stops opening
    /// on launch. A failure here only costs one extra showing next run.
    pub fn mark_how_to_read_seen(&mut self) {
        if let Err(e) = self.settings.set(crate::how_to_read::SEEN_KEY, &true) {
            tracing::warn!("saving how-to-read flag: {e}");
        }
    }

    pub fn set_ledger_offset(&mut self, offset: usize) {
        self.ledger_offset = offset;
        if let (Some(cell), Some(window)) = (self.selected_cell, self.current_window()) {
            self.pending_ledger =
                Some(
                    self.store
                        .region_events(cell, window, self.ledger_offset, LEDGER_PAGE_SIZE),
                );
        }
    }

    /// Switch top-level pages. The Daily Events day list is queried on first
    /// entry rather than at startup: a session that never leaves the map
    /// should not pay for a full-table day rollup.
    pub fn set_page(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        self.page = page;
        if matches!(page, Page::DailyEvents)
            && !self.digest_days_loaded
            && self.pending_digest_days.is_none()
        {
            self.pending_digest_days = Some(self.store.digest_days(crate::daily_events::DAY_LIMIT));
        }
    }

    /// Show a day: clear whatever the previous day left on screen, then load
    /// its cached digest (if any). Cheap — a cache read, never an API call.
    pub fn select_digest_day(&mut self, day: DayKey) {
        if self.digest_day == Some(day) {
            return;
        }
        self.digest_day = Some(day);
        self.digest = None;
        self.digest_error = None;
        // Drops any in-flight load for the previous day, so a slow reply can
        // never land under the new day's heading.
        self.pending_digest_load = Some(self.store.load_digest(day));
        // A facts query for the old day is likewise abandoned; a *generation*
        // already handed to the worker is not — it still gets cached, it just
        // isn't displayed until the user comes back to that day.
        self.pending_digest_facts = None;
    }

    /// A generation is in flight, or its facts query is. The page uses this
    /// to keep one paid call in flight at a time.
    pub fn digest_busy(&self) -> bool {
        self.digest_generating.is_some() || self.pending_digest_facts.is_some()
    }

    /// The cache read for the selected day has not landed yet.
    pub fn digest_loading(&self) -> bool {
        self.pending_digest_load.is_some()
    }

    /// Begin writing a day: read its facts from storage, then hand them to
    /// the digest worker. Guarded so a double-click cannot spend two calls.
    pub fn start_digest(&mut self, day: DayKey) {
        if self.digest_generating.is_some() || self.pending_digest_facts.is_some() {
            return;
        }
        self.digest_error = None;
        self.pending_digest_facts = Some(self.store.digest_facts(day));
    }

    fn advance_playback(&mut self, ctx: &egui::Context) {
        if !self.timeline.playing || self.extent.is_none() {
            return;
        }
        const SECS_PER_STEP: f32 = 0.4;
        self.timeline.accum += ctx.input(|i| i.stable_dt).min(0.25);
        let total = self.timeline_total_buckets();
        let len = self.timeline.len.buckets(total);
        let max_start = (total - len).max(0);
        while self.timeline.accum >= SECS_PER_STEP {
            self.timeline.accum -= SECS_PER_STEP;
            self.timeline.start_bucket += 1;
            if self.timeline.start_bucket > max_start {
                self.timeline.start_bucket = 0; // loop the replay
            }
            self.dirty = true;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }

    /// Keep an auto-following window on wall-clock "now" after a batch that
    /// changed no data: the extent is unchanged, so only re-anchor locally and
    /// requery the map if the window actually moved.
    fn follow_now_without_new_data(&mut self) {
        if !self.timeline.auto_follow {
            return;
        }
        let before = self.current_window();
        self.sync_window_to_now();
        if self.current_window() != before {
            self.dirty = true;
            self.rebuild_histogram();
        }
    }

    fn refresh_metadata(&mut self) {
        self.map_queries.invalidate();
        self.detail_prefetch.clear();
        for kind in ["extent", "log", "vocab", "histogram"] {
            self.stats.note(kind);
        }
        self.pending_extent = Some(self.store.time_extent());
        self.pending_log = Some(self.store.ingest_log(20));
        self.pending_vocab = Some(self.store.theme_vocab());
        self.pending_histogram = Some(self.store.timeline_histogram());
    }

    /// Re-project `histogram_raw` into the dense, bucket-index-aligned
    /// `timeline_histogram` array. Spans the *timeline reach* (7 days by
    /// default), not the raw storage extent — refreshed on ingest and on a
    /// reach change, never on scrub/window changes. Rows older than the
    /// reachable floor are simply skipped, so UCDP history does not inflate
    /// the strip.
    fn rebuild_histogram(&mut self) {
        let Some((extent_start, _)) = self.timeline_extent() else {
            self.timeline_histogram.clear();
            return;
        };
        let total = self.timeline_total_buckets().max(0) as usize;
        let mut dense = vec![HistogramBucket::default(); total];
        for p in &self.histogram_raw {
            let idx = (p.bucket_start - extent_start) / BUCKET_SECS;
            if idx < 0 || idx as usize >= dense.len() {
                continue; // stale row outside the current extent
            }
            let slot = &mut dense[idx as usize];
            // Family decides the lane, exhaustively — no catch-all arm, so a
            // sixth family has to be placed here rather than silently joining
            // whichever lane the fallthrough happened to be.
            match p.family {
                SignalFamily::MediaAttention => slot.attention_count += p.count,
                SignalFamily::Chatter => slot.chatter_count += p.count,
                SignalFamily::RecordedEvent | SignalFamily::OfficialAlert => {
                    if let Some(i) = HISTOGRAM_STACK_KINDS.iter().position(|&k| k == p.kind) {
                        slot.event_counts[i] += p.count;
                    }
                }
                // Declared, with no lane of its own yet.
                SignalFamily::Measurement => {}
            }
        }
        self.timeline_histogram = dense;
    }

    /// Select a cell the user picked from a list rather than the map, and fly
    /// the viewport to it (docs/VISUALIZATION.md V2 item 6). Selection still
    /// happens if the cell has no derivable center, so the inspector works
    /// even when the map cannot move.
    pub fn select_and_fly(&mut self, cell: u64) {
        let center = geo_utils::cell_center_lonlat(cell).ok();
        self.select_cell(cell, center);
        if let Some((lon, lat)) = center {
            self.map.fly_to(lon, lat);
        }
    }

    /// Space plays/pauses the timeline, arrows step the window one bucket,
    /// Esc closes the popover first and the selection second.
    fn map_keyboard(&mut self, ctx: &egui::Context) {
        let (space, left, right, esc) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if space && self.extent.is_some() {
            self.timeline.playing = !self.timeline.playing;
            self.timeline.accum = 0.0;
            if self.timeline.playing {
                self.timeline.auto_follow = false;
            }
        }
        if left || right {
            let total = self.timeline_total_buckets();
            let len = self.timeline.len.buckets(total);
            let max_start = (total - len).max(0);
            let step = if right { 1 } else { -1 };
            let next = (self.timeline.start_bucket + step).clamp(0, max_start);
            if next != self.timeline.start_bucket {
                self.timeline.start_bucket = next;
                self.timeline.auto_follow = false;
                self.mark_dirty();
            }
        }
        if esc {
            if self.pinned_marker.is_some() {
                self.pinned_marker = None;
            } else if self.region_popover {
                self.region_popover = false;
            } else if self.selected_cell.is_some() {
                self.clear_selection();
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_cell = None;
        self.detail = None;
        self.region_popover = false;
    }

    pub fn select_cell(&mut self, cell: u64, lonlat: Option<(f64, f64)>) {
        self.region_popover = true;
        self.selected_cell = Some(cell);
        self.detail = None;
        self.region_history.clear();
        self.ledger = None;
        self.ledger_offset = 0;
        self.selected_label = lonlat.and_then(|(lon, lat)| {
            self.countries
                .country_at(lon, lat)
                .map(|c| format!("{} ({})", c.name, c.iso_a3))
        });
        if let Some(window) = self.current_window() {
            self.fire_region_queries(cell, window);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.snapshotter.inject(ctx, raw_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_async();
        self.poll_tiles(&ctx);
        self.advance_playback(&ctx);
        self.bench_tick(&ctx);

        // `?` reopens the reading guide. Ignored while a text field has focus
        // so typing a question mark into the theme filter doesn't fire it.
        if !ctx.egui_wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::Questionmark))
        {
            self.show_how_to_read = !self.show_how_to_read;
        }
        if self.page == Page::Map && !ctx.egui_wants_keyboard_input() {
            self.map_keyboard(&ctx);
        }

        // Panel order matters in egui 0.35: sides first, central last.
        self.sidebar(ui);
        match self.page {
            // The player is a native child window, so leaving the Media page
            // has to take it down explicitly — otherwise it keeps painting
            // over whatever replaces it.
            Page::Map => {
                self.media_player.hide();
                // Timeline before the side rails, so it spans the full width
                // under them instead of leaving dead rail-coloured columns.
                self.timeline_panel(ui);
                self.map_filters_panel(ui);
                self.inspector_panel(ui);
                self.central_map(ui);
            }
            Page::Timeline => {
                self.media_player.hide();
                self.timeline_page(ui);
            }
            Page::DailyEvents => {
                self.media_player.hide();
                self.daily_events_page(ui);
            }
            Page::Media => self.media_page(ui, frame),
            Page::Settings => {
                self.media_player.hide();
                self.settings_page(ui);
            }
            Page::About => {
                self.media_player.hide();
                self.about_page(ui);
            }
        }
        self.log_window(&ctx);
        self.how_to_read_window(&ctx);
        // The guide's last page offers "Open Settings".
        if crate::how_to_read::take_open_settings_request(&ctx) {
            self.set_page(Page::Settings);
        }

        // Zoom crossed a rollup threshold → re-aggregate the cached buckets
        // at the new display resolution (no storage round-trip).
        if matches!(self.phase, Phase::Ready) {
            let deg_per_px = self.map.viewport.as_ref().map_or(0.225, |v| v.deg_per_px);
            if Self::heat_resolution(deg_per_px) != self.heat_res {
                self.rebuild_heatmap();
                // The alert overlay shares the heatmap's display resolution so
                // its cells line up with the shaded regions underneath.
                self.rebuild_alerts();
            }
        }

        if matches!(self.phase, Phase::Ready) {
            self.pump_map_queries(&ctx);
        }
        self.request_tiles(&ctx);
        self.persist_settings(&ctx);
        self.snapshotter.tick(&ctx);
    }
}

/// Rows per page in the inspector's event ledger (docs/VISUALIZATION.md V2
/// item 7 — the ledger paginates; it never scrolls unbounded).
pub const LEDGER_PAGE_SIZE: usize = 25;

const SECS_PER_DAY: i64 = 86_400;

/// Whether an ingest batch changed stored event rows (inserted or pruned),
/// i.e. whether extent, vocab, histogram and map queries can differ.
fn ingest_changed_events(report: &IngestReport) -> bool {
    report.inserted > 0 || report.pruned > 0
}

/// Clamp `extent`'s start to `now − 7 days`, bucket-aligned. This is the
/// whole of [`TimelineRange::Recent`]: the tail stays the raw extent's tail,
/// only the reachable past is bounded so a UCDP-long history cannot drag
/// the timeline back years.
fn clamp_recent_extent(extent: EpochWindow, now_epoch_s: i64) -> EpochWindow {
    let (start, end) = extent;
    let floor = bucket_start_epoch(now_epoch_s) - RECENT_REACH_BUCKETS * BUCKET_SECS;
    (start.max(floor), end)
}

/// Position `start_bucket` so the window's right edge sits at wall-clock
/// "now" (bucket-aligned), not at the raw data extent's tail. The extent's
/// own max timestamp is the wrong anchor for "current": it can sit behind
/// "now" (fresh launch, before every source has reported — UCDP in
/// particular publishes a month or more behind) or ahead of it
/// (NOAA alerts are timestamped by `onset`, which can be future-dated for a
/// watch/warning issued ahead of the event). Either way the extent's tail is
/// not "now", so it is not used as the anchor here — only as the clamp range.
fn now_anchored_start_bucket(extent: EpochWindow, len_buckets: i64, now_epoch_s: i64) -> i64 {
    let (start, end) = extent;
    let total = ((end - start) / BUCKET_SECS).max(1);
    let max_start = (total - len_buckets).max(0);
    let now_bucket = (bucket_start_epoch(now_epoch_s) - start).div_euclid(BUCKET_SECS);
    (now_bucket + 1 - len_buckets).clamp(0, max_start)
}

/// Format expected from the timeline panel's typed custom-range inputs.
pub const CUSTOM_RANGE_FORMAT: &str = "%Y-%m-%d %H:%M";

/// Parse a typed `(start, end)` UTC pair (`CUSTOM_RANGE_FORMAT`) into a
/// bucket-aligned `(start_bucket, len_buckets)` pair against `extent`,
/// clamped into the extent — the rest of the app assumes `start_bucket`
/// stays within `[0, total)`, same invariant `now_anchored_start_bucket`
/// keeps. `Err` carries a short message for display next to the inputs.
fn parse_custom_range(
    start_s: &str,
    end_s: &str,
    extent: EpochWindow,
) -> Result<(i64, i64), &'static str> {
    let parse = |s: &str| {
        chrono::NaiveDateTime::parse_from_str(s.trim(), CUSTOM_RANGE_FORMAT)
            .map(|dt| dt.and_utc().timestamp())
    };
    let start_ts = parse(start_s).map_err(|_| "start: expected YYYY-MM-DD HH:MM")?;
    let end_ts = parse(end_s).map_err(|_| "end: expected YYYY-MM-DD HH:MM")?;
    if end_ts <= start_ts {
        return Err("end must be after start");
    }
    let (ext_start, ext_end) = extent;
    let total = ((ext_end - ext_start) / BUCKET_SECS).max(1);
    let start_bucket = (bucket_start_epoch(start_ts) - ext_start)
        .div_euclid(BUCKET_SECS)
        .clamp(0, total - 1);
    let end_bucket = ((bucket_start_epoch(end_ts - 1) - ext_start).div_euclid(BUCKET_SECS) + 1)
        .clamp(start_bucket + 1, total);
    Ok((start_bucket, end_bucket - start_bucket))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_anchored_start_bucket_ends_the_window_at_nows_bucket() {
        let extent = (0, 10 * BUCKET_SECS); // 10 buckets: [0, 10)
        let now = 5 * BUCKET_SECS + 1_000; // inside bucket 5
        assert_eq!(now_anchored_start_bucket(extent, 4, now), 2);
    }

    /// The regression this function exists to fix: a NOAA `onset` timestamp
    /// (or any future-dated row) can stretch the extent's tail past "now".
    /// The window must still anchor at "now", not at that future tail.
    #[test]
    fn now_anchored_start_bucket_ignores_a_future_tail() {
        let extent = (0, 20 * BUCKET_SECS); // extent reaches 20 buckets out
        let now = 5 * BUCKET_SECS + 1_000; // "now" is only at bucket 5
        assert_eq!(now_anchored_start_bucket(extent, 4, now), 2);
    }

    /// The mirror case: "now" is newer than anything ingested yet (a fresh
    /// launch, or a source that hasn't reported this cycle). There is
    /// nothing to show for "now", so this falls back to the latest
    /// available data rather than pointing past the end of the extent.
    #[test]
    fn now_anchored_start_bucket_falls_back_to_the_tail_when_now_is_beyond_the_extent() {
        let extent = (0, 10 * BUCKET_SECS);
        let now = 20 * BUCKET_SECS;
        assert_eq!(now_anchored_start_bucket(extent, 4, now), 6); // total - len
    }

    #[test]
    fn now_anchored_start_bucket_clamps_to_zero_when_now_precedes_the_extent() {
        let extent = (10 * BUCKET_SECS, 20 * BUCKET_SECS);
        let now = 0;
        assert_eq!(now_anchored_start_bucket(extent, 4, now), 0);
    }

    /// An all-duplicate batch (the common steady-state re-fetch) or a
    /// failures-only batch must not trigger the full metadata + map refresh;
    /// any inserted or pruned row must.
    #[test]
    fn only_row_changing_batches_count_as_changed_events() {
        let report = |inserted, duplicates, failures, pruned| IngestReport {
            inserted,
            duplicates,
            failures,
            pruned,
        };
        assert!(!ingest_changed_events(&report(0, 0, 0, 0)));
        assert!(!ingest_changed_events(&report(0, 250, 0, 0)));
        assert!(!ingest_changed_events(&report(0, 0, 3, 0)));
        assert!(ingest_changed_events(&report(1, 250, 0, 0)));
        assert!(ingest_changed_events(&report(0, 0, 0, 4)));
    }

    #[test]
    fn clamp_recent_extent_bounds_the_past_to_seven_days() {
        // Extent starts 100 days back; the recent clamp must lift its start
        // to exactly `now - 7 days` (bucket-aligned) and keep the tail.
        let now = 1_000 * 86_400; // arbitrary epoch
        let start = now - 100 * 86_400;
        let end = now + 2 * 86_400;
        let (clamped_start, clamped_end) = clamp_recent_extent((start, end), now);
        assert_eq!(clamped_end, end);
        assert_eq!(
            clamped_start,
            bucket_start_epoch(now) - RECENT_REACH_BUCKETS * BUCKET_SECS
        );
    }

    #[test]
    fn clamp_recent_extent_leaves_a_short_extent_alone() {
        // A fresh install whose whole extent is already inside 7 days must
        // not be stretched — the clamp only raises the floor, never lowers it.
        let now = 2_000 * 86_400;
        let start = now - 2 * 86_400;
        let end = now;
        assert_eq!(clamp_recent_extent((start, end), now), (start, end));
    }

    #[test]
    fn recent_reach_keeps_the_window_within_seven_days() {
        // Mirror of the default experience: a months-long extent, reach
        // `Recent`, window `D1`. `now_anchored_start_bucket` over the clamped
        // extent must place the 1-day window at the very end of the last 7
        // days — never back at the raw extent's 2025-era start.
        let now = 500 * 86_400;
        let raw = (now - 200 * 86_400, now);
        let (cs, ce) = clamp_recent_extent(raw, now);
        let total = (ce - cs) / BUCKET_SECS;
        assert_eq!(total, RECENT_REACH_BUCKETS);
        let start = now_anchored_start_bucket((cs, ce), 4, now);
        assert_eq!(start, total - 4); // last four buckets = last day
    }

    #[test]
    fn parse_custom_range_bucket_aligns_a_valid_typed_range() {
        // Extent: epoch 0 .. 10 buckets. Typed range: bucket-aligned
        // 1970-01-01 06:00 .. 1970-01-01 18:00 = buckets [1, 3).
        let extent = (0, 10 * BUCKET_SECS);
        let (start_bucket, len) =
            parse_custom_range("1970-01-01 06:00", "1970-01-01 18:00", extent).unwrap();
        assert_eq!((start_bucket, len), (1, 2));
    }

    #[test]
    fn parse_custom_range_rejects_end_before_start() {
        let extent = (0, 10 * BUCKET_SECS);
        assert!(parse_custom_range("1970-01-01 18:00", "1970-01-01 06:00", extent).is_err());
    }

    #[test]
    fn parse_custom_range_rejects_unparseable_input() {
        let extent = (0, 10 * BUCKET_SECS);
        assert!(parse_custom_range("not a date", "1970-01-01 18:00", extent).is_err());
        assert!(parse_custom_range("1970-01-01 06:00", "also not a date", extent).is_err());
    }

    #[test]
    fn parse_custom_range_clamps_into_the_extent() {
        // Both ends fall far outside the 10-bucket extent; the result must
        // still land inside [0, total) so start_bucket's usual invariant
        // (see now_anchored_start_bucket) holds for a typed range too.
        let extent = (0, 10 * BUCKET_SECS);
        let (start_bucket, len) =
            parse_custom_range("1969-01-01 00:00", "1975-01-01 00:00", extent).unwrap();
        assert_eq!((start_bucket, len), (0, 10));
    }
}
