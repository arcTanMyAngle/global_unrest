//! App state machine: ingest → storage → queries → layers → panels.
//!
//! The UI thread never blocks: every storage call returns a `Reply` that is
//! polled once per frame, and the storage actor requests a repaint whenever
//! a reply lands.

use std::sync::mpsc;

use core_types::{
    BUCKET_SECS, EventKind, GeoTemporalEvent, IngestFailure, LocationRole, RegionBucket,
    SignalFamily, SourceId, bucket_start_epoch,
};
use daily_digest::{DayDigest, DayKey, DigestFacts};
use geo_utils::CountryIndex;
use renderer::{BasemapLayer, HaloLayer, HeatmapLayer, MapStyle, MarkerInput, MarkerLayer, TileId};
use serde::{Deserialize, Serialize};
use storage::{
    DigestDay, EpochWindow, EventPoint, ExportReport, IngestLogRow, IngestReport, RegionDetail,
    RegionEventsPage, RegionHistoryPoint, Reply, SettingsDb, StorageHandle, TimelineHistogramPoint,
};

use crate::digest::{DigestHandle, DigestMsg};
use crate::ingest::{self, IngestHandle, IngestMsg, SourceStatus};
use crate::map_view::{MapView, PinnedMarker};
use crate::media::{MediaHandle, MediaMsg, MediaSession};
use crate::tiles::TileMsg;
use crate::video::VideoPlayer;

/// Natural Earth 1:110m countries (public domain; attribution in README).
pub const NE_COUNTRIES: &str =
    include_str!("../../../assets/natural_earth/ne_110m_admin_0_countries.geojson");

/// Settings key holding the sources the user has switched off. `SettingsDb` is
/// a schemaless key/value store, so a new key needs no migration; the `_v1`
/// suffix is how this repo retires a value shape instead.
const DISABLED_SOURCES_KEY: &str = "disabled_sources_v1";

/// How long changed filters wait before they are written to settings. A
/// slider drag or a burst of typing changes `Filters` every frame; writing
/// each one would put a SQLite write on the UI thread per frame. Changes are
/// held while a pointer button is down and then saved at most this often, and
/// `Drop for App` flushes whatever is still unsaved at exit.
const FILTER_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// What to do this frame with filters that first went unsaved at
/// `dirty_since`.
#[derive(Debug, PartialEq, Eq)]
enum FilterSave {
    /// A pointer button is held (mid-drag). Its release is an input event
    /// that repaints, so no wake-up is needed.
    Hold,
    /// Write now.
    Now,
    /// Not yet; repaint after this long so an idle UI still saves.
    After(std::time::Duration),
}

fn filter_save_step(
    dirty_since: std::time::Instant,
    now: std::time::Instant,
    pointer_down: bool,
) -> FilterSave {
    if pointer_down {
        return FilterSave::Hold;
    }
    let waited = now.saturating_duration_since(dirty_since);
    if waited >= FILTER_SAVE_DEBOUNCE {
        FilterSave::Now
    } else {
        FilterSave::After(FILTER_SAVE_DEBOUNCE - waited)
    }
}

pub enum Phase {
    Loading(String),
    Ready,
    Error(String),
}

/// Which top-level view is on screen. Every page is one click away from the
/// sidebar. The map, digest, and media pages stay separate pages rather than
/// panels inside the map: the digest shows generated prose, not stored
/// records, and the embedded player is a native child window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Map,
    /// The time-window controls and per-bucket history at full size. The map
    /// keeps a compact copy of the same controls, because scrubbing time is
    /// how the map is used; this page is the roomier version.
    Timeline,
    DailyEvents,
    /// On-demand video lookup for one named place (`crate::media_page`). Its
    /// own page for a mechanical reason as well as an editorial one: the
    /// embedded player is a native child window that paints over any egui
    /// layout sharing its rectangle.
    Media,
    Settings,
    About,
}

