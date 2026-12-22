//! M4 ingest worker: owns its own DuckDB — never shared with the desktop app
//! or `services/api` (DuckDB is single-writer-per-file across processes,
//! docs/ARCHITECTURE.md) — and republishes the session as a versioned
//! Parquet snapshot after every ingest. That snapshot is the *only* surface
//! `services/api` reads (docs/API.md).
//!
//! Ingestion mirrors the desktop's online loop (same `source-gdelt`
//! rate-limit/backoff/cadence policy, same dedup-by-event-id semantics) but
//! is its own binary: the desktop and the worker never touch the same
//! `.duckdb` file, so there is deliberately some duplication of the cycle
//! orchestration here rather than a shared dependency on the desktop crate.

use std::path::PathBuf;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use core_types::{SignalSource, SourceFilters, TimeWindow};
use source_fixtures::FixtureSource;
use source_gdelt::{GdeltSource, sched};
use storage::StorageHandle;
use tokio::time::{Instant, sleep_until};

/// How far back each online DOC poll looks; overlapping windows plus
/// storage's dedup-by-id absorb the 15-minute feed boundary.
const DOC_LOOKBACK_MINS: i64 = 60;
/// Versioned snapshots kept under the publish root unless overridden.
const DEFAULT_KEEP_LAST_SNAPSHOTS: usize = 3;
/// ACLED publishes weekly (plus corrections): poll twice a day with a
/// lookback that absorbs late additions (dedup-by-id makes overlap idempotent).
const ACLED_POLL_SECS: u64 = 12 * 60 * 60;
const ACLED_LOOKBACK_DAYS: i64 = 14;
/// NOAA active alerts are a *now* snapshot; poll politely every 10 minutes.
const NOAA_POLL_SECS: u64 = 10 * 60;
/// IODA detects outages in near-real-time; same cadence/lookback reasoning
/// as the desktop's `ingest` module (extendWindow server-side plus dedup-by-id
/// absorb any gap between polls).
const IODA_POLL_SECS: u64 = 15 * 60;
const IODA_LOOKBACK_HOURS: i64 = 6;
/// Bluesky is a stream: the socket counts continuously and each cycle only
/// drains the windows that have completed, so this is a flush cadence rather
/// than a poll interval.
const BLUESKY_POLL_SECS: u64 = 5 * 60;
/// Telegram is poll-based (unlike Bluesky): each cycle sweeps a small
/// curated channel allowlist over MTProto, same cadence as IODA.
const TELEGRAM_POLL_SECS: u64 = 15 * 60;
/// UCDP GED is a yearly freeze with monthly candidate updates; poll daily
/// with a lookback that absorbs the monthly candidates (dedup-by-id makes
/// the overlap idempotent, same as ACLED).
const UCDP_POLL_SECS: u64 = 24 * 60 * 60;
const UCDP_LOOKBACK_DAYS: i64 = 31;
/// City crime portals revise recent days, so the source records only settled
/// days; twice a day picks each one up promptly (dedup-by-id absorbs the
/// 30-day overlap).
const CRIME_POLL_SECS: u64 = 12 * 60 * 60;
const CRIME_LOOKBACK_DAYS: i64 = 30;

/// Feature-gated ACLED handle; the stub keeps the loop cfg-free (with the
/// feature off `make()` is always `None` and `source-acled` isn't compiled).
/// Same pattern as the desktop's `ingest::acled`.
#[cfg(feature = "acled-live")]
mod acled {
    pub use source_acled::AcledSource;
    pub fn make() -> Result<Option<AcledSource>, core_types::SourceError> {
        AcledSource::from_env()
    }
}
#[cfg(not(feature = "acled-live"))]
mod acled {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct AcledSource;
    pub fn make() -> Result<Option<AcledSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for AcledSource {
        fn id(&self) -> SourceId {
            SourceId::Acled
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the acled-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the acled-live feature")
        }
    }
}

/// Feature-gated NOAA handle — same stub pattern as [`acled`]; keyless, so
/// with the feature on `make()` is effectively always `Some`.
#[cfg(feature = "noaa-live")]
mod noaa {
    pub use source_noaa::NoaaSource;
    pub fn make() -> Result<Option<NoaaSource>, core_types::SourceError> {
        NoaaSource::from_env().map(Some)
    }
}
#[cfg(not(feature = "noaa-live"))]
mod noaa {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct NoaaSource;
    pub fn make() -> Result<Option<NoaaSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for NoaaSource {
        fn id(&self) -> SourceId {
            SourceId::Noaa
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the noaa-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the noaa-live feature")
        }
    }
}

