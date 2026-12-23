//! Public row, report and error types returned by the storage actor.

use std::path::PathBuf;

use core_types::{EventKind, LocationPrecision, LocationRole, SignalFamily, SourceId};
use daily_digest::DayKey;

/// Version of the *facts* a cached Daily Events digest was generated from.
///
/// Bump when a change alters what the day's numbers mean, not merely how they
/// are stored. v1 is the family split: before it, chatter rollups were counted
/// as media attention, so pre-v1 prose describes a day that never happened.
/// Cached rows below this version are dropped rather than shown.
pub const DIGEST_FACTS_SCHEMA_VERSION: i32 = 1;

/// Cap on rows returned to the UI in one query, as a memory safety valve.
pub(crate) const MAX_POINT_ROWS: usize = 100_000;
/// Rows examined for a region detail; plenty for one cell and one window.
pub(crate) const MAX_DETAIL_ROWS: usize = 5_000;
/// Attention rows scanned when counting a day's distinct outlet domains.
/// The domains live inside a JSON array column, so the set is built in Rust
/// rather than SQL; this caps the memory that costs. Well above a real day's
/// attention volume — `distinct_outlets` is documented as "over the rows
/// scanned" precisely because this cap exists.
pub(crate) const MAX_DIGEST_OUTLET_ROWS: usize = 50_000;
/// Source-link groups retained for one inspector query. Each row can contain
/// more than one URL, while global URL dedup prevents repeated actions.
pub(crate) const MAX_SOURCE_LINK_ROWS: usize = 40;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("duckdb: {0}")]
    Duck(#[from] duckdb::Error),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage actor unavailable: {0}")]
    Actor(String),
    #[error("corrupt row: {0}")]
    Corrupt(String),
    /// Another process (usually a second copy of the desktop) holds the
    /// database file open. DuckDB allows one writer process per file.
    #[error("database {} is in use by another process", .0.display())]
    Locked(PathBuf),
}

/// Result of one ingest batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IngestReport {
    pub inserted: usize,
    /// Events whose id already existed (idempotent re-ingest).
    pub duplicates: usize,
    /// Failed records written to `ingest_log`.
    pub failures: usize,
    /// Events dropped by the retention cap this batch (0 when disabled).
    pub pruned: usize,
}

/// Slim row for the marker layer. Only City/Exact-precision records are
/// returned as points (precision rendering contract).
#[derive(Debug, Clone)]
pub struct EventPoint {
    pub id: u64,
    pub lat: f64,
    pub lon: f64,
    pub family: SignalFamily,
    pub kind: EventKind,
    /// What this point's coordinates are a statement about. The map layer
    /// checks it: a publisher-origin record is not evidence about the place
    /// it is drawn on (docs/SIGNAL_MODEL.md).
    pub location_role: LocationRole,
    pub precision: LocationPrecision,
    pub confidence: f32,
    pub ts_epoch_s: i64,
    /// Volume in this record's family unit — articles, records, alerts, or
    /// posts. Never summed across families.
    pub volume_count: u32,
    pub headline: Option<String>,
    /// Outlet domains behind a media-attention record; empty for records with
    /// no outlet (chatter, alerts, ACLED). Used by the on-map source popup.
    pub outlet_domains: Vec<String>,
    /// 0.0–1.0 when the source provides one (docs/VISUALIZATION.md V1 item 3).
    pub severity: Option<f32>,
    pub source: SourceId,
    /// Any URL on this record classifies as video (`core_types::is_video_url`).
    pub has_video: bool,
    /// A science & tech news record ([`core_types::SCIENCE_TECH_TOPIC`]):
    /// drawn in its own colour under its own toggle, never as the kind's.
    pub science_tech: bool,
}

/// One `(bucket, family, kind)` count from the full-extent timeline histogram
/// query. Every family is returned; the caller decides which lane each one
/// belongs to. `family` is what that decision must be made on — `kind` alone
/// cannot say whether a row is stackable (docs/SIGNAL_MODEL.md).
#[derive(Debug, Clone, Copy)]
pub struct TimelineHistogramPoint {
    pub bucket_start: i64,
    pub family: SignalFamily,
    pub kind: EventKind,
    pub count: u32,
}

