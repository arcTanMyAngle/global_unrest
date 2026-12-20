//! DuckDB analytics storage behind a dedicated actor thread, plus a small
//! rusqlite settings store.
//!
//! `duckdb::Connection` is `!Sync`, so a single OS thread owns it and
//! serializes all access; callers talk to it through [`StorageHandle`] and
//! get non-blocking [`Reply`] handles back. The UI polls `Reply::try_take`
//! each frame; tests use `Reply::wait`.
//!
//! DuckDB is **single-writer per file across processes**: the desktop app
//! owns its database exclusively through M3 (docs/ARCHITECTURE.md).

mod settings;

pub use settings::SettingsDb;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use chrono::Utc;
use daily_digest::{
    AttentionFacts, DayDigest, DayKey, DigestFacts, EventFact, EventFacts, HeadlineFact,
    MAX_HEADLINES, MAX_NOTABLE, MAX_PLACES, PlaceCount, row_level_permitted,
};

use core_types::{
    EventKind, GeoTemporalEvent, IngestFailure, LocationPrecision, LocationRole, RegionBucket,
    SignalFamily, SourceId, bucket_start_epoch,
};
use duckdb::{Connection, params};

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_scores.sql")),
    (3, include_str!("../migrations/0003_daily_digest.sql")),
    (4, include_str!("../migrations/0004_signal_families.sql")),
    (5, include_str!("../migrations/0005_coverage_ledger.sql")),
];

/// Version of the *facts* a cached Daily Events digest was generated from.
///
/// Bump when a change alters what the day's numbers mean, not merely how they
/// are stored. v1 is the family split: before it, chatter rollups were counted
/// as media attention, so pre-v1 prose describes a day that never happened.
/// Cached rows below this version are dropped rather than shown.
pub const DIGEST_FACTS_SCHEMA_VERSION: i32 = 1;

/// Cap on rows returned to the UI in one query, as a memory safety valve.
const MAX_POINT_ROWS: usize = 100_000;
/// Rows examined for a region detail; plenty for one cell and one window.
const MAX_DETAIL_ROWS: usize = 5_000;
/// Attention rows scanned when counting a day's distinct outlet domains.
/// The domains live inside a JSON array column, so the set is built in Rust
/// rather than SQL; this caps the memory that costs. Well above a real day's
/// attention volume — `distinct_outlets` is documented as "over the rows
/// scanned" precisely because this cap exists.
const MAX_DIGEST_OUTLET_ROWS: usize = 50_000;
/// Source-link groups retained for one inspector query. Each row can contain
/// more than one URL, while global URL dedup prevents repeated actions.
const MAX_SOURCE_LINK_ROWS: usize = 40;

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

/// One headline row in the region inspector.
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

#[derive(Debug, Clone)]
pub struct HeadlineRow {
    pub ts_epoch_s: i64,
    pub family: SignalFamily,
    pub kind: EventKind,
    pub headline: String,
    pub outlet_domains: Vec<String>,
    pub confidence: f32,
    pub precision: LocationPrecision,
    /// Volume in `family`'s own unit — see docs/SIGNAL_MODEL.md.
    pub volume_count: u32,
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

/// Aggregated detail for one region (H3 cell) over a window.
#[derive(Debug, Clone, Default)]
pub struct RegionDetail {
    pub h3_cell: u64,
    pub counts_by_kind: Vec<(EventKind, u32)>,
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
    /// this cell's stored buckets); `None` when the window holds no buckets.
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

enum Cmd {
    Ingest {
        events: Vec<GeoTemporalEvent>,
        failures: Vec<IngestFailure>,
        reply: mpsc::Sender<Result<IngestReport, StorageError>>,
    },
    SetRetention {
        days: Option<u32>,
    },
    PurgeSource {
        source: core_types::SourceId,
        reply: mpsc::Sender<Result<usize, StorageError>>,
    },
    TimeExtent {
        reply: mpsc::Sender<Result<Option<EpochWindow>, StorageError>>,
    },
    QueryBuckets {
        window: EpochWindow,
        themes: Option<Vec<String>>,
        reply: mpsc::Sender<Result<Vec<RegionBucket>, StorageError>>,
    },
    QueryPoints {
        window: EpochWindow,
        kinds: Option<Vec<EventKind>>,
        themes: Option<Vec<String>>,
        min_confidence: f32,
        video_only: bool,
        reply: mpsc::Sender<Result<Vec<EventPoint>, StorageError>>,
    },
    ThemeVocab {
        reply: mpsc::Sender<Result<Vec<(String, u32)>, StorageError>>,
    },
    TimelineHistogram {
        reply: mpsc::Sender<Result<Vec<TimelineHistogramPoint>, StorageError>>,
    },
    AlertCells {
        window: EpochWindow,
        reply: mpsc::Sender<Result<Vec<AlertCell>, StorageError>>,
    },
    RegionDetail {
        h3_cell: u64,
        window: EpochWindow,
        reply: mpsc::Sender<Result<RegionDetail, StorageError>>,
    },
    RegionHistory {
        h3_cell: u64,
        until_epoch_s: i64,
        reply: mpsc::Sender<Result<Vec<RegionHistoryPoint>, StorageError>>,
    },
    RegionEvents {
        h3_cell: u64,
        window: EpochWindow,
        offset: usize,
        limit: usize,
        reply: mpsc::Sender<Result<RegionEventsPage, StorageError>>,
    },
    IngestLog {
        limit: usize,
        reply: mpsc::Sender<Result<(u64, Vec<IngestLogRow>), StorageError>>,
    },
    RecordCoverage {
        window: CoverageWindow,
        reply: mpsc::Sender<Result<(), StorageError>>,
    },
    CoverageCovered {
        provider: String,
        config_hash: String,
        adapter_version: String,
        reply: mpsc::Sender<Result<Vec<EpochWindow>, StorageError>>,
    },
    Baselines {
        h3_cell: u64,
        reply: mpsc::Sender<Result<Vec<BaselineDbRow>, StorageError>>,
    },
    ExportParquet {
        dir: PathBuf,
        reply: mpsc::Sender<Result<ExportReport, StorageError>>,
    },
    PublishSnapshot {
        root: PathBuf,
        keep_last: Option<usize>,
        reply: mpsc::Sender<Result<PublishReport, StorageError>>,
    },
    DigestDays {
        limit: usize,
        reply: mpsc::Sender<Result<Vec<DigestDay>, StorageError>>,
    },
    DigestFactsFor {
        day: DayKey,
        reply: mpsc::Sender<Result<DigestFacts, StorageError>>,
    },
    LoadDigest {
        day: DayKey,
        reply: mpsc::Sender<Result<Option<DayDigest>, StorageError>>,
    },
    StoreDigest {
        digest: Box<DayDigest>,
        reply: mpsc::Sender<Result<(), StorageError>>,
    },
    Shutdown,
}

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

/// Non-blocking reply handle. Poll `try_take` from the UI; `wait` in tests.
///
/// Dropping a `Reply` before its answer arrives abandons the request: a
/// read-only command whose `Reply` is gone by the time the actor reaches it
/// is skipped, not run. The desktop relies on this — replacing a pending
/// query (a window drag, a filter change, a new cell) drops the old `Reply`,
/// so a burst of superseded reads costs nothing on the single actor thread
/// and cannot delay the fresh one, an ingest batch, or shutdown. Writes
/// always run.
pub struct Reply<T> {
    rx: mpsc::Receiver<Result<T, StorageError>>,
    /// The actor holds a `Weak` to this; it dies with the `Reply`.
    _listening: Arc<()>,
}

impl<T> Reply<T> {
    pub fn try_take(&self) -> Option<Result<T, StorageError>> {
        match self.rx.try_recv() {
            Ok(v) => Some(v),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(StorageError::Actor("reply channel dropped".into())))
            }
        }
    }

    pub fn wait(self) -> Result<T, StorageError> {
        self.rx
            .recv()
            .unwrap_or_else(|e| Err(StorageError::Actor(format!("reply channel dropped: {e}"))))
    }
}

/// Handle to the storage actor thread. Cloneable; dropping the last clone
/// shuts the actor down.
pub struct StorageHandle {
    tx: mpsc::Sender<Envelope>,
    join: Option<std::thread::JoinHandle<()>>,
    /// Set by `Drop` before `Shutdown` is queued, so the actor skips the
    /// read-only commands still ahead of it instead of making close wait on
    /// answers nobody will read. Queued writes still run.
    shutting_down: Arc<AtomicBool>,
}

/// One queued command. `listener` is a weak link to the caller's [`Reply`]
/// (`None` for fire-and-forget commands); once it is dead, nobody can read
/// the answer.
struct Envelope {
    cmd: Cmd,
    listener: Option<Weak<()>>,
}

impl Cmd {
    /// Read-only commands, which the actor may skip when their answer can no
    /// longer be read. Everything else changes the database or the disk and
    /// always runs.
    fn is_read_only(&self) -> bool {
        match self {
            Cmd::TimeExtent { .. }
            | Cmd::QueryBuckets { .. }
            | Cmd::QueryPoints { .. }
            | Cmd::ThemeVocab { .. }
            | Cmd::TimelineHistogram { .. }
            | Cmd::AlertCells { .. }
            | Cmd::RegionDetail { .. }
            | Cmd::RegionHistory { .. }
            | Cmd::RegionEvents { .. }
            | Cmd::IngestLog { .. }
            | Cmd::CoverageCovered { .. }
            | Cmd::Baselines { .. }
            | Cmd::DigestDays { .. }
            | Cmd::DigestFactsFor { .. }
            | Cmd::LoadDigest { .. } => true,
            Cmd::Ingest { .. }
            | Cmd::SetRetention { .. }
            | Cmd::PurgeSource { .. }
            | Cmd::RecordCoverage { .. }
            | Cmd::ExportParquet { .. }
            | Cmd::PublishSnapshot { .. }
            | Cmd::StoreDigest { .. }
            | Cmd::Shutdown => false,
        }
    }
}

impl StorageHandle {
    /// Open (or create) the DuckDB database, run pending migrations, and
    /// start the actor thread. `notifier` fires after every reply is sent —
    /// the desktop passes `ctx.request_repaint()` so results are painted
    /// promptly; tests pass a no-op.
    pub fn open(
        db_path: Option<PathBuf>,
        notifier: Box<dyn Fn() + Send>,
    ) -> Result<Self, StorageError> {
        let conn = match &db_path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                Connection::open(p).map_err(|e| classify_open_error(p, e))?
            }
            None => Connection::open_in_memory()?,
        };
        migrate(&conn)?;
        rebuild_if_marked(&conn)?;
        prune_stale_digests(&conn)?;

        let (tx, rx) = mpsc::channel::<Envelope>();
        let shutting_down = Arc::new(AtomicBool::new(false));
        let actor_shutting_down = Arc::clone(&shutting_down);
        let join = std::thread::Builder::new()
            .name("storage-actor".into())
            .spawn(move || actor_loop(conn, rx, notifier, &actor_shutting_down))
            .map_err(StorageError::Io)?;
        Ok(Self {
            tx,
            join: Some(join),
            shutting_down,
        })
    }

    fn send(&self, cmd: Cmd) {
        // If the actor died the reply channel drops and callers see
        // StorageError::Actor on take/wait.
        let _ = self.tx.send(Envelope {
            cmd,
            listener: None,
        });
    }

    /// Queue a command that answers on `rx`, tied to the returned [`Reply`]
    /// so the actor can tell when the answer is no longer wanted.
    fn ask<T>(&self, cmd: Cmd, rx: mpsc::Receiver<Result<T, StorageError>>) -> Reply<T> {
        let listening = Arc::new(());
        let _ = self.tx.send(Envelope {
            cmd,
            listener: Some(Arc::downgrade(&listening)),
        });
        Reply {
            rx,
            _listening: listening,
        }
    }

    pub fn ingest(
        &self,
        events: Vec<GeoTemporalEvent>,
        failures: Vec<IngestFailure>,
    ) -> Reply<IngestReport> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::Ingest {
                events,
                failures,
                reply,
            },
            rx,
        )
    }

    /// Set the retention cap in days (applied on every subsequent ingest);
    /// `None` or 0 disables pruning (keep everything). Fire-and-forget.
    pub fn set_retention(&self, days: Option<u32>) {
        self.send(Cmd::SetRetention { days });
    }

    /// Remove every event and ingest-log row attributed to `source`, then
    /// rebuild derived buckets and baselines. The desktop uses this once at
    /// startup to migrate legacy mixed fixture/live databases to live-only
    /// data without discarding real records.
    pub fn purge_source(&self, source: core_types::SourceId) -> Reply<usize> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::PurgeSource { source, reply }, rx)
    }

    /// (min, max+1) event timestamp — i.e. a half-open window covering all
    /// data — or None when the store is empty.
    pub fn time_extent(&self) -> Reply<Option<EpochWindow>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::TimeExtent { reply }, rx)
    }

    /// Bucket rows in a window. With `themes`, buckets are recomputed over
    /// only the events carrying one of those themes — including baselines
    /// and spike, so a theme's spike reads "vs. that theme's own baseline".
    pub fn query_buckets(
        &self,
        window: EpochWindow,
        themes: Option<Vec<String>>,
    ) -> Reply<Vec<RegionBucket>> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::QueryBuckets {
                window,
                themes,
                reply,
            },
            rx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn query_points(
        &self,
        window: EpochWindow,
        kinds: Option<Vec<EventKind>>,
        themes: Option<Vec<String>>,
        min_confidence: f32,
        video_only: bool,
    ) -> Reply<Vec<EventPoint>> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::QueryPoints {
                window,
                kinds,
                themes,
                min_confidence,
                video_only,
                reply,
            },
            rx,
        )
    }

    /// Distinct themes across all events with usage counts, most-used first.
    pub fn theme_vocab(&self) -> Reply<Vec<(String, u32)>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::ThemeVocab { reply }, rx)
    }

    /// `(bucket_start, kind) -> count` over the **full** event extent (not
    /// windowed) — the data behind the timeline histogram strip. Cheap at
    /// current scale (one DuckDB `GROUP BY`); refresh on ingest, not on
    /// window/scrub changes.
    pub fn timeline_histogram(&self) -> Reply<Vec<TimelineHistogramPoint>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::TimelineHistogram { reply }, rx)
    }

    /// H3 cells carrying NOAA/NWS weather alerts in `window`, with the peak
    /// severity per cell — the map's weather-alert overlay.
    ///
    /// Source-scoped in SQL rather than by filtering a general query in the
    /// UI: this layer's whole claim is "these are weather alerts, not
    /// unrest", so nothing else must ever be able to reach it.
    pub fn alert_cells(&self, window: EpochWindow) -> Reply<Vec<AlertCell>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::AlertCells { window, reply }, rx)
    }

    pub fn region_detail(&self, h3_cell: u64, window: EpochWindow) -> Reply<RegionDetail> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::RegionDetail {
                h3_cell,
                window,
                reply,
            },
            rx,
        )
    }

    /// One cell's stored 6-h buckets over the trailing
    /// `analytics::weights::BASELINE_WINDOW_DAYS` ending at `until_epoch_s` —
    /// the sparkline behind the inspector's spike component. Bucket-grained
    /// and cell-scoped, so it stays small (≤ 112 rows) and is not worth
    /// folding into `region_detail`, which is window-scoped.
    pub fn region_history(
        &self,
        h3_cell: u64,
        until_epoch_s: i64,
    ) -> Reply<Vec<RegionHistoryPoint>> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::RegionHistory {
                h3_cell,
                until_epoch_s,
                reply,
            },
            rx,
        )
    }

    /// One page of a cell's **discrete events** in `window`, newest first.
    ///
    /// News-attention rows are excluded in SQL, not in the UI: media attention
    /// and event data are computed and displayed separately (hard project
    /// rule), so an attention observation must never be able to reach a view
    /// titled "events".
    pub fn region_events(
        &self,
        h3_cell: u64,
        window: EpochWindow,
        offset: usize,
        limit: usize,
    ) -> Reply<RegionEventsPage> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::RegionEvents {
                h3_cell,
                window,
                offset,
                limit,
                reply,
            },
            rx,
        )
    }

    /// Total ingest-log row count plus the most recent `limit` rows.
    pub fn ingest_log(&self, limit: usize) -> Reply<(u64, Vec<IngestLogRow>)> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::IngestLog { limit, reply }, rx)
    }

    /// Record one coverage window (idempotent: recording the same
    /// (provider, config, version, window, status) twice is a no-op).
    pub fn record_coverage(&self, window: CoverageWindow) -> Reply<()> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::RecordCoverage { window, reply }, rx)
    }

    /// The `[start, end)` windows successfully covered (`status = 'ok'`) for a
    /// provider/config/adapter identity, oldest first. The GKG backfill driver
    /// subtracts these from the full range to learn what still needs fetching.
    pub fn coverage_covered(
        &self,
        provider: String,
        config_hash: String,
        adapter_version: String,
    ) -> Reply<Vec<EpochWindow>> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::CoverageCovered {
                provider,
                config_hash,
                adapter_version,
                reply,
            },
            rx,
        )
    }

    /// The four persisted time-of-day baselines for one cell.
    pub fn baselines(&self, h3_cell: u64) -> Reply<Vec<BaselineDbRow>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::Baselines { h3_cell, reply }, rx)
    }

    /// Export the session to Parquet under `dir` (must not already contain
    /// data): `events/` and `region_buckets/` as hive `date=YYYY-MM-DD`
    /// partitions plus `baselines.parquet`. This layout is the M4 handoff
    /// surface — the worker publishes the same shape (see "Snapshot layout"
    /// in docs/DATA_MODEL.md).
    pub fn export_parquet(&self, dir: PathBuf) -> Reply<ExportReport> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::ExportParquet { dir, reply }, rx)
    }

    /// Publish the current session as a new versioned snapshot under `root`
    /// (`{root}/v<millis>/...`), then atomically repoint `{root}/LATEST` at
    /// it. `keep_last` (`None` = keep all) prunes older version directories
    /// after a successful publish. This is the M4 cross-process handoff: the
    /// worker calls this after every ingest cycle, and `services/api` only
    /// ever reads immutable snapshots this produced — never a `.duckdb` file
    /// (docs/ARCHITECTURE.md's single-writer rule).
    pub fn publish_snapshot(
        &self,
        root: PathBuf,
        keep_last: Option<usize>,
    ) -> Reply<PublishReport> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::PublishSnapshot {
                root,
                keep_last,
                reply,
            },
            rx,
        )
    }

    /// The most recent UTC days that have any data, newest first, each tagged
    /// with whether a digest is already cached. Drives the Daily Events day
    /// picker.
    pub fn digest_days(&self, limit: usize) -> Reply<Vec<DigestDay>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::DigestDays { limit, reply }, rx)
    }

    /// Everything one day's digest may be generated from.
    ///
    /// This is the only place row-level content is selected for a third-party
    /// API, so the licence filter lives here rather than at the call site:
    /// sources `daily_digest::row_level_permitted` rejects contribute counts
    /// and nothing else. ACLED rows in particular are counted, never
    /// forwarded (CLAUDE.md's no-redistribution rule).
    pub fn digest_facts(&self, day: DayKey) -> Reply<DigestFacts> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::DigestFactsFor { day, reply }, rx)
    }

    /// The cached digest for a day, if one was generated.
    pub fn load_digest(&self, day: DayKey) -> Reply<Option<DayDigest>> {
        let (reply, rx) = mpsc::channel();
        self.ask(Cmd::LoadDigest { day, reply }, rx)
    }

    /// Cache a generated digest, replacing any existing row for that day.
    pub fn store_digest(&self, digest: DayDigest) -> Reply<()> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::StoreDigest {
                digest: Box::new(digest),
                reply,
            },
            rx,
        )
    }
}