/// One normalized batch awaiting ingest (events + normalization failures).
type Batch = (Vec<GeoTemporalEvent>, Vec<IngestFailure>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeatMetric {
    Attention,
    Events,
    /// Peak distinct outlet domains in any 6 h bucket of the window.
    Diversity,
    /// Attention ↔ unrest divergence (docs/VISUALIZATION.md V2 item 5): a
    /// diverging metric, not an intensity, so it takes its own palette and
    /// its own build path in `rebuild_heatmap`.
    Divergence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Filters {
    pub protest: bool,
    pub conflict: bool,
    pub disruption: bool,
    pub other: bool,
    /// City-wide daily crime totals (hexagon markers). Its own toggle because
    /// crime is not unrest and never enters scoring. `serde(default)` keeps
    /// settings saved before this toggle existed loadable.
    #[serde(default = "default_true")]
    pub crime: bool,
    /// Show news-attention observations as point markers too (the heatmap
    /// always carries attention; markers default to discrete events only).
    pub attention_markers: bool,
    /// Show aggregate chatter rollups as point markers. Off by default and
    /// separate from `attention_markers` because posts are not coverage: the
    /// two are counted in different units and drawn in different colours
    /// (docs/SIGNAL_MODEL.md). `serde(default)` keeps settings saved before
    /// this toggle existed loadable.
    #[serde(default)]
    pub chatter_markers: bool,
    pub min_confidence: f32,
    pub show_heatmap: bool,
    pub show_markers: bool,
    /// Pulsing rings on cells whose spike score clears
    /// `analytics::weights::SPIKE_HALO_THRESHOLD`. `serde(default)` keeps
    /// settings saved before this toggle existed loadable.
    #[serde(default = "default_true")]
    pub show_spike_halos: bool,
    /// NOAA/NWS weather-alert cell overlay (docs/VISUALIZATION.md V3 item 8).
    /// `serde(default)` keeps settings saved before this toggle existed
    /// loadable.
    #[serde(default = "default_true")]
    pub show_alerts: bool,
    // --- orientation (docs/VISUALIZATION.md V3 item 9) ---
    #[serde(default = "default_true")]
    pub show_graticule: bool,
    #[serde(default = "default_true")]
    pub show_labels: bool,
    /// EPSG:4326 imagery layer (docs/BASEMAP.md). Off by default — it starts
    /// recurring third-party traffic as a side effect of panning once the
    /// tile worker lands, so it is opt-in. Phase 1 wires the compositing and
    /// scrim; Phase 2 loads textures.
    #[serde(default)]
    pub show_tiles: bool,
    /// Dim the map outside the selected cell. Off by default: dimming hides
    /// real data, so it stays something the user turns on.
    #[serde(default)]
    pub focus_selection: bool,
    pub heat_metric: HeatMetric,
    /// Selected themes; empty = no theme filtering. `serde(default)` keeps
    /// settings saved before M2 loadable.
    #[serde(default)]
    pub themes: Vec<String>,
    /// Only show markers whose record carries a classified video URL.
    #[serde(default)]
    pub video_only: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            protest: true,
            conflict: true,
            disruption: true,
            other: true,
            crime: true,
            attention_markers: false,
            chatter_markers: false,
            min_confidence: 0.0,
            show_heatmap: true,
            show_markers: true,
            show_spike_halos: true,
            show_alerts: true,
            show_graticule: true,
            show_labels: true,
            show_tiles: false,
            focus_selection: false,
            heat_metric: HeatMetric::Attention,
            themes: Vec::new(),
            video_only: false,
        }
    }
}

impl Filters {
    pub fn kinds_for_query(&self) -> Vec<EventKind> {
        let mut kinds = Vec::new();
        if self.protest {
            kinds.push(EventKind::Protest);
        }
        if self.conflict {
            kinds.push(EventKind::Conflict);
        }
        if self.disruption {
            kinds.push(EventKind::Disruption);
        }
        if self.other {
            kinds.push(EventKind::Other);
        }
        if self.crime {
            kinds.push(EventKind::Crime);
        }
        if self.attention_markers {
            kinds.push(EventKind::NewsAttention);
        }
        if self.chatter_markers {
            kinds.push(EventKind::Chatter);
        }
        kinds
    }
}

/// Timeline window length in buckets (6h each); `None` = whole extent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLen {
    H6,
    D1,
    D3,
    D7,
    All,
    /// A typed exact start/end range (`timeline_panel`'s custom-range
    /// inputs), stored as a bucket count rather than a preset. Never a
    /// member of `CHOICES` — it only exists once the user has typed one.
    Custom(i64),
}