/// Feature-gated IODA handle — same stub pattern as [`noaa`]; keyless, so
/// with the feature on `make()` is effectively always `Some`.
#[cfg(feature = "ioda-live")]
mod ioda {
    pub use source_ioda::IodaSource;
    pub fn make() -> Result<Option<IodaSource>, core_types::SourceError> {
        IodaSource::from_env().map(Some)
    }
}
#[cfg(not(feature = "ioda-live"))]
mod ioda {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct IodaSource;
    pub fn make() -> Result<Option<IodaSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for IodaSource {
        fn id(&self) -> SourceId {
            SourceId::Ioda
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the ioda-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the ioda-live feature")
        }
    }
}

/// Feature-gated Bluesky handle — same stub pattern, except `make()` also
/// starts the socket task, since a stream nobody started would drain empty
/// forever without surfacing an error. The worker has no per-source
/// switches, so unlike the desktop it starts the socket once and never
/// stops it.
#[cfg(feature = "bluesky-live")]
mod bluesky {
    pub use source_bluesky::BlueskySource;
    pub fn make() -> Result<Option<BlueskySource>, core_types::SourceError> {
        let src = BlueskySource::from_env()?;
        src.start_stream();
        Ok(Some(src))
    }
}
#[cfg(not(feature = "bluesky-live"))]
mod bluesky {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct BlueskySource;
    pub fn make() -> Result<Option<BlueskySource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for BlueskySource {
        fn id(&self) -> SourceId {
            SourceId::Bluesky
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the bluesky-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the bluesky-live feature")
        }
    }
}

/// Feature-gated Telegram handle — same credential-gated stub pattern as
/// [`acled`] (a missing session means missing setup, not a hard error).
#[cfg(feature = "telegram-live")]
mod telegram {
    pub use source_telegram::TelegramSource;
    pub fn make() -> Result<Option<TelegramSource>, core_types::SourceError> {
        TelegramSource::from_env()
    }
}
#[cfg(not(feature = "telegram-live"))]
mod telegram {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct TelegramSource;
    pub fn make() -> Result<Option<TelegramSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for TelegramSource {
        fn id(&self) -> SourceId {
            SourceId::Telegram
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the telegram-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the telegram-live feature")
        }
    }
}

/// Feature-gated UCDP handle — same credential-gated stub pattern as
/// [`acled`] (a missing token means missing setup, not a hard error).
#[cfg(feature = "crime-live")]
mod crime {
    pub use source_crime::CityCrimeSource;
    pub fn make() -> Result<Option<CityCrimeSource>, core_types::SourceError> {
        CityCrimeSource::from_env().map(Some)
    }
}
#[cfg(not(feature = "crime-live"))]
mod crime {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct CityCrimeSource;
    pub fn make() -> Result<Option<CityCrimeSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for CityCrimeSource {
        fn id(&self) -> SourceId {
            SourceId::CityCrime
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the crime-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the crime-live feature")
        }
    }
}

#[cfg(feature = "ucdp-live")]
mod ucdp {
    pub use source_ucdp::UcdpSource;
    pub fn make() -> Result<Option<UcdpSource>, core_types::SourceError> {
        UcdpSource::from_env()
    }
}
#[cfg(not(feature = "ucdp-live"))]
mod ucdp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct UcdpSource;
    pub fn make() -> Result<Option<UcdpSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for UcdpSource {
        fn id(&self) -> SourceId {
            SourceId::Ucdp
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the ucdp-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the ucdp-live feature")
        }
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let data_dir = env_path("LES_WORKER_DATA_DIR").unwrap_or_else(default_data_dir);
    std::fs::create_dir_all(&data_dir)?;
    let publish_root = env_path("LES_PUBLISH_DIR").unwrap_or_else(|| data_dir.join("publish"));
    let retention_days: Option<u32> = std::env::var("LES_RETENTION_DAYS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .filter(|d| *d > 0);
    let keep_last: usize = std::env::var("LES_PUBLISH_KEEP_LAST")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(DEFAULT_KEEP_LAST_SNAPSHOTS);
    // The worker's whole job is live ingestion, so it defaults to online;
    // LES_ONLINE=0 pins it to fixtures-only (e.g. offline dev/CI smoke runs).
    let online = env_flag("LES_ONLINE", true);
    // The fixture seed is the offline base the Compose smoke stack asserts on,
    // so it stays on by default. LES_SEED_FIXTURES=0 gives a live-only worker
    // whose store and snapshots contain nothing but what it actually ingested.
    let seed_fixtures = env_flag("LES_SEED_FIXTURES", true);
    if !online && !seed_fixtures {
        anyhow::bail!(
            "LES_ONLINE=0 with LES_SEED_FIXTURES=0 leaves the worker with nothing to \
             ingest and nothing to publish; enable one of them"
        );
    }

    // Resolved only when it will be read: with seeding off the worker must not
    // refuse to start over a fixtures directory it was told not to use.
    let fixtures_dir = if seed_fixtures {
        Some(
            env_path("LES_FIXTURES_DIR")
                .or_else(find_fixtures_dir)
                .ok_or_else(|| anyhow::anyhow!("no fixtures dir found; set LES_FIXTURES_DIR"))?,
        )
    } else {
        None
    };

    let fixtures_display = fixtures_dir
        .as_deref()
        .map_or_else(|| "(none)".to_string(), |p| p.display().to_string());
    tracing::info!(
        data_dir = %data_dir.display(),
        publish_root = %publish_root.display(),
        fixtures_dir = %fixtures_display,
        online,
        seed_fixtures,
        keep_last,
        "worker starting"
    );

    let store = StorageHandle::open(Some(data_dir.join("worker.duckdb")), Box::new(|| {}))?;
    store.set_retention(retention_days);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(store, fixtures_dir, publish_root, keep_last, online))
}

