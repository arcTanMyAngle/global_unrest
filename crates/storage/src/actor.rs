//! The actor thread that owns the sole DuckDB connection, its command
//! queue, and the [`StorageHandle`]/[`Reply`] API callers use.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};

use chrono::Utc;
use core_types::{EventKind, GeoTemporalEvent, IngestFailure, RegionBucket};
use daily_digest::{DayDigest, DayKey, DigestFacts};
use duckdb::{Connection, params};

use crate::briefing::{
    FamilyHistory, PlaceBriefing, PlaceScope, do_family_history, do_place_briefing,
};
use crate::digest::{
    do_digest_days, do_digest_facts, do_load_digest, do_store_digest, prune_stale_digests,
};
use crate::ingest::{do_ingest, do_purge_source, rebuild_if_marked};
use crate::mentions::{EventMention, do_record_mentions};
use crate::queries::{
    ThemeScoreCache, do_alert_cells, do_baselines, do_coverage_covered, do_ingest_log,
    do_query_buckets, do_query_points, do_record_coverage, do_region_detail, do_region_events,
    do_region_history, do_theme_vocab, do_time_extent, do_timeline_histogram,
};
use crate::snapshot::{do_export_parquet, do_publish_snapshot};
use crate::types::{
    AlertCell, BaselineDbRow, CoverageWindow, DigestDay, EpochWindow, EventPoint, ExportReport,
    IngestLogRow, IngestReport, PublishReport, RegionDetail, RegionEventsPage, RegionHistoryPoint,
    StorageError, TimelineHistogramPoint,
};

pub(crate) const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_scores.sql")),
    (3, include_str!("../migrations/0003_daily_digest.sql")),
    (4, include_str!("../migrations/0004_signal_families.sql")),
    (5, include_str!("../migrations/0005_coverage_ledger.sql")),
    (6, include_str!("../migrations/0006_place_briefing.sql")),
    (7, include_str!("../migrations/0007_event_mentions.sql")),
];

enum Cmd {
    Ingest {
        events: Vec<GeoTemporalEvent>,
        failures: Vec<IngestFailure>,
        reply: mpsc::Sender<Result<IngestReport, StorageError>>,
    },
    SetRetention {
        days: Option<u32>,
    },
    RecordMentions {
        mentions: Vec<EventMention>,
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
        science: bool,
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
        place: PlaceScope,
        window: EpochWindow,
        reply: mpsc::Sender<Result<RegionDetail, StorageError>>,
    },
    PlaceBriefing {
        place: PlaceScope,
        window: EpochWindow,
        reply: mpsc::Sender<Result<PlaceBriefing, StorageError>>,
    },
    FamilyHistory {
        place: PlaceScope,
        until_epoch_s: i64,
        reply: mpsc::Sender<Result<FamilyHistory, StorageError>>,
    },
    RegionHistory {
        h3_cell: u64,
        until_epoch_s: i64,
        reply: mpsc::Sender<Result<Vec<RegionHistoryPoint>, StorageError>>,
    },
    RegionEvents {
        place: PlaceScope,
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
            | Cmd::PlaceBriefing { .. }
            | Cmd::FamilyHistory { .. }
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
            | Cmd::RecordMentions { .. }
            | Cmd::PurgeSource { .. }
            | Cmd::RecordCoverage { .. }
            | Cmd::ExportParquet { .. }
            | Cmd::PublishSnapshot { .. }
            | Cmd::StoreDigest { .. }
            | Cmd::Shutdown => false,
        }
    }
}

/// DuckDB memory cap applied to every opened store unless
/// `LES_DB_MEMORY_LIMIT_MB` overrides it. DuckDB's own default is 80% of RAM
/// (about 25 GB on a 32 GB machine), which lets one wide scan balloon the
/// desktop's private bytes; past the cap DuckDB spills to `<db>.tmp` or fails
/// the one query rather than the whole process.
pub(crate) const DEFAULT_MEMORY_LIMIT_MB: u64 = 768;