/// One H3 cell carrying NOAA/NWS weather alerts in a window — the input to
/// the map's alert overlay (docs/VISUALIZATION.md V3 item 8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlertCell {
    pub h3_cell: u64,
    /// Peak alert severity in the cell, 0..1. Alerts whose NWS severity is
    /// `Unknown` carry no severity at all and contribute 0 — the layer's dark
    /// end therefore means "an alert with no severity claim", not "mild".
    pub severity: f32,
    pub alerts: u32,
}

/// One headline row in the place drill-down: source metadata only, never an
/// article body.
#[derive(Debug, Clone)]
pub struct HeadlineRow {
    pub ts_epoch_s: i64,
    pub family: SignalFamily,
    pub kind: EventKind,
    /// The adapter the record came from; the outlet, when there is one, is in
    /// `outlet_domains`.
    pub source: SourceId,
    pub headline: String,
    pub outlet_domains: Vec<String>,
    /// Links the upstream record carried (article, report, post page). The UI
    /// opens them only when clicked.
    pub urls: Vec<String>,
    pub confidence: f32,
    pub precision: LocationPrecision,
    /// What the coordinates mean for this record (docs/SIGNAL_MODEL.md).
    pub location_role: LocationRole,
    /// The admin-1 area the source named, when it named one.
    pub admin1: Option<String>,
    /// Volume in `family`'s own unit — see docs/SIGNAL_MODEL.md.
    pub volume_count: u32,
    /// A science & tech news record: listed in its own "Science & tech"
    /// group, never under its family.
    pub science_tech: bool,
}

/// Real source links associated with one record in the selected region.
/// The UI identifies known video hosts/direct media URLs, but retains the
/// original source and headline so it never implies a stronger match than the
/// upstream record provides.
#[derive(Debug, Clone)]
pub struct SourceLinkRow {
    pub ts_epoch_s: i64,
    pub source: SourceId,
    pub kind: EventKind,
    pub headline: Option<String>,
    pub urls: Vec<String>,
}

/// Aggregated detail for one place (an H3 cell or a country) over a window.
///
/// `counts_by_kind`, `total_articles` and `chatter_posts` are exact. Themes,
/// outlets, headlines, links and confidence come from the newest
/// `rows_scanned` records; `truncated` says when that was not all of them.
#[derive(Debug, Clone, Default)]
pub struct RegionDetail {
    pub counts_by_kind: Vec<(EventKind, u32)>,
    /// Records the per-row fields were built from, newest first.
    pub rows_scanned: u32,
    /// The window held more records than the scan cap.
    pub truncated: bool,
    pub top_themes: Vec<(String, u32)>,
    pub headlines: Vec<HeadlineRow>,
    pub source_links: Vec<SourceLinkRow>,
    /// Attention-only by construction: outlets are counted from
    /// `MediaAttention` records and nothing else (docs/SIGNAL_MODEL.md).
    pub distinct_outlets: u32,
    pub mean_confidence: f32,
    /// Attention-only by construction. Volume from other families is measured
    /// in records, alerts, or posts and is never added in here.
    pub total_articles: u64,
    /// Posts counted by `Chatter` rollups in this cell/window, kept in its own
    /// field precisely so it can never be added to `total_articles`.
    pub chatter_posts: u64,
    /// Window-composed score components (`analytics::compose_window` over
    /// this cell's stored buckets); `None` when the window holds no buckets,
    /// and always `None` for a country — per-cell scores do not add up.
    pub scores: Option<analytics::WindowScores>,
    /// Share of the cell's records geocoded only to country/admin1 level.
    /// High values earn a low-confidence badge in the UI.
    pub coarse_share: f32,
    /// Trailing 28-day median (records per 6 h) behind the newest bucket in
    /// the window — shown alongside the spike bar for context.
    pub baseline_hint: Option<f32>,
}

/// One 6-h bucket of a region's own history (docs/VISUALIZATION.md V2 item 7).
/// Counts and baseline together are what make the spike component *visible*
/// rather than just a number.
#[derive(Debug, Clone, Copy)]
pub struct RegionHistoryPoint {
    pub bucket_start: i64,
    pub event_count: u32,
    pub attention_count: u32,
    /// Trailing 28-day median records/6 h behind this bucket.
    pub baseline: f32,
    /// Too little history behind this bucket for the baseline to mean
    /// anything — drawn as a gap in the band, never as a confident zero.
    pub spike_cold_start: bool,
}

impl RegionHistoryPoint {
    /// Total records, the same quantity `baseline` is a median of.
    pub fn records(&self) -> u32 {
        self.event_count + self.attention_count
    }
}