/// `fixtures_dir` is `Some` exactly when `LES_SEED_FIXTURES` is on; `None`
/// skips the offline seed entirely.
async fn run(
    store: StorageHandle,
    fixtures_dir: Option<PathBuf>,
    publish_root: PathBuf,
    keep_last: usize,
    online: bool,
) -> anyhow::Result<()> {
    // 1. Offline base: load and ingest fixtures once, then publish so the API
    // has a snapshot before the first live cycle lands. Fatal if the fixtures
    // are missing — seeding was asked for and cannot be honoured. With seeding
    // off, the seed *and* this first publish are skipped together: publishing
    // here would pin LATEST to an empty snapshot, whereas no LATEST at all is
    // the clean `ApiError::NoSnapshot` the API already answers with.
    if let Some(dir) = &fixtures_dir {
        let (events, failures) = load_fixtures(dir).await?;
        let n = events.len();
        let report = store.ingest(events, failures).wait()?;
        tracing::info!(loaded = n, ?report, "fixtures ingested");
        publish(&store, &publish_root, keep_last)?;
    } else {
        tracing::info!("LES_SEED_FIXTURES=0 — no fixture seed; only live cycles publish");
    }

    let gdelt = if online {
        match GdeltSource::new() {
            Ok(mut g) => {
                if let Ok(doc) = std::env::var("LES_GDELT_DOC_ENDPOINT") {
                    g = g.with_endpoint(doc);
                }
                if let Ok(events_url) = std::env::var("LES_GDELT_EVENTS_URL") {
                    g = g.with_events_url(events_url);
                }
                Some(g)
            }
            Err(e) => {
                tracing::warn!(error = %e, "gdelt source init failed; staying fixtures-only");
                None
            }
        }
    } else {
        tracing::info!("LES_ONLINE=0 — fixtures only, no live loop");
        None
    };

    // ACLED (feature-gated + credentialed) rides the same worker on its own,
    // much slower cadence.
    let acled_src = if online {
        match acled::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "acled source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if acled_src.is_some() {
        tracing::info!("acled source enabled (poll every {}s)", ACLED_POLL_SECS);
    }

    // NOAA (feature-gated, keyless): a fast *now*-snapshot feed.
    let noaa_src = if online {
        match noaa::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "noaa source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if noaa_src.is_some() {
        tracing::info!("noaa source enabled (poll every {}s)", NOAA_POLL_SECS);
    }

    // IODA (feature-gated, keyless): near-real-time internet-outage events.
    let ioda_src = if online {
        match ioda::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "ioda source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if ioda_src.is_some() {
        tracing::info!("ioda source enabled (poll every {}s)", IODA_POLL_SECS);
    }

    // Bluesky (feature-gated, keyless): aggregate chatter volume from the
    // Jetstream firehose. Never individual posts (docs/SAFETY_AND_PRIVACY.md).
    let bluesky_src = if online {
        match bluesky::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "bluesky source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if bluesky_src.is_some() {
        tracing::info!(
            "bluesky source enabled (flush every {}s)",
            BLUESKY_POLL_SECS
        );
    }

    // Telegram (feature-gated, credential-gated): aggregate chatter volume
    // over a curated public-channel allowlist.
    let telegram_src = if online {
        match telegram::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "telegram source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if telegram_src.is_some() {
        tracing::info!(
            "telegram source enabled (poll every {}s)",
            TELEGRAM_POLL_SECS
        );
    }

    // UCDP (feature-gated, token-gated): yearly-freeze + monthly-candidate
    // conflict events, on its own daily cadence.
    let ucdp_src = if online {
        match ucdp::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "ucdp source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if ucdp_src.is_some() {
        tracing::info!("ucdp source enabled (poll every {}s)", UCDP_POLL_SECS);
    }

    // City crime (feature-gated, keyless): settled daily city-wide counts.
    let crime_src = if online {
        match crime::make() {
            Ok(src) => src,
            Err(e) => {
                tracing::warn!(error = %e, "city crime source init failed; continuing without it");
                None
            }
        }
    } else {
        None
    };
    if crime_src.is_some() {
        tracing::info!(
            "city crime source enabled (poll every {}s)",
            CRIME_POLL_SECS
        );
    }

    let Some(gdelt) = gdelt else {
        // Fixtures-only mode never runs live loops, ACLED/NOAA/IODA included.
        return Ok(());
    };

    let limiter = sched::request_limiter();
    // Explicit, restartable GKG backfill (env-gated, off by default). Runs
    // before the live loop so a backfill run is not delayed by the cadence.
    #[cfg(feature = "gkg-live")]
    if let Err(e) = backfill_gkg(&gdelt, &limiter, &store, &publish_root, keep_last).await {
        tracing::warn!(error = %e, "gkg backfill failed");
    }
    let mut backoff = sched::Backoff::default();
    let mut next_at = Instant::now();
    let acled_limiter = sched::request_limiter();
    // First retry after a minute, capped at an hour — tuned to a twice-daily
    // poll, not GDELT's 15-minute feed.
    let mut acled_backoff = sched::Backoff::new(
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(3600),
    );
    // Fixed-window override for date-restricted ACLED tiers (some accounts
    // may only read events older than N months, so a rolling recent window
    // would always be empty). Dedup keeps the repeat polls idempotent.
    let acled_window = fixed_window_env("LES_ACLED_WINDOW");
    let mut acled_next = Instant::now();
    let noaa_limiter = sched::request_limiter();
    let mut noaa_backoff = sched::Backoff::default();
    let mut noaa_next = Instant::now();
    let ioda_limiter = sched::request_limiter();
    let mut ioda_backoff = sched::Backoff::default();
    let mut ioda_next = Instant::now();
    let bluesky_limiter = sched::request_limiter();
    let mut bluesky_backoff = sched::Backoff::default();
    // First flush waits a full window: draining immediately would only find
    // an empty accumulator.
    let mut bluesky_next = Instant::now() + std::time::Duration::from_secs(BLUESKY_POLL_SECS);
    let telegram_limiter = sched::request_limiter();
    // Never sooner than the cadence, then up to an hour: a sweep fails only
    // when no channel answered (a flood wait or a stalled connection), and a
    // quick retry would only press MTProto harder.
    let mut telegram_backoff = sched::Backoff::new(
        std::time::Duration::from_secs(TELEGRAM_POLL_SECS),
        std::time::Duration::from_secs(3600),
    );
    let mut telegram_next = Instant::now();
    let ucdp_limiter = sched::request_limiter();
    let mut ucdp_backoff = sched::Backoff::new(
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(3600),
    );
    let mut ucdp_next = Instant::now();
    let crime_limiter = sched::request_limiter();
    let mut crime_backoff = sched::Backoff::new(
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(3600),
    );
    let mut crime_next = Instant::now();

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown signal received");
                break;
            }
            _ = sleep_until(next_at) => {
                let delay = fetch_cycle(&gdelt, &limiter, &mut backoff, &store, &publish_root, keep_last).await;
                next_at = Instant::now() + delay;
            }
            _ = sleep_until(acled_next), if acled_src.is_some() => {
                let acled_src = acled_src.as_ref().unwrap();
                let window = acled_window.unwrap_or_else(|| {
                    let now = Utc::now();
                    TimeWindow::new(now - ChronoDuration::days(ACLED_LOOKBACK_DAYS), now)
                });
                let delay = live_cycle(acled_src, "acled", window, ACLED_POLL_SECS,
                    &acled_limiter, &mut acled_backoff, &store, &publish_root, keep_last).await;
                acled_next = Instant::now() + delay;
            }
            _ = sleep_until(noaa_next), if noaa_src.is_some() => {
                let noaa_src = noaa_src.as_ref().unwrap();
                // The alerts feed is a now-snapshot; the window is nominal.
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::hours(1), now);
                let delay = live_cycle(noaa_src, "noaa", window, NOAA_POLL_SECS,
                    &noaa_limiter, &mut noaa_backoff, &store, &publish_root, keep_last).await;
                noaa_next = Instant::now() + delay;
            }
            _ = sleep_until(ioda_next), if ioda_src.is_some() => {
                let ioda_src = ioda_src.as_ref().unwrap();
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::hours(IODA_LOOKBACK_HOURS), now);
                let delay = live_cycle(ioda_src, "ioda", window, IODA_POLL_SECS,
                    &ioda_limiter, &mut ioda_backoff, &store, &publish_root, keep_last).await;
                ioda_next = Instant::now() + delay;
            }
            _ = sleep_until(bluesky_next), if bluesky_src.is_some() => {
                let bluesky_src = bluesky_src.as_ref().unwrap();
                // Nominal window: a stream has no addressable past, the
                // accumulator holds whatever arrived since the last drain.
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::seconds(BLUESKY_POLL_SECS as i64), now);
                let delay = live_cycle(bluesky_src, "bluesky", window, BLUESKY_POLL_SECS,
                    &bluesky_limiter, &mut bluesky_backoff, &store, &publish_root, keep_last).await;
                bluesky_next = Instant::now() + delay;
            }
            _ = sleep_until(telegram_next), if telegram_src.is_some() => {
                let telegram_src = telegram_src.as_ref().unwrap();
                // Nominal window: each channel's own high-water mark bounds
                // the sweep to new messages, so the query window is unused.
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::seconds(TELEGRAM_POLL_SECS as i64), now);
                let delay = live_cycle(telegram_src, "telegram", window, TELEGRAM_POLL_SECS,
                    &telegram_limiter, &mut telegram_backoff, &store, &publish_root, keep_last).await;
                telegram_next = Instant::now() + delay;
            }
            _ = sleep_until(ucdp_next), if ucdp_src.is_some() => {
                let ucdp_src = ucdp_src.as_ref().unwrap();
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::days(UCDP_LOOKBACK_DAYS), now);
                let delay = live_cycle(ucdp_src, "ucdp", window, UCDP_POLL_SECS,
                    &ucdp_limiter, &mut ucdp_backoff, &store, &publish_root, keep_last).await;
                ucdp_next = Instant::now() + delay;
            }
            _ = sleep_until(crime_next), if crime_src.is_some() => {
                let crime_src = crime_src.as_ref().unwrap();
                let now = Utc::now();
                let window = TimeWindow::new(now - ChronoDuration::days(CRIME_LOOKBACK_DAYS), now);
                let delay = live_cycle(crime_src, "crime", window, CRIME_POLL_SECS,
                    &crime_limiter, &mut crime_backoff, &store, &publish_root, keep_last).await;
                crime_next = Instant::now() + delay;
            }
        }
    }
    Ok(())
}