impl Drop for StorageHandle {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        self.send(Cmd::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Whether the actor should skip `envelope` rather than run it: a read whose
/// [`Reply`] was dropped before the actor got to it, or any read once the
/// handle is shutting down. Writes are never skipped.
fn is_abandoned(envelope: &Envelope, shutting_down: &AtomicBool) -> bool {
    envelope.cmd.is_read_only()
        && (shutting_down.load(Ordering::Acquire)
            || envelope
                .listener
                .as_ref()
                .is_some_and(|l| l.strong_count() == 0))
}

fn actor_loop(
    mut conn: Connection,
    rx: mpsc::Receiver<Envelope>,
    notifier: Box<dyn Fn() + Send>,
    shutting_down: &AtomicBool,
) {
    // Retention cap in days, held by the actor (the connection's owner). `None`
    // keeps everything (fixture default); online mode sets a finite window.
    let mut retention_days: Option<u32> = None;
    // Bumped whenever the actor may have changed the `events` table, so the
    // theme-filtered score memo below knows when it went stale.
    let mut data_generation: u64 = 0;
    let mut theme_cache: Option<ThemeScoreCache> = None;
    while let Ok(envelope) = rx.recv() {
        if is_abandoned(&envelope, shutting_down) {
            // Nobody can read the answer: drop it unrun (its reply sender
            // with it) and skip the repaint too.
            continue;
        }
        match envelope.cmd {
            Cmd::Ingest {
                events,
                failures,
                reply,
            } => {
                let result = do_ingest(&conn, &events, &failures, retention_days);
                // An error may have left a partial append, so only a clean
                // no-op tick keeps the generation.
                if !matches!(&result, Ok(r) if r.inserted == 0 && r.pruned == 0) {
                    data_generation = data_generation.wrapping_add(1);
                }
                let _ = reply.send(result);
            }
            Cmd::SetRetention { days } => {
                retention_days = days.filter(|d| *d > 0);
                continue; // no reply, no repaint needed
            }
            Cmd::PurgeSource { source, reply } => {
                let result = do_purge_source(&mut conn, source);
                if !matches!(result, Ok(0)) {
                    data_generation = data_generation.wrapping_add(1);
                }
                let _ = reply.send(result);
            }
            Cmd::TimeExtent { reply } => {
                let _ = reply.send(do_time_extent(&conn));
            }
            Cmd::QueryBuckets {
                window,
                themes,
                reply,
            } => {
                let _ = reply.send(do_query_buckets(
                    &conn,
                    &mut theme_cache,
                    data_generation,
                    window,
                    themes.as_deref(),
                ));
            }
            Cmd::QueryPoints {
                window,
                kinds,
                themes,
                min_confidence,
                video_only,
                reply,
            } => {
                let _ = reply.send(do_query_points(
                    &conn,
                    window,
                    kinds.as_deref(),
                    themes.as_deref(),
                    min_confidence,
                    video_only,
                ));
            }
            Cmd::ThemeVocab { reply } => {
                let _ = reply.send(do_theme_vocab(&conn));
            }
            Cmd::TimelineHistogram { reply } => {
                let _ = reply.send(do_timeline_histogram(&conn));
            }
            Cmd::AlertCells { window, reply } => {
                let _ = reply.send(do_alert_cells(&conn, window));
            }
            Cmd::RegionDetail {
                h3_cell,
                window,
                reply,
            } => {
                let _ = reply.send(do_region_detail(&conn, h3_cell, window));
            }
            Cmd::RegionHistory {
                h3_cell,
                until_epoch_s,
                reply,
            } => {
                let _ = reply.send(do_region_history(&conn, h3_cell, until_epoch_s));
            }
            Cmd::RegionEvents {
                h3_cell,
                window,
                offset,
                limit,
                reply,
            } => {
                let _ = reply.send(do_region_events(&conn, h3_cell, window, offset, limit));
            }
            Cmd::IngestLog { limit, reply } => {
                let _ = reply.send(do_ingest_log(&conn, limit));
            }
            Cmd::RecordCoverage { window, reply } => {
                let _ = reply.send(do_record_coverage(&conn, &window));
            }
            Cmd::CoverageCovered {
                provider,
                config_hash,
                adapter_version,
                reply,
            } => {
                let _ = reply.send(do_coverage_covered(
                    &conn,
                    &provider,
                    &config_hash,
                    &adapter_version,
                ));
            }
            Cmd::Baselines { h3_cell, reply } => {
                let _ = reply.send(do_baselines(&conn, h3_cell));
            }
            Cmd::ExportParquet { dir, reply } => {
                let _ = reply.send(do_export_parquet(&conn, dir));
            }
            Cmd::PublishSnapshot {
                root,
                keep_last,
                reply,
            } => {
                let _ = reply.send(do_publish_snapshot(&conn, root, keep_last));
            }
            Cmd::DigestDays { limit, reply } => {
                let _ = reply.send(do_digest_days(&conn, limit));
            }
            Cmd::DigestFactsFor { day, reply } => {
                let _ = reply.send(do_digest_facts(&conn, day));
            }
            Cmd::LoadDigest { day, reply } => {
                let _ = reply.send(do_load_digest(&conn, day));
            }
            Cmd::StoreDigest { digest, reply } => {
                let _ = reply.send(do_store_digest(&conn, &digest));
            }
            Cmd::Shutdown => break,
        }
        notifier();
    }
}

/// Turn "another process holds this file" into [`StorageError::Locked`] so the
/// desktop can say "already running" instead of exiting on a raw DuckDB error.
///
/// DuckDB reports the conflict differently per platform. On Unix it fails the
/// `fcntl` lock with a fixed English message. On Windows it opens the file
/// with no sharing, and the OS text in its message is localised. So the Windows
/// check reopens the file and looks for the sharing-violation error code.
fn classify_open_error(path: &std::path::Path, err: duckdb::Error) -> StorageError {
    if is_lock_conflict(path, &err.to_string()) {
        StorageError::Locked(path.to_path_buf())
    } else {
        StorageError::Duck(err)
    }
}

fn is_lock_conflict(path: &std::path::Path, message: &str) -> bool {
    if message.contains("Could not set lock on file") {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33).
        if let Err(e) = std::fs::OpenOptions::new().read(true).open(path) {
            return matches!(e.raw_os_error(), Some(32 | 33));
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    false
}

fn migrate(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_version (
            version BIGINT PRIMARY KEY,
            applied_at_epoch_s BIGINT NOT NULL
        );",
    )?;
    let current: i64 = conn.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_version",
        [],
        |r| r.get(0),
    )?;
    for (version, sql) in MIGRATIONS {
        if *version > current {
            tracing::info!(version, "applying storage migration");
            conn.execute_batch(sql)?;
            conn.execute(
                "INSERT INTO schema_version (version, applied_at_epoch_s) VALUES (?, ?)",
                params![version, Utc::now().timestamp()],
            )?;
        }
    }
    Ok(())
}

/// u64 ↔ BIGINT bit-cast helpers (lossless round-trip).
fn u64_to_db(v: u64) -> i64 {
    v as i64
}

fn u64_from_db(v: i64) -> u64 {
    v as u64
}

/// Ids per `IN (...)` lookup chunk when deduplicating an ingest batch.
const DEDUP_LOOKUP_CHUNK: usize = 1000;

/// The subset of `events`' ids already stored, found by a batch-scoped
/// primary-key lookup rather than a scan of every stored id. The ids are
/// integers formatted into the query text, so there is nothing to escape.
fn existing_event_ids(
    conn: &Connection,
    events: &[GeoTemporalEvent],
) -> Result<HashSet<u64>, StorageError> {
    let mut ids: Vec<i64> = events.iter().map(|e| u64_to_db(e.id)).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut existing = HashSet::new();
    for chunk in ids.chunks(DEDUP_LOOKUP_CHUNK) {
        let list = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = conn.prepare(&format!("SELECT id FROM events WHERE id IN ({list})"))?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        for row in rows {
            existing.insert(u64_from_db(row?));
        }
    }
    Ok(existing)
}

fn do_ingest(
    conn: &Connection,
    events: &[GeoTemporalEvent],
    failures: &[IngestFailure],
    retention_days: Option<u32>,
) -> Result<IngestReport, StorageError> {
    // Idempotent re-ingest: drop events whose id is already present.
    // (The appender has no ON CONFLICT path, so dedup up front.) Only the
    // batch's own ids are looked up, never the whole events table.
    let existing = existing_event_ids(conn, events)?;

    let mut inserted = 0usize;
    let mut duplicates = 0usize;
    // Oldest genuinely new timestamp: everything scored at or after its
    // bucket can change, everything before it cannot.
    let mut oldest_new: Option<i64> = None;
    {
        let mut appender = conn.appender("events")?;
        let mut batch_seen: HashSet<u64> = HashSet::new();
        for ev in events {
            if existing.contains(&ev.id) || !batch_seen.insert(ev.id) {
                duplicates += 1;
                continue;
            }
            appender.append_row(params![
                u64_to_db(ev.id),
                ev.source.as_str(),
                ev.source_event_id,
                ev.family.as_str(),
                ev.kind.as_str(),
                ev.location_role.as_str(),
                serde_json::to_string(&ev.themes).unwrap_or_else(|_| "[]".into()),
                ev.ts_utc.timestamp(),
                ev.ingested_at.timestamp(),
                ev.lat,
                ev.lon,
                ev.location_precision.as_str(),
                ev.location_confidence,
                ev.country_iso,
                ev.admin1,
                u64_to_db(ev.h3_cell),
                ev.volume_count,
                ev.distinct_source_count,
                ev.severity,
                ev.headline,
                serde_json::to_string(&ev.outlet_domains).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&ev.urls).unwrap_or_else(|_| "[]".into()),
            ])?;
            inserted += 1;
            let ts = ev.ts_utc.timestamp();
            oldest_new = Some(oldest_new.map_or(ts, |m: i64| m.min(ts)));
        }
        appender.flush()?;
    }

    for failure in failures {
        conn.execute(
            "INSERT INTO ingest_log (ts_epoch_s, source, reason, raw_excerpt) VALUES (?, ?, ?, ?)",
            params![
                failure.occurred_at.timestamp(),
                failure.source.as_str(),
                failure.reason,
                failure.raw_excerpt,
            ],
        )?;
    }

    // Apply retention before rescoring so buckets/baselines are computed over
    // exactly the retained events (no dangling buckets for pruned days).
    let pruned = match retention_days {
        Some(days) => prune_events(conn, i64::from(days))?,
        None => 0,
    };

    if pruned > 0 {
        // Pruning moves the store's first data day, which re-clips the
        // trailing baselines of every bucket in the window after it. Only a
        // full rescore is correct here — the day-aligned cutoff in
        // `prune_events` is what keeps that to once a day.
        rebuild_buckets(conn, None)?;
    } else if let Some(oldest) = oldest_new {
        rebuild_buckets(conn, Some(bucket_start_epoch(oldest)))?;
    }
    // Otherwise nothing entered or left the table, so nothing derived can
    // have changed. Skipping is what keeps a quiet cadence tick cheap on a
    // large store; scoring reads no wall clock, only the data's own extent.

    tracing::info!(
        inserted,
        duplicates,
        failures = failures.len(),
        pruned,
        "ingest complete"
    );
    Ok(IngestReport {
        inserted,
        duplicates,
        failures: failures.len(),
        pruned,
    })
}

fn do_purge_source(
    conn: &mut Connection,
    source: core_types::SourceId,
) -> Result<usize, StorageError> {
    let source_name = source.as_str();
    let deleted: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE source = ?",
        params![source_name],
        |r| r.get(0),
    )?;

    if deleted == 0 {
        conn.execute(
            "DELETE FROM ingest_log WHERE source = ?",
            params![source_name],
        )?;
        return Ok(0);
    }

    // DuckDB 1.5 can fail a large predicate DELETE against this table's
    // primary-key ART index ("Failed to delete all rows from index"). Build
    // a fully constrained shadow table and atomically swap it instead.
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS events_purged;
         CREATE TABLE events_purged (
            id BIGINT PRIMARY KEY,
            source VARCHAR NOT NULL,
            source_event_id VARCHAR NOT NULL,
            family VARCHAR NOT NULL,
            kind VARCHAR NOT NULL,
            location_role VARCHAR NOT NULL,
            themes VARCHAR NOT NULL,
            ts_epoch_s BIGINT NOT NULL,
            ingested_at_epoch_s BIGINT NOT NULL,
            lat DOUBLE NOT NULL,
            lon DOUBLE NOT NULL,
            location_precision VARCHAR NOT NULL,
            location_confidence REAL NOT NULL,
            country_iso VARCHAR NOT NULL,
            admin1 VARCHAR,
            h3_cell BIGINT NOT NULL,
            volume_count INTEGER NOT NULL,
            distinct_source_count INTEGER NOT NULL,
            severity REAL,
            headline VARCHAR,
            outlet_domains VARCHAR NOT NULL,
            urls VARCHAR NOT NULL
         );",
    )?;
    tx.execute(
        "INSERT INTO events_purged SELECT * FROM events WHERE source <> ?",
        params![source_name],
    )?;
    tx.execute_batch(
        "DROP TABLE events;
         ALTER TABLE events_purged RENAME TO events;
         CREATE INDEX idx_events_ts ON events (ts_epoch_s);
         CREATE INDEX idx_events_cell ON events (h3_cell);",
    )?;

    // Ingest log is small, direct DELETE is fine.
    tx.execute(
        "DELETE FROM ingest_log WHERE source = ?",
        params![source_name],
    )?;

    // Keep the table swap and all derived analytics atomic.
    rebuild_buckets(&tx, None)?;
    tx.commit()?;

    let deleted = usize::try_from(deleted)
        .map_err(|_| StorageError::Corrupt("negative source row count".into()))?;
    tracing::info!(source = source_name, deleted, "source data purged");
    Ok(deleted)
}

/// Drop events older than `retention_days` relative to the newest event, so the
/// table stays bounded at online volumes (~100k/day). Retention ≥ the 28-day
/// baseline window (docs/SCORING.md) keeps recent baselines fully warm; shorter
/// windows are allowed but degrade the oldest retained buckets to cold start.
/// Returns the number of rows pruned.
///
/// The cutoff is floored to a UTC day, so retention means "at least
/// `retention_days`, enforced to the day". That is deliberate and it is what
/// makes ingest cheap: a raw cutoff advances every tick and therefore prunes
/// every tick, and pruning is the one thing that forces a full rescore
/// (docs/DATA_MODEL.md). Day-aligned, the store pays that once a day.
fn prune_events(conn: &Connection, retention_days: i64) -> Result<usize, StorageError> {
    let max_ts: Option<i64> =
        conn.query_row("SELECT max(ts_epoch_s) FROM events", [], |r| r.get(0))?;
    let Some(max_ts) = max_ts else {
        return Ok(0);
    };
    let cutoff = analytics::baseline::day_of(max_ts - retention_days.saturating_mul(86_400))
        * analytics::baseline::SECS_PER_DAY;
    let pruned = conn.execute("DELETE FROM events WHERE ts_epoch_s < ?", params![cutoff])?;
    if pruned > 0 {
        tracing::info!(pruned, retention_days, "pruned events past retention");
    }
    Ok(pruned)
}

/// How far back scoring has to read to produce correct output for buckets at
/// or after `from`: a bucket's spike baseline is the trailing median of the
/// previous `BASELINE_WINDOW_DAYS`, so nothing older can reach it. Floored to
/// a UTC day because the baseline index counts whole days — a partial first
/// day would under-count one sample.
fn score_read_start(from: i64) -> i64 {
    let raw = from
        - i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * analytics::baseline::SECS_PER_DAY;
    analytics::baseline::day_of(raw) * analytics::baseline::SECS_PER_DAY
}

