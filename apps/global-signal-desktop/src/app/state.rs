//! The app's plain state types: page and phase, map filters, heat metric,
//! timeline window and reach, the histogram strip, and the filter-save step.

use core_types::EventKind;
use serde::{Deserialize, Serialize};

/// What to do this frame with filters that first went unsaved at
/// `dirty_since`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FilterSave {
    /// A pointer button is held (mid-drag). Its release is an input event
    /// that repaints, so no wake-up is needed.
    Hold,
    /// Write now.
    Now,
    /// Not yet; repaint after this long so an idle UI still saves.
    After(std::time::Duration),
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
    /// Show science & tech news (`core_types::SCIENCE_TECH_TOPIC`) as its
    /// own pink markers. Independent of the kind toggles: these rows are
    /// never "News attention" or "Other events", and never in any heat or
    /// count. On by default; `serde(default)` keeps older settings loadable.
    #[serde(default = "default_true")]
    pub science_markers: bool,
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
            science_markers: true,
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