/// Parse a fixed `YYYY-MM-DD|YYYY-MM-DD` window from an env var (both dates
/// inclusive → half-open window ending at the day after the second date).
/// Invalid values are ignored with a warning rather than killing the loop.
fn fixed_window_env(var: &str) -> Option<TimeWindow> {
    let raw = std::env::var(var).ok()?;
    let parse = |s: &str| chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok();
    let window = raw.split_once('|').and_then(|(a, b)| {
        let (start, end) = (parse(a)?, parse(b)?);
        let start = Utc.from_utc_datetime(&start.and_hms_opt(0, 0, 0)?);
        let end = Utc.from_utc_datetime(&(end + ChronoDuration::days(1)).and_hms_opt(0, 0, 0)?);
        (start < end).then(|| TimeWindow::new(start, end))
    });
    match &window {
        Some(w) => tracing::info!(%var, start = %w.start, end = %w.end, "fixed window override"),
        None => {
            tracing::warn!(%var, raw, "ignoring unparseable window (want YYYY-MM-DD|YYYY-MM-DD)")
        }
    }
    window
}

/// One poll of a simple single-feed live source (ACLED, NOAA): fetch
/// `window`, ingest + republish when it produced anything, and return the
/// wait before the next attempt (`poll_secs` on success, backoff on
/// failure). GDELT keeps its bespoke two-feed [`fetch_cycle`].
#[allow(clippy::too_many_arguments)] // internal plumbing, mirrors fetch_cycle
async fn live_cycle<S: SignalSource>(
    src: &S,
    origin: &'static str,
    window: TimeWindow,
    poll_secs: u64,
    limiter: &sched::Limiter,
    backoff: &mut sched::Backoff,
    store: &StorageHandle,
    publish_root: &std::path::Path,
    keep_last: usize,
) -> std::time::Duration {
    limiter.until_ready().await;

    match src.fetch(window, &SourceFilters::default()).await {
        Ok(raws) => {
            let (events, failures) = storage::partition_normalized(src, &raws);
            backoff.reset();
            if !events.is_empty() || !failures.is_empty() {
                let loaded = events.len();
                match store.ingest(events, failures).wait() {
                    Ok(report) => {
                        tracing::info!(loaded, ?report, origin, "live cycle ingested");
                        if let Err(e) = publish(store, publish_root, keep_last) {
                            tracing::error!(error = %e, "snapshot publish failed");
                        }
                    }
                    Err(e) => tracing::error!(error = %e, origin, "live cycle ingest failed"),
                }
            }
            std::time::Duration::from_secs(poll_secs)
        }
        Err(e) => {
            let d = backoff.after_error(&e, jitter01());
            tracing::warn!(
                retry_in_s = d.as_secs(),
                attempt = backoff.attempt(),
                origin,
                error = %e,
                "live fetch failed; backing off"
            );
            d
        }
    }
}