/// Recompute region_buckets and baselines from events by running the
/// analytics reference pipeline (`analytics::score_buckets`) and persisting
/// the result. One implementation, no SQL twin to keep in sync.
///
/// `from = None` rescores the whole table. `from = Some(t)` rescores only
/// buckets at or after `t`, reading events back to [`score_read_start`] — a
/// cadence tick then costs the baseline window, not the whole of retention,
/// which is what lets retention grow past it. `baselines` is a whole-store
/// "as of the newest data" snapshot and is always replaced in full; the
/// bounded read still carries every cell (see [`read_score_events_since`]).
fn rebuild_buckets(conn: &Connection, from: Option<i64>) -> Result<(), StorageError> {
    let events = read_score_events_since(conn, from.map(score_read_start))?;
    let scored = analytics::score_buckets(&events);

    match from {
        None => conn.execute("DELETE FROM region_buckets", [])?,
        Some(t) => conn.execute(
            "DELETE FROM region_buckets WHERE bucket_start >= ?",
            params![t],
        )?,
    };
    {
        let mut app = conn.appender("region_buckets")?;
        // The bounded read also produces buckets for the pre-window rows it
        // carries for bookkeeping; those are not ours to rewrite.
        for b in scored
            .buckets
            .iter()
            .filter(|b| from.is_none_or(|t| b.bucket_start >= t))
        {
            app.append_row(params![
                u64_to_db(b.h3_cell),
                b.bucket_start,
                b.event_count as i32,
                b.attention_count as i32,
                b.article_count as i64,
                b.source_count as i64,
                b.distinct_outlets as i32,
                b.attention_score,
                b.unrest_score,
                b.spike_score,
                b.combined_score,
                b.baseline,
                b.spike_cold_start,
            ])?;
        }
        app.flush()?;
    }

    match from {
        None => conn.execute("DELETE FROM family_buckets", [])?,
        Some(t) => conn.execute(
            "DELETE FROM family_buckets WHERE bucket_start >= ?",
            params![t],
        )?,
    };
    {
        let mut app = conn.appender("family_buckets")?;
        for f in scored
            .family_buckets
            .iter()
            .filter(|f| from.is_none_or(|t| f.bucket_start >= t))
        {
            app.append_row(params![
                u64_to_db(f.h3_cell),
                f.bucket_start,
                f.family.as_str(),
                f.record_count as i32,
                f.volume_count as i64,
            ])?;
        }
        app.flush()?;
    }

    let computed_at = Utc::now().timestamp();
    conn.execute("DELETE FROM baselines", [])?;
    {
        let mut app = conn.appender("baselines")?;
        for r in &scored.baselines {
            app.append_row(params![
                u64_to_db(r.h3_cell),
                i32::from(r.tod_bucket),
                r.baseline,
                r.sample_days as i32,
                computed_at,
            ])?;
        }
        app.flush()?;
    }

    conn.execute("DELETE FROM family_baselines", [])?;
    {
        let mut app = conn.appender("family_baselines")?;
        for r in &scored.family_baselines {
            app.append_row(params![
                u64_to_db(r.h3_cell),
                i32::from(r.tod_bucket),
                r.family.as_str(),
                r.baseline,
                r.sample_days as i32,
                computed_at,
            ])?;
        }
        app.flush()?;
    }

    clear_rebuild_marker(conn)?;
    Ok(())
}

/// The v4 migration leaves `derived_rebuild_required` set, because migrating
/// does not itself rescore. Honour it once at open: without this the app would
/// answer from empty derived tables and present that as "no signal".
fn rebuild_if_marked(conn: &Connection) -> Result<(), StorageError> {
    let marked: bool = conn
        .query_row(
            "SELECT count(*) FROM storage_meta
              WHERE key = 'derived_rebuild_required' AND value = '1'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if marked {
        tracing::info!("derived tables marked stale by a migration; rebuilding");
        rebuild_buckets(conn, None)?;
    }
    Ok(())
}

/// Drop cached Daily Events prose written from an older facts schema.
///
/// The prose is not regenerable from the row — it is what a model said about
/// facts we have since redefined. A digest written when chatter counted as
/// media attention describes a world this build no longer reports, so it is
/// deleted rather than shown with a caveat. `NULL` means "written before the
/// version existed" and is equally stale.
fn prune_stale_digests(conn: &Connection) -> Result<(), StorageError> {
    let dropped = conn.execute(
        "DELETE FROM daily_digest
         WHERE facts_schema_version IS NULL OR facts_schema_version < ?",
        params![DIGEST_FACTS_SCHEMA_VERSION],
    )?;
    if dropped > 0 {
        tracing::info!(
            dropped,
            version = DIGEST_FACTS_SCHEMA_VERSION,
            "dropped cached digests generated from an older facts schema"
        );
    }
    Ok(())
}

fn clear_rebuild_marker(conn: &Connection) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE storage_meta SET value = '0' WHERE key = 'derived_rebuild_required'",
        [],
    )?;
    Ok(())
}

/// The event columns scoring consumes, in the order both read paths bind.
const SCORE_EVENT_COLS: &str =
    "h3_cell, ts_epoch_s, family, kind, volume_count, distinct_source_count,
     location_confidence, severity, location_precision, themes, outlet_domains";

/// Read back the event columns that scoring consumes.
///
/// `since = None` reads the whole table. `since = Some(t)` reads events at or
/// after `t` **plus the oldest surviving event of every cell older than `t`**.
/// That tail is not decoration. `analytics::baseline::BaselineIndex` clips
/// trailing medians at the store's first data day and emits one baseline row
/// per cell it ever saw, so both of those have to be derived from the whole
/// table even when only a recent slice is being rescored. The tail rows are
/// real events landing on days older than any trailing window the caller
/// keeps, so they change no score: a bounded read is bit-identical to a full
/// one for every bucket at or after `t + BASELINE_WINDOW_DAYS`.
fn read_score_events_since(
    conn: &Connection,
    since: Option<i64>,
) -> Result<Vec<analytics::ScoreEvent>, StorageError> {
    let sql = match since {
        None => format!("SELECT {SCORE_EVENT_COLS} FROM events"),
        // Ties in the tail leg duplicate an old row, which is harmless: it
        // only doubles a count on a day no trailing window reads.
        Some(_) => format!(
            "SELECT {SCORE_EVENT_COLS} FROM events WHERE ts_epoch_s >= ?
             UNION ALL
             SELECT {SCORE_EVENT_COLS} FROM events
             SEMI JOIN (
                 SELECT h3_cell AS c, min(ts_epoch_s) AS t
                 FROM events WHERE ts_epoch_s < ? GROUP BY h3_cell
             ) ON h3_cell = c AND ts_epoch_s = t"
        ),
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = match since {
        None => stmt.query_map([], score_row)?,
        Some(t) => stmt.query_map(params![t, t], score_row)?,
    };
    let mut out = Vec::new();
    for row in rows {
        out.push(score_event(row?)?);
    }
    Ok(out)
}

/// One [`SCORE_EVENT_COLS`] row as read, before parsing.
type ScoreRow = (
    i64,
    i64,
    String,
    String,
    i64,
    i64,
    f32,
    Option<f32>,
    String,
    String,
    String,
);

fn score_row(r: &duckdb::Row<'_>) -> duckdb::Result<ScoreRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
    ))
}

fn score_event(row: ScoreRow) -> Result<analytics::ScoreEvent, StorageError> {
    let (cell, ts, family, kind, volume, sources, conf, severity, precision, themes, outlets) = row;
    Ok(analytics::ScoreEvent {
        h3_cell: u64_from_db(cell),
        ts_epoch_s: ts,
        family: parse_family(&family)?,
        kind: parse_kind(&kind)?,
        volume_count: volume.max(0) as u32,
        distinct_source_count: sources.max(0) as u32,
        location_confidence: conf,
        severity,
        renders_as_point: parse_precision(&precision)?.renders_as_point(),
        themes: serde_json::from_str(&themes).unwrap_or_default(),
        outlet_domains: serde_json::from_str(&outlets).unwrap_or_default(),
    })
}

/// Read the scoring columns of every event carrying one of `themes` (sorted,
/// deduplicated), across the whole table.
///
/// The `themes` column holds the JSON array `serde_json` wrote at ingest, so a
/// `LIKE` on each theme's own JSON encoding is a cheap superset pre-filter
/// pushed into DuckDB; the exact membership test runs after parsing. A
/// recompute therefore parses only candidate rows, not the whole table.
fn read_theme_score_events(
    conn: &Connection,
    themes: &[String],
) -> Result<Vec<analytics::ScoreEvent>, StorageError> {
    #[cfg(test)]
    THEME_RESCORES.with(|n| n.set(n.get() + 1));
    if themes.is_empty() {
        return Ok(Vec::new());
    }
    let clause = vec!["themes LIKE ? ESCAPE '\\'"; themes.len()].join(" OR ");
    let sql = format!("SELECT {SCORE_EVENT_COLS} FROM events WHERE {clause}");
    let patterns: Vec<String> = themes
        .iter()
        .map(|t| {
            let json = serde_json::to_string(t).unwrap_or_default();
            let mut pat = String::with_capacity(json.len() + 2);
            pat.push('%');
            for ch in json.chars() {
                if matches!(ch, '\\' | '%' | '_') {
                    pat.push('\\');
                }
                pat.push(ch);
            }
            pat.push('%');
            pat
        })
        .collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(duckdb::params_from_iter(patterns.iter()), score_row)?;
    let mut out = Vec::new();
    for row in rows {
        let ev = score_event(row?)?;
        if ev.themes.iter().any(|t| themes.contains(t)) {
            out.push(ev);
        }
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// How many times the theme-filtered view re-read and re-scored events
    /// on this thread (tests call `do_query_buckets` on their own thread).
    static THEME_RESCORES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The actor's memo of the theme-filtered map view: the full-history scoring
/// of one theme set, valid while the `events` table is at `generation`.
/// Scrubbing, playback and filter toggles then only trim this to a window.
struct ThemeScoreCache {
    themes: Vec<String>,
    generation: u64,
    buckets: Vec<RegionBucket>,
}

fn do_time_extent(conn: &Connection) -> Result<Option<EpochWindow>, StorageError> {
    let (min, max): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT min(ts_epoch_s), max(ts_epoch_s) FROM events",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(match (min, max) {
        (Some(a), Some(b)) => Some((a, b + 1)),
        _ => None,
    })
}

fn do_query_buckets(
    conn: &Connection,
    cache: &mut Option<ThemeScoreCache>,
    generation: u64,
    window: EpochWindow,
    themes: Option<&[String]>,
) -> Result<Vec<RegionBucket>, StorageError> {
    let Some(themes) = themes else {
        return select_buckets(conn, window, None);
    };
    // Theme-filtered view: run the scoring pipeline over only the events
    // carrying a selected theme (full history, so the theme's baselines and
    // spike stay meaningful), then trim to the window. The scoring depends
    // on the theme set and the table, never on the window, so it is memoized
    // until either changes.
    let mut key = themes.to_vec();
    key.sort_unstable();
    key.dedup();
    let fresh = cache
        .as_ref()
        .is_some_and(|c| c.generation == generation && c.themes == key);
    if !fresh {
        // Drop the stale memo first so a failed read cannot leave it behind.
        *cache = None;
        let events = read_theme_score_events(conn, &key)?;
        *cache = Some(ThemeScoreCache {
            themes: key,
            generation,
            buckets: analytics::score_buckets(&events).buckets,
        });
    }
    let from = bucket_start_epoch(window.0);
    Ok(cache
        .as_ref()
        .map_or(&[][..], |c| c.buckets.as_slice())
        .iter()
        .filter(|b| b.bucket_start >= from && b.bucket_start < window.1)
        .copied()
        .collect())
}

fn do_theme_vocab(conn: &Connection) -> Result<Vec<(String, u32)>, StorageError> {
    let mut stmt = conn.prepare("SELECT themes FROM events")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for row in rows {
        let themes: Vec<String> = serde_json::from_str(&row?).unwrap_or_default();
        for theme in themes {
            *counts.entry(theme).or_insert(0) += 1;
        }
    }
    let mut vocab: Vec<(String, u32)> = counts.into_iter().collect();
    vocab.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(vocab)
}

/// Full-extent `(bucket_start, kind) -> count`, aggregated directly against
/// `events` (no `region_buckets` roll-up exists for this — it's per-cell).
/// Modulo, not integer division, floors each timestamp to its bucket start,
/// so this doesn't depend on DuckDB's integer/float division rules.
fn do_timeline_histogram(conn: &Connection) -> Result<Vec<TimelineHistogramPoint>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT ts_epoch_s - (ts_epoch_s % ?) AS bucket_start, family, kind, COUNT(*) AS cnt
         FROM events
         GROUP BY 1, 2, 3
         ORDER BY 1",
    )?;
    let rows = stmt.query_map(params![core_types::BUCKET_SECS], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (bucket_start, family, kind, count) = row?;
        out.push(TimelineHistogramPoint {
            bucket_start,
            family: parse_family(&family)?,
            kind: parse_kind(&kind)?,
            count: count.max(0) as u32,
        });
    }
    Ok(out)
}