impl WindowLen {
    pub const CHOICES: [WindowLen; 5] = [
        WindowLen::H6,
        WindowLen::D1,
        WindowLen::D3,
        WindowLen::D7,
        WindowLen::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WindowLen::H6 => "6 hours",
            WindowLen::D1 => "1 day",
            WindowLen::D3 => "3 days",
            WindowLen::D7 => "7 days",
            WindowLen::All => "all data",
            // The exact typed range is already shown next to the combo
            // (`current_window()`'s "start → end" label), so this generic
            // fallback never needs to carry the bucket count itself.
            WindowLen::Custom(_) => "custom",
        }
    }

    pub fn buckets(self, total: i64) -> i64 {
        match self {
            WindowLen::H6 => 1,
            WindowLen::D1 => 4,
            WindowLen::D3 => 12,
            WindowLen::D7 => 28,
            WindowLen::All => total,
            WindowLen::Custom(n) => n,
        }
        .min(total.max(1))
    }
}

/// How far back the timeline may reach. The raw storage extent can stretch
/// months back (UCDP in particular carries a long historical record), which
/// is exactly what a live dashboard must not do by default: an anchored
/// "today" strip would still let a scrub or playback run all the way back to
/// the oldest stored row. `Recent` clamps the reach to the last 7 days;
/// `Full` opens the whole stored extent for an explicit review of the older
/// record (UCDP included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineRange {
    /// Last 7 days (28 six-hour buckets), anchored at wall-clock now.
    Recent,
    /// The whole stored extent, UCDP history included.
    Full,
}

impl TimelineRange {
    pub const CHOICES: [TimelineRange; 2] = [TimelineRange::Recent, TimelineRange::Full];

    pub fn label(self) -> &'static str {
        match self {
            TimelineRange::Recent => "last 7 days",
            TimelineRange::Full => "full history",
        }
    }
}

/// Buckets of reach `TimelineRange::Recent` keeps: 7 days of 6h buckets.
const RECENT_REACH_BUCKETS: i64 = 7 * 4;

pub struct Timeline {
    pub len: WindowLen,
    pub start_bucket: i64,
    /// How far back the strip, playback, and scrub may reach
    /// ([`TimelineRange`]). Independent of `len`, which is the width of the
    /// selected window *within* that reach.
    pub range: TimelineRange,
    pub playing: bool,
    pub accum: f32,
    /// While `true`, every extent refresh and window-length change
    /// repositions the window to track wall-clock "now" (see
    /// `now_anchored_start_bucket`). Cleared the moment the user takes
    /// manual control (scrub, playback, or a typed custom range) so a
    /// background ingest tick can never yank them away from where they're
    /// looking; the timeline panel's "now" control turns it back on.
    pub auto_follow: bool,
    /// Typed custom-range text (`timeline_panel`'s "start"/"end" fields),
    /// `%Y-%m-%d %H:%M` UTC. Kept across frames so the user's partial input
    /// survives a redraw; applied on Enter, not on every keystroke.
    pub custom_start_input: String,
    pub custom_end_input: String,
    /// Set when the last apply attempt failed to parse; cleared on the next
    /// successful apply or edit. Shown next to the inputs.
    pub custom_range_error: Option<String>,
}

/// Kind order for the timeline histogram stack: the `RecordedEvent` kinds
/// plus `Alert`, which is stacked because an official alert *is* something
/// that happened, and drawn in its own colour because it is not unrest.
/// Attention and chatter are line overlays on their own scales, so neither
/// can be read off the same bar as an event count (docs/SIGNAL_MODEL.md).
pub const HISTOGRAM_STACK_KINDS: [EventKind; 5] = [
    EventKind::Protest,
    EventKind::Conflict,
    EventKind::Disruption,
    EventKind::Alert,
    EventKind::Other,
];