/// Run one live fetch (DOC attention + Events dump); ingest and republish
/// only when it produced something new. Returns how long to wait before the
/// next attempt.
async fn fetch_cycle(
    gdelt: &GdeltSource,
    limiter: &sched::Limiter,
    backoff: &mut sched::Backoff,
    store: &StorageHandle,
    publish_root: &std::path::Path,
    keep_last: usize,
) -> std::time::Duration {
    limiter.until_ready().await;

    let now = Utc::now();
    let window = TimeWindow::new(now - ChronoDuration::minutes(DOC_LOOKBACK_MINS), now);
    let filters = SourceFilters::default();

    let mut events = Vec::new();
    let mut failures = Vec::new();
    let mut coverage: Vec<storage::CoverageWindow> = Vec::new();
    let mut doc_err = None;
    let mut events_err = None;

    let doc_config = source_gdelt::config_hash(&[
        source_gdelt::COVERAGE_PROVIDER_DOC,
        &gdelt.doc_query(window, &filters).query,
    ]);
    match gdelt.fetch(window, &filters).await {
        Ok(raws) => {
            let (e, f) = storage::partition_normalized(gdelt, &raws);
            events.extend(e);
            failures.extend(f);
            coverage.push(cover(
                source_gdelt::COVERAGE_PROVIDER_DOC,
                &doc_config,
                window.start.timestamp(),
                window.end.timestamp(),
                storage::CoverageStatus::Ok,
                None,
            ));
        }
        Err(e) => {
            let detail = e.to_string();
            doc_err = Some(e);
            coverage.push(cover(
                source_gdelt::COVERAGE_PROVIDER_DOC,
                &doc_config,
                window.start.timestamp(),
                window.end.timestamp(),
                storage::CoverageStatus::Failed,
                Some(detail),
            ));
        }
    }
    match gdelt.fetch_events().await {
        Ok(fetched) => {
            let (e, f) = storage::partition_normalized(gdelt, &fetched.rows);
            events.extend(e);
            failures.extend(f);
            coverage.push(cover(
                source_gdelt::COVERAGE_PROVIDER_EVENTS,
                &source_gdelt::config_hash(&[source_gdelt::COVERAGE_PROVIDER_EVENTS]),
                fetched.window_start,
                fetched.window_end,
                storage::CoverageStatus::Ok,
                fetched.etag,
            ));
        }
        Err(e) => events_err = Some(e),
    }
    // GKG is a supplementary attention leg: a failure here is logged but does
    // not count toward degraded — DOC attention and Events stand on their own.
    #[cfg(feature = "gkg-live")]
    match gdelt.fetch_gkg().await {
        Ok(fetched) => {
            let (e, f) = storage::partition_normalized(gdelt, &fetched.rows);
            events.extend(e);
            failures.extend(f);
            coverage.push(cover(
                source_gdelt::COVERAGE_PROVIDER_GKG,
                &source_gdelt::config_hash(&[source_gdelt::COVERAGE_PROVIDER_GKG]),
                fetched.window_start,
                fetched.window_end,
                storage::CoverageStatus::Ok,
                fetched.etag,
            ));
        }
        Err(e) => tracing::warn!(error = %e, "gkg fetch failed"),
    }

    // Record coverage even when a cycle produced no rows (a 15-minute window
    // can legitimately be empty): the ledger tracks what was *fetched*, not
    // what was normalized (docs/ROADMAP.md § M9.1 A4).
    for window in coverage {
        if let Err(e) = store.record_coverage(window).wait() {
            tracing::warn!(error = %e, "coverage record failed");
        }
    }

    let both_failed = doc_err.is_some() && events_err.is_some();
    let delay = if both_failed {
        let err = pick_backoff_error(&doc_err, &events_err);
        let d = backoff.after_error(err, jitter01());
        tracing::warn!(
            retry_in_s = d.as_secs(),
            attempt = backoff.attempt(),
            doc_err = ?doc_err,
            events_err = ?events_err,
            "gdelt fetch failed; backing off"
        );
        d
    } else {
        backoff.reset();
        let secs = sched::until_next_slot(
            now.timestamp(),
            sched::FEED_INTERVAL_SECS,
            sched::FEED_LAG_SECS,
        );
        std::time::Duration::from_secs(secs.max(1) as u64)
    };

    if !events.is_empty() || !failures.is_empty() {
        let loaded = events.len();
        match store.ingest(events, failures).wait() {
            Ok(report) => {
                tracing::info!(loaded, ?report, "gdelt cycle ingested");
                if let Err(e) = publish(store, publish_root, keep_last) {
                    tracing::error!(error = %e, "snapshot publish failed");
                }
            }
            Err(e) => tracing::error!(error = %e, "gdelt cycle ingest failed"),
        }
    }
    delay
}