/// Cells with NOAA alerts in a window, peak severity first so a caller that
/// truncates to a display cap keeps the most severe alerts.
///
/// `source = 'noaa'` is fixed here, in SQL, not passed in: the overlay this
/// feeds asserts "weather, not unrest", and a caller must not be able to
/// aim it at another source.
fn do_alert_cells(conn: &Connection, window: EpochWindow) -> Result<Vec<AlertCell>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT h3_cell, MAX(COALESCE(severity, 0.0)) AS sev, COUNT(*) AS cnt
         FROM events
         WHERE source = 'noaa' AND ts_epoch_s >= ? AND ts_epoch_s < ?
         GROUP BY h3_cell
         ORDER BY sev DESC, cnt DESC, h3_cell",
    )?;
    let rows = stmt.query_map(params![window.0, window.1], |r| {
        Ok((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, f64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (h3_cell, severity, alerts) = row?;
        out.push(AlertCell {
            h3_cell,
            severity: (severity as f32).clamp(0.0, 1.0),
            alerts: alerts.max(0) as u32,
        });
    }
    Ok(out)
}

/// Bucket rows in a window, optionally restricted to one cell.
fn select_buckets(
    conn: &Connection,
    window: EpochWindow,
    h3_cell: Option<u64>,
) -> Result<Vec<RegionBucket>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT h3_cell, bucket_start, event_count, attention_count, article_count, source_count,
                distinct_outlets, attention_score, unrest_score, spike_score, combined_score,
                baseline, spike_cold_start
         FROM region_buckets
         WHERE bucket_start >= ? AND bucket_start < ?
           AND h3_cell = coalesce(?, h3_cell)
         ORDER BY h3_cell, bucket_start",
    )?;
    // Include the bucket the window start falls into.
    let from = bucket_start_epoch(window.0);
    let rows = stmt.query_map(params![from, window.1, h3_cell.map(u64_to_db)], |r| {
        Ok(RegionBucket {
            h3_cell: u64_from_db(r.get(0)?),
            bucket_start: r.get(1)?,
            event_count: r.get::<_, i64>(2)? as u32,
            attention_count: r.get::<_, i64>(3)? as u32,
            article_count: r.get::<_, i64>(4)? as u64,
            source_count: r.get::<_, i64>(5)? as u64,
            distinct_outlets: r.get::<_, i64>(6)? as u32,
            attention_score: r.get(7)?,
            unrest_score: r.get(8)?,
            spike_score: r.get(9)?,
            combined_score: r.get(10)?,
            baseline: r.get(11)?,
            spike_cold_start: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn parse_family(s: &str) -> Result<SignalFamily, StorageError> {
    SignalFamily::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown family `{s}`")))
}

fn parse_role(s: &str) -> Result<LocationRole, StorageError> {
    LocationRole::parse(s)
        .ok_or_else(|| StorageError::Corrupt(format!("unknown location role `{s}`")))
}

fn parse_kind(s: &str) -> Result<EventKind, StorageError> {
    EventKind::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown kind `{s}`")))
}

fn parse_precision(s: &str) -> Result<LocationPrecision, StorageError> {
    LocationPrecision::parse(s)
        .ok_or_else(|| StorageError::Corrupt(format!("unknown precision `{s}`")))
}

fn parse_source(s: &str) -> Result<SourceId, StorageError> {
    SourceId::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown source `{s}`")))
}

#[allow(clippy::too_many_arguments)]
fn do_query_points(
    conn: &Connection,
    window: EpochWindow,
    kinds: Option<&[EventKind]>,
    themes: Option<&[String]>,
    min_confidence: f32,
    video_only: bool,
) -> Result<Vec<EventPoint>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, lat, lon, family, kind, location_role, location_precision,
                location_confidence, ts_epoch_s, volume_count, headline, themes,
                severity, source, urls, outlet_domains
         FROM events
         WHERE ts_epoch_s >= ? AND ts_epoch_s < ?
           AND location_precision IN ('city', 'exact')
           AND location_confidence >= ?
         ORDER BY ts_epoch_s
         LIMIT ?",
    )?;
    let rows = stmt.query_map(
        params![window.0, window.1, min_confidence, MAX_POINT_ROWS],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, f32>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, Option<f32>>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
                r.get::<_, String>(15)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            lat,
            lon,
            family,
            kind,
            role,
            precision,
            confidence,
            ts,
            volume,
            headline,
            themes_s,
            severity,
            source_s,
            urls_s,
            outlet_s,
        ) = row?;
        let kind = parse_kind(&kind)?;
        if let Some(filter) = kinds
            && !filter.contains(&kind)
        {
            continue;
        }
        if let Some(filter) = themes {
            let event_themes: Vec<String> = serde_json::from_str(&themes_s).unwrap_or_default();
            if !event_themes.iter().any(|t| filter.contains(t)) {
                continue;
            }
        }
        let urls: Vec<String> = serde_json::from_str(&urls_s).unwrap_or_default();
        let outlet_domains: Vec<String> = serde_json::from_str(&outlet_s).unwrap_or_default();
        let has_video = urls.iter().any(|u| core_types::is_video_url(u));
        if video_only && !has_video {
            continue;
        }
        out.push(EventPoint {
            id: u64_from_db(id),
            lat,
            lon,
            family: parse_family(&family)?,
            kind,
            location_role: parse_role(&role)?,
            precision: parse_precision(&precision)?,
            confidence,
            ts_epoch_s: ts,
            volume_count: volume as u32,
            headline,
            outlet_domains,
            severity,
            source: parse_source(&source_s)?,
            has_video,
        });
    }
    Ok(out)
}

fn do_region_history(
    conn: &Connection,
    h3_cell: u64,
    until_epoch_s: i64,
) -> Result<Vec<RegionHistoryPoint>, StorageError> {
    let span = i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * 86_400;
    let from = until_epoch_s - span;
    let mut stmt = conn.prepare(
        "SELECT bucket_start, event_count, attention_count, baseline, spike_cold_start
         FROM region_buckets
         WHERE h3_cell = ? AND bucket_start >= ? AND bucket_start < ?
         ORDER BY bucket_start",
    )?;
    let rows = stmt.query_map(params![u64_to_db(h3_cell), from, until_epoch_s], |r| {
        Ok(RegionHistoryPoint {
            bucket_start: r.get(0)?,
            event_count: r.get::<_, i64>(1)?.max(0) as u32,
            attention_count: r.get::<_, i64>(2)?.max(0) as u32,
            baseline: r.get(3)?,
            spike_cold_start: r.get(4)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn do_region_events(
    conn: &Connection,
    h3_cell: u64,
    window: EpochWindow,
    offset: usize,
    limit: usize,
) -> Result<RegionEventsPage, StorageError> {
    // The event half is a *family* predicate, never "everything that is not
    // attention" — that inverted form is what let chatter rollups land in the
    // event list. Enforced here rather than in the UI so no caller can
    // accidentally opt out of it. See docs/SIGNAL_MODEL.md.
    const WHERE: &str = "WHERE h3_cell = ? AND ts_epoch_s >= ? AND ts_epoch_s < ?
                           AND family IN ('recorded_event', 'official_alert')";
    let cell = u64_to_db(h3_cell);

    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM events {WHERE}"),
        params![cell, window.0, window.1],
        |r| r.get(0),
    )?;

    // `id` breaks ties so paging can't show the same row twice or skip one
    // when several events share a timestamp.
    let mut stmt = conn.prepare(&format!(
        "SELECT id, ts_epoch_s, kind, source, location_precision, location_confidence,
                severity, headline, outlet_domains, urls
         FROM events {WHERE}
         ORDER BY ts_epoch_s DESC, id DESC
         LIMIT ? OFFSET ?"
    ))?;
    let rows = stmt.query_map(
        params![cell, window.0, window.1, limit as i64, offset as i64],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, f32>(5)?,
                r.get::<_, Option<f32>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        },
    )?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            ts,
            kind_s,
            source_s,
            precision_s,
            confidence,
            severity,
            headline,
            domains_s,
            urls_s,
        ) = row?;
        out.push(LedgerRow {
            id: u64_from_db(id),
            ts_epoch_s: ts,
            kind: parse_kind(&kind_s)?,
            source: parse_source(&source_s)?,
            precision: parse_precision(&precision_s)?,
            confidence,
            severity,
            headline,
            outlet_domains: serde_json::from_str(&domains_s).unwrap_or_default(),
            urls: serde_json::from_str(&urls_s).unwrap_or_default(),
        });
    }
    Ok(RegionEventsPage {
        rows: out,
        total: total.max(0) as u64,
        offset,
    })
}

fn do_region_detail(
    conn: &Connection,
    h3_cell: u64,
    window: EpochWindow,
) -> Result<RegionDetail, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT source, family, kind, themes, headline, outlet_domains, urls,
                location_confidence, location_precision, volume_count,
                ts_epoch_s
         FROM events
         WHERE h3_cell = ? AND ts_epoch_s >= ? AND ts_epoch_s < ?
         ORDER BY volume_count DESC, ts_epoch_s DESC
         LIMIT ?",
    )?;
    let rows = stmt.query_map(
        params![u64_to_db(h3_cell), window.0, window.1, MAX_DETAIL_ROWS],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, f32>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
            ))
        },
    )?;

    let mut detail = RegionDetail {
        h3_cell,
        ..Default::default()
    };
    let mut kind_counts: std::collections::BTreeMap<&'static str, (EventKind, u32)> =
        std::collections::BTreeMap::new();
    let mut theme_counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut outlets: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut conf_sum = 0.0f64;
    let mut n_rows = 0u32;
    let mut n_coarse = 0u32;

    for row in rows {
        let (
            source_s,
            family_s,
            kind_s,
            themes_s,
            headline,
            domains_s,
            urls_s,
            confidence,
            precision_s,
            volume,
            ts,
        ) = row?;
        let source = parse_source(&source_s)?;
        let family = parse_family(&family_s)?;
        let kind = parse_kind(&kind_s)?;
        let precision = parse_precision(&precision_s)?;
        let themes: Vec<String> = serde_json::from_str(&themes_s).unwrap_or_default();
        let domains: Vec<String> = serde_json::from_str(&domains_s).unwrap_or_default();
        let urls: Vec<String> = serde_json::from_str(&urls_s).unwrap_or_default();

        n_coarse += u32::from(!precision.renders_as_point());
        kind_counts.entry(kind.as_str()).or_insert((kind, 0)).1 += 1;
        for theme in themes {
            *theme_counts.entry(theme).or_insert(0) += 1;
        }
        // Outlets and article totals are attention-only. A chatter or alert
        // row carries neither, and adding its volume here would restate posts
        // as articles — the artefact docs/SIGNAL_MODEL.md exists to stop.
        if family.enters_attention() {
            for domain in &domains {
                outlets.insert(domain.clone());
            }
            detail.total_articles += volume.max(0) as u64;
        }
        if family == SignalFamily::Chatter {
            detail.chatter_posts += volume.max(0) as u64;
        }
        conf_sum += f64::from(confidence);
        n_rows += 1;

        if detail.source_links.len() < MAX_SOURCE_LINK_ROWS {
            let unique_urls: Vec<String> = urls
                .into_iter()
                .filter(|url| seen_urls.insert(url.clone()))
                .collect();
            if !unique_urls.is_empty() {
                detail.source_links.push(SourceLinkRow {
                    ts_epoch_s: ts,
                    source,
                    kind,
                    headline: headline.clone(),
                    urls: unique_urls,
                });
            }
        }

        if let Some(headline) = headline
            && detail.headlines.len() < 30
        {
            detail.headlines.push(HeadlineRow {
                ts_epoch_s: ts,
                family,
                kind,
                headline,
                outlet_domains: domains,
                confidence,
                precision,
                volume_count: volume as u32,
            });
        }
    }

    detail.counts_by_kind = kind_counts.into_values().collect();
    let mut themes: Vec<(String, u32)> = theme_counts.into_iter().collect();
    themes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    themes.truncate(12);
    detail.top_themes = themes;
    detail.distinct_outlets = outlets.len() as u32;
    detail.mean_confidence = if n_rows > 0 {
        (conf_sum / f64::from(n_rows)) as f32
    } else {
        0.0
    };
    detail.coarse_share = if n_rows > 0 {
        n_coarse as f32 / n_rows as f32
    } else {
        0.0
    };

    // Window-composed score components from this cell's stored buckets.
    let buckets = select_buckets(conn, window, Some(h3_cell))?;
    detail.scores = analytics::compose_window(&buckets, window);
    detail.baseline_hint = buckets.last().map(|b| b.baseline);
    Ok(detail)
}

fn do_ingest_log(
    conn: &Connection,
    limit: usize,
) -> Result<(u64, Vec<IngestLogRow>), StorageError> {
    let total: i64 = conn.query_row("SELECT count(*) FROM ingest_log", [], |r| r.get(0))?;
    let mut stmt = conn.prepare(
        "SELECT ts_epoch_s, source, reason, raw_excerpt
         FROM ingest_log ORDER BY ts_epoch_s DESC LIMIT ?",
    )?;
    let rows = stmt.query_map(params![limit], |r| {
        Ok(IngestLogRow {
            ts_epoch_s: r.get(0)?,
            source: r.get(1)?,
            reason: r.get(2)?,
            raw_excerpt: r.get(3)?,
        })
    })?;
    Ok((total.max(0) as u64, rows.collect::<Result<Vec<_>, _>>()?))
}

/// Persist one coverage window. Idempotent per (provider, config, version,
/// window, status): a retried fetch of an already-recorded outcome adds no
/// row, so the ledger can be refreshed without growing on every poll.
fn do_record_coverage(conn: &Connection, window: &CoverageWindow) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM coverage_ledger
         WHERE provider = ? AND config_hash = ? AND adapter_version = ?
           AND window_start = ? AND window_end = ? AND status = ?",
        params![
            window.provider.as_str(),
            window.config_hash.as_str(),
            window.adapter_version.as_str(),
            window.window_start,
            window.window_end,
            window.status.as_str(),
        ],
        |r| r.get(0),
    )?;
    if exists > 0 {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO coverage_ledger
            (provider, config_hash, adapter_version, window_start, window_end,
             status, detail, recorded_at_epoch_s)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            window.provider.as_str(),
            window.config_hash.as_str(),
            window.adapter_version.as_str(),
            window.window_start,
            window.window_end,
            window.status.as_str(),
            window.detail.as_deref(),
            Utc::now().timestamp(),
        ],
    )?;
    Ok(())
}

/// The windows a provider/config/adapter identity has fully covered.
fn do_coverage_covered(
    conn: &Connection,
    provider: &str,
    config_hash: &str,
    adapter_version: &str,
) -> Result<Vec<EpochWindow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT window_start, window_end FROM coverage_ledger
         WHERE provider = ? AND config_hash = ? AND adapter_version = ?
           AND status = 'ok'
         ORDER BY window_start",
    )?;
    let rows = stmt.query_map(params![provider, config_hash, adapter_version], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn do_baselines(conn: &Connection, h3_cell: u64) -> Result<Vec<BaselineDbRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT tod_bucket, baseline, sample_days, computed_at_epoch_s
         FROM baselines WHERE h3_cell = ? ORDER BY tod_bucket",
    )?;
    let rows = stmt.query_map(params![u64_to_db(h3_cell)], |r| {
        Ok(BaselineDbRow {
            h3_cell,
            tod_bucket: r.get::<_, i32>(0)? as u8,
            baseline: r.get(1)?,
            sample_days: r.get::<_, i32>(2)?.max(0) as u32,
            computed_at_epoch_s: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// A filesystem path as a single-quoted DuckDB SQL string literal.
/// DuckDB accepts forward slashes on Windows; single quotes are doubled.
fn sql_path(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/").replace('\'', "''")
}

fn do_export_parquet(conn: &Connection, dir: PathBuf) -> Result<ExportReport, StorageError> {
    std::fs::create_dir_all(&dir)?;
    let count = |table: &str| -> Result<u64, StorageError> {
        let n: i64 = conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        Ok(n.max(0) as u64)
    };
    let report = ExportReport {
        events: count("events")?,
        buckets: count("region_buckets")?,
        baselines: count("baselines")?,
        dir: dir.clone(),
    };

    // Hive `date=YYYY-MM-DD` partitions; the derived date is UTC.
    // make_timestamp(µs) keeps this timezone-setting-independent.
    let sql = format!(
        "COPY (SELECT *, strftime(make_timestamp(ts_epoch_s * 1000000), '%Y-%m-%d') AS date
               FROM events)
         TO '{d}/events' (FORMAT PARQUET, PARTITION_BY (date));
         COPY (SELECT *, strftime(make_timestamp(bucket_start * 1000000), '%Y-%m-%d') AS date
               FROM region_buckets)
         TO '{d}/region_buckets' (FORMAT PARQUET, PARTITION_BY (date));
         COPY baselines TO '{d}/baselines.parquet' (FORMAT PARQUET);",
        d = sql_path(&dir)
    );
    conn.execute_batch(&sql)?;
    tracing::info!(dir = %dir.display(), events = report.events, "parquet export complete");
    Ok(report)
}

/// A small JSON sidecar in each snapshot directory — lets `services/api`
/// answer `/health` from disk alone, no DuckDB read needed.
#[derive(serde::Serialize)]
struct SnapshotManifest {
    version: String,
    published_at_epoch_s: i64,
    events: u64,
    buckets: u64,
    baselines: u64,
}

fn do_publish_snapshot(
    conn: &Connection,
    root: PathBuf,
    keep_last: Option<usize>,
) -> Result<PublishReport, StorageError> {
    std::fs::create_dir_all(&root)?;
    let published_at_epoch_s = Utc::now().timestamp();
    // Millis (not seconds) so two publishes in the same second still land in
    // distinct, lexicographically-sortable version directories; nudge past
    // the rare exact-millis collision (e.g. back-to-back test publishes).
    let mut millis = Utc::now().timestamp_millis();
    let mut version = format!("v{millis}");
    while root.join(&version).exists() {
        millis += 1;
        version = format!("v{millis}");
    }
    let version_dir = root.join(&version);

    let export = do_export_parquet(conn, version_dir.clone())?;
    let manifest = SnapshotManifest {
        version: version.clone(),
        published_at_epoch_s,
        events: export.events,
        buckets: export.buckets,
        baselines: export.baselines,
    };
    std::fs::write(
        version_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )?;

    // Atomic pointer flip: write-temp-then-rename replaces `LATEST` in one
    // filesystem op on both Windows and POSIX, so `services/api` never
    // observes a half-written pointer.
    let tmp = root.join(".LATEST.tmp");
    std::fs::write(&tmp, &version)?;
    std::fs::rename(&tmp, root.join("LATEST"))?;

    if let Some(keep) = keep_last {
        prune_old_snapshots(&root, &version, keep)?;
    }

    tracing::info!(version = %version, events = export.events, "snapshot published");
    Ok(PublishReport {
        version,
        dir: version_dir,
        events: export.events,
        buckets: export.buckets,
        baselines: export.baselines,
        published_at_epoch_s,
    })
}

/// Remove version directories under `root` beyond the newest `keep` (the
/// just-published `current` version always survives). Best-effort: a failed
/// removal is logged, not fatal — a stray old snapshot just costs disk.
fn prune_old_snapshots(
    root: &std::path::Path,
    current: &str,
    keep: usize,
) -> Result<(), StorageError> {
    let mut versions: Vec<String> = std::fs::read_dir(root)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with('v'))
        .collect();
    versions.sort_unstable();
    versions.reverse(); // newest first
    debug_assert_eq!(versions.first().map(String::as_str), Some(current));
    for stale in versions.into_iter().skip(keep.max(1)) {
        let path = root.join(&stale);
        if let Err(e) = std::fs::remove_dir_all(&path) {
            tracing::warn!(version = %stale, error = %e, "failed to prune old snapshot");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Daily Events digest
//
// `family` splits every query below into its attention half and its event
// half. That predicate is the hard separation rule in SQL: a coverage
// observation cannot reach the event totals and an event cannot reach the
// coverage totals, whatever a caller or a prompt asks for. Both halves name
// the families they want, so `chatter` and `measurement` reach neither.
// ---------------------------------------------------------------------------

/// Days with data, newest first, tagged with whether a digest is cached.
fn do_digest_days(conn: &Connection, limit: usize) -> Result<Vec<DigestDay>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT strftime(to_timestamp(ts_epoch_s), '%Y-%m-%d') AS day,
                count(*) FILTER (WHERE family = 'media_attention'),
                count(*) FILTER (WHERE family IN ('recorded_event', 'official_alert'))
         FROM events
         GROUP BY day
         ORDER BY day DESC
         LIMIT ?",
    )?;
    let rows = stmt.query_map(params![limit as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;

    let cached: HashSet<String> = {
        let mut stmt =
            conn.prepare("SELECT day_utc FROM daily_digest WHERE facts_schema_version >= ?")?;
        let days = stmt.query_map(params![DIGEST_FACTS_SCHEMA_VERSION], |r| {
            r.get::<_, String>(0)
        })?;
        days.collect::<Result<_, _>>()?
    };

    let mut out = Vec::new();
    for row in rows {
        let (day_s, attention, events) = row?;
        let Some(day) = DayKey::parse(&day_s) else {
            return Err(StorageError::Corrupt(format!("unparseable day `{day_s}`")));
        };
        out.push(DigestDay {
            day,
            attention_records: attention.max(0) as u64,
            event_records: events.max(0) as u64,
            cached: cached.contains(&day_s),
        });
    }
    Ok(out)
}

/// Daily Events place lists name only rows with a place and a known country:
/// an unlocated record, or a located one whose country is unknown, is still
/// counted in the totals but is never listed as a place.
const PLACE_KNOWN: &str = "AND location_precision <> 'unlocated' AND country_iso <> ''";

/// The country tag on a Daily Events headline or notable row. Spelled out,
/// not `???`, so the model is told the country is unknown rather than left
/// to guess one from the headline.
const COUNTRY_TAG: &str = "coalesce(nullif(country_iso, ''), 'country unknown')";

fn do_digest_facts(conn: &Connection, day: DayKey) -> Result<DigestFacts, StorageError> {
    let (from, to) = day.window();
    Ok(DigestFacts {
        day_utc: day,
        attention: digest_attention(conn, (from, to))?,
        events: digest_events(conn, (from, to))?,
    })
}

fn digest_attention(
    conn: &Connection,
    window: EpochWindow,
) -> Result<AttentionFacts, StorageError> {
    const WHERE: &str = "WHERE ts_epoch_s >= ? AND ts_epoch_s < ? AND family = 'media_attention'";

    let (records, articles): (i64, i64) = conn.query_row(
        &format!("SELECT count(*), coalesce(sum(volume_count), 0) FROM events {WHERE}"),
        params![window.0, window.1],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    // Unlocated articles (an unrecognised DOC `sourcecountry`) count in the
    // totals above and the outlet set below, but they name no place, so they
    // are not a "place" here. Neither is a located row with no known country
    // (a GKG mention whose FIPS code is unmapped).
    let mut top_places = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT country_iso, count(*), coalesce(sum(volume_count), 0)
             FROM events {WHERE} {PLACE_KNOWN}
             GROUP BY 1
             ORDER BY 3 DESC, 2 DESC, 1
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1, MAX_PLACES as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (country_iso, records, articles) = row?;
            top_places.push(PlaceCount {
                country_iso,
                records: records.max(0) as u64,
                articles: articles.max(0) as u64,
            });
        }
    }

    // Outlet domains live inside a JSON array column, so the distinct set is
    // built here rather than in SQL. Capped; see MAX_DIGEST_OUTLET_ROWS.
    let mut outlets: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT outlet_domains FROM events {WHERE} LIMIT ?"
        ))?;
        let rows = stmt.query_map(
            params![window.0, window.1, MAX_DIGEST_OUTLET_ROWS as i64],
            |r| r.get::<_, String>(0),
        )?;
        for row in rows {
            let domains: Vec<String> = serde_json::from_str(&row?).unwrap_or_default();
            outlets.extend(domains);
        }
    }

    // Headline metadata, from permitted sources only. Highest article counts
    // first: those are the stories the day's coverage actually concentrated on.
    let mut headlines = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COUNTRY_TAG}, source, headline, outlet_domains
             FROM events {WHERE} AND headline IS NOT NULL
             ORDER BY volume_count DESC, ts_epoch_s DESC
             LIMIT ?"
        ))?;
        // Over-fetch: the licence filter below is applied in Rust (it is a
        // per-source policy, not a SQL predicate), so some rows are dropped.
        let rows = stmt.query_map(
            params![window.0, window.1, (MAX_HEADLINES * 4) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        for row in rows {
            if headlines.len() >= MAX_HEADLINES {
                break;
            }
            let (country_iso, source_s, headline, domains_s) = row?;
            if !row_level_permitted(parse_source(&source_s)?) {
                continue;
            }
            let Some(headline) = headline else { continue };
            let domains: Vec<String> = serde_json::from_str(&domains_s).unwrap_or_default();
            headlines.push(HeadlineFact {
                country_iso,
                outlet_domain: domains.into_iter().next().unwrap_or_default(),
                headline,
            });
        }
    }

    Ok(AttentionFacts {
        records: records.max(0) as u64,
        articles: articles.max(0) as u64,
        distinct_outlets: outlets.len() as u32,
        top_places,
        headlines,
    })
}