/// DuckDB worker threads. Its default is one per logical core (22 on the
/// reference laptop); queries here are small and serial behind the actor, so
/// more threads only add stacks and contention with the UI and ingest.
pub(crate) const DB_THREADS: u32 = 4;

/// Reads `LES_DB_MEMORY_LIMIT_MB`: a whole number of megabytes, at least 64.
/// Anything else (unset, empty, garbage, too small) keeps the default, so a
/// typo can never lift the cap or starve the store.
pub(crate) fn memory_limit_mb(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|mb| *mb >= 64)
        .unwrap_or(DEFAULT_MEMORY_LIMIT_MB)
}

fn apply_resource_limits(conn: &Connection) -> Result<(), StorageError> {
    let raw = std::env::var("LES_DB_MEMORY_LIMIT_MB").ok();
    let mb = memory_limit_mb(raw.as_deref());
    // Both values are integers produced here, never caller text.
    conn.execute_batch(&format!(
        "SET memory_limit = '{mb}MB'; SET threads = {DB_THREADS};"
    ))?;
    tracing::info!(memory_limit_mb = mb, threads = DB_THREADS, "duckdb limits");
    Ok(())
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
        apply_resource_limits(&conn)?;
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

    /// Record which outlets mentioned stored GDELT events (Mentions dumps).
    /// Only mentions of events already stored are kept, each (event, outlet)
    /// pair once. Fire-and-forget: queue it right after the
    /// [`ingest`](Self::ingest) of the same cycle's events, so they exist
    /// first; the actor runs commands in order, and any read queued after
    /// this one sees its rows. A failure is logged, never surfaced.
    pub fn record_mentions(&self, mentions: Vec<EventMention>) {
        if !mentions.is_empty() {
            self.send(Cmd::RecordMentions { mentions });
        }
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

    /// City/exact points in a window. `kinds` filters civic rows; science &
    /// tech news rows are included exactly when `science` is set, whatever
    /// their kind.
    #[allow(clippy::too_many_arguments)]
    pub fn query_points(
        &self,
        window: EpochWindow,
        kinds: Option<Vec<EventKind>>,
        themes: Option<Vec<String>>,
        min_confidence: f32,
        video_only: bool,
        science: bool,
    ) -> Reply<Vec<EventPoint>> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::QueryPoints {
                window,
                kinds,
                themes,
                min_confidence,
                video_only,
                science,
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

    /// The drill-down for a place: a cell (`u64` converts) or a country.
    pub fn region_detail(
        &self,
        place: impl Into<PlaceScope>,
        window: EpochWindow,
    ) -> Reply<RegionDetail> {
        let (reply, rx) = mpsc::channel();
        let place = place.into();
        self.ask(
            Cmd::RegionDetail {
                place,
                window,
                reply,
            },
            rx,
        )
    }

    /// Per family and per source: count, latest record, and the spike against
    /// that family's own baseline at this place (`crate::briefing`).
    pub fn place_briefing(&self, place: PlaceScope, window: EpochWindow) -> Reply<PlaceBriefing> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::PlaceBriefing {
                place,
                window,
                reply,
            },
            rx,
        )
    }

    /// A place's four-family 6-h timeline over the trailing baseline window.
    pub fn family_history(&self, place: PlaceScope, until_epoch_s: i64) -> Reply<FamilyHistory> {
        let (reply, rx) = mpsc::channel();
        self.ask(
            Cmd::FamilyHistory {
                place,
                until_epoch_s,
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
        place: impl Into<PlaceScope>,
        window: EpochWindow,
        offset: usize,
        limit: usize,
    ) -> Reply<RegionEventsPage> {
        let (reply, rx) = mpsc::channel();
        let place = place.into();
        self.ask(
            Cmd::RegionEvents {
                place,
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
            Cmd::RecordMentions { mentions } => {
                // Reads no derived table, so no data_generation bump; the
                // refresh queries the UI sends after the ingest reply queue
                // behind this and see its rows.
                if let Err(e) = do_record_mentions(&conn, &mentions) {
                    tracing::warn!(error = %e, "recording gdelt mentions failed");
                }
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
                science,
                reply,
            } => {
                let _ = reply.send(do_query_points(
                    &conn,
                    window,
                    kinds.as_deref(),
                    themes.as_deref(),
                    min_confidence,
                    video_only,
                    science,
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
                place,
                window,
                reply,
            } => {
                let _ = reply.send(do_region_detail(&conn, &place, window));
            }
            Cmd::PlaceBriefing {
                place,
                window,
                reply,
            } => {
                let _ = reply.send(do_place_briefing(&conn, &place, window));
            }
            Cmd::FamilyHistory {
                place,
                until_epoch_s,
                reply,
            } => {
                let _ = reply.send(do_family_history(&conn, &place, until_epoch_s));
            }
            Cmd::RegionHistory {
                h3_cell,
                until_epoch_s,
                reply,
            } => {
                let _ = reply.send(do_region_history(&conn, h3_cell, until_epoch_s));
            }
            Cmd::RegionEvents {
                place,
                window,
                offset,
                limit,
                reply,
            } => {
                let _ = reply.send(do_region_events(&conn, &place, window, offset, limit));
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

pub(crate) fn migrate(conn: &Connection) -> Result<(), StorageError> {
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
pub(crate) fn u64_to_db(v: u64) -> i64 {
    v as i64
}

pub(crate) fn u64_from_db(v: i64) -> u64 {
    v as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use core_types::{LocationRole, SignalFamily};

    #[test]
    fn memory_limit_env_parses_whole_megabytes_only() {
        assert_eq!(memory_limit_mb(None), DEFAULT_MEMORY_LIMIT_MB);
        assert_eq!(memory_limit_mb(Some("")), DEFAULT_MEMORY_LIMIT_MB);
        assert_eq!(memory_limit_mb(Some(" 1024 ")), 1024);
        assert_eq!(memory_limit_mb(Some("1GB")), DEFAULT_MEMORY_LIMIT_MB);
        assert_eq!(memory_limit_mb(Some("-5")), DEFAULT_MEMORY_LIMIT_MB);
        // Below the floor would starve the store; keep the default instead.
        assert_eq!(memory_limit_mb(Some("8")), DEFAULT_MEMORY_LIMIT_MB);
        assert_eq!(memory_limit_mb(Some("64")), 64);
    }

    #[test]
    fn opened_connection_carries_the_limits() {
        let conn = Connection::open_in_memory().unwrap();
        apply_resource_limits(&conn).unwrap();
        let threads: i64 = conn
            .query_row("SELECT current_setting('threads')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(threads, i64::from(DB_THREADS));
        // DuckDB reports the cap in its own units (768MB reads back as
        // "732.4 MiB"); it only has to be far below the 80%-of-RAM default.
        let limit: String = conn
            .query_row("SELECT current_setting('memory_limit')", [], |r| r.get(0))
            .unwrap();
        assert!(limit.contains("MiB") || limit.contains("MB"), "{limit}");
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
        drop(store.query_points(window, None, None, 0.0, false, true));
        drop(store.alert_cells(window));
        drop(store.ingest(vec![sample_event(1, EventKind::Protest, 10, 0x1)], vec![]));
        drop(store.region_detail(0x1_u64, window));
        let wanted = store.query_points(window, None, None, 0.0, false, true);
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

    #[test]
    fn v3_rows_are_classified_per_record_not_per_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let window = DayKey::parse(MIGRATION_DAY).unwrap().window();
        let points = store
            .query_points(window, None, None, 0.0, false, true)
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

        // The same split, seen through the inspector. Its one attention row
        // is GDELT DOC, which the migration marks publisher-origin, so the
        // place drill-down leaves it out: it says where the outlet is, not
        // where the story is. Chatter posts still never become articles.
        let detail = store.region_detail(100_u64, window).wait().unwrap();
        assert_eq!(detail.total_articles, 0);
        assert_eq!(detail.chatter_posts, 59);
        assert_eq!(detail.distinct_outlets, 0);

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
                .query_points(window, None, None, 0.0, false, true)
                .wait()
                .unwrap()
                .len(),
            7,
            "a second open must not duplicate or drop rows"
        );
    }
}