/// Build one coverage-ledger row (docs/ROADMAP.md § M9.1 A4). The worker owns
/// storage, so it records these directly after a cycle.
fn cover(
    provider: &str,
    config_hash: &str,
    start: i64,
    end: i64,
    status: storage::CoverageStatus,
    detail: Option<String>,
) -> storage::CoverageWindow {
    storage::CoverageWindow {
        provider: provider.into(),
        config_hash: config_hash.into(),
        adapter_version: source_gdelt::COVERAGE_ADAPTER_VERSION.into(),
        window_start: start,
        window_end: end,
        status,
        detail,
    }
}

/// One bounded GKG backfill pass: fetch up to `LES_GKG_BACKFILL_MAX` 15-minute
/// windows not already recorded as covered, oldest first, from
/// `LES_GKG_BACKFILL_START` (RFC3339) to now. Off by default — GKG is ~470
/// MB/day English and backfill is an explicit, restartable operator action
/// (docs/adr/0002-gdelt-gkg-over-geo.md). The coverage ledger makes it restartable: each
/// window is recorded as it lands, so a killed run resumes at the first gap.
#[cfg(feature = "gkg-live")]
async fn backfill_gkg(
    gdelt: &GdeltSource,
    limiter: &sched::Limiter,
    store: &StorageHandle,
    publish_root: &std::path::Path,
    keep_last: usize,
) -> anyhow::Result<()> {
    let Some(start_s) = std::env::var("LES_GKG_BACKFILL_START").ok() else {
        return Ok(());
    };
    let start = chrono::DateTime::parse_from_rfc3339(start_s.trim())
        .map_err(|e| anyhow::anyhow!("LES_GKG_BACKFILL_START is not RFC3339: `{start_s}`: {e}"))?
        .with_timezone(&Utc);
    let max = std::env::var("LES_GKG_BACKFILL_MAX")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(96); // one day of 15-minute windows

    let now = Utc::now();
    if start >= now {
        return Ok(());
    }
    let step = std::time::Duration::from_secs(source_gdelt::DUMP_WINDOW_SECS as u64);
    let all = sched::backfill_windows(start, now, step);
    let config = source_gdelt::config_hash(&[source_gdelt::COVERAGE_PROVIDER_GKG]);
    let covered = store
        .coverage_covered(
            source_gdelt::COVERAGE_PROVIDER_GKG.into(),
            config.clone(),
            source_gdelt::COVERAGE_ADAPTER_VERSION.into(),
        )
        .wait()?;
    let missing = sched::missing_windows(&all, &covered);

    let mut done = 0usize;
    for window in missing.into_iter().take(max) {
        limiter.until_ready().await;
        let window_start = window.start.timestamp();
        match gdelt.fetch_gkg_window(window_start).await {
            Ok(fetched) => {
                let (events, failures) = storage::partition_normalized(gdelt, &fetched.rows);
                if !events.is_empty() || !failures.is_empty() {
                    store.ingest(events, failures).wait()?;
                }
                store
                    .record_coverage(cover(
                        source_gdelt::COVERAGE_PROVIDER_GKG,
                        &config,
                        fetched.window_start,
                        fetched.window_end,
                        storage::CoverageStatus::Ok,
                        fetched.etag,
                    ))
                    .wait()?;
                done += 1;
            }
            Err(e) => {
                store
                    .record_coverage(cover(
                        source_gdelt::COVERAGE_PROVIDER_GKG,
                        &config,
                        window_start,
                        window_start + source_gdelt::DUMP_WINDOW_SECS,
                        storage::CoverageStatus::Failed,
                        Some(e.to_string()),
                    ))
                    .wait()?;
                tracing::warn!(window = window_start, error = %e, "gkg backfill window failed");
            }
        }
    }
    if done > 0 {
        tracing::info!(done, "gkg backfill windows ingested");
        publish(store, publish_root, keep_last)?;
    }
    Ok(())
}