fn digest_events(conn: &Connection, window: EpochWindow) -> Result<EventFacts, StorageError> {
    const WHERE: &str = "WHERE ts_epoch_s >= ? AND ts_epoch_s < ?
                           AND family IN ('recorded_event', 'official_alert')";

    let records: i64 = conn.query_row(
        &format!("SELECT count(*) FROM events {WHERE}"),
        params![window.0, window.1],
        |r| r.get(0),
    )?;

    let group_by = |column: &str| -> Result<Vec<(String, u64)>, StorageError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {column}, count(*) FROM events {WHERE} GROUP BY 1 ORDER BY 2 DESC, 1"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, n) = row?;
            out.push((key, n.max(0) as u64));
        }
        Ok(out)
    };
    let by_kind = group_by("kind")?;
    let by_source = group_by("source")?;

    // Split out of the same set rather than queried separately, so the two
    // numbers can never disagree about which rows the section covers.
    let official_alerts: i64 = conn.query_row(
        &format!("SELECT count(*) FROM events {WHERE} AND family = 'official_alert'"),
        params![window.0, window.1],
        |r| r.get(0),
    )?;

    // Every source whose rows are withheld is named with its count, so the
    // digest can say the events happened without describing them.
    let mut counts_only_sources = Vec::new();
    for (source_s, n) in &by_source {
        if !row_level_permitted(parse_source(source_s)?) {
            counts_only_sources.push((source_s.clone(), *n));
        }
    }

    let mut top_places = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT country_iso, count(*)
             FROM events {WHERE} {PLACE_KNOWN}
             GROUP BY 1
             ORDER BY 2 DESC, 1
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1, MAX_PLACES as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (country_iso, n) = row?;
            top_places.push(PlaceCount {
                country_iso,
                records: n.max(0) as u64,
                // Event records carry no article count, and a fabricated one
                // here would be the exact blend this project forbids.
                articles: 0,
            });
        }
    }

    // Rank by what the model can actually *name*, then by severity — and let
    // no one dataset own the sample.
    //
    // A flat `ORDER BY severity DESC` reads as neutral and is not: severity is
    // only comparable within a source. GDELT Events rows all land at 1.0 and
    // carry no label, so on a real day they took every slot and the model was
    // handed forty anonymous rows — which is why the event prose could only
    // recite totals. Labelled rows sort first, identical labels collapse (see
    // `EventFact::occurrences`), and the round-robin below keeps a source with
    // thousands of rows from crowding out one with nine.
    let mut notable = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COUNTRY_TAG}, kind, source, headline,
                    max(severity), count(*)
             FROM events {WHERE}
             GROUP BY 1, 2, 3, 4
             ORDER BY (headline IS NOT NULL) DESC,
                      max(severity) DESC NULLS LAST,
                      count(*) DESC
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(
            params![window.0, window.1, (MAX_NOTABLE * 20) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<f32>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        // Grouped, in rank order, per source. Withheld sources are dropped here
        // and not before: `row_level_permitted` stays the single gate.
        let mut per_source: Vec<(String, Vec<EventFact>)> = Vec::new();
        for row in rows {
            let (country_iso, kind, source, headline, severity, n) = row?;
            if !row_level_permitted(parse_source(&source)?) {
                continue;
            }
            let fact = EventFact {
                country_iso,
                kind,
                source: source.clone(),
                label: headline,
                severity,
                occurrences: n.max(1) as u64,
            };
            match per_source.iter_mut().find(|(s, _)| *s == source) {
                Some((_, queue)) => queue.push(fact),
                None => per_source.push((source, vec![fact])),
            }
        }
        let mut cursor = 0usize;
        while notable.len() < MAX_NOTABLE {
            let before = notable.len();
            for (_, queue) in &per_source {
                if notable.len() >= MAX_NOTABLE {
                    break;
                }
                if let Some(fact) = queue.get(cursor) {
                    notable.push(fact.clone());
                }
            }
            if notable.len() == before {
                break;
            }
            cursor += 1;
        }
        // Round-robin picks *which* entries survive; this puts the survivors
        // back in a rank order the prompt can read top-down.
        notable.sort_by(|a, b| {
            b.label
                .is_some()
                .cmp(&a.label.is_some())
                .then_with(|| {
                    b.severity
                        .unwrap_or(f32::MIN)
                        .total_cmp(&a.severity.unwrap_or(f32::MIN))
                })
                .then_with(|| b.occurrences.cmp(&a.occurrences))
        });
    }

    Ok(EventFacts {
        records: records.max(0) as u64,
        official_alerts: official_alerts.max(0) as u64,
        by_kind,
        by_source,
        top_places,
        notable,
        counts_only_sources,
    })
}

fn do_load_digest(conn: &Connection, day: DayKey) -> Result<Option<DayDigest>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT model, generated_at_epoch_s, media_attention, event_data,
                attention_records, event_records
         FROM daily_digest
         WHERE day_utc = ? AND facts_schema_version >= ?",
    )?;
    let mut rows = stmt.query_map(params![day.key(), DIGEST_FACTS_SCHEMA_VERSION], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let Some(row) = rows.next() else {
        return Ok(None);
    };
    let (model, generated_at_epoch_s, media_attention, event_data, attention, events) = row?;
    Ok(Some(DayDigest {
        day_utc: day,
        model,
        generated_at_epoch_s,
        media_attention,
        event_data,
        attention_records: attention.max(0) as u64,
        event_records: events.max(0) as u64,
    }))
}

fn do_store_digest(conn: &Connection, digest: &DayDigest) -> Result<(), StorageError> {
    // Delete-then-insert: DuckDB has no upsert on a plain PRIMARY KEY, and
    // regenerating a day must replace it rather than fail.
    conn.execute(
        "DELETE FROM daily_digest WHERE day_utc = ?",
        params![digest.day_utc.key()],
    )?;
    conn.execute(
        "INSERT INTO daily_digest
            (day_utc, model, generated_at_epoch_s, media_attention, event_data,
             attention_records, event_records, facts_schema_version)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            digest.day_utc.key(),
            digest.model,
            digest.generated_at_epoch_s,
            digest.media_attention,
            digest.event_data,
            digest.attention_records as i64,
            digest.event_records as i64,
            DIGEST_FACTS_SCHEMA_VERSION,
        ],
    )?;
    Ok(())
}