/// One row of the region event ledger (docs/VISUALIZATION.md V2 item 7).
///
/// `headline` is source metadata only — for ACLED it is the structural event
/// label ("Armed clash"), because the `notes` narrative is never fetched into
/// `normalize_event` and the schema has no column for it. Nothing here can
/// carry an article body.
#[derive(Debug, Clone)]
pub struct LedgerRow {
    pub id: u64,
    pub ts_epoch_s: i64,
    pub kind: EventKind,
    pub source: SourceId,
    pub precision: LocationPrecision,
    pub confidence: f32,
    pub severity: Option<f32>,
    pub headline: Option<String>,
    pub outlet_domains: Vec<String>,
    pub urls: Vec<String>,
    /// Distinct outlets on record as reporting this event: the larger of the
    /// source's own count (`distinct_source_count`, GDELT `NumSources`) and,
    /// for GDELT, the outlets that mentioned it in later windows
    /// (`event_mentions`, migration 0007). Reporting breadth, not
    /// confirmation.
    pub outlets: u32,
}

/// One page of a region's event ledger, plus the total so the UI can show
/// where the page sits without fetching everything.
#[derive(Debug, Clone, Default)]
pub struct RegionEventsPage {
    pub rows: Vec<LedgerRow>,
    /// Discrete events matching the query across all pages.
    pub total: u64,
    /// Row offset `rows` starts at.
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct IngestLogRow {
    pub ts_epoch_s: i64,
    pub source: String,
    pub reason: String,
    pub raw_excerpt: String,
}

/// Outcome of one coverage attempt, persisted in `coverage_ledger`
/// (docs/ROADMAP.md § M9.1 A4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageStatus {
    /// The window was fetched completely.
    Ok,
    /// The window could not be fetched (transport error, rate limit).
    Failed,
    /// The window was fetched but the provider served only part of it
    /// (DOC's silent one-slot truncation, docs/adr/0002-gdelt-gkg-over-geo.md).
    Truncated,
}

impl CoverageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CoverageStatus::Ok => "ok",
            CoverageStatus::Failed => "failed",
            CoverageStatus::Truncated => "truncated",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ok" => Some(CoverageStatus::Ok),
            "failed" => Some(CoverageStatus::Failed),
            "truncated" => Some(CoverageStatus::Truncated),
            _ => None,
        }
    }
}

/// One coverage-ledger row (docs/ROADMAP.md § M9.1 A4). `provider`,
/// `config_hash`, and `adapter_version` are opaque identities supplied by the
/// caller — storage only persists and queries them. The window is `[start,
/// end)` epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageWindow {
    pub provider: String,
    pub config_hash: String,
    pub adapter_version: String,
    pub window_start: i64,
    pub window_end: i64,
    pub status: CoverageStatus,
    /// ETag / 15-minute filename / error excerpt, as supplied by the caller.
    pub detail: Option<String>,
}

/// Result of a Parquet session export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub dir: PathBuf,
    pub events: u64,
    pub buckets: u64,
    pub baselines: u64,
}

/// Result of a versioned snapshot publish under a publish root (M4 handoff:
/// `services/workers` calls this; `services/api` reads the `LATEST` pointer
/// it writes). See docs/API.md.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishReport {
    /// Snapshot version directory name, e.g. `v1752624000123`.
    pub version: String,
    /// `{root}/{version}` — the same hive-partitioned layout as
    /// [`ExportReport`]/`export_parquet`.
    pub dir: PathBuf,
    pub events: u64,
    pub buckets: u64,
    pub baselines: u64,
    pub published_at_epoch_s: i64,
}

/// One persisted baseline row (trailing median as of the newest data day).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaselineDbRow {
    pub h3_cell: u64,
    pub tod_bucket: u8,
    pub baseline: f64,
    pub sample_days: u32,
    pub computed_at_epoch_s: i64,
}

/// Epoch-seconds window `[start, end)` as used by all queries.
pub type EpochWindow = (i64, i64);

/// One UTC day that has data, for the Daily Events day picker. The two counts
/// stay separate here too — a day can be busy in one half and empty in the
/// other, and collapsing them would hide exactly that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestDay {
    pub day: DayKey,
    pub attention_records: u64,
    pub event_records: u64,
    /// Whether a generated digest is already cached for this day.
    pub cached: bool,
}