fn publish(store: &StorageHandle, root: &std::path::Path, keep_last: usize) -> anyhow::Result<()> {
    let keep = if keep_last == 0 {
        None
    } else {
        Some(keep_last)
    };
    let report = store
        .publish_snapshot(root.to_path_buf(), keep)
        .wait()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    tracing::info!(version = %report.version, events = report.events, "snapshot published");
    Ok(())
}

fn pick_backoff_error<'a>(
    doc_err: &'a Option<core_types::SourceError>,
    events_err: &'a Option<core_types::SourceError>,
) -> &'a core_types::SourceError {
    for e in [doc_err, events_err].into_iter().flatten() {
        if matches!(e, core_types::SourceError::RateLimited { .. }) {
            return e;
        }
    }
    doc_err
        .as_ref()
        .or(events_err.as_ref())
        .expect("a failure exists")
}

fn jitter01() -> f64 {
    f64::from(Utc::now().timestamp_subsec_nanos()) / 1e9
}

async fn load_fixtures(
    dir: &std::path::Path,
) -> anyhow::Result<(
    Vec<core_types::GeoTemporalEvent>,
    Vec<core_types::IngestFailure>,
)> {
    let source = FixtureSource::from_dir(dir)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", dir.display()))?;
    if source.files().is_empty() {
        anyhow::bail!(
            "no fixture files in {} — run `cargo run -p source-fixtures --bin generate-fixtures`",
            dir.display()
        );
    }
    let window = TimeWindow::new(
        Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0).unwrap(),
        Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0).unwrap(),
    );
    let raws = source
        .fetch(window, &SourceFilters::default())
        .await
        .map_err(|e| anyhow::anyhow!("fixture fetch: {e}"))?;
    Ok(storage::partition_normalized(&source, &raws))
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var(var).ok().map(PathBuf::from)
}