/// Convenience used by the ingest pipeline: normalize a batch of raw records
/// with a source, partitioning successes and failures.
pub fn partition_normalized<S: core_types::SignalSource>(
    source: &S,
    raws: &[core_types::RawRecord],
) -> (Vec<GeoTemporalEvent>, Vec<IngestFailure>) {
    let mut events = Vec::with_capacity(raws.len());
    let mut failures = Vec::new();
    for raw in raws {
        match source.normalize(raw) {
            Ok(mut evs) => events.append(&mut evs),
            Err(err) => failures.push(IngestFailure {
                source: source.id(),
                reason: err.to_string(),
                raw_excerpt: raw.excerpt(300),
                occurred_at: Utc::now(),
            }),
        }
    }
    (events, failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use core_types::{BUCKET_SECS, SourceId, UNLOCATED_H3_CELL, event_id};

    fn sample_event(seq: u32, kind: EventKind, hour: u32, cell: u64) -> GeoTemporalEvent {
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, hour, 30, 0).unwrap();
        GeoTemporalEvent {
            id: event_id(SourceId::Fixtures, &format!("evt-{seq}")),
            source: SourceId::Fixtures,
            source_event_id: format!("evt-{seq}"),
            family: kind.family(),
            location_role: LocationRole::EventSite,
            kind,
            themes: vec!["protest".into(), "labor".into()],
            ts_utc: ts,
            ingested_at: ts,
            lat: 48.85,
            lon: 2.35,
            location_precision: LocationPrecision::City,
            location_confidence: 0.85,
            country_iso: "FRA".into(),
            admin1: Some("Île-de-France".into()),
            h3_cell: cell,
            volume_count: 10,
            distinct_source_count: 4,
            severity: None,
            headline: Some(format!("[synthetic] headline {seq}")),
            outlet_domains: vec!["globalwire.example".into(), "worldpost.example".into()],
            urls: vec![],
        }
    }

    /// A NOAA-shaped alert: `Disruption`, Admin1 precision, optional severity.
    fn noaa_alert(seq: u32, hour: u32, cell: u64, severity: Option<f32>) -> GeoTemporalEvent {
        let mut e = sample_event(seq, EventKind::Disruption, hour, cell);
        e.id = event_id(SourceId::Noaa, &format!("nws-{seq}"));
        e.source = SourceId::Noaa;
        e.source_event_id = format!("nws-{seq}");
        e.location_precision = LocationPrecision::Admin1;
        e.severity = severity;
        e
    }

    fn failure() -> IngestFailure {
        IngestFailure {
            source: SourceId::Fixtures,
            reason: "coordinates out of range: lat=999, lon=0".into(),
            raw_excerpt: "{...}".into(),
            occurred_at: Utc::now(),
        }
    }

    fn open_mem() -> StorageHandle {
        StorageHandle::open(None, Box::new(|| {})).unwrap()
    }

    /// An in-memory store whose actor parks inside the notifier after its
    /// first command until `gate` is sent to, so a test can queue commands
    /// behind it deterministically. Returns the handle, the gate, and the
    /// running count of notifier calls (one per command actually run).
    fn open_gated() -> (
        StorageHandle,
        mpsc::Sender<()>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::Mutex;
        use std::sync::atomic::AtomicUsize;
        let (gate, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let store = StorageHandle::open(
            None,
            Box::new(move || {
                if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                    let _ = gate_rx.lock().unwrap().recv();
                }
            }),
        )
        .unwrap();
        // The first command parks the actor; everything queued after it
        // waits until the gate opens. A write, so dropping its reply here
        // cannot get it skipped.
        drop(store.record_coverage(coverage("gate", 0, CoverageStatus::Ok)));
        (store, gate, runs)
    }

    #[test]
    fn superseded_reads_are_skipped_but_writes_still_run() {
        let (store, gate, runs) = open_gated();
        let window = (0, i64::MAX / 2);

        // A burst of reads whose replies the caller dropped (the desktop
        // replacing a pending query), around one write whose reply was also
        // dropped, then one read still wanted.
        drop(store.query_buckets(window, None));
        drop(store.query_points(window, None, None, 0.0, false));
        drop(store.alert_cells(window));
        drop(store.ingest(vec![sample_event(1, EventKind::Protest, 10, 0x1)], vec![]));
        drop(store.region_detail(0x1, window));
        let wanted = store.query_points(window, None, None, 0.0, false);
        gate.send(()).unwrap();

        // The write ran even though nobody kept its reply; the wanted read
        // sees its row.
        assert_eq!(wanted.wait().unwrap().len(), 1);
        // Joining the actor makes the notifier count final. Run: the parking
        // command, the ingest, the wanted read. The four abandoned reads
        // never executed (no notifier call either).
        drop(store);
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn shutdown_skips_queued_reads_and_finishes_queued_writes() {
        let (store, gate, _runs) = open_gated();
        let window = (0, i64::MAX / 2);
        let read = store.query_buckets(window, None);
        let write = store.ingest(vec![sample_event(2, EventKind::Protest, 10, 0x1)], vec![]);

        let flag = Arc::clone(&store.shutting_down);
        let dropper = std::thread::spawn(move || drop(store));
        while !flag.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        gate.send(()).unwrap();
        dropper.join().unwrap();

        // The read was skipped (its sender dropped unanswered); the write ran.
        assert!(matches!(read.wait(), Err(StorageError::Actor(_))));
        assert_eq!(write.wait().unwrap().inserted, 1);
    }

    fn coverage(provider: &str, start: i64, status: CoverageStatus) -> CoverageWindow {
        CoverageWindow {
            provider: provider.into(),
            config_hash: "cfghash".into(),
            adapter_version: "1".into(),
            window_start: start,
            window_end: start + 900,
            status,
            detail: Some("etag".into()),
        }
    }

    #[test]
    fn coverage_ledger_records_idempotently_and_lists_only_ok_windows() {
        let store = open_mem();

        // One ok window, one failed, one truncated, and a duplicate of the ok
        // window (idempotent re-record).
        store
            .record_coverage(coverage("gkg", 1000, CoverageStatus::Ok))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 1900, CoverageStatus::Failed))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 2800, CoverageStatus::Truncated))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 1000, CoverageStatus::Ok))
            .wait()
            .unwrap();

        // Only the ok window is "covered"; failed/truncated windows are gaps.
        let covered = store
            .coverage_covered("gkg".into(), "cfghash".into(), "1".into())
            .wait()
            .unwrap();
        assert_eq!(covered, vec![(1000, 1900)]);

        // A different config hash sees none of the above.
        let other = store
            .coverage_covered("gkg".into(), "otherhash".into(), "1".into())
            .wait()
            .unwrap();
        assert!(other.is_empty());
    }

    #[test]
    fn coverage_windows_are_sorted_oldest_first() {
        let store = open_mem();
        for start in [3700, 1000, 2800, 1900] {
            store
                .record_coverage(coverage("events", start, CoverageStatus::Ok))
                .wait()
                .unwrap();
        }
        let covered = store
            .coverage_covered("events".into(), "cfghash".into(), "1".into())
            .wait()
            .unwrap();
        let starts: Vec<i64> = covered.iter().map(|(s, _)| *s).collect();
        assert_eq!(starts, vec![1000, 1900, 2800, 3700]);
    }

    /// The alert overlay's claim is "this is weather, not unrest". That holds
    /// only if nothing but NOAA can reach it, which is asserted in SQL — so a
    /// non-NOAA `Disruption` sitting in the same cell must not appear.
    #[test]
    fn alert_cells_are_noaa_only_and_report_peak_severity() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        store
            .ingest(
                vec![
                    noaa_alert(1, 1, 100, Some(0.5)),
                    noaa_alert(2, 3, 100, Some(0.9)), // peak in cell 100
                    noaa_alert(3, 5, 200, None),      // severity Unknown ⇒ 0.0
                    // Same kind, same cell, different source — IODA outages are
                    // Disruptions too, and must stay out of the weather layer.
                    {
                        let mut e = sample_event(4, EventKind::Disruption, 7, 100);
                        e.id = event_id(SourceId::Ioda, "ioda-4");
                        e.source = SourceId::Ioda;
                        e.severity = Some(1.0);
                        e
                    },
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let cells = store.alert_cells((day, day + 86_400)).wait().unwrap();
        assert_eq!(cells.len(), 2, "{cells:?}");
        // Ordered peak-severity first, so truncating to a display cap keeps
        // the most severe alerts.
        assert_eq!(cells[0].h3_cell, 100);
        assert!((cells[0].severity - 0.9).abs() < 1e-6, "{:?}", cells[0]);
        assert_eq!(cells[0].alerts, 2, "the IODA row must not be counted");
        assert_eq!(cells[1].h3_cell, 200);
        assert_eq!(cells[1].severity, 0.0, "unknown severity is not a claim");

        // Windowed: a range before the alerts returns nothing.
        assert!(
            store
                .alert_cells((day - 86_400, day))
                .wait()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ingest_query_roundtrip_and_idempotency() {
        let store = open_mem();
        let events = vec![
            sample_event(1, EventKind::NewsAttention, 1, 100),
            sample_event(2, EventKind::Protest, 2, 100),
            sample_event(3, EventKind::Conflict, 8, 200),
        ];
        let report = store
            .ingest(events.clone(), vec![failure()])
            .wait()
            .unwrap();
        assert_eq!(
            report,
            IngestReport {
                inserted: 3,
                duplicates: 0,
                failures: 1,
                pruned: 0,
            }
        );

        // Re-ingest: everything deduplicates, nothing double-counts.
        let report2 = store.ingest(events, vec![]).wait().unwrap();
        assert_eq!(report2.inserted, 0);
        assert_eq!(report2.duplicates, 3);

        let extent = store.time_extent().wait().unwrap().unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(extent.0, day + 3600 + 1800);

        // Buckets match the hand-computed aggregation: cell 100 bucket 0
        // holds 1 attention + 1 event; cell 200 bucket 1 holds 1 event.
        let buckets = store
            .query_buckets((day, day + 86_400), None)
            .wait()
            .unwrap();
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].h3_cell, 100);
        assert_eq!(buckets[0].attention_count, 1);
        assert_eq!(buckets[0].event_count, 1);
        // Attention-only: the protest record's volume is measured in records,
        // so only the one attention record's 10 articles land here.
        assert_eq!(buckets[0].article_count, 10);
        assert_eq!(buckets[1].h3_cell, 200);
        assert_eq!(buckets[1].bucket_start, day + BUCKET_SECS);

        // Scores were computed and persisted: mixed bucket has both
        // components; a single day of data is always spike-cold-start.
        assert!(buckets[0].attention_score > 0.0);
        assert!(buckets[0].unrest_score > 0.0);
        assert_eq!(buckets[0].distinct_outlets, 2);
        assert!(buckets[0].spike_cold_start);
        assert_eq!(buckets[0].spike_score, 0.5);

        // Baselines were persisted for every time-of-day slot of the cell:
        // one day of history, 2 records in the 00–06 slot, none elsewhere.
        let base = store.baselines(100).wait().unwrap();
        assert_eq!(base.len(), 4);
        assert_eq!(base[0].tod_bucket, 0);
        assert!((base[0].baseline - 2.0).abs() < 1e-9);
        assert!(base.iter().all(|r| r.sample_days == 1));
        assert!((base[1].baseline).abs() < 1e-9);

        // Ingest log kept the failure.
        let (total, rows) = store.ingest_log(10).wait().unwrap();
        assert_eq!(total, 1);
        assert!(rows[0].reason.contains("coordinates out of range"));
    }

    #[test]
    fn purge_source_removes_only_that_sources_rows_and_rebuilds_aggregates() {
        let store = open_mem();
        let fixture = sample_event(1, EventKind::Protest, 2, 100);
        let mut live = sample_event(2, EventKind::Conflict, 8, 200);
        live.source = SourceId::Gdelt;
        live.source_event_id = "gdelt-2".into();
        live.id = event_id(SourceId::Gdelt, &live.source_event_id);

        store
            .ingest(vec![fixture, live], vec![failure()])
            .wait()
            .unwrap();
        assert_eq!(store.purge_source(SourceId::Fixtures).wait().unwrap(), 1);

        let (min_ts, max_ts) = store.time_extent().wait().unwrap().unwrap();
        let buckets = store.query_buckets((min_ts, max_ts), None).wait().unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].h3_cell, 200);
        assert_eq!(buckets[0].event_count, 1);
        assert_eq!(store.ingest_log(10).wait().unwrap().0, 0);
        assert_eq!(store.purge_source(SourceId::Fixtures).wait().unwrap(), 0);
    }

    #[test]
    fn purge_source_handles_more_than_one_index_chunk() {
        let store = open_mem();
        let mut events = Vec::with_capacity(2_501);
        for seq in 0..2_500 {
            events.push(sample_event(
                seq,
                EventKind::Protest,
                seq % 24,
                100 + u64::from(seq % 4),
            ));
        }
        let mut live = sample_event(3_000, EventKind::Conflict, 8, 200);
        live.source = SourceId::Acled;
        live.source_event_id = "acled-live-row".into();
        live.id = event_id(SourceId::Acled, &live.source_event_id);
        events.push(live);
        store.ingest(events, vec![]).wait().unwrap();

        assert_eq!(
            store.purge_source(SourceId::Fixtures).wait().unwrap(),
            2_500
        );
        let extent = store.time_extent().wait().unwrap().unwrap();
        let buckets = store.query_buckets(extent, None).wait().unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].h3_cell, 200);
        assert_eq!(buckets[0].event_count, 1);
    }

    /// Every derived row of `region_buckets` as text, with floats printed by
    /// bits so a bounded rescore has to reproduce the reference exactly, not
    /// closely — and so a mismatch prints the offending row.
    fn dump_buckets(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT h3_cell, bucket_start, event_count, attention_count, article_count,
                        source_count, distinct_outlets, attention_score, unrest_score,
                        spike_score, combined_score, baseline, spike_cold_start
                 FROM region_buckets ORDER BY h3_cell, bucket_start",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(format!(
                    "{} {} {} {} {} {} {} {:08x} {:08x} {:08x} {:08x} {:08x} {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i32>(2)?,
                    r.get::<_, i32>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i32>(6)?,
                    r.get::<_, f32>(7)?.to_bits(),
                    r.get::<_, f32>(8)?.to_bits(),
                    r.get::<_, f32>(9)?.to_bits(),
                    r.get::<_, f32>(10)?.to_bits(),
                    r.get::<_, f32>(11)?.to_bits(),
                    r.get::<_, bool>(12)?,
                ))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn dump_baselines(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT h3_cell, tod_bucket, baseline, sample_days
                 FROM baselines ORDER BY h3_cell, tod_bucket",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(format!(
                    "{} {} {:016x} {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, f64>(2)?.to_bits(),
                    r.get::<_, i32>(3)?,
                ))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The bounded rescore is an optimisation, so it has to produce exactly
    /// what a full rescore produces — including the store-wide first data day
    /// that clips trailing medians and the one baseline row per cell the
    /// store ever saw, neither of which is visible in a recent slice. Drive
    /// both against raw connections: a single full rebuild as the reference,
    /// cadence-shaped ticks as the subject.
    #[test]
    fn bounded_rescore_matches_a_full_rebuild() {
        // 45 days across three cells, so history reaches well past the 28-day
        // baseline window; cell 300 falls silent after day 3 and must still
        // carry baseline rows the recent slice knows nothing about.
        let day0 = Utc.with_ymd_and_hms(2026, 4, 1, 3, 0, 0).unwrap();
        let mut events = Vec::new();
        let mut seq = 0u32;
        for d in 0..45i64 {
            for (cell, per_day) in [(100u64, 3usize), (200, 1), (300, 2)] {
                if cell == 300 && d > 3 {
                    continue;
                }
                for k in 0..per_day {
                    let kind = if (d as usize + k).is_multiple_of(3) {
                        EventKind::Protest
                    } else {
                        EventKind::NewsAttention
                    };
                    let mut e = sample_event(seq, kind, 3, cell);
                    e.ts_utc =
                        day0 + chrono::Duration::days(d) + chrono::Duration::hours(6 * k as i64);
                    e.id = event_id(SourceId::Fixtures, &format!("evt-{seq}"));
                    e.source_event_id = format!("evt-{seq}");
                    events.push(e);
                    seq += 1;
                }
            }
        }
        events.sort_by_key(|e| e.ts_utc);

        let full = Connection::open_in_memory().unwrap();
        migrate(&full).unwrap();
        do_ingest(&full, &events, &[], None).unwrap();
        rebuild_buckets(&full, None).unwrap();

        let incr = Connection::open_in_memory().unwrap();
        migrate(&incr).unwrap();
        for tick in events.chunks(11) {
            do_ingest(&incr, tick, &[], None).unwrap();
        }
        // A quiet tick and a duplicate tick both have to be no-ops.
        do_ingest(&incr, &[], &[], None).unwrap();
        do_ingest(&incr, &events, &[], None).unwrap();

        assert_eq!(dump_buckets(&full), dump_buckets(&incr));
        assert_eq!(dump_baselines(&full), dump_baselines(&incr));

        // Backfill: a source handing over a record two weeks old has to
        // re-score the history in front of it, not just the newest bucket.
        let mut late = sample_event(9_000, EventKind::Protest, 3, 100);
        late.ts_utc = day0 + chrono::Duration::days(30);
        late.id = event_id(SourceId::Fixtures, "evt-late");
        late.source_event_id = "evt-late".into();
        let backfilled: Vec<GeoTemporalEvent> = events
            .iter()
            .cloned()
            .chain(std::iter::once(late.clone()))
            .collect();

        do_ingest(&incr, std::slice::from_ref(&late), &[], None).unwrap();
        let full2 = Connection::open_in_memory().unwrap();
        migrate(&full2).unwrap();
        do_ingest(&full2, &backfilled, &[], None).unwrap();
        rebuild_buckets(&full2, None).unwrap();

        assert_eq!(dump_buckets(&full2), dump_buckets(&incr));
        assert_eq!(dump_baselines(&full2), dump_baselines(&incr));
    }

    #[test]
    fn ingest_dedup_is_batch_scoped_across_lookup_chunks() {
        let store = open_mem();
        let make = |seq: u32| {
            let mut e = sample_event(seq, EventKind::NewsAttention, 7, 100);
            e.id = event_id(SourceId::Fixtures, &format!("dedup-{seq}"));
            e.source_event_id = format!("dedup-{seq}");
            e
        };
        // More than one lookup chunk, plus an id with the high bit set (a
        // negative BIGINT once stored).
        let n = (DEDUP_LOOKUP_CHUNK + 5) as u32;
        let mut first: Vec<_> = (0..n).map(make).collect();
        let mut high = make(n);
        high.id = u64::MAX - 1;
        first.push(high.clone());
        let r = store.ingest(first.clone(), vec![]).wait().unwrap();
        assert_eq!(r.inserted, first.len());
        assert_eq!(r.duplicates, 0);

        // Mixed batch: every stored id, the high id again, an in-batch
        // repeat, and two genuinely new events.
        let mut second = first.clone();
        second.push(high);
        second.push(make(n + 1));
        second.push(make(n + 1));
        second.push(make(n + 2));
        let r2 = store.ingest(second, vec![]).wait().unwrap();
        assert_eq!(r2.inserted, 2);
        assert_eq!(r2.duplicates, first.len() + 2);
    }

    #[test]
    fn retention_prunes_old_events_but_keeps_recent_baselines_warm() {
        let store = open_mem();
        // 40 days of daily attention at one cell: 2 records/day in the 06–12
        // slot (07:00). Spread across days so pruning has something to remove.
        let mut events = Vec::new();
        let day0 = Utc.with_ymd_and_hms(2026, 6, 1, 7, 0, 0).unwrap();
        let mut seq = 0u32;
        for d in 0..40 {
            for _ in 0..2 {
                let mut e = sample_event(seq, EventKind::NewsAttention, 7, 100);
                e.ts_utc = day0 + chrono::Duration::days(d);
                e.id = event_id(SourceId::Fixtures, &format!("evt-{seq}"));
                e.source_event_id = format!("evt-{seq}");
                events.push(e);
                seq += 1;
            }
        }

        // No retention: all 80 events, nothing pruned.
        let r = store.ingest(events.clone(), vec![]).wait().unwrap();
        assert_eq!(r.inserted, 80);
        assert_eq!(r.pruned, 0);

        // Enable 30-day retention and re-ingest (all dedupe; prune then runs).
        // Newest event is day 39 (07:00); the cutoff floors to day 9 (00:00).
        // Days 0–8 are strictly older ⇒ 9 days × 2 = 18 events pruned.
        store.set_retention(Some(30));
        let r2 = store.ingest(events.clone(), vec![]).wait().unwrap();
        assert_eq!(r2.inserted, 0);
        assert_eq!(r2.duplicates, 80);
        assert_eq!(r2.pruned, 18);

        // Extent now starts at day 9; 62 events (31 days × 2) remain.
        let (min_ts, _max) = store.time_extent().wait().unwrap().unwrap();
        assert_eq!(min_ts, (day0 + chrono::Duration::days(9)).timestamp());

        // Baselines stay warm: with 31 retained days behind the newest bucket,
        // the trailing 28-day median for the 06–12 slot is still full (28) and
        // reads 2 records/6 h — retention ≥ 28 days preserves this.
        let base = store.baselines(100).wait().unwrap();
        let slot1 = base.iter().find(|r| r.tod_bucket == 1).unwrap();
        assert_eq!(slot1.sample_days, 28);
        assert!((slot1.baseline - 2.0).abs() < 1e-9);

        // Steady state: the online loop only re-sends recent (forward-moving)
        // data, never events already past the cap. Re-ingesting an in-window
        // slice dedupes and prunes nothing.
        let recent: Vec<_> = events
            .iter()
            .filter(|e| e.ts_utc >= day0 + chrono::Duration::days(35))
            .cloned()
            .collect();
        let r3 = store.ingest(recent, vec![]).wait().unwrap();
        assert_eq!(r3.inserted, 0);
        assert_eq!(r3.pruned, 0);
    }

    #[test]
    fn point_query_respects_precision_confidence_and_kind() {
        let store = open_mem();
        let mut country_precision = sample_event(10, EventKind::Protest, 3, 300);
        country_precision.location_precision = LocationPrecision::Country;
        let mut low_conf = sample_event(11, EventKind::Protest, 3, 300);
        low_conf.location_confidence = 0.2;
        let events = vec![
            sample_event(12, EventKind::Protest, 3, 300),
            sample_event(13, EventKind::NewsAttention, 3, 300),
            country_precision,
            low_conf,
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Precision contract: country-precision rows never come back as points.
        let all = store
            .query_points(window, None, None, 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(all.len(), 3);

        // Confidence floor.
        let confident = store
            .query_points(window, None, None, 0.5, false)
            .wait()
            .unwrap();
        assert_eq!(confident.len(), 2);

        // Kind filter.
        let protests = store
            .query_points(window, Some(vec![EventKind::Protest]), None, 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(protests.len(), 2);
        assert!(protests.iter().all(|p| p.kind == EventKind::Protest));
    }

    /// A GDELT DOC article whose `sourcecountry` was not recognised: kept,
    /// but with no place (M9.1 A3).
    fn unlocated_doc_article(seq: u32, hour: u32) -> GeoTemporalEvent {
        let mut e = sample_event(seq, EventKind::NewsAttention, hour, UNLOCATED_H3_CELL);
        e.id = event_id(SourceId::Gdelt, &format!("doc-{seq}"));
        e.source = SourceId::Gdelt;
        e.source_event_id = format!("doc-{seq}");
        e.location_role = LocationRole::PublisherOrigin;
        e.location_precision = LocationPrecision::Unlocated;
        e.location_confidence = 0.0;
        e.lat = 0.0;
        e.lon = 0.0;
        e.country_iso = String::new();
        e.admin1 = None;
        e.volume_count = 1;
        e.distinct_source_count = 1;
        e.validate().expect("a valid unlocated record");
        e
    }

    #[test]
    fn unlocated_records_are_neither_points_nor_regions() {
        let store = open_mem();
        let located = sample_event(50, EventKind::NewsAttention, 3, 500);
        store
            .ingest(
                vec![
                    located,
                    unlocated_doc_article(51, 3),
                    unlocated_doc_article(52, 4),
                ],
                vec![],
            )
            .wait()
            .unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Stored, not discarded.
        let histogram = store.timeline_histogram().wait().unwrap();
        assert_eq!(histogram.iter().map(|p| p.count).sum::<u32>(), 3);

        // No point: only the city-precision record comes back.
        let points = store
            .query_points(window, None, None, 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(points.len(), 1);
        assert!(points.iter().all(|p| p.precision.is_located()));

        // No region, on the persisted path and the theme-filtered re-score
        // alike: one bucket for the located record's cell, nothing for the
        // sentinel, and the located bucket counts only its own record.
        for themes in [None, Some(vec!["protest".to_owned()])] {
            let buckets = store.query_buckets(window, themes).wait().unwrap();
            assert_eq!(buckets.len(), 1, "{buckets:?}");
            assert_eq!(buckets[0].h3_cell, 500);
            assert_eq!(buckets[0].attention_count, 1);
            assert!(buckets.iter().all(|b| b.h3_cell != UNLOCATED_H3_CELL));
        }

        // Daily Events: still media attention in the totals, but never a place.
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        assert_eq!(facts.attention.records, 3);
        assert!(
            facts
                .attention
                .top_places
                .iter()
                .all(|p| !p.country_iso.is_empty())
        );
        assert_eq!(
            facts
                .attention
                .top_places
                .iter()
                .map(|p| p.records)
                .sum::<u64>(),
            1
        );
        // Their headlines go to the model tagged as country-unknown, never
        // with an empty or cryptic country.
        assert!(
            facts
                .attention
                .headlines
                .iter()
                .any(|h| h.country_iso == "country unknown")
        );
        assert!(
            facts
                .attention
                .headlines
                .iter()
                .all(|h| !h.country_iso.is_empty())
        );
    }

    #[test]
    fn unlocated_event_records_are_never_a_daily_events_place() {
        // Defence in depth: only DOC emits `Unlocated` today, but the event
        // half filters it too, so a future source cannot list "" as a place.
        let store = open_mem();
        let mut unlocated = unlocated_doc_article(60, 3);
        unlocated.family = SignalFamily::RecordedEvent;
        unlocated.kind = EventKind::Protest;
        unlocated.source = SourceId::Fixtures;
        unlocated.validate().unwrap();
        store.ingest(vec![unlocated], vec![]).wait().unwrap();

        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        assert_eq!(facts.events.records, 1);
        assert!(
            facts.events.top_places.is_empty(),
            "{:?}",
            facts.events.top_places
        );
    }

    #[test]
    fn point_query_carries_severity_source_and_filters_by_video() {
        let store = open_mem();
        let mut with_video = sample_event(20, EventKind::Conflict, 3, 400);
        with_video.severity = Some(0.75);
        with_video.source = SourceId::Acled;
        with_video.source_event_id = "acled-20".into();
        with_video.id = event_id(SourceId::Acled, &with_video.source_event_id);
        with_video.urls = vec![
            "https://news.example.org/article".into(),
            "https://www.youtube.com/watch?v=onscene".into(),
        ];
        let no_video = sample_event(21, EventKind::Conflict, 3, 400);
        store
            .ingest(vec![with_video, no_video], vec![])
            .wait()
            .unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        let all = store
            .query_points(window, None, None, 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(all.len(), 2);
        let video_row = all.iter().find(|p| p.has_video).unwrap();
        assert_eq!(video_row.severity, Some(0.75));
        assert_eq!(video_row.source, SourceId::Acled);
        let plain_row = all.iter().find(|p| !p.has_video).unwrap();
        assert_eq!(plain_row.severity, None);
        assert_eq!(plain_row.source, SourceId::Fixtures);

        let video_only = store
            .query_points(window, None, None, 0.0, true)
            .wait()
            .unwrap();
        assert_eq!(video_only.len(), 1);
        assert!(video_only[0].has_video);
    }

    #[test]
    fn region_detail_aggregates_one_cell() {
        let store = open_mem();
        let mut video = sample_event(20, EventKind::Protest, 1, 400);
        video.urls = vec!["https://www.youtube.com/watch?v=real-report".into()];
        let mut article = sample_event(21, EventKind::Protest, 2, 400);
        article.urls = vec!["https://news.example/report/21".into()];
        let events = vec![
            video,
            article,
            sample_event(22, EventKind::NewsAttention, 3, 400),
            sample_event(23, EventKind::Conflict, 3, 999), // other cell
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let detail = store
            .region_detail(400, (day, day + 86_400))
            .wait()
            .unwrap();
        let total: u32 = detail.counts_by_kind.iter().map(|(_, c)| c).sum();
        assert_eq!(total, 3);
        assert_eq!(detail.distinct_outlets, 2);
        assert_eq!(detail.headlines.len(), 3);
        assert_eq!(detail.source_links.len(), 2);
        assert_eq!(detail.source_links[0].source, SourceId::Fixtures);
        assert_eq!(detail.source_links[0].urls.len(), 1);
        // Attention-only: one of the cell's three rows is media attention.
        assert_eq!(detail.total_articles, 10);
        assert!((detail.mean_confidence - 0.85).abs() < 1e-6);
        assert_eq!(detail.top_themes[0].1, 3); // protest & labor appear 3x each

        // Window-composed scores ride along: both components present, one
        // day of data ⇒ cold-start spike; all rows are city precision.
        let scores = detail.scores.expect("cell has buckets in window");
        assert!(scores.attention > 0.0);
        assert!(scores.unrest > 0.0);
        assert!(scores.spike_cold_start);
        assert_eq!(detail.coarse_share, 0.0);
        assert!(detail.baseline_hint.is_some());
    }

    #[test]
    fn theme_vocab_and_theme_filtered_queries() {
        let store = open_mem();
        let mut flood = sample_event(40, EventKind::NewsAttention, 1, 700);
        flood.themes = vec!["flood".into()];
        let events = vec![
            sample_event(41, EventKind::Protest, 1, 700), // themes: protest, labor
            sample_event(42, EventKind::Protest, 8, 700),
            flood,
        ];
        store.ingest(events, vec![]).wait().unwrap();

        // Vocabulary comes from the data, most-used first.
        let vocab = store.theme_vocab().wait().unwrap();
        assert_eq!(
            vocab,
            vec![
                ("labor".into(), 2),
                ("protest".into(), 2),
                ("flood".into(), 1)
            ]
        );

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Theme-filtered buckets: only the flood record's bucket remains,
        // with counts recomputed over the filtered set.
        let buckets = store
            .query_buckets(window, Some(vec!["flood".into()]))
            .wait()
            .unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].attention_count, 1);
        assert_eq!(buckets[0].event_count, 0);

        // Theme-filtered points: both protest events match "labor".
        let points = store
            .query_points(window, None, Some(vec!["labor".into()]), 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(points.len(), 2);
        assert!(points.iter().all(|p| p.kind == EventKind::Protest));
    }

    #[test]
    fn timeline_histogram_aggregates_by_bucket_and_kind_over_the_full_extent() {
        let store = open_mem();
        // Hours 1 and 5 share bucket 00–06; hour 7 falls in bucket 06–12.
        let events = vec![
            sample_event(60, EventKind::NewsAttention, 1, 100),
            sample_event(61, EventKind::Protest, 5, 200), // different cell, same bucket
            sample_event(62, EventKind::NewsAttention, 7, 100),
            sample_event(63, EventKind::Conflict, 7, 300),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let mut rows = store.timeline_histogram().wait().unwrap();
        rows.sort_by_key(|r| (r.bucket_start, r.kind.as_str()));

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        // Each bucket holds two distinct kinds, so they group separately even
        // though the second bucket's two events share a bucket_start.
        let want = [
            (day, EventKind::NewsAttention, 1),
            (day, EventKind::Protest, 1),
            (day + BUCKET_SECS, EventKind::Conflict, 1),
            (day + BUCKET_SECS, EventKind::NewsAttention, 1),
        ];
        assert_eq!(rows.len(), want.len());
        for (row, &(bucket_start, kind, count)) in rows.iter().zip(&want) {
            assert_eq!(
                (row.bucket_start, row.kind, row.count),
                (bucket_start, kind, count)
            );
        }
    }

    /// The attention/event separation is a hard project rule, so it is
    /// enforced in the ledger's SQL rather than trusted to the caller.
    #[test]
    fn region_events_ledger_never_returns_attention_rows() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let mut acled = sample_event(70, EventKind::Conflict, 4, 100);
        acled.source = SourceId::Acled;
        acled.headline = Some("Armed clash".into()); // structural label only
        acled.severity = Some(0.4);
        store
            .ingest(
                vec![
                    sample_event(71, EventKind::NewsAttention, 1, 100),
                    sample_event(72, EventKind::NewsAttention, 2, 100),
                    sample_event(73, EventKind::Protest, 3, 100),
                    acled,
                    sample_event(74, EventKind::Conflict, 5, 200), // other cell
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let page = store
            .region_events(100, (day, day + 86_400), 0, 50)
            .wait()
            .unwrap();
        assert_eq!(page.total, 2, "only the cell's discrete events count");
        assert!(
            page.rows
                .iter()
                .all(|r| r.kind.family() == SignalFamily::RecordedEvent)
        );
        // Newest first.
        assert_eq!(page.rows[0].kind, EventKind::Conflict);
        assert_eq!(page.rows[0].headline.as_deref(), Some("Armed clash"));
        assert_eq!(page.rows[0].source, SourceId::Acled);
        assert_eq!(page.rows[0].severity, Some(0.4));
        assert_eq!(page.rows[1].kind, EventKind::Protest);
    }

    #[test]
    fn region_events_paginates_without_repeating_or_skipping_rows() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        // All five share one timestamp, so ordering rests entirely on the
        // `id` tiebreak — exactly the case a naive ORDER BY would page wrong.
        let events: Vec<GeoTemporalEvent> = (0..5)
            .map(|i| sample_event(80 + i, EventKind::Protest, 4, 100))
            .collect();
        store.ingest(events, vec![]).wait().unwrap();

        let window = (day, day + 86_400);
        let mut seen = Vec::new();
        for offset in [0usize, 2, 4] {
            let page = store.region_events(100, window, offset, 2).wait().unwrap();
            assert_eq!(page.total, 5);
            assert_eq!(page.offset, offset);
            seen.extend(page.rows.iter().map(|r| r.id));
        }
        assert_eq!(seen.len(), 5, "last page is short, not padded");
        let unique: HashSet<u64> = seen.iter().copied().collect();
        assert_eq!(unique.len(), 5, "a row appeared on two pages");

        // Past the end is empty, not an error.
        let past = store.region_events(100, window, 99, 2).wait().unwrap();
        assert!(past.rows.is_empty());
        assert_eq!(past.total, 5);
    }

    #[test]
    fn region_history_returns_the_cells_own_buckets_within_the_trailing_window() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        store
            .ingest(
                vec![
                    sample_event(90, EventKind::NewsAttention, 1, 100),
                    sample_event(91, EventKind::Protest, 2, 100), // same bucket
                    sample_event(92, EventKind::Conflict, 8, 100), // next bucket
                    sample_event(93, EventKind::Conflict, 8, 200), // other cell
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let hist = store.region_history(100, day + 86_400).wait().unwrap();
        assert_eq!(hist.len(), 2, "cell 200's bucket must not leak in");
        assert_eq!(hist[0].bucket_start, day);
        assert_eq!(hist[0].attention_count, 1);
        assert_eq!(hist[0].event_count, 1);
        assert_eq!(hist[0].records(), 2);
        assert!(hist[0].spike_cold_start, "one day of history is cold start");
        assert_eq!(hist[1].bucket_start, day + BUCKET_SECS);
        assert_eq!(hist[1].records(), 1);

        // A window that ends before the data holds nothing, rather than
        // silently falling back to "all history".
        let older = i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * 86_400 + 86_400;
        assert!(
            store
                .region_history(100, day - older)
                .wait()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parquet_export_is_date_partitioned_and_reimportable() {
        let store = open_mem();
        let mut day2 = sample_event(51, EventKind::Conflict, 3, 800);
        day2.ts_utc = Utc.with_ymd_and_hms(2026, 6, 2, 9, 0, 0).unwrap();
        let events = vec![
            sample_event(50, EventKind::NewsAttention, 1, 800),
            day2,
            sample_event(52, EventKind::Protest, 20, 900),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("session");
        let report = store.export_parquet(out.clone()).wait().unwrap();
        assert_eq!(report.events, 3);
        assert!(report.buckets >= 3);
        assert_eq!(report.baselines, 8); // 2 cells × 4 time-of-day slots

        // Hive date partitioning on disk (the M4 handoff layout).
        let partitions: Vec<String> = std::fs::read_dir(out.join("events"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(partitions.contains(&"date=2026-06-01".to_string()));
        assert!(partitions.contains(&"date=2026-06-02".to_string()));

        // A fresh DuckDB can read everything back, scores included.
        let conn = Connection::open_in_memory().unwrap();
        let glob = |sub: &str| format!("{}/{sub}/**/*.parquet", sql_path(&out));
        let n: i64 = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM read_parquet('{}', hive_partitioning=1)",
                    glob("events")
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3);
        let (buckets, scored): (i64, i64) = conn
            .query_row(
                &format!(
                    "SELECT count(*), count(*) FILTER (WHERE combined_score > 0)
                     FROM read_parquet('{}', hive_partitioning=1)",
                    glob("region_buckets")
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(buckets as u64, report.buckets);
        assert_eq!(scored, buckets, "score columns must survive the roundtrip");
        let baselines: i64 = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM read_parquet('{}/baselines.parquet')",
                    sql_path(&out)
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(baselines, 8);
    }

    #[test]
    fn publish_snapshot_versions_latest_pointer_and_prunes() {
        let store = open_mem();
        store
            .ingest(vec![sample_event(60, EventKind::Protest, 1, 500)], vec![])
            .wait()
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("publish");

        let first = store
            .publish_snapshot(root.clone(), Some(2))
            .wait()
            .unwrap();
        assert_eq!(first.events, 1);
        assert!(root.join(&first.version).join("manifest.json").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("LATEST")).unwrap(),
            first.version
        );

        // A second publish repoints LATEST and both versions survive (keep_last=2).
        let second = store
            .publish_snapshot(root.clone(), Some(2))
            .wait()
            .unwrap();
        assert_ne!(first.version, second.version);
        assert_eq!(
            std::fs::read_to_string(root.join("LATEST")).unwrap(),
            second.version
        );
        assert!(root.join(&first.version).is_dir());

        // A third publish with keep_last=1 prunes everything but itself.
        let third = store
            .publish_snapshot(root.clone(), Some(1))
            .wait()
            .unwrap();
        assert!(!root.join(&first.version).exists());
        assert!(!root.join(&second.version).exists());
        assert!(root.join(&third.version).is_dir());

        // Re-readable via read_parquet, same as a plain export.
        let conn = Connection::open_in_memory().unwrap();
        let glob = format!(
            "{}/events/**/*.parquet",
            sql_path(&root.join(&third.version))
        );
        let n: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM read_parquet('{glob}', hive_partitioning=1)"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn persists_to_file_and_migrations_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.duckdb");
        {
            let store = StorageHandle::open(Some(path.clone()), Box::new(|| {})).unwrap();
            store
                .ingest(vec![sample_event(30, EventKind::Protest, 1, 500)], vec![])
                .wait()
                .unwrap();
        }
        // Re-open: data survives, migrations re-run harmlessly.
        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let extent = store.time_extent().wait().unwrap();
        assert!(extent.is_some());
    }

    #[test]
    fn unix_lock_message_is_classified_as_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.duckdb");
        let msg = "IO Error: Could not set lock on file \"x.duckdb\": Conflicting lock is held";
        assert!(is_lock_conflict(&path, msg));
        assert!(!is_lock_conflict(&path, "IO Error: disk full"));
    }

    /// Windows: DuckDB opens the file with no sharing, so a second open of
    /// the same file fails even inside one process. That must surface as
    /// `Locked`, not a raw DuckDB error.
    #[cfg(windows)]
    #[test]
    fn second_open_of_a_held_database_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.duckdb");
        let _first = StorageHandle::open(Some(path.clone()), Box::new(|| {})).unwrap();
        match StorageHandle::open(Some(path.clone()), Box::new(|| {})) {
            Err(StorageError::Locked(p)) => assert_eq!(p, path),
            Err(e) => panic!("expected Locked, got {e}"),
            Ok(_) => panic!("second open of a held database succeeded"),
        }
    }

    /// Retag a sample event onto a real source so the digest's licence filter
    /// has something to filter.
    fn from_source(mut e: GeoTemporalEvent, source: SourceId, seq: u32) -> GeoTemporalEvent {
        let sid = format!("{}-{seq}", source.as_str());
        e.id = event_id(source, &sid);
        e.source = source;
        e.source_event_id = sid;
        e
    }

    /// A day's worth of both halves: GDELT attention, ACLED protests (rows
    /// withheld), IODA disruptions (rows permitted).
    fn digest_day_fixture() -> StorageHandle {
        let store = open_mem();
        let mut events = vec![
            from_source(
                sample_event(1, EventKind::NewsAttention, 2, 100),
                SourceId::Gdelt,
                1,
            ),
            from_source(
                sample_event(2, EventKind::NewsAttention, 4, 100),
                SourceId::Gdelt,
                2,
            ),
            from_source(
                sample_event(3, EventKind::Protest, 6, 100),
                SourceId::Acled,
                3,
            ),
            from_source(
                sample_event(4, EventKind::Protest, 7, 100),
                SourceId::Acled,
                4,
            ),
            from_source(
                sample_event(5, EventKind::Disruption, 8, 100),
                SourceId::Ioda,
                5,
            ),
        ];
        // Distinguishable text so the row-level assertions cannot pass by
        // accident.
        events[2].headline = Some("[synthetic] acled row text".into());
        events[3].headline = Some("[synthetic] acled row text".into());
        events[4].headline = Some("[synthetic] ioda outage label".into());
        events[4].severity = Some(0.8);
        store.ingest(events, vec![]).wait().unwrap();
        store
    }

    const DIGEST_DAY: &str = "2026-06-01";

    #[test]
    fn digest_facts_split_attention_from_events() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();

        assert_eq!(facts.attention.records, 2);
        assert_eq!(facts.attention.articles, 20);
        assert_eq!(facts.events.records, 3);
        // Neither half leaks into the other's totals or place lists.
        assert_eq!(facts.attention.top_places[0].records, 2);
        assert_eq!(facts.events.top_places[0].records, 3);
        assert!(facts.events.top_places.iter().all(|p| p.articles == 0));
        assert!(!facts.is_empty());
    }

    #[test]
    fn digest_facts_count_acled_but_never_carry_its_rows() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();

        // Counted…
        assert!(facts.events.by_source.contains(&("acled".into(), 2)));
        assert_eq!(facts.events.counts_only_sources, vec![("acled".into(), 2)]);
        // …but no ACLED row survives into anything that gets sent.
        assert!(facts.events.notable.iter().all(|e| e.source != "acled"));
        assert_eq!(facts.events.notable.len(), 1);
        assert_eq!(facts.events.notable[0].source, "ioda");
        let rendered = daily_digest::render_facts(&facts);
        assert!(!rendered.contains("acled row text"), "{rendered}");
        assert!(rendered.contains("acled=2"), "{rendered}");
    }

    /// The failure this ranking exists to prevent: a source with thousands of
    /// unlabelled rows at a saturated severity took every notable slot, and the
    /// digest was handed nothing it could name.
    #[test]
    fn digest_notable_prefers_named_rows_and_collapses_repeats() {
        let store = open_mem();
        let mut events = Vec::new();
        // 60 unlabelled GDELT event rows, all at the top of the severity scale.
        for seq in 0..60u32 {
            let mut e = from_source(
                sample_event(seq, EventKind::Protest, 3, 100),
                SourceId::Gdelt,
                seq,
            );
            e.headline = None;
            e.severity = Some(1.0);
            events.push(e);
        }
        // Six NOAA alerts, lower severity, two labels repeated three times each.
        for seq in 0..6u32 {
            let mut e = noaa_alert(1000 + seq, 5, 200, Some(0.5));
            e.headline = Some(if seq < 3 {
                "Flood Warning".into()
            } else {
                "Winter Storm Warning".into()
            });
            events.push(e);
        }
        store.ingest(events, vec![]).wait().unwrap();

        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        let notable = &facts.events.notable;

        assert!(notable.len() <= MAX_NOTABLE);
        // Both named alerts survive the flood of higher-severity anonymous rows…
        let flood = notable
            .iter()
            .find(|e| e.label.as_deref() == Some("Flood Warning"))
            .expect("named alert crowded out by unlabelled rows");
        assert_eq!(flood.occurrences, 3, "repeats must collapse into a count");
        assert!(
            notable
                .iter()
                .any(|e| e.label.as_deref() == Some("Winter Storm Warning"))
        );
        // …and they sort ahead of the unlabelled rows, which are still present.
        assert!(notable[0].label.is_some());
        let gdelt = notable
            .iter()
            .find(|e| e.source == "gdelt")
            .expect("the busy source is dropped entirely");
        assert_eq!(gdelt.occurrences, 60);
    }

    #[test]
    fn digest_facts_for_an_empty_day_are_empty() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse("2026-06-02").unwrap())
            .wait()
            .unwrap();
        assert!(facts.is_empty());
    }

    #[test]
    fn digest_cache_round_trips_and_regenerating_replaces_the_day() {
        let store = digest_day_fixture();
        let day = DayKey::parse(DIGEST_DAY).unwrap();
        assert!(store.load_digest(day).wait().unwrap().is_none());

        let mut digest = DayDigest {
            day_utc: day,
            model: "gemini-3.7-flash".into(),
            generated_at_epoch_s: 1_786_500_000,
            media_attention: "first attention text".into(),
            event_data: "first event text".into(),
            attention_records: 2,
            event_records: 3,
        };
        store.store_digest(digest.clone()).wait().unwrap();
        let loaded = store.load_digest(day).wait().unwrap().unwrap();
        assert_eq!(loaded, digest);

        digest.media_attention = "second attention text".into();
        store.store_digest(digest.clone()).wait().unwrap();
        assert_eq!(store.load_digest(day).wait().unwrap().unwrap(), digest);
    }

    #[test]
    fn digest_days_lists_days_with_their_two_counts_and_cache_state() {
        let store = digest_day_fixture();
        let day = DayKey::parse(DIGEST_DAY).unwrap();

        let days = store.digest_days(10).wait().unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].day, day);
        assert_eq!(days[0].attention_records, 2);
        assert_eq!(days[0].event_records, 3);
        assert!(!days[0].cached);

        store
            .store_digest(DayDigest {
                day_utc: day,
                model: "gemini-3.7-flash".into(),
                generated_at_epoch_s: 0,
                media_attention: "a".into(),
                event_data: "b".into(),
                attention_records: 2,
                event_records: 3,
            })
            .wait()
            .unwrap();
        assert!(store.digest_days(10).wait().unwrap()[0].cached);
    }

    // ---- v3 -> v4: the signal-family migration (migrations/0004) ----------

    /// The UTC day every seeded v3 row lands in.
    const MIGRATION_DAY: &str = "2026-06-01";

    /// Build a database in the shape v3 actually left behind: chatter written
    /// as `news_attention` with post counts in `article_count`, a synthesized
    /// headline and a claimed outlet domain; NOAA alerts written as
    /// `disruption`; derived rows computed under those meanings; and a cached
    /// digest describing them. Only migrations 1..=3 run here, by hand, so
    /// this is genuinely the old schema rather than the new one holding
    /// old-looking data.
    fn seed_v3_database(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (
                version BIGINT PRIMARY KEY,
                applied_at_epoch_s BIGINT NOT NULL
            );",
        )
        .unwrap();
        for (version, sql) in MIGRATIONS.iter().take(3) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_version (version, applied_at_epoch_s) VALUES (?, ?)",
                params![*version, 0i64],
            )
            .unwrap();
        }

        let day = DayKey::parse(MIGRATION_DAY).unwrap().window().0;
        // All rows share one 6-h bucket, so the rebuilt derived row is a
        // single bucket whose columns can be asserted exactly.
        let insert = |id: i64,
                      source: &str,
                      kind: &str,
                      hour: i64,
                      articles: i64,
                      sources: i64,
                      headline: &str,
                      domains: &str| {
            conn.execute(
                "INSERT INTO events VALUES
                 (?, ?, ?, ?, '[\"protest\"]', ?, ?, 48.85, 2.35, 'city', 0.9,
                  'FRA', 'Ile-de-France', 100, ?, ?, NULL, ?, ?, '[]')",
                params![
                    id,
                    source,
                    format!("{source}-{id}"),
                    kind,
                    day + hour * 3600,
                    day + hour * 3600,
                    articles,
                    sources,
                    headline,
                    domains,
                ],
            )
            .unwrap();
        };

        // Chatter, as v3 stored it: posts in an articles column, a headline
        // nobody wrote, and a domain the rollup never observed.
        insert(
            1,
            "bluesky",
            "news_attention",
            1,
            42,
            1,
            "42 posts mentioned Paris",
            "[\"bsky.app\"]",
        );
        insert(
            2,
            "telegram",
            "news_attention",
            2,
            17,
            1,
            "17 posts mentioned Paris",
            "[\"t.me\"]",
        );
        // Real media attention, from the same source id as the Events dump.
        insert(
            3,
            "gdelt",
            "news_attention",
            2,
            9,
            3,
            "Wire report on the march",
            "[\"globalwire.example\",\"worldpost.example\"]",
        );
        insert(
            4,
            "gdelt",
            "protest",
            3,
            1,
            1,
            "March through the 11th",
            "[]",
        );
        // NOAA, written as a disruption and therefore scored as unrest.
        insert(
            5,
            "noaa",
            "disruption",
            3,
            1,
            1,
            "Severe thunderstorm warning",
            "[]",
        );
        insert(6, "acled", "conflict", 4, 1, 1, "Clash reported", "[]");
        insert(7, "ioda", "disruption", 4, 1, 1, "Connectivity drop", "[]");

        // Derived rows computed under the old meanings, plus prose written
        // from them. Neither must survive as it is.
        conn.execute_batch(&format!(
            "INSERT INTO region_buckets VALUES
                 (100, {day}, 999, 999, 999, 999, 9, 1.0, 1.0, 1.0, 1.0, 1.0, false);
             INSERT INTO baselines VALUES (100, 0, 999.0, 28, 0);
             INSERT INTO daily_digest VALUES
                 ('{MIGRATION_DAY}', 'gemini-3.7-flash', 0,
                  '68 media-attention records across zero identified outlets',
                  'three events', 68, 3);"
        ))
        .unwrap();
    }

    #[test]
    fn v3_rows_are_classified_per_record_not_per_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let window = DayKey::parse(MIGRATION_DAY).unwrap().window();
        let points = store
            .query_points(window, None, None, 0.0, false)
            .wait()
            .unwrap();
        assert_eq!(points.len(), 7, "{points:?}");

        // `permits` is the matrix itself, so this asserts the backfill cannot
        // have produced a family/kind pair the normalizer would reject.
        for p in &points {
            assert!(p.family.permits(p.kind), "{:?}/{:?}", p.family, p.kind);
        }

        let row = |id: u64| points.iter().find(|p| p.id == id).unwrap().clone();
        let classified = |id: u64| {
            let p = row(id);
            (p.family, p.kind, p.location_role)
        };

        // Chatter: its own family, and its coordinates are a mention, not a
        // site. Both rows lose the headline the normalizer invented.
        for id in [1, 2] {
            assert_eq!(
                classified(id),
                (
                    SignalFamily::Chatter,
                    EventKind::Chatter,
                    LocationRole::MentionedPlace
                )
            );
            assert_eq!(
                row(id).headline,
                None,
                "a synthesized headline must not survive"
            );
        }
        assert_eq!(row(1).volume_count, 42, "posts move across as posts");

        // `gdelt` is two adapters. The DOC row is attention geocoded to the
        // publisher; the Events row under the same source id is a record.
        assert_eq!(
            classified(3),
            (
                SignalFamily::MediaAttention,
                EventKind::NewsAttention,
                LocationRole::PublisherOrigin
            )
        );
        assert_eq!(row(3).volume_count, 9);
        assert_eq!(
            row(3).headline.as_deref(),
            Some("Wire report on the march"),
            "real attention metadata is untouched"
        );
        assert_eq!(
            classified(4),
            (
                SignalFamily::RecordedEvent,
                EventKind::Protest,
                LocationRole::EventSite
            )
        );

        // NOAA stops being a disruption: an agency warning is an alert.
        assert_eq!(
            classified(5),
            (
                SignalFamily::OfficialAlert,
                EventKind::Alert,
                LocationRole::ReportingJurisdiction
            )
        );
        assert_eq!(
            classified(6),
            (
                SignalFamily::RecordedEvent,
                EventKind::Conflict,
                LocationRole::EventSite
            )
        );
        // A measured outage is a discrete record, not an alert about one.
        assert_eq!(
            classified(7),
            (
                SignalFamily::RecordedEvent,
                EventKind::Disruption,
                LocationRole::EventSite
            )
        );
    }

    #[test]
    fn migration_rebuilds_derived_rows_under_the_new_meanings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let window = DayKey::parse(MIGRATION_DAY).unwrap().window();

        // The stale bucket (999s, written when chatter counted as articles)
        // is gone, replaced by a rebuild the migration only *marked* as owed.
        let buckets = store.query_buckets(window, None).wait().unwrap();
        assert_eq!(buckets.len(), 1, "{buckets:?}");
        let b = buckets[0];
        assert_eq!(b.attention_count, 1, "one attention record, not three");
        assert_eq!(
            b.event_count, 3,
            "gdelt protest, acled conflict, ioda outage - the alert is not unrest"
        );
        assert_eq!(b.article_count, 9, "59 chatter posts are not articles");
        assert_eq!(b.source_count, 3, "attention-only source count");
        assert_eq!(b.distinct_outlets, 2, "bsky.app and t.me are not outlets");

        // The same split, seen through the inspector.
        let detail = store.region_detail(100, window).wait().unwrap();
        assert_eq!(detail.total_articles, 9);
        assert_eq!(detail.chatter_posts, 59);
        assert_eq!(detail.distinct_outlets, 2);

        // And through the histogram the timeline strip lanes on family.
        let hist = store.timeline_histogram().wait().unwrap();
        let chatter: u32 = hist
            .iter()
            .filter(|p| p.family == SignalFamily::Chatter)
            .map(|p| p.count)
            .sum();
        assert_eq!(chatter, 2, "{hist:?}");
        assert!(hist.iter().all(|p| p.family.permits(p.kind)));

        // Region history is bucket-grained and reads the same rebuilt row.
        let history = store.region_history(100, window.1).wait().unwrap();
        assert!(
            history.iter().any(|p| p.records() == 4),
            "3 records + 1 attention: {history:?}"
        );
    }

    #[test]
    fn migration_invalidates_prose_written_from_the_old_facts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let day = DayKey::parse(MIGRATION_DAY).unwrap();

        // The cached digest described 68 media-attention records. There were
        // never 68; it must be gone rather than shown with a caveat.
        assert!(store.load_digest(day).wait().unwrap().is_none());

        let facts = store.digest_facts(day).wait().unwrap();
        assert_eq!(facts.attention.records, 1);
        assert_eq!(facts.attention.articles, 9);
        assert_eq!(facts.attention.distinct_outlets, 2);
        assert_eq!(
            facts.events.records, 4,
            "three records plus the alert, which stays in the event section"
        );
        assert_eq!(facts.events.official_alerts, 1, "labelled, not silent");
    }

    #[test]
    fn migration_is_idempotent_and_clears_the_rebuild_marker_it_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);
        let window = DayKey::parse(MIGRATION_DAY).unwrap().window();

        let first = {
            let store = StorageHandle::open(Some(path.clone()), Box::new(|| {})).unwrap();
            store.query_buckets(window, None).wait().unwrap()
        };

        {
            // Handle dropped, actor joined, file free: inspect the raw state.
            let conn = Connection::open(&path).unwrap();
            let version: i64 = conn
                .query_row("SELECT max(version) FROM schema_version", [], |r| r.get(0))
                .unwrap();
            // Every migration applied: the seed provides 1..=3, open applies
            // the rest. Tied to the list, not a literal, so a new migration
            // bumps this expectation with it.
            assert_eq!(version, MIGRATIONS.len() as i64);
            let marker: String = conn
                .query_row(
                    "SELECT value FROM storage_meta WHERE key = 'derived_rebuild_required'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(marker, "0", "left set, every open would rescore the world");
            // The shadow table is dropped, not left standing beside the real one.
            let leftovers: i64 = conn
                .query_row(
                    "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'events_v4'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(leftovers, 0);
        }

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let second = store.query_buckets(window, None).wait().unwrap();
        assert_eq!(first.len(), second.len());
        assert_eq!(first[0].article_count, second[0].article_count);
        assert_eq!(first[0].event_count, second[0].event_count);
        assert_eq!(first[0].combined_score, second[0].combined_score);
        assert_eq!(
            store
                .query_points(window, None, None, 0.0, false)
                .wait()
                .unwrap()
                .len(),
            7,
            "a second open must not duplicate or drop rows"
        );
    }

    /// Theme-filtered events for the memo tests: two days, three cells, a mix
    /// of theme sets (one with a LIKE wildcard character in it).
    fn themed_events(first_seq: u32) -> Vec<GeoTemporalEvent> {
        let theme_sets: [&[&str]; 4] = [
            &["protest", "labor"],
            &["flood"],
            &["civil_unrest", "protest"],
            &["labor"],
        ];
        let mut out = Vec::new();
        for i in 0..24u32 {
            let seq = first_seq + i;
            let mut e = sample_event(seq, EventKind::Protest, i % 24, 600 + u64::from(i % 3));
            if i >= 12 {
                e.ts_utc += chrono::Duration::days(1);
                e.ingested_at = e.ts_utc;
            }
            e.themes = theme_sets[(i % 4) as usize]
                .iter()
                .map(|t| (*t).to_owned())
                .collect();
            out.push(e);
        }
        out
    }

    /// The pre-memo implementation: full-table read, Rust-side filter, score,
    /// trim. The memoized path must agree with it exactly.
    fn theme_buckets_reference(
        conn: &Connection,
        window: EpochWindow,
        themes: &[String],
    ) -> Vec<RegionBucket> {
        let mut events = read_score_events_since(conn, None).unwrap();
        events.retain(|ev| ev.themes.iter().any(|t| themes.contains(t)));
        let from = bucket_start_epoch(window.0);
        let mut buckets = analytics::score_buckets(&events).buckets;
        buckets.retain(|b| b.bucket_start >= from && b.bucket_start < window.1);
        buckets
    }

    #[test]
    fn theme_buckets_are_memoized_per_theme_set_and_generation() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        do_ingest(&conn, &themed_events(0), &[], None).unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let windows = [(day, day + 43_200), (day + 43_200, day + 2 * 86_400)];
        let rescores = || THEME_RESCORES.with(std::cell::Cell::get);
        let mut cache = None;
        let mut generation = 0u64;

        let themes = vec!["protest".to_owned(), "civil_unrest".to_owned()];
        let start = rescores();
        for window in windows {
            let got =
                do_query_buckets(&conn, &mut cache, generation, window, Some(&themes)).unwrap();
            assert!(!got.is_empty());
            assert_eq!(got, theme_buckets_reference(&conn, window, &themes));
        }
        // Same set in another order (and with a duplicate) is the same key.
        let reordered = vec![
            "civil_unrest".to_owned(),
            "protest".to_owned(),
            "protest".to_owned(),
        ];
        do_query_buckets(&conn, &mut cache, generation, windows[0], Some(&reordered)).unwrap();
        assert_eq!(
            rescores() - start,
            1,
            "two windows, one theme set: one read"
        );

        // The wildcard character in a theme is matched literally, and a
        // different theme set recomputes.
        let unrest = vec!["civil_unrest".to_owned()];
        let got =
            do_query_buckets(&conn, &mut cache, generation, windows[1], Some(&unrest)).unwrap();
        assert_eq!(got, theme_buckets_reference(&conn, windows[1], &unrest));
        assert!(!got.is_empty());
        assert_eq!(rescores() - start, 2);

        // New rows bump the generation; the next query rereads and sees them.
        do_ingest(&conn, &themed_events(100), &[], None).unwrap();
        generation += 1;
        for window in windows {
            let got =
                do_query_buckets(&conn, &mut cache, generation, window, Some(&unrest)).unwrap();
            assert_eq!(got, theme_buckets_reference(&conn, window, &unrest));
        }
        assert_eq!(rescores() - start, 3, "one reread after the ingest");

        // No theme filter never touches the memo's read path.
        do_query_buckets(&conn, &mut cache, generation, windows[0], None).unwrap();
        assert_eq!(rescores() - start, 3);
    }

    #[test]
    fn theme_buckets_follow_ingest_and_purge_through_the_actor() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 2 * 86_400);
        let flood = || Some(vec!["flood".to_owned()]);
        let count = |b: &[RegionBucket]| b.iter().map(|b| b.event_count).sum::<u32>();

        store.ingest(themed_events(0), vec![]).wait().unwrap();
        let before = store.query_buckets(window, flood()).wait().unwrap();
        // A no-op tick keeps the memo and the answer.
        store.ingest(vec![], vec![]).wait().unwrap();
        assert_eq!(store.query_buckets(window, flood()).wait().unwrap(), before);

        // An ingest that inserts rows must invalidate it.
        store.ingest(themed_events(100), vec![]).wait().unwrap();
        let after = store.query_buckets(window, flood()).wait().unwrap();
        assert_eq!(count(&after), 2 * count(&before), "{before:?} vs {after:?}");

        // So must a purge that deletes rows.
        assert!(store.purge_source(SourceId::Fixtures).wait().unwrap() > 0);
        assert!(
            store
                .query_buckets(window, flood())
                .wait()
                .unwrap()
                .is_empty()
        );
    }
}