/// One column of the timeline histogram strip: stacked record counts by kind
/// (indexed by [`HISTOGRAM_STACK_KINDS`]), plus the two overlay counts. The
/// three are in different units and are never added together.
#[derive(Debug, Clone, Copy, Default)]
pub struct HistogramBucket {
    pub event_counts: [u32; 5],
    /// Articles' worth of coverage — `MediaAttention` records.
    pub attention_count: u32,
    /// Aggregate social rollups. Its own overlay so post volume can never be
    /// mistaken for coverage or for events.
    pub chatter_count: u32,
}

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

    pending_buckets: Option<Reply<Vec<RegionBucket>>>,
    pending_points: Option<Reply<Vec<EventPoint>>>,
    pending_alerts: Option<Reply<Vec<storage::AlertCell>>>,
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
        let store = StorageHandle::open(
            Some(data_dir.join("signals.duckdb")),
            Box::new(move || ctx.request_repaint()),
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
        let pending_extent = Some(store.time_extent());
        let pending_log = Some(store.ingest_log(20));
        let pending_vocab = Some(store.theme_vocab());
        let pending_histogram = Some(store.timeline_histogram());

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
            ingest_report: None,
            pending_log,
            ingest_log: None,
            show_log_window: false,
            show_how_to_read: !how_to_read_seen,
            disabled_sources,
            pending_extent,
            extent: None,
            pending_vocab,
            theme_vocab: None,
            pending_histogram,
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
            pending_buckets: None,
            pending_points: None,
            pending_alerts: None,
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
        };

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
    pub fn sync_window_to_now(&mut self) {
        let Some(extent) = self.timeline_extent() else {
            return;
        };
        let len = self.timeline.len.buckets(self.timeline_total_buckets());
        self.timeline.start_bucket =
            now_anchored_start_bucket(extent, len, chrono::Utc::now().timestamp());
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

    /// Poll every async reply; drive the phase machine.
    fn poll_async(&mut self) {
        // 1a. Drain all worker messages: queue live batches and apply status.
        if let Some(rx) = &self.ingest_rx {
            loop {
                match rx.try_recv() {
                    Ok(IngestMsg::Loaded {
                        events,
                        failures,
                        coverage,
                        origin,
                    }) => {
                        tracing::debug!(origin, events = events.len(), "batch queued for ingest");
                        self.ingest_queue.push_back((events, failures));
                        // Coverage is recorded independently of ingest: the
                        // ledger says "this window was fetched", whether or not
                        // its rows survived dedup (docs/ROADMAP.md § M9.1 A4).
                        for window in coverage {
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

        // 1b. One ingest in flight at a time: hand the next queued batch to the
        // storage actor. New live batches wait their turn (no double-ingest).
        if self.pending_ingest.is_none()
            && let Some((events, failures)) = self.ingest_queue.pop_front()
        {
            if !matches!(self.phase, Phase::Ready) {
                self.phase = Phase::Loading("storing events…".into());
            }
            self.pending_ingest = Some(self.store.ingest(events, failures));
        }

        // 2. Storage ingest finished → learn the data extent + failure log.
        if let Some(reply) = &self.pending_ingest
            && let Some(result) = reply.try_take()
        {
            self.pending_ingest = None;
            match result {
                Ok(report) => {
                    self.ingest_report = Some(report);
                    // A batch that changed no event rows (all duplicates)
                    // leaves extent, vocab, histogram and the map unchanged,
                    // so skip the four metadata queries and the map requery.
                    // Before Ready, keep refreshing: the extent reply is what
                    // leaves the "storing events…" phase.
                    if ingest_changed_events(&report) || !matches!(self.phase, Phase::Ready) {
                        self.refresh_metadata();
                    } else {
                        if report.failures > 0 {
                            self.pending_log = Some(self.store.ingest_log(20));
                        }
                        self.follow_now_without_new_data();
                    }
                }
                Err(e) => self.phase = Phase::Error(format!("ingest: {e}")),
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

        if let Some(reply) = &self.pending_alerts
            && let Some(result) = reply.try_take()
        {
            self.pending_alerts = None;
            match result {
                Ok(cells) => {
                    self.alert_cells = cells;
                    self.rebuild_alerts();
                }
                Err(e) => tracing::error!("alert cells query: {e}"),
            }
        }

        // 3. Window queries → rebuild layers.
        if let Some(reply) = &self.pending_buckets
            && let Some(result) = reply.try_take()
        {
            self.pending_buckets = None;
            match result {
                Ok(buckets) => {
                    self.window_buckets = buckets;
                    self.rebuild_heatmap();
                    self.rebuild_halos();
                    self.rebuild_top_movers();
                }
                Err(e) => tracing::error!("bucket query: {e}"),
            }
        }
        if let Some(reply) = &self.pending_points
            && let Some(result) = reply.try_take()
        {
            self.pending_points = None;
            match result {
                Ok(points) => self.rebuild_markers(points),
                Err(e) => tracing::error!("point query: {e}"),
            }
        }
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
    fn poll_tiles(&mut self, ctx: &egui::Context) {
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
    fn request_tiles(&mut self, ctx: &egui::Context) {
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

    fn fire_queries(&mut self) {
        let Some(window) = self.current_window() else {
            return;
        };
        let themes = (!self.filters.themes.is_empty()).then(|| self.filters.themes.clone());
        self.pending_buckets = Some(self.store.query_buckets(window, themes.clone()));
        self.pending_points = Some(self.store.query_points(
            window,
            Some(self.filters.kinds_for_query()),
            themes,
            self.filters.min_confidence,
            self.filters.video_only,
        ));
        self.pending_alerts = Some(self.store.alert_cells(window));
        if let Some(cell) = self.selected_cell {
            // The window moved under the existing page, so the old offset no
            // longer points at the same rows.
            self.ledger_offset = 0;
            self.fire_region_queries(cell, window);
        }
    }

    /// Heatmap display resolution for a zoom level: res-3 cells shrink to a
    /// few pixels at world zoom, so roll up to coarser H3 parents (derived
    /// via `geo_utils::cell_parent`; only res 3 is ever stored).
    fn heat_resolution(deg_per_px: f64) -> u8 {
        if deg_per_px >= 0.25 {
            1
        } else if deg_per_px >= 0.08 {
            2
        } else {
            core_types::H3_RESOLUTION
        }
    }

    fn rebuild_heatmap(&mut self) {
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
    fn rebuild_top_movers(&mut self) {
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
    fn rebuild_halos(&mut self) {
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
    fn rebuild_alerts(&mut self) {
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

    fn rebuild_markers(&mut self, mut points: Vec<EventPoint>) {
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

    /// Debounced filter persistence (see `FILTER_SAVE_DEBOUNCE`): a slider
    /// drag costs one write on release, not one per frame.
    fn persist_settings(&mut self, ctx: &egui::Context) {
        if self.filters == self.last_saved_filters {
            self.filters_dirty_since = None;
            return;
        }
        let now = std::time::Instant::now();
        let since = *self.filters_dirty_since.get_or_insert(now);
        match filter_save_step(since, now, ctx.input(|i| i.pointer.any_down())) {
            FilterSave::Hold => {}
            FilterSave::Now => self.save_filters(),
            FilterSave::After(wait) => ctx.request_repaint_after(wait),
        }
    }

    /// Write the current filters. A failed write is logged and not retried
    /// until the next change, so a broken settings file cannot cost a write
    /// attempt every frame.
    fn save_filters(&mut self) {
        if let Err(e) = self.settings.set("filters_live_v1", &self.filters) {
            tracing::warn!("saving filters: {e}");
        }
        self.last_saved_filters = self.filters.clone();
        self.filters_dirty_since = None;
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

        if self.dirty && matches!(self.phase, Phase::Ready) {
            self.dirty = false;
            self.fire_queries();
        }
        self.request_tiles(&ctx);
        self.persist_settings(&ctx);
        self.snapshotter.tick(&ctx);
    }
}

/// eframe drops the app when the window closes, so this is the exit flush
/// for a filter change still inside its debounce window. It runs before the
/// fields drop, while the settings connection is still open.
impl Drop for App {
    fn drop(&mut self) {
        if self.filters != self.last_saved_filters {
            self.save_filters();
        }
    }
}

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

/// Rows per page in the inspector's event ledger (docs/VISUALIZATION.md V2
/// item 7 — the ledger paginates; it never scrolls unbounded).
pub const LEDGER_PAGE_SIZE: usize = 25;

const SECS_PER_DAY: i64 = 86_400;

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
    fn filter_save_holds_during_drag_and_waits_out_the_debounce() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        // Mid-drag: never write, however long the button is held.
        assert_eq!(filter_save_step(t0, t0 + ms(5_000), true), FilterSave::Hold);
        // Fresh change: wait out the remainder of the window.
        assert_eq!(
            filter_save_step(t0, t0 + ms(100), false),
            FilterSave::After(FILTER_SAVE_DEBOUNCE - ms(100))
        );
        // Released after the window: one write now.
        assert_eq!(
            filter_save_step(t0, t0 + FILTER_SAVE_DEBOUNCE, false),
            FilterSave::Now
        );
        assert_eq!(filter_save_step(t0, t0 + ms(5_000), false), FilterSave::Now);
    }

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