/// Shell-boolean convention shared by every worker toggle: only `1`, `true`,
/// or `yes` turn something on, any other value present turns it off, and an
/// absent variable falls back to `default`.
fn env_flag(var: &str, default: bool) -> bool {
    parse_flag(std::env::var(var).ok().as_deref(), default)
}

fn parse_flag(raw: Option<&str>, default: bool) -> bool {
    raw.map_or(default, |v| matches!(v.trim(), "1" | "true" | "yes"))
}

/// Mirrors the desktop's fixtures lookup: `LES_FIXTURES_DIR` env override,
/// then `fixtures/` in the working directory or any ancestor.
fn find_fixtures_dir() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .map(|a| a.join("fixtures"))
        .find(|p| p.is_dir())
}

/// Separate app-data namespace from the desktop (`live-earth-signals`) so the
/// two processes never resolve to the same directory by accident.
fn default_data_dir() -> PathBuf {
    directories::ProjectDirs::from("org", "LiveEarthSignals", "live-earth-signals-worker")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("data"))
}

#[cfg(test)]
mod tests {
    use super::parse_flag;

    #[test]
    fn absent_flag_takes_the_default() {
        assert!(parse_flag(None, true));
        assert!(!parse_flag(None, false));
    }

    #[test]
    fn only_the_affirmative_spellings_turn_a_flag_on() {
        for on in [" 1 ", "true", "yes"] {
            assert!(parse_flag(Some(on), false), "{on:?} should be on");
        }
        for off in ["0", "false", "no", "", "TRUE"] {
            assert!(!parse_flag(Some(off), true), "{off:?} should be off");
        }
    }
}
