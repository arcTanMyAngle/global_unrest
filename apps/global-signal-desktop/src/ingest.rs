//! Ingest worker: a long-lived thread with a current-thread tokio runtime
//! that polls live sources on their own cadences (GDELT every feed interval;
//! NOAA and IODA, both keyless, every several minutes; the daily Wikipedia
//! current-events digest hourly; UCDP and city crime on slower loops),
//! normalizes, and streams incremental batches back to the UI.
//!
//! Each source is a [`Lane`] with at most one cycle in flight, and every
//! cycle runs as its own future on the one runtime ([`run_lanes`]), so a slow
//! or stalled source (a 45 s GDELT request, a stalled Telegram connection)
//! holds only itself: other sources and control messages carry on.
//!
//! The desktop runtime never loads synthetic fixtures. The UI thread owns
//! storage, so the worker never touches the database: it hands `(events,
//! failures)` back over a channel and the app ingests them. Live failures
//! degrade gracefully: last-known real data stays visible while the worker
//! reports status and backs off.

use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc;
use std::task::Poll;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use core_types::{
    GeoTemporalEvent, IngestFailure, SignalSource, SourceError, SourceFilters, SourceId, TimeWindow,
};
use source_gdelt::{GdeltSource, sched};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::time::{Instant, sleep_until};

/// How far back each online DOC poll looks. Overlapping successive windows
/// guarantees no gaps at the 15-minute boundary; storage dedup absorbs the
/// overlap.
const DOC_LOOKBACK_MINS: i64 = 60;

/// NOAA active alerts are a *now* snapshot of a feed that changes on the
/// minutes scale; poll politely every 10 minutes.
const NOAA_POLL_SECS: u64 = 10 * 60;

/// IODA detects outages in near-real-time; poll on the same cadence as
/// GDELT's feed. Each poll looks back further than the poll interval so a
/// short gap (startup, a missed cycle) doesn't lose an outage that started
/// and ended between polls — IODA's own server-side `extendWindow` (14 days
/// by default) additionally surfaces alerts that started earlier and are
/// still ongoing. Dedup-by-id absorbs the overlap, as everywhere else.
const IODA_POLL_SECS: u64 = 15 * 60;
const IODA_LOOKBACK_HOURS: i64 = 6;

/// Feature-gated Telegram handle — same credential-gated stub pattern as
/// [`ucdp`] (a missing session means missing setup, not a hard error).
#[cfg(feature = "telegram-live")]
mod telegram {
    pub use source_telegram::TelegramSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<TelegramSource>, core_types::SourceError> {
        TelegramSource::from_env()
    }
    pub fn shortfall(src: &TelegramSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(unread, total)| format!("{unread}/{total} channels unread"))
    }
}
#[cfg(not(feature = "telegram-live"))]
mod telegram {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct TelegramSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<TelegramSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &TelegramSource) -> Option<String> {
        None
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

/// Bluesky is a *stream*, not a feed: the socket task counts continuously and
/// each "poll" only drains what it counted. Draining on the accumulator's own
/// flush cadence keeps at most one partial window pending at a time.
const BLUESKY_POLL_SECS: u64 = 5 * 60;

/// Telegram is poll-based (unlike Bluesky): each cycle sweeps a small
/// curated channel allowlist over MTProto. Kept well clear of flood limits —
/// eight channels every 15 minutes, same cadence as IODA.
const TELEGRAM_POLL_SECS: u64 = 15 * 60;

/// UCDP GED publishes recent months as monthly candidate releases, each a
/// few weeks after its month ends, so the newest data is always one to two
/// months old. The loop polls daily with a lookback of about four months so
/// the latest candidates are always inside the window (one request per
/// month; the source reads each month's version). Dedup-by-id makes the
/// overlap idempotent, same as every other windowed source.
const UCDP_POLL_SECS: u64 = 24 * 60 * 60;
const UCDP_LOOKBACK_DAYS: i64 = 120;

/// City crime portals publish daily and keep revising recent days, so the
/// source only records days at least `source_crime::SETTLE_DAYS` old; twice a
/// day is enough to pick each settled day up promptly. The 30-day lookback
/// re-asks for days already stored, which storage drops by event id.
const CRIME_POLL_SECS: u64 = 12 * 60 * 60;
const CRIME_LOOKBACK_DAYS: i64 = 30;

/// Wikipedia's Current events pages are edited through the day and for a
/// day or two after; hourly is ample for a daily rundown and is a handful of
/// small page reads (the source asks only for the last three UTC days).
const WIKIPEDIA_POLL_SECS: u64 = 60 * 60;
const WIKIPEDIA_LOOKBACK_DAYS: i64 = 3;

/// Feature-gated UCDP handle. The stub keeps the ingest loop cfg-free: with
/// the feature off `make()` is always `None`, so the UCDP select arm is dead
/// code that still typechecks, and `source-ucdp` is not compiled at all. A
/// missing token means missing setup, not a hard error.
#[cfg(feature = "ucdp-live")]
mod ucdp {
    pub use source_ucdp::UcdpSource;
    pub const BUILT: bool = true;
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
    pub const BUILT: bool = false;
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

/// Feature-gated city crime handle. Keyless (an optional Socrata app token
/// only raises the rate limit), so `make()` with the feature on is `Some`.
#[cfg(feature = "crime-live")]
mod crime {
    pub use source_crime::CityCrimeSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<CityCrimeSource>, core_types::SourceError> {
        CityCrimeSource::from_env().map(Some)
    }
    pub fn shortfall(src: &CityCrimeSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(failed, total)| format!("{failed}/{total} cities failed"))
    }
}
#[cfg(not(feature = "crime-live"))]
mod crime {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct CityCrimeSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<CityCrimeSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &CityCrimeSource) -> Option<String> {
        None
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

/// Feature-gated Wikipedia Current events handle. Keyless, so `make()` with
/// the feature on is `Some` unless the bundled gazetteer fails to load.
#[cfg(feature = "wikipedia-live")]
mod wikipedia {
    pub use source_wikipedia::WikipediaSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<WikipediaSource>, core_types::SourceError> {
        WikipediaSource::from_env().map(Some)
    }
    pub fn shortfall(src: &WikipediaSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(failed, total)| format!("{failed}/{total} days failed"))
    }
}
#[cfg(not(feature = "wikipedia-live"))]
mod wikipedia {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct WikipediaSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<WikipediaSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &WikipediaSource) -> Option<String> {
        None
    }
    impl SignalSource for WikipediaSource {
        fn id(&self) -> SourceId {
            SourceId::Wikipedia
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the wikipedia-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the wikipedia-live feature")
        }
    }
}

/// Feature-gated NOAA handle — same stub pattern as [`ucdp`]. Keyless, so
/// `make()` with the feature on is effectively always `Some`.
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

/// Feature-gated Bluesky handle. Unlike the other sources the socket is a
/// lifecycle of its own, so `make()` only builds the source: [`sync_stream`]
/// starts and stops it from the same switches that gate every other source.
#[cfg(feature = "bluesky-live")]
mod bluesky {
    pub use source_bluesky::BlueskySource;
    pub fn make() -> Result<Option<BlueskySource>, core_types::SourceError> {
        Ok(Some(BlueskySource::from_env()?))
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
    impl BlueskySource {
        pub fn start_stream(&self) -> bool {
            unreachable!("built without the bluesky-live feature")
        }
        pub async fn stop_stream(&self) -> bool {
            unreachable!("built without the bluesky-live feature")
        }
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

/// Live-source status surfaced in the UI — one per source, keyed by `source`.
#[derive(Debug, Clone)]
pub struct SourceStatus {
    /// Which live source this line describes. The Settings screen joins on
    /// this rather than on `name`: `core_types::attribution` is keyed by
    /// `SourceId`, and matching display strings across two crates is exactly
    /// the drift this field exists to prevent.
    pub source: SourceId,
    /// Display label for this source ("GDELT", "UCDP").
    pub name: &'static str,
    pub online: bool,
    pub last_attempt_epoch_s: Option<i64>,
    pub last_success_epoch_s: Option<i64>,
    pub next_attempt_epoch_s: Option<i64>,
    /// Human-readable summary of the last cycle (counts, or the error).
    pub detail: String,
    /// The last attempt failed; the UI shows cached data with a degraded badge.
    pub degraded: bool,
    /// Some of a multi-request source's requests failed while others
    /// succeeded (a GDELT feed, crime cities, Wikipedia days, Telegram
    /// channels); `detail` says which and how many.
    pub partial: bool,
    /// The user has this source switched on in Settings. Distinct from
    /// `online` (global live-updates pause), from being compiled in, and from
    /// being credentialed — a source can be enabled and still never fetch
    /// because one of those three is false.
    pub enabled: bool,
}

impl SourceStatus {
    fn offline(source: SourceId, name: &'static str) -> Self {
        Self {
            source,
            name,
            online: false,
            last_attempt_epoch_s: None,
            last_success_epoch_s: None,
            next_attempt_epoch_s: None,
            detail: "live updates paused — cached real data only".into(),
            degraded: false,
            partial: false,
            enabled: true,
        }
    }
}

/// Nominal poll interval for a source, in seconds — what the Settings screen
/// shows as its cadence. `None` for a source the desktop never schedules
/// (fixtures are not a desktop runtime source at all). These are the
/// *nominal* intervals: a failing source is on `sched::Backoff`'s longer
/// retry delay instead, which is why the Settings screen shows the live
/// "next fetch" beside this rather than in place of it.
pub fn cadence_secs(source: SourceId) -> Option<u64> {
    match source {
        SourceId::Gdelt => Some(sched::FEED_INTERVAL_SECS as u64),
        SourceId::Noaa => Some(NOAA_POLL_SECS),
        SourceId::Ioda => Some(IODA_POLL_SECS),
        SourceId::Bluesky => Some(BLUESKY_POLL_SECS),
        SourceId::Telegram => Some(TELEGRAM_POLL_SECS),
        SourceId::Ucdp => Some(UCDP_POLL_SECS),
        SourceId::CityCrime => Some(CRIME_POLL_SECS),
        SourceId::Wikipedia => Some(WIKIPEDIA_POLL_SECS),
        SourceId::Fixtures | SourceId::Acled => None,
    }
}

/// Failure-retry policy for a source. The slow sources (UCDP, city crime,
/// Wikipedia) start at a minute and cap at an hour, so a failing 12–24 h
/// source keeps retrying at most about hourly instead of waiting a whole
/// cycle. Telegram never retries sooner than its own cadence: a sweep fails
/// only when no channel answered (a FLOOD_WAIT storm or a stalled
/// connection, each of which holds the Telegram lane for up to a per-channel
/// deadline), so it waits 15 min, then 30 min, then hourly — a quick retry
/// would only press MTProto harder. The
/// rest use the GDELT default (30 s first retry, capped at one 15-minute feed
/// interval).
fn backoff_for(source: SourceId) -> sched::Backoff {
    match source {
        SourceId::Ucdp | SourceId::CityCrime | SourceId::Wikipedia => sched::Backoff::new(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(3600),
        ),
        SourceId::Telegram => sched::Backoff::new(
            std::time::Duration::from_secs(TELEGRAM_POLL_SECS),
            std::time::Duration::from_secs(3600),
        ),
        _ => sched::Backoff::default(),
    }
}

/// When a source is first due after the worker starts, live updates resume,
/// or the source is switched on in Settings: immediately, except Bluesky,
/// whose drain would publish a stub window before one cadence has been
/// counted. (A manual "fetch now" deliberately bypasses this: only completed
/// Bluesky windows are published, so an early drain is safe.)
fn first_due(source: SourceId, now: Instant) -> Instant {
    match source {
        SourceId::Bluesky => now + std::time::Duration::from_secs(BLUESKY_POLL_SECS),
        _ => now,
    }
}

/// The scheduling decision for one source, as a pure function of an
/// injected clock reading: given the cycle that just finished at `now`,
/// when is the source next due?
///
/// - Success: one nominal `cadence` later, and the backoff resets.
/// - Failure: the backoff's retry delay (which honors a server
///   `Retry-After`), and the backoff advances. The first exponential retry
///   comes well inside a cadence (a server `Retry-After` can be longer, up
///   to the cap); under sustained failure the delay grows to the cap, which
///   with jitter stays below the 12–24 h cadences but can exceed a 5–60
///   minute one.
///
/// `backoff` carries the consecutive-failure count; each source owns its
/// own, so one failing source never changes another's schedule. The wait
/// is floored at [`sched::MIN_REQUEST_INTERVAL`] so a zero `Retry-After`
/// cannot leave a source permanently due: the worker would otherwise keep
/// starting cycles that only wait inside the source's rate limiter.
fn next_due(
    now: Instant,
    outcome: Result<(), &SourceError>,
    cadence: std::time::Duration,
    backoff: &mut sched::Backoff,
    jitter01: f64,
) -> Instant {
    let wait = match outcome {
        Ok(()) => {
            backoff.reset();
            cadence
        }
        Err(e) => backoff.after_error(e, jitter01),
    };
    now + wait.max(sched::MIN_REQUEST_INTERVAL)
}

/// The server-imposed floor a finished cycle leaves behind: when the error
/// that drove [`next_due`] was a `RateLimited` with a `Retry-After`, the
/// source may not be asked again before `finished + retry_after` (bounded by
/// `due`, which already applies the backoff's cap). `None` after a success
/// or any other error, so a cycle that runs always clears an older floor.
///
/// Unlike the exponential backoff, this floor survives "Fetch now", a pause
/// and resume, and switching the source off and on: those reset *our*
/// politeness schedule, but the server's instruction still stands.
fn server_floor(
    finished: Instant,
    outcome: Result<(), &SourceError>,
    due: Instant,
) -> Option<Instant> {
    match outcome {
        Err(SourceError::RateLimited {
            retry_after_secs: Some(secs),
        }) => Some(finished + std::time::Duration::from_secs(*secs).min(due - finished)),
        _ => None,
    }
}

/// Schedule a "fetch promptly" request (Fetch now, live updates resumed, a
/// source switched back on) for one source: at `earliest`, unless the
/// server's last `Retry-After` (`hold`, from [`server_floor`]) still holds it
/// back. When it does, the status is degraded and says so, and the real next
/// attempt goes in `next_attempt_epoch_s` (the UI's live countdown) instead
/// of a "fetching…" line that would not come true. The detail carries no
/// number of its own, so it cannot go stale beside that countdown. Returns
/// whether the source is held back.
fn fetch_promptly(
    now: Instant,
    earliest: Instant,
    hold: Option<Instant>,
    next: &mut Instant,
    status: &mut SourceStatus,
) -> bool {
    match hold.filter(|h| *h > earliest) {
        Some(h) => {
            *next = h;
            let wait = h - now;
            status.degraded = true;
            status.detail = "rate-limited by the server — waiting out its Retry-After".into();
            status.next_attempt_epoch_s =
                Some((Utc::now() + ChronoDuration::from_std(wait).unwrap_or_default()).timestamp());
            true
        }
        None => {
            *next = earliest;
            false
        }
    }
}

pub enum IngestMsg {
    /// One normalized batch to ingest (`origin` names the source for the UI),
    /// plus the coverage windows to record in the ledger.
    Loaded {
        events: Vec<GeoTemporalEvent>,
        failures: Vec<IngestFailure>,
        coverage: Vec<storage::CoverageWindow>,
        origin: &'static str,
    },
    /// Updated live-source status.
    Status(SourceStatus),
    /// Fatal worker initialization failure.
    Failed(String),
}

/// Commands from the UI to the worker.
enum Ctl {
    SetOnline(bool),
    FetchNow,
    /// Turn one source's scheduled polling on or off (Settings screen).
    SetSourceEnabled(SourceId, bool),
}

/// UI-side handle to the worker. Dropping it stops the worker.
pub struct IngestHandle {
    ctl: tokio_mpsc::UnboundedSender<Ctl>,
}

impl IngestHandle {
    pub fn set_online(&self, on: bool) {
        let _ = self.ctl.send(Ctl::SetOnline(on));
    }

    pub fn fetch_now(&self) {
        let _ = self.ctl.send(Ctl::FetchNow);
    }

    /// Switch one source's scheduled polling on or off. Takes effect on the
    /// worker's next loop turn; an in-flight fetch is allowed to finish
    /// rather than being cancelled mid-request.
    pub fn set_source_enabled(&self, source: SourceId, on: bool) {
        let _ = self.ctl.send(Ctl::SetSourceEnabled(source, on));
    }
}

/// What one cycle of one source hands back to the worker loop.
///
/// A cycle future ([`live_cycle`], [`gdelt_cycle`]) builds this without
/// touching any worker state, so a source's backoff, schedule, `Retry-After`
/// floor and status change only when its own report is applied
/// ([`Lane::finish`]) — never from another source's completion.
struct CycleReport {
    /// When the request went out (after the source's rate limiter).
    started: DateTime<Utc>,
    /// The wait until the next cycle after a success: the nominal cadence,
    /// or for GDELT the time to the next feed slot.
    cadence: std::time::Duration,
    /// The failure that degrades the source and drives its backoff; `None`
    /// for a full or partial success.
    error: Option<SourceError>,
    /// The status line: counts (with any `partial:` suffix) or the error.
    detail: String,
    /// A success that left part of a multi-request source unread.
    partial: bool,
    events: Vec<GeoTemporalEvent>,
    failures: Vec<IngestFailure>,
    coverage: Vec<storage::CoverageWindow>,
}

/// One cycle of one source, borrowed from the worker's locals.
type Cycle<'a> = Pin<Box<dyn Future<Output = CycleReport> + 'a>>;
/// Builds a source's next [`Cycle`]. `None` in a [`Lane`] when the source is
/// not built, failed to start, or lacks its credentials.
type Starter<'a> = Box<dyn Fn() -> Cycle<'a> + 'a>;

/// One source's slot in the worker: its switches, schedule, backoff, status,
/// and the one cycle it may have in flight.
///
/// `inflight` being an `Option` is what bounds a source to a single fetch at
/// a time: a lane is started only while it is `None`, and only its own
/// completion clears it.
struct Lane<'a> {
    id: SourceId,
    /// The `origin` this source's batches and log lines carry.
    origin: &'static str,
    start: Option<Starter<'a>>,
    /// Publish this source's status on pause/resume even when it cannot run,
    /// so a built-but-unconfigured source still has a line in Settings.
    listed: bool,
    /// The Settings switch. The UI replays its saved state at startup, so
    /// the default (on) only stands until then.
    enabled: bool,
    status: SourceStatus,
    backoff: sched::Backoff,
    next: Instant,
    /// The server's last `Retry-After` floor ([`server_floor`]): kept across
    /// Fetch now, pause/resume and the Settings switch, which reset only the
    /// backoff.
    hold: Option<Instant>,
    inflight: Option<Cycle<'a>>,
}

impl<'a> Lane<'a> {
    fn new(
        id: SourceId,
        name: &'static str,
        origin: &'static str,
        listed: bool,
        start: Option<Starter<'a>>,
        now: Instant,
    ) -> Self {
        Self {
            id,
            origin,
            start,
            listed,
            enabled: true,
            status: SourceStatus::offline(id, name),
            backoff: backoff_for(id),
            next: first_due(id, now),
            hold: None,
            inflight: None,
        }
    }

    fn available(&self) -> bool {
        self.start.is_some()
    }

    /// Live updates are on, the source is switched on, and it can run.
    fn active(&self, online: bool) -> bool {
        online && self.enabled && self.available()
    }

    /// When this lane should next start a cycle, if it may start one at all:
    /// active and with nothing in flight.
    fn due_at(&self, online: bool) -> Option<Instant> {
        (self.active(online) && self.inflight.is_none()).then_some(self.next)
    }

    fn begin(&mut self) {
        debug_assert!(self.inflight.is_none(), "{:?} already in flight", self.id);
        if let Some(start) = &self.start {
            self.inflight = Some(start());
        }
    }

    fn publish(&self, tx: &mpsc::Sender<IngestMsg>) {
        let _ = tx.send(IngestMsg::Status(self.status.clone()));
    }

    /// Apply this source's finished cycle: hand its batch to the UI, then
    /// (when the source is still `active`) reschedule it from
    /// [`next_due`] and publish the new status.
    ///
    /// A cycle that finishes after live updates were paused or the source was
    /// switched off still delivers its batch — the data is real, and some
    /// sources have already advanced their own bookkeeping (Telegram's
    /// high-water marks, a drained Bluesky window), so dropping it would lose
    /// it. Its schedule, backoff and status line stay as the pause or switch
    /// left them; only the attempt times and a server `Retry-After` are kept.
    fn finish(
        &mut self,
        report: CycleReport,
        active: bool,
        tx: &mpsc::Sender<IngestMsg>,
        wake: &impl Fn(),
    ) {
        let CycleReport {
            started,
            cadence,
            error,
            detail,
            partial,
            events,
            failures,
            coverage,
        } = report;
        let records = events.len();
        let gdelt = self.id == SourceId::Gdelt;
        let origin = self.origin;
        self.status.last_attempt_epoch_s = Some(started.timestamp());
        if error.is_none() {
            self.status.last_success_epoch_s = Some(started.timestamp());
            // `detail` last, so a partial cycle ends the line with
            // "partial: ..." (scripts/live-report.ps1).
            if gdelt {
                tracing::info!(records, detail = %detail, "gdelt cycle ok");
            } else {
                tracing::info!(records, origin, detail = %detail, "live cycle ok");
            }
        }
        if !events.is_empty() || !failures.is_empty() || !coverage.is_empty() {
            let _ = tx.send(IngestMsg::Loaded {
                events,
                failures,
                coverage,
                origin,
            });
        }

        let finished = Instant::now();
        let outcome = error.as_ref().map_or(Ok(()), Err);
        if active {
            let due = next_due(finished, outcome, cadence, &mut self.backoff, jitter01());
            self.hold = server_floor(finished, outcome, due);
            self.next = due;
            let delay = due - finished;
            if let Some(e) = &error {
                let (retry_in_s, attempt) = (delay.as_secs(), self.backoff.attempt());
                if gdelt {
                    tracing::warn!(
                        retry_in_s,
                        attempt,
                        detail = %detail,
                        "gdelt fetch failed; degraded, showing cached data"
                    );
                } else {
                    tracing::warn!(
                        retry_in_s,
                        attempt,
                        origin,
                        error = %e,
                        "live fetch failed; degraded, showing cached data"
                    );
                }
            }
            self.status.degraded = error.is_some();
            self.status.partial = partial;
            self.status.detail = detail;
            self.status.next_attempt_epoch_s = Some(
                (Utc::now() + ChronoDuration::from_std(delay).unwrap_or_default()).timestamp(),
            );
        } else {
            // The server's instruction stands whatever our own switches say;
            // a probe backoff bounds it exactly as an active cycle would,
            // without advancing the real one.
            let mut probe = self.backoff.clone();
            let due = next_due(finished, outcome, cadence, &mut probe, 0.0);
            self.hold = server_floor(finished, outcome, due);
            if let Some(e) = &error {
                if gdelt {
                    tracing::warn!(
                        detail = %detail,
                        "gdelt fetch failed while paused or switched off; not rescheduled"
                    );
                } else {
                    tracing::warn!(
                        origin,
                        error = %e,
                        "live fetch failed while paused or switched off; not rescheduled"
                    );
                }
            }
        }
        self.publish(tx);
        wake();
    }
}

/// Build a [`Starter`] for a single-feed live source: each cycle asks for the
/// `lookback` before the moment it starts.
fn live_starter<'a, S: SignalSource>(
    src: &'a S,
    limiter: &'a sched::Limiter,
    poll_secs: u64,
    lookback: ChronoDuration,
    shortfall: fn(&S) -> Option<String>,
) -> Starter<'a> {
    Box::new(move || -> Cycle<'a> {
        let now = Utc::now();
        let window = TimeWindow::new(now - lookback, now);
        Box::pin(live_cycle(src, window, poll_secs, limiter, shortfall))
    })
}

/// Unwrap a feature-gated source's constructor, logging an init failure
/// (scripts/live-report.ps1 reads "<what> source init failed").
fn init<S>(what: &str, made: Result<Option<S>, SourceError>) -> Option<S> {
    made.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "{what} source init failed; continuing without it");
        None
    })
}

/// Spawn the ingest worker. Results arrive on the returned channel; `wake`
/// (a repaint request) fires after every message so the UI polls promptly.
/// The returned handle controls online mode and stops the worker when dropped.
pub fn spawn(wake: impl Fn() + Send + 'static) -> (mpsc::Receiver<IngestMsg>, IngestHandle) {
    let (tx_res, rx_res) = mpsc::channel();
    let (tx_ctl, rx_ctl) = tokio_mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("ingest".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx_res.send(IngestMsg::Failed(format!("tokio runtime: {e}")));
                    wake();
                    return;
                }
            };
            runtime.block_on(worker(tx_res, rx_ctl, wake));
        })
        .expect("spawn ingest thread");
    (rx_res, IngestHandle { ctl: tx_ctl })
}

/// Build every source and its lane, then run the loop until the handle drops.
async fn worker(
    tx: mpsc::Sender<IngestMsg>,
    rx_ctl: tokio_mpsc::UnboundedReceiver<Ctl>,
    wake: impl Fn(),
) {
    // Endpoint env overrides let tests/mocks point the loop at a local server
    // (and reproduce the network-down path deterministically).
    let gdelt = GdeltSource::new().ok().map(|mut g| {
        if let Ok(doc) = std::env::var("LES_GDELT_DOC_ENDPOINT") {
            g = g.with_endpoint(doc);
        }
        if let Ok(events) = std::env::var("LES_GDELT_EVENTS_URL") {
            g = g.with_events_url(events);
        }
        g
    });
    // NOAA and IODA (keyless): an alerts now-snapshot and near-real-time
    // outages. Bluesky (keyless): its socket is started and stopped by
    // `sync_stream`; cycles only drain what it counted. Telegram and UCDP are
    // credential-gated; city crime and Wikipedia are keyless.
    let noaa_src = init("noaa", noaa::make());
    let ioda_src = init("ioda", ioda::make());
    let bluesky_src = init("bluesky", bluesky::make());
    let telegram_src = init("telegram", telegram::make());
    let ucdp_src = init("ucdp", ucdp::make());
    let crime_src = init("city crime", crime::make());
    let wikipedia_src = init("wikipedia", wikipedia::make());

    // One limiter per source: a source's requests are spaced from each
    // other, never from another source's.
    let limiters: [sched::Limiter; 8] = std::array::from_fn(|_| sched::request_limiter());
    let [
        gdelt_limiter,
        noaa_limiter,
        ioda_limiter,
        bluesky_limiter,
        telegram_limiter,
        ucdp_limiter,
        crime_limiter,
        wikipedia_limiter,
    ] = &limiters;

    let now = Instant::now();
    let mut lanes = vec![
        Lane::new(
            SourceId::Gdelt,
            "GDELT",
            "gdelt",
            true,
            gdelt.as_ref().map(|g| -> Starter<'_> {
                Box::new(move || -> Cycle<'_> { Box::pin(gdelt_cycle(g, gdelt_limiter)) })
            }),
            now,
        ),
        // The alerts feed is a now-snapshot; the window is nominal.
        Lane::new(
            SourceId::Noaa,
            "NOAA",
            "noaa",
            false,
            noaa_src.as_ref().map(|s| {
                live_starter(
                    s,
                    noaa_limiter,
                    NOAA_POLL_SECS,
                    ChronoDuration::hours(1),
                    |_| None,
                )
            }),
            now,
        ),
        Lane::new(
            SourceId::Ioda,
            "IODA",
            "ioda",
            false,
            ioda_src.as_ref().map(|s| {
                live_starter(
                    s,
                    ioda_limiter,
                    IODA_POLL_SECS,
                    ChronoDuration::hours(IODA_LOOKBACK_HOURS),
                    |_| None,
                )
            }),
            now,
        ),
        // Nominal window: draining a stream has no addressable past; the
        // accumulator holds everything since the last drain. Nothing is
        // counted while the source is off.
        Lane::new(
            SourceId::Bluesky,
            "Bluesky",
            "bluesky",
            false,
            bluesky_src.as_ref().map(|s| {
                live_starter(
                    s,
                    bluesky_limiter,
                    BLUESKY_POLL_SECS,
                    ChronoDuration::seconds(BLUESKY_POLL_SECS as i64),
                    |_| None,
                )
            }),
            now,
        ),
        // Nominal window: each channel's own high-water mark bounds the
        // sweep to new messages.
        Lane::new(
            SourceId::Telegram,
            "Telegram",
            "telegram",
            false,
            telegram_src.as_ref().map(|s| {
                live_starter(
                    s,
                    telegram_limiter,
                    TELEGRAM_POLL_SECS,
                    ChronoDuration::seconds(TELEGRAM_POLL_SECS as i64),
                    telegram::shortfall,
                )
            }),
            now,
        ),
        Lane::new(
            SourceId::Ucdp,
            "UCDP",
            "ucdp",
            ucdp::BUILT,
            ucdp_src.as_ref().map(|s| {
                live_starter(
                    s,
                    ucdp_limiter,
                    UCDP_POLL_SECS,
                    ChronoDuration::days(UCDP_LOOKBACK_DAYS),
                    |_| None,
                )
            }),
            now,
        ),
        Lane::new(
            SourceId::CityCrime,
            "City crime",
            "crime",
            crime::BUILT,
            crime_src.as_ref().map(|s| {
                live_starter(
                    s,
                    crime_limiter,
                    CRIME_POLL_SECS,
                    ChronoDuration::days(CRIME_LOOKBACK_DAYS),
                    crime::shortfall,
                )
            }),
            now,
        ),
        Lane::new(
            SourceId::Wikipedia,
            "Wikipedia current events",
            "wikipedia",
            wikipedia::BUILT,
            wikipedia_src.as_ref().map(|s| {
                live_starter(
                    s,
                    wikipedia_limiter,
                    WIKIPEDIA_POLL_SECS,
                    ChronoDuration::days(WIKIPEDIA_LOOKBACK_DAYS),
                    wikipedia::shortfall,
                )
            }),
            now,
        ),
    ];

    // A built source missing its setup says so, rather than reading as merely
    // paused. Logged so scripts/live-report.ps1 can say "off", not "never ran".
    for lane in &mut lanes {
        let note = match lane.id {
            SourceId::Telegram if telegram::BUILT => {
                "off — needs a one-time terminal sign-in (README \"Telegram\")"
            }
            SourceId::Ucdp if ucdp::BUILT => "off — add a UCDP token in Settings → Set up keys",
            _ => continue,
        };
        if lane.available() {
            continue;
        }
        lane.status.detail = note.into();
        tracing::info!(origin = lane.origin, reason = %lane.status.detail, "live source off");
        lane.publish(&tx);
        wake();
    }

    run_lanes(lanes, rx_ctl, bluesky_src.as_ref(), &tx, &wake).await;
}

/// The next finished cycle among the lanes, as `(lane index, report)`.
/// Pending while nothing is in flight; the loop's other arms wake it.
async fn next_finished(lanes: &mut [Lane<'_>]) -> (usize, CycleReport) {
    std::future::poll_fn(|cx| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            if let Some(cycle) = lane.inflight.as_mut()
                && let Poll::Ready(report) = cycle.as_mut().poll(cx)
            {
                lane.inflight = None;
                return Poll::Ready((i, report));
            }
        }
        Poll::Pending
    })
    .await
}

/// What woke one turn of [`run_lanes`].
enum Turn {
    Control(Option<Ctl>),
    Finished(usize, CycleReport),
    Due,
}

/// The worker loop: every source's cycle runs as its own future on this one
/// current-thread runtime, so a slow or stalled source holds only its own
/// lane. Each turn handles one control message, one finished cycle, or the
/// start of every lane that has come due.
///
/// - **One fetch per source.** A lane starts only when it has nothing in
///   flight ([`Lane::due_at`]); Fetch now, resume or a switch turned back on
///   while a cycle is in flight wait for that cycle rather than adding one.
/// - **Pause and switch-off let in-flight cycles finish** (see
///   [`Lane::finish`]): no new cycle starts, and what finishes is delivered
///   without being rescheduled. Cancelling instead would be unsafe for
///   Telegram, whose sweep loses `ChannelSweep::finish` mid-channel and then
///   counts the same messages twice (docs/ENGINEERING_NOTES.md).
/// - **Shutdown drops whatever is in flight**: returning drops the lanes and
///   their futures, which closes their requests. Nothing is awaited, so a
///   45 s GDELT request cannot hold the exit.
async fn run_lanes(
    mut lanes: Vec<Lane<'_>>,
    mut rx_ctl: tokio_mpsc::UnboundedReceiver<Ctl>,
    bluesky: Option<&bluesky::BlueskySource>,
    tx: &mpsc::Sender<IngestMsg>,
    wake: &impl Fn(),
) {
    let mut online = false;
    loop {
        let due_at = lanes.iter().filter_map(|l| l.due_at(online)).min();
        // `biased;` polls the arms top to bottom, so a queued control message
        // (pause, a source switched off, shutdown) always wins over a finished
        // or due cycle, and several queued messages are each handled on
        // successive turns before any cycle starts. With every cycle running
        // in its own lane, a control message never waits on a fetch at all.
        // Finished cycles come before due ones so a lane is rescheduled before
        // the loop decides what to start. `the_control_arm_is_polled_first`
        // guards this order.
        let turn = tokio::select! {
            biased;
            ctl = rx_ctl.recv() => Turn::Control(ctl),
            (i, report) = next_finished(&mut lanes) => Turn::Finished(i, report),
            () = sleep_until(due_at.unwrap_or_else(Instant::now)), if due_at.is_some() => Turn::Due,
        };
        match turn {
            Turn::Control(None) => break, // handle dropped → shut down
            Turn::Control(Some(ctl)) => {
                control(ctl, &mut lanes, &mut online, bluesky, tx, wake).await;
            }
            Turn::Finished(i, report) => {
                let active = lanes[i].active(online);
                lanes[i].finish(report, active, tx, wake);
            }
            Turn::Due => {
                let now = Instant::now();
                for lane in &mut lanes {
                    if lane.due_at(online).is_some_and(|at| at <= now) {
                        lane.begin();
                    }
                }
            }
        }
    }
}

/// Handle one control message from the UI.
async fn control(
    ctl: Ctl,
    lanes: &mut [Lane<'_>],
    online: &mut bool,
    bluesky: Option<&bluesky::BlueskySource>,
    tx: &mpsc::Sender<IngestMsg>,
    wake: &impl Fn(),
) {
    match ctl {
        Ctl::SetOnline(on) => {
            *online = on;
            let now = Instant::now();
            for lane in lanes.iter_mut() {
                // A source switched off in Settings stays off when live
                // updates resume — the global toggle does not override the
                // per-source one.
                lane.status.online = lane.active(on);
                if on {
                    if !lane.enabled {
                        // Say so rather than inherit a stale "paused" line.
                        lane.status.detail = "off — switched off in Settings".into();
                        lane.status.next_attempt_epoch_s = None;
                    } else if lane.available() {
                        lane.status.detail = if lane.id == SourceId::Bluesky {
                            // Counting resumes immediately, but a drain now
                            // would publish a stub window; wait one cadence.
                            "online — counting…".into()
                        } else {
                            "online — fetching…".into()
                        };
                        lane.status.partial = false;
                        // Fetch promptly — except where a server's
                        // `Retry-After` still stands (pausing reset only the
                        // backoff), or a cycle still in flight will
                        // reschedule the lane when it finishes.
                        if lane.inflight.is_none() {
                            fetch_promptly(
                                now,
                                first_due(lane.id, now),
                                lane.hold,
                                &mut lane.next,
                                &mut lane.status,
                            );
                        }
                    }
                } else {
                    lane.backoff.reset();
                    lane.status.degraded = false;
                    lane.status.partial = false;
                    lane.status.detail = "live updates paused — cached real data only".into();
                    lane.status.next_attempt_epoch_s = None;
                }
            }
            // Pausing live updates closes the firehose rather than leaving it
            // counting into an accumulator nobody drains.
            let bluesky_on = lanes.iter().any(|l| l.id == SourceId::Bluesky && l.enabled);
            sync_stream(bluesky, on && bluesky_on).await;
            for lane in lanes.iter().filter(|l| l.listed || l.available()) {
                lane.publish(tx);
            }
            wake();
        }
        Ctl::FetchNow => {
            if !*online {
                return;
            }
            // Fetch now resets nothing the server asked for: a source still
            // under its `Retry-After` waits it out and says so, rather than
            // being re-hit. A source already fetching is not asked twice.
            // Bluesky drains early here: only completed windows are
            // published, so nothing is half-counted.
            let now = Instant::now();
            let mut held = false;
            for lane in lanes.iter_mut() {
                if lane.active(true)
                    && lane.inflight.is_none()
                    && fetch_promptly(now, now, lane.hold, &mut lane.next, &mut lane.status)
                {
                    held = true;
                    lane.publish(tx);
                }
            }
            if held {
                wake();
            }
        }
        // The desktop never schedules fixtures or ACLED, so there is nothing
        // to switch. ACLED stays a worker-only source (services/workers
        // `acled-live`).
        Ctl::SetSourceEnabled(SourceId::Fixtures | SourceId::Acled, _) => {}
        Ctl::SetSourceEnabled(source, on) => {
            let Some(lane) = lanes.iter_mut().find(|l| l.id == source) else {
                return;
            };
            if lane.enabled == on {
                return;
            }
            lane.enabled = on;
            lane.status.enabled = on;
            lane.status.online = lane.active(*online);
            lane.status.degraded = false;
            lane.status.partial = false;
            if !on {
                lane.status.detail = "off — switched off in Settings".into();
                lane.status.next_attempt_epoch_s = None;
            } else if lane.status.online {
                lane.status.detail = "online — fetching…".into();
                // Bluesky counts continuously; a drain now would publish a
                // stub window, so it waits one cadence exactly as the
                // resume-from-paused path does. A standing server
                // `Retry-After` still applies, and a cycle still in flight
                // reschedules the lane itself.
                if lane.inflight.is_none() {
                    let now = Instant::now();
                    fetch_promptly(
                        now,
                        first_due(source, now),
                        lane.hold,
                        &mut lane.next,
                        &mut lane.status,
                    );
                }
            } else {
                lane.status.detail = "on — waiting for live updates".into();
                lane.status.next_attempt_epoch_s = None;
            }
            lane.publish(tx);
            if source == SourceId::Bluesky {
                // Switching Bluesky off closes the socket, so "off" stops the
                // counting, not just the draining.
                sync_stream(bluesky, on && *online).await;
            }
            wake();
        }
    }
}

/// Bring the Bluesky socket in line with the switches: it runs exactly when
/// live updates are on *and* the source is enabled in Settings, and is closed
/// otherwise.
///
/// `start_stream` is idempotent and `stop_stream` returns only once the task
/// is gone, so this can be called on every switch change without tracking
/// whether the socket is already in the wanted state. Stopping also discards
/// the partly-counted window, so nothing counted before the switch can be
/// published after it comes back on.
async fn sync_stream(src: Option<&bluesky::BlueskySource>, want_running: bool) {
    let Some(src) = src else { return };
    if want_running {
        src.start_stream();
    } else {
        src.stop_stream().await;
    }
}

/// One cycle of a single-feed live source (NOAA, IODA, Bluesky, Telegram,
/// UCDP, crime, Wikipedia): wait for the source's own limiter, fetch
/// `window`, normalize. GDELT has its own multi-leg cycle ([`gdelt_cycle`]).
/// `shortfall` reads what a multi-request source (crime cities, Wikipedia
/// days, Telegram channels) left unread on a successful fetch, so a partial
/// result says so instead of reading as a full one; with one cycle per
/// source in flight, nothing else can overwrite it between the fetch and the
/// read.
async fn live_cycle<S: SignalSource>(
    src: &S,
    window: TimeWindow,
    poll_secs: u64,
    limiter: &sched::Limiter,
    shortfall: fn(&S) -> Option<String>,
) -> CycleReport {
    limiter.until_ready().await;
    let started = Utc::now();
    let cadence = std::time::Duration::from_secs(poll_secs);
    match src.fetch(window, &SourceFilters::default()).await {
        Ok(raws) => {
            let (events, failures) = storage::partition_normalized(src, &raws);
            let partial = shortfall(src);
            CycleReport {
                started,
                cadence,
                error: None,
                detail: cycle_detail(events.len(), record_noun(src.id()), partial.as_deref()),
                partial: partial.is_some(),
                events,
                failures,
                coverage: Vec::new(),
            }
        }
        Err(e) => CycleReport {
            started,
            cadence,
            detail: format!(
                "degraded — showing cached real data · {}",
                compact_error(&e)
            ),
            error: Some(e),
            partial: false,
            events: Vec::new(),
            failures: Vec::new(),
            coverage: Vec::new(),
        },
    }
}

/// What a cycle's count is of: chatter sources publish aggregate rollups,
/// never posts, so calling them "records" would overstate what arrived.
fn record_noun(id: SourceId) -> &'static str {
    match id {
        SourceId::Bluesky | SourceId::Telegram => "rollups",
        _ => "records",
    }
}

/// The status line for a successful [`live_cycle`], with GDELT's
/// `partial:` suffix when the source left part of its requests unread.
fn cycle_detail(count: usize, noun: &str, partial: Option<&str>) -> String {
    match partial {
        Some(partial) => format!("online · {count} {noun} this cycle · partial: {partial}"),
        None => format!("online · {count} {noun} this cycle"),
    }
}

/// One GDELT cycle (DOC attention, then the Events dump, then — with
/// `gkg-live` — the GKG dump), as a [`CycleReport`] whose success cadence is
/// the wait to the feed's next 15-minute slot.
async fn gdelt_cycle(gdelt: &GdeltSource, limiter: &sched::Limiter) -> CycleReport {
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
            failures.push(fetch_failure(
                "doc",
                &e,
                gdelt.doc_query(window, &filters).query,
            ));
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
        Err(e) => {
            failures.push(fetch_failure(
                "events",
                &e,
                source_gdelt::EVENTS_LASTUPDATE_URL.to_owned(),
            ));
            events_err = Some(e);
        }
    }
    // GKG is a supplementary attention leg: a failure here is recorded in
    // `ingest_log` but does not degrade the app — DOC attention and Events
    // still stand on their own.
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
        Err(e) => {
            failures.push(fetch_failure(
                "gkg",
                &e,
                source_gdelt::EVENTS_LASTUPDATE_URL.to_owned(),
            ));
        }
    }

    // On success the "cadence" is the wait to the next feed slot.
    let slot = sched::until_next_slot(
        now.timestamp(),
        sched::FEED_INTERVAL_SECS,
        sched::FEED_LAG_SECS,
    );
    let summary = errors_summary(&doc_err, &events_err);
    let (error, detail, partial) = match (doc_err, events_err) {
        // Only both halves failing degrades the source.
        (Some(doc), Some(ev)) => (
            Some(pick_backoff_error(doc, ev)),
            format!("degraded — showing cached data · {summary}"),
            false,
        ),
        _ if summary.is_empty() => (
            None,
            format!("online · {} records fetched", events.len()),
            false,
        ),
        _ => (
            None,
            format!(
                "online · {} records fetched · partial: {summary}",
                events.len()
            ),
            true,
        ),
    };
    CycleReport {
        started: now,
        cadence: std::time::Duration::from_secs(slot.max(1) as u64),
        error,
        detail,
        partial,
        events,
        failures,
        coverage,
    }
}

/// Record a whole-fetch failure as an [`IngestFailure`] so it reaches
/// `ingest_log`.
///
/// A failure of *one* GDELT half is not `degraded` — the cycle still succeeds
/// on the other half — so without this its only trace is a `partial:` fragment
/// inside a `SourceStatus.detail` that the next cycle overwrites. A malformed
/// DOC query emptied the entire media-attention half of the dashboard for a
/// whole session that way, while the app reported itself online. There is no
/// `RawRecord` to attribute, so the excerpt carries the request instead (the
/// DOC query expression, or the Events pointer URL) — the thing you need to
/// know to reproduce it. Volume is bounded by the scheduler's backoff.
fn fetch_failure(half: &str, err: &SourceError, request: String) -> IngestFailure {
    IngestFailure {
        source: SourceId::Gdelt,
        reason: format!("{half} fetch failed: {err}"),
        raw_excerpt: request,
        occurred_at: Utc::now(),
    }
}

/// Build one coverage-ledger row (docs/ROADMAP.md § M9.1 A4). The desktop's
/// ingest worker does not own storage, so these ride `IngestMsg::Loaded` to
/// the UI thread, which records them.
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

/// Choose which error drives backoff: a `RateLimited` (so its `Retry-After` is
/// honored) wins, otherwise the DOC error.
fn pick_backoff_error(doc_err: SourceError, events_err: SourceError) -> SourceError {
    if !matches!(doc_err, SourceError::RateLimited { .. })
        && matches!(events_err, SourceError::RateLimited { .. })
    {
        events_err
    } else {
        doc_err
    }
}

fn errors_summary(doc_err: &Option<SourceError>, events_err: &Option<SourceError>) -> String {
    let mut parts = Vec::new();
    if let Some(e) = doc_err {
        parts.push(format!("DOC: {}", compact_error(e)));
    }
    if let Some(e) = events_err {
        parts.push(format!("Events: {}", compact_error(e)));
    }
    parts.join("; ")
}

/// Status-line form of a source error: the request URL is dropped, but the
/// cause chain reqwest appends after it (`…: client error (Connect): operation
/// timed out`) is kept, so a 429, a connect/TLS timeout and a total timeout stay
/// distinguishable without opening the database. DOC URLs percent-encode
/// parentheses, so the first `"): "` after the URL ends it.
fn compact_error(error: &SourceError) -> String {
    let text = error.to_string();
    let without_url = match text.split_once(" for url (") {
        Some((summary, rest)) => match rest.split_once("): ") {
            Some((_, cause)) => format!("{summary}: {cause}"),
            None => summary.to_owned(),
        },
        None => text,
    };
    const MAX_CHARS: usize = 180;
    if without_url.chars().count() <= MAX_CHARS {
        without_url
    } else {
        format!(
            "{}…",
            without_url.chars().take(MAX_CHARS).collect::<String>()
        )
    }
}

/// Cheap sub-second jitter in [0, 1) from the wall clock (no `rand` dep needed
/// for politeness jitter).
fn jitter01() -> f64 {
    f64::from(Utc::now().timestamp_subsec_nanos()) / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_error_drops_request_urls() {
        let error = SourceError::Http(
            "error sending request for url (https://example.invalid/private?long=query)".into(),
        );
        let summary = compact_error(&error);
        assert_eq!(summary, "http error: error sending request");
        assert!(!summary.contains("https://"));
    }

    #[test]
    fn compact_error_keeps_the_cause_chain_after_the_url() {
        let error = SourceError::Http(
            "error sending request for url (https://api.gdeltproject.org/api/v2/doc/doc?query=%28protest%29&mode=artlist): client error (Connect): operation timed out".into(),
        );
        let summary = compact_error(&error);
        assert_eq!(
            summary,
            "http error: error sending request: client error (Connect): operation timed out"
        );
        assert!(!summary.contains("https://"));
    }

    #[test]
    fn compact_error_bounds_unstructured_messages() {
        let summary = compact_error(&SourceError::Other("x".repeat(300)));
        assert_eq!(summary.chars().count(), 181);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn a_partial_cycle_says_so_and_chatter_counts_rollups() {
        assert_eq!(
            cycle_detail(12, record_noun(SourceId::CityCrime), None),
            "online · 12 records this cycle"
        );
        assert_eq!(
            cycle_detail(
                9,
                record_noun(SourceId::CityCrime),
                Some("1/4 cities failed")
            ),
            "online · 9 records this cycle · partial: 1/4 cities failed"
        );
        assert_eq!(
            cycle_detail(
                3,
                record_noun(SourceId::Telegram),
                Some("2/8 channels unread")
            ),
            "online · 3 rollups this cycle · partial: 2/8 channels unread"
        );
        assert_eq!(record_noun(SourceId::Bluesky), "rollups");
    }

    // ---- Scheduling under a fake clock -------------------------------------
    //
    // These replace leaving the app running for hours to watch the cadences:
    // the worker starts a lane when `now >= next`, and outside a
    // user's "fetch now" or a pause/resume, `next` comes only from
    // `first_due` and `next_due`, so driving those two with a synthetic clock
    // reproduces the unattended schedule. (GDELT's success cadence is
    // slot-aligned in `gdelt_cycle`; the simulation uses its nominal 15 min.)

    use std::time::Duration;

    const HOUR: u64 = 60 * 60;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn transient() -> SourceError {
        SourceError::Http("connection reset".into())
    }

    const SCHEDULED: [SourceId; 8] = [
        SourceId::Gdelt,
        SourceId::Noaa,
        SourceId::Ioda,
        SourceId::Bluesky,
        SourceId::Telegram,
        SourceId::Ucdp,
        SourceId::CityCrime,
        SourceId::Wikipedia,
    ];

    /// One source's slot in the worker loop: its real cadence, its real
    /// backoff policy, and its next-due instant.
    struct Slot {
        cadence: Duration,
        backoff: sched::Backoff,
        next: Instant,
    }

    impl Slot {
        fn new(source: SourceId, start: Instant) -> Self {
            Self {
                cadence: secs(cadence_secs(source).expect("scheduled source")),
                backoff: backoff_for(source),
                next: first_due(source, start),
            }
        }

        /// What `Lane::due_at` compared with the clock decides.
        fn due(&self, now: Instant) -> bool {
            now >= self.next
        }

        /// A cycle finished at `now` (no jitter: the worst case is tested
        /// separately).
        fn finish(&mut self, now: Instant, outcome: Result<(), &SourceError>) {
            self.next = next_due(now, outcome, self.cadence, &mut self.backoff, 0.0);
        }
    }

    #[test]
    fn cadences_match_the_documented_values() {
        let documented = [
            (SourceId::Gdelt, 15 * 60),
            (SourceId::Noaa, 10 * 60),
            (SourceId::Ioda, 15 * 60),
            (SourceId::Telegram, 15 * 60),
            (SourceId::Wikipedia, HOUR),
            (SourceId::CityCrime, 12 * HOUR),
            (SourceId::Ucdp, 24 * HOUR),
            (SourceId::Bluesky, 5 * 60),
        ];
        for (source, want) in documented {
            assert_eq!(cadence_secs(source), Some(want), "{source:?}");
        }
        assert_eq!(cadence_secs(SourceId::Fixtures), None);
        assert_eq!(cadence_secs(SourceId::Acled), None);
    }

    #[test]
    fn every_source_but_bluesky_is_due_at_start() {
        let t0 = Instant::now();
        for source in SCHEDULED {
            let want = if source == SourceId::Bluesky {
                t0 + secs(5 * 60)
            } else {
                t0
            };
            assert_eq!(first_due(source, t0), want, "{source:?}");
        }
    }

    #[test]
    fn crime_fires_at_start_then_not_again_until_twelve_hours() {
        let t0 = Instant::now();
        let mut crime = Slot::new(SourceId::CityCrime, t0);
        assert!(crime.due(t0), "fires at start");

        crime.finish(t0, Ok(()));
        assert!(!crime.due(t0 + secs(HOUR)));
        assert!(
            !crime.due(t0 + secs(12 * HOUR) - secs(1)),
            "not before 12 h"
        );
        assert!(crime.due(t0 + secs(12 * HOUR)), "again at 12 h");

        let t1 = t0 + secs(12 * HOUR);
        crime.finish(t1, Ok(()));
        assert_eq!(crime.next, t0 + secs(24 * HOUR));
    }

    #[test]
    fn crime_failure_backs_off_and_retries_without_waiting_a_cadence() {
        let t0 = Instant::now();
        let mut crime = Slot::new(SourceId::CityCrime, t0);
        let err = transient();

        crime.finish(t0, Err(&err));
        assert_eq!(crime.next, t0 + secs(60), "first retry after a minute");

        // Sustained failure: exponential, capped at an hour — never the 12 h
        // cadence.
        let mut now = crime.next;
        let mut waits = Vec::new();
        for _ in 0..10 {
            crime.finish(now, Err(&err));
            waits.push(crime.next - now);
            now = crime.next;
        }
        let want: Vec<Duration> = [120, 240, 480, 960, 1920, 3600, 3600, 3600, 3600, 3600]
            .into_iter()
            .map(secs)
            .collect();
        assert_eq!(waits, want);
    }

    #[test]
    fn worst_case_retry_stays_inside_the_slow_cadences() {
        // Full jitter at the cap (1.5 × 1 h) is still far inside UCDP's and
        // crime's cadence. For the 5–60 minute sources only the *first*
        // retry is guaranteed to beat a cadence; asserted below. Telegram is
        // the deliberate exception (it never retries inside its cadence; see
        // `telegram_failure_never_retries_sooner_than_its_cadence`).
        for source in [SourceId::Ucdp, SourceId::CityCrime] {
            let t0 = Instant::now();
            let mut slot = Slot::new(source, t0);
            let err = transient();
            let mut now = t0;
            for _ in 0..40 {
                slot.next = next_due(now, Err(&err), slot.cadence, &mut slot.backoff, 1.0);
                assert!(slot.next - now < slot.cadence, "{source:?}");
                now = slot.next;
            }
        }
        for source in SCHEDULED.into_iter().filter(|s| *s != SourceId::Telegram) {
            let t0 = Instant::now();
            let mut slot = Slot::new(source, t0);
            let next = next_due(t0, Err(&transient()), slot.cadence, &mut slot.backoff, 1.0);
            assert!(next - t0 < slot.cadence, "{source:?} first retry");
        }
    }

    #[test]
    fn telegram_failure_never_retries_sooner_than_its_cadence() {
        // A Telegram sweep fails only when no channel answered (a flood wait
        // or a stalled connection); a quick retry would press MTProto and
        // hold the Telegram lane again, so it waits at least a cadence.
        let t0 = Instant::now();
        let mut tg = Slot::new(SourceId::Telegram, t0);
        let err = transient();
        let mut now = t0;
        let mut waits = Vec::new();
        for _ in 0..5 {
            tg.finish(now, Err(&err));
            waits.push(tg.next - now);
            now = tg.next;
        }
        let want: Vec<Duration> = [900, 1800, HOUR, HOUR, HOUR]
            .into_iter()
            .map(secs)
            .collect();
        assert_eq!(waits, want);
        assert!(waits.iter().all(|w| *w >= tg.cadence));
    }

    /// A stand-in multi-request source whose fetch outcome is fixed.
    struct FakeSource {
        fail: bool,
    }

    impl SignalSource for FakeSource {
        fn id(&self) -> SourceId {
            SourceId::CityCrime
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<core_types::RawRecord>, SourceError> {
            if self.fail {
                Err(transient())
            } else {
                Ok(Vec::new())
            }
        }
        fn normalize(
            &self,
            _: &core_types::RawRecord,
        ) -> Result<Vec<GeoTemporalEvent>, core_types::NormalizeError> {
            unreachable!("the fake returns no records")
        }
    }

    /// Run one `live_cycle` of `src` with `shortfall`, apply it to an
    /// active lane as the worker does, and return the status it published.
    fn run_live_cycle(
        src: &FakeSource,
        shortfall: fn(&FakeSource) -> Option<String>,
    ) -> SourceStatus {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let (tx, rx) = mpsc::channel();
        let mut lane = Lane::new(
            SourceId::CityCrime,
            "City crime",
            "crime",
            true,
            None,
            Instant::now(),
        );
        let report = rt.block_on(async {
            let now = Utc::now();
            let window = TimeWindow::new(now - ChronoDuration::hours(1), now);
            live_cycle(
                src,
                window,
                CRIME_POLL_SECS,
                &sched::request_limiter(),
                shortfall,
            )
            .await
        });
        lane.finish(report, true, &tx, &|| {});
        let published = rx
            .try_iter()
            .find_map(|m| match m {
                IngestMsg::Status(s) => Some(s),
                _ => None,
            })
            .expect("a status message");
        assert_eq!(published.detail, lane.status.detail);
        assert_eq!(published.partial, lane.status.partial);
        published
    }

    #[test]
    fn live_cycle_marks_a_shortfall_partial_and_names_it() {
        let ok = FakeSource { fail: false };

        let full = run_live_cycle(&ok, |_| None);
        assert!(!full.degraded && !full.partial);
        assert_eq!(full.detail, "online · 0 records this cycle");

        let partial = run_live_cycle(&ok, |_| Some("1/4 cities failed".into()));
        assert!(!partial.degraded);
        assert!(partial.partial);
        assert_eq!(
            partial.detail,
            "online · 0 records this cycle · partial: 1/4 cities failed"
        );

        // A failed fetch is degraded, never partial, whatever the hook says.
        let failed = run_live_cycle(&FakeSource { fail: true }, |_| {
            Some("1/4 cities failed".into())
        });
        assert!(failed.degraded);
        assert!(!failed.partial);
        assert!(failed.detail.starts_with("degraded"), "{}", failed.detail);
    }

    #[test]
    fn success_resets_backoff() {
        let t0 = Instant::now();
        let mut crime = Slot::new(SourceId::CityCrime, t0);
        let err = transient();
        let mut now = t0;
        for _ in 0..4 {
            crime.finish(now, Err(&err));
            now = crime.next;
        }
        assert_eq!(crime.backoff.attempt(), 4);

        crime.finish(now, Ok(()));
        assert_eq!(crime.backoff.attempt(), 0);
        assert_eq!(crime.next, now + secs(12 * HOUR), "back on the cadence");

        let later = crime.next;
        crime.finish(later, Err(&err));
        assert_eq!(crime.next, later + secs(60), "first-retry delay again");
    }

    #[test]
    fn server_retry_after_is_honored_and_zero_cannot_spin() {
        let t0 = Instant::now();
        let mut slot = Slot::new(SourceId::Noaa, t0);
        let wait = SourceError::RateLimited {
            retry_after_secs: Some(120),
        };
        slot.finish(t0, Err(&wait));
        assert_eq!(slot.next, t0 + secs(120));

        let now_please = SourceError::RateLimited {
            retry_after_secs: Some(0),
        };
        slot.finish(t0, Err(&now_please));
        assert_eq!(slot.next, t0 + sched::MIN_REQUEST_INTERVAL);
        assert!(
            !slot.due(t0),
            "a zero Retry-After never leaves a source permanently due"
        );
    }

    #[test]
    fn only_a_server_retry_after_leaves_a_floor() {
        let t0 = Instant::now();
        let mut slot = Slot::new(SourceId::Noaa, t0);
        let wait = SourceError::RateLimited {
            retry_after_secs: Some(120),
        };
        slot.finish(t0, Err(&wait));
        assert_eq!(
            server_floor(t0, Err(&wait), slot.next),
            Some(t0 + secs(120))
        );

        // Bounded by `due`, which already applies the backoff's 15 min cap.
        let huge = SourceError::RateLimited {
            retry_after_secs: Some(10 * HOUR),
        };
        slot.finish(t0, Err(&huge));
        assert_eq!(
            server_floor(t0, Err(&huge), slot.next),
            Some(t0 + secs(15 * 60))
        );

        let no_header = SourceError::RateLimited {
            retry_after_secs: None,
        };
        for outcome in [Ok(()), Err(&transient()), Err(&no_header)] {
            assert_eq!(server_floor(t0, outcome, t0 + secs(60)), None);
        }
    }

    #[test]
    fn fetch_now_and_resume_wait_out_a_standing_retry_after() {
        let t0 = Instant::now();
        let mut slot = Slot::new(SourceId::Ioda, t0);
        let wait = SourceError::RateLimited {
            retry_after_secs: Some(600),
        };
        slot.finish(t0, Err(&wait));
        let hold = server_floor(t0, Err(&wait), slot.next);

        // Pause resets the backoff; the server's instruction survives it.
        slot.backoff.reset();
        let mut status = SourceStatus::offline(SourceId::Ioda, "IODA");
        status.detail = "online — fetching…".into();
        let now = t0 + secs(60);
        let mut next = now;
        assert!(fetch_promptly(now, now, hold, &mut next, &mut status));
        assert_eq!(next, t0 + secs(600), "not re-hit before Retry-After");
        assert_eq!(
            status.detail,
            "rate-limited by the server — waiting out its Retry-After"
        );
        assert!(status.degraded, "a held source is not shown as healthy");
        assert!(status.next_attempt_epoch_s.is_some());

        // Once it has passed, "fetch promptly" means now again.
        let later = t0 + secs(601);
        let mut status = SourceStatus::offline(SourceId::Ioda, "IODA");
        status.detail = "online — fetching…".into();
        assert!(!fetch_promptly(later, later, hold, &mut next, &mut status));
        assert_eq!(next, later);
        assert_eq!(status.detail, "online — fetching…");

        // Bluesky's resume already waits a cadence; a shorter hold is moot.
        let bluesky_resume = first_due(SourceId::Bluesky, now);
        assert!(!fetch_promptly(
            now,
            bluesky_resume,
            Some(now + secs(120)),
            &mut next,
            &mut status
        ));
        assert_eq!(next, bluesky_resume);

        // No floor at all: due immediately.
        assert!(!fetch_promptly(now, now, None, &mut next, &mut status));
        assert_eq!(next, now);
    }

    #[test]
    fn a_failing_source_never_starves_the_others() {
        // 48 simulated hours of a *serialized* loop, the worst case the
        // schedule must survive: since each source got its own lane, fetches
        // overlap and the real loop only does better (the concurrent loop
        // itself is driven by `a_stuck_source_does_not_delay_another_due_source`).
        // GDELT fails every cycle with `Retry-After: 0` — the hottest a source
        // can run — and is served first whenever it is due. The other due
        // sources are picked in declaration order and, to show no source
        // relies on its place, in the reverse order too. Every fetch occupies
        // the loop for `COST`.
        for last_declared_first in [false, true] {
            starvation_run(last_declared_first);
        }
    }

    fn starvation_run(last_declared_first: bool) {
        const COST: Duration = Duration::from_secs(2);
        let bad = 0;
        assert_eq!(SCHEDULED[bad], SourceId::Gdelt);
        let err = SourceError::RateLimited {
            retry_after_secs: Some(0),
        };

        let t0 = Instant::now();
        let end = t0 + secs(48 * HOUR);
        let mut slots: Vec<Slot> = SCHEDULED.iter().map(|&s| Slot::new(s, t0)).collect();
        let mut fired: Vec<Vec<Instant>> = vec![Vec::new(); slots.len()];
        let mut now = t0;
        while now < end {
            let pick = if slots[bad].due(now) {
                Some(bad)
            } else if last_declared_first {
                (0..slots.len()).rev().find(|&i| slots[i].due(now))
            } else {
                (0..slots.len()).find(|&i| slots[i].due(now))
            };
            match pick {
                Some(i) => {
                    fired[i].push(now);
                    now += COST;
                    let outcome = if i == bad { Err(&err) } else { Ok(()) };
                    slots[i].finish(now, outcome);
                }
                None => now = slots.iter().map(|s| s.next).min().expect("sources"),
            }
        }

        // One turn for every source plus the floor-limited failing one is the
        // most any healthy source can wait past its due time.
        let slack = COST * 16;
        for (i, source) in SCHEDULED.iter().enumerate().skip(1) {
            let cadence = slots[i].cadence;
            let f = &fired[i];
            assert!(
                f[0] <= first_due(*source, t0) + slack,
                "{source:?} first fire late (last_declared_first={last_declared_first})"
            );
            for w in f.windows(2) {
                assert!(
                    w[1] - w[0] <= cadence + slack,
                    "{source:?} gap {:?} exceeds cadence {cadence:?} \
                     (last_declared_first={last_declared_first})",
                    w[1] - w[0]
                );
            }
            assert!(
                *f.last().expect("fired") + cadence + slack >= end,
                "{source:?} stopped firing (last_declared_first={last_declared_first})"
            );
        }
        // The failing source keeps retrying, but no faster than the floor.
        for w in fired[bad].windows(2) {
            assert!(w[1] - w[0] >= sched::MIN_REQUEST_INTERVAL);
        }
        assert!(fired[bad].len() > 10_000);
    }

    // ---- Control messages pre-empt due cycles ------------------------------

    /// The worker's `select!` must be `biased` with the control arm first,
    /// then finished cycles, then due ones: otherwise a pause can wait behind
    /// due cycles, and a lane could be started again before its finished
    /// cycle rescheduled it. The arm order is not observable from outside the
    /// macro, so this reads it from the source.
    #[test]
    fn the_control_arm_is_polled_first() {
        let src = include_str!("ingest.rs");
        let worker = &src[src.find("async fn run_lanes(").expect("loop fn")..];
        let select = &worker[worker.find("tokio::select! {").expect("select")..];
        let mut lines = select
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("//"));
        assert_eq!(lines.next(), Some("biased;"));
        assert_eq!(
            lines.next(),
            Some("ctl = rx_ctl.recv() => Turn::Control(ctl),")
        );
        assert!(
            lines
                .next()
                .is_some_and(|l| l.starts_with("(i, report) = next_finished(")),
            "finished cycles are polled before due ones"
        );
    }

    /// A model of one worker turn with the control message already queued
    /// and every source due (startup, resume, Fetch now): with `biased` the
    /// control arm runs before any cycle. Unbiased, it would run first only
    /// about one turn in eight and this would fail.
    #[test]
    fn a_queued_control_message_runs_before_any_due_cycle() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        rt.block_on(async {
            let past = Instant::now();
            for _ in 0..64 {
                let (tx, mut rx) = tokio_mpsc::unbounded_channel::<()>();
                tx.send(()).expect("queued");
                let cycles_before_ctl = tokio::select! {
                    biased;
                    _ = rx.recv() => 0,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                    _ = sleep_until(past) => 1,
                };
                assert_eq!(cycles_before_ctl, 0);
            }
        });
    }

    // ---- The real loop: every source runs in its own lane ------------------
    //
    // These drive `run_lanes` itself with fake cycles on one current-thread
    // runtime, as the worker does. A script is joined beside the loop on the
    // same task: it sends control messages and yields until the loop has
    // published what it waits for. No fake is Bluesky, so every lane is due
    // as soon as live updates go on and nothing waits on a real cadence.

    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const STUCK: SourceId = SourceId::Gdelt;
    const QUICK: SourceId = SourceId::Noaa;
    const OK: &str = "online · 0 records this cycle";
    const PAUSED: &str = "live updates paused — cached real data only";
    const SWITCHED_OFF: &str = "off — switched off in Settings";

    fn ok_report() -> CycleReport {
        CycleReport {
            started: Utc::now(),
            cadence: secs(15 * 60),
            error: None,
            detail: OK.into(),
            partial: false,
            events: Vec::new(),
            failures: Vec::new(),
            coverage: Vec::new(),
        }
    }

    fn quick() -> Cycle<'static> {
        Box::pin(async { ok_report() })
    }

    fn never() -> Cycle<'static> {
        Box::pin(std::future::pending())
    }

    /// A lane whose cycles come from `cycle`, counting each start.
    fn fake_lane(
        id: SourceId,
        origin: &'static str,
        starts: &Rc<Cell<usize>>,
        cycle: impl Fn() -> Cycle<'static> + 'static,
    ) -> Lane<'static> {
        let starts = starts.clone();
        let start: Starter<'static> = Box::new(move || {
            starts.set(starts.get() + 1);
            cycle()
        });
        Lane::new(id, "fake", origin, true, Some(start), Instant::now())
    }

    /// What the loop has published so far.
    struct Inbox {
        rx: mpsc::Receiver<IngestMsg>,
        statuses: RefCell<Vec<SourceStatus>>,
        batches: RefCell<Vec<&'static str>>,
    }

    impl Inbox {
        fn pump(&self) {
            for msg in self.rx.try_iter() {
                match msg {
                    IngestMsg::Status(s) => self.statuses.borrow_mut().push(s),
                    IngestMsg::Loaded { origin, .. } => self.batches.borrow_mut().push(origin),
                    IngestMsg::Failed(e) => panic!("worker failed: {e}"),
                }
            }
        }

        /// Yield to the loop until `pred` holds, failing after a bounded
        /// number of turns rather than hanging.
        async fn until(&self, what: &str, pred: impl Fn(&Self) -> bool) {
            for _ in 0..10_000 {
                self.pump();
                if pred(self) {
                    return;
                }
                tokio::task::yield_now().await;
            }
            panic!("never saw: {what}");
        }

        /// Give the loop plenty of turns to act on whatever is queued.
        async fn settle(&self) {
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
            self.pump();
        }

        fn count(&self, source: SourceId, detail: &str) -> usize {
            self.statuses
                .borrow()
                .iter()
                .filter(|s| s.source == source && s.detail == detail)
                .count()
        }

        fn last(&self, source: SourceId) -> SourceStatus {
            self.statuses
                .borrow()
                .iter()
                .rev()
                .find(|s| s.source == source)
                .cloned()
                .expect("a status for the source")
        }
    }

    /// Run the loop over `lanes` beside `script`. The script owns the control
    /// sender, so the script ending is the handle dropping — a shutdown —
    /// after which the loop must return. The bound turns a loop that waits
    /// on an in-flight fetch into a failure instead of a stalled suite.
    fn drive<F: Future<Output = ()>>(
        lanes: Vec<Lane<'static>>,
        script: impl FnOnce(tokio_mpsc::UnboundedSender<Ctl>, Rc<Inbox>) -> F,
    ) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        let (tx, rx) = mpsc::channel();
        let (ctl, rx_ctl) = tokio_mpsc::unbounded_channel();
        let inbox = Rc::new(Inbox {
            rx,
            statuses: RefCell::default(),
            batches: RefCell::default(),
        });
        let script = script(ctl, inbox);
        let wake = || {};
        rt.block_on(async {
            let both = async { tokio::join!(run_lanes(lanes, rx_ctl, None, &tx, &wake), script) };
            tokio::time::timeout(secs(5), both)
                .await
                .expect("the loop returns promptly once the handle drops");
        });
    }

    #[test]
    fn a_stuck_source_does_not_delay_another_due_source() {
        // The stuck source is GDELT, the first lane — the one that used to be
        // awaited inline ahead of every other source.
        let (stuck, fast) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let lanes = vec![
            fake_lane(STUCK, "stuck", &stuck, never),
            fake_lane(QUICK, "quick", &fast, quick),
        ];
        drive(lanes, |ctl, inbox| async move {
            ctl.send(Ctl::SetOnline(true)).expect("send");
            inbox
                .until("the quick source's cycle", |i| i.count(QUICK, OK) == 1)
                .await;
            // And again on demand, with the stuck fetch still in flight.
            ctl.send(Ctl::FetchNow).expect("send");
            inbox
                .until("a second quick cycle", |i| i.count(QUICK, OK) == 2)
                .await;
            assert_eq!(stuck.get(), 1, "the stuck fetch is still the only one");
            assert_eq!(fast.get(), 2);
            assert_eq!(inbox.count(STUCK, OK), 0, "the stuck source never finished");
        });
    }

    #[test]
    fn pause_and_switch_off_are_handled_while_a_fetch_is_in_flight() {
        let starts = Rc::new(Cell::new(0));
        let lanes = vec![fake_lane(STUCK, "stuck", &starts, never)];
        drive(lanes, |ctl, inbox| async move {
            ctl.send(Ctl::SetOnline(true)).expect("send");
            inbox
                .until("the fetch to start", |_| starts.get() == 1)
                .await;

            ctl.send(Ctl::SetOnline(false)).expect("send");
            inbox
                .until("the pause", |i| i.count(STUCK, PAUSED) == 1)
                .await;
            let paused = inbox.last(STUCK);
            assert!(!paused.online);
            assert_eq!(paused.next_attempt_epoch_s, None);

            ctl.send(Ctl::SetOnline(true)).expect("send");
            ctl.send(Ctl::SetSourceEnabled(STUCK, false)).expect("send");
            inbox
                .until("the switch-off", |i| i.count(STUCK, SWITCHED_OFF) == 1)
                .await;
            assert!(!inbox.last(STUCK).enabled);
            assert_eq!(
                starts.get(),
                1,
                "resume added no fetch beside the stuck one"
            );
            // The script ends here: a shutdown with the fetch still in flight.
        });
    }

    #[test]
    fn a_source_never_has_two_fetches_in_flight() {
        let starts = Rc::new(Cell::new(0));
        let running = Rc::new(Cell::new(0usize));
        let peak = Rc::new(Cell::new(0usize));
        let gate = Rc::new(tokio::sync::Notify::new());
        let cycle = {
            let (running, peak, gate) = (running.clone(), peak.clone(), gate.clone());
            move || -> Cycle<'static> {
                let (running, peak, gate) = (running.clone(), peak.clone(), gate.clone());
                Box::pin(async move {
                    running.set(running.get() + 1);
                    peak.set(peak.get().max(running.get()));
                    gate.notified().await;
                    running.set(running.get() - 1);
                    ok_report()
                })
            }
        };
        let lanes = vec![fake_lane(STUCK, "gated", &starts, cycle)];
        drive(lanes, |ctl, inbox| async move {
            ctl.send(Ctl::SetOnline(true)).expect("send");
            inbox.until("the first fetch", |_| starts.get() == 1).await;

            // Everything that asks for a prompt fetch, while one is in flight.
            for _ in 0..20 {
                ctl.send(Ctl::FetchNow).expect("send");
                tokio::task::yield_now().await;
            }
            for msg in [
                Ctl::SetOnline(false),
                Ctl::SetOnline(true),
                Ctl::SetSourceEnabled(STUCK, false),
                Ctl::SetSourceEnabled(STUCK, true),
                Ctl::FetchNow,
            ] {
                ctl.send(msg).expect("send");
            }
            inbox.settle().await;
            assert_eq!(
                starts.get(),
                1,
                "nothing started beside the in-flight fetch"
            );

            gate.notify_one();
            inbox
                .until("the first cycle", |i| i.count(STUCK, OK) == 1)
                .await;
            ctl.send(Ctl::FetchNow).expect("send");
            inbox.until("the second fetch", |_| starts.get() == 2).await;
            gate.notify_one();
            inbox
                .until("the second cycle", |i| i.count(STUCK, OK) == 2)
                .await;
            assert_eq!(peak.get(), 1, "at most one fetch in flight");
        });
    }

    #[test]
    fn shutdown_with_a_fetch_in_flight_returns_without_waiting_for_it() {
        struct Dropped(Rc<Cell<bool>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let starts = Rc::new(Cell::new(0));
        let dropped = Rc::new(Cell::new(false));
        // A GDELT-length request: `drive` fails after 5 s, so the loop must
        // drop it rather than wait it out.
        let cycle = {
            let dropped = dropped.clone();
            move || -> Cycle<'static> {
                let guard = Dropped(dropped.clone());
                Box::pin(async move {
                    let _guard = guard;
                    tokio::time::sleep(secs(45)).await;
                    ok_report()
                })
            }
        };
        let lanes = vec![fake_lane(STUCK, "slow", &starts, cycle)];
        let seen = dropped.clone();
        drive(lanes, |ctl, inbox| async move {
            ctl.send(Ctl::SetOnline(true)).expect("send");
            inbox
                .until("the fetch to start", |_| starts.get() == 1)
                .await;
            assert!(!seen.get(), "in flight before the shutdown");
        });
        assert!(dropped.get(), "the shutdown dropped the in-flight fetch");
    }

    #[test]
    fn a_cycle_finishing_after_a_pause_is_delivered_but_not_rescheduled() {
        let starts = Rc::new(Cell::new(0));
        let gate = Rc::new(tokio::sync::Notify::new());
        let cycle = {
            let gate = gate.clone();
            move || -> Cycle<'static> {
                let gate = gate.clone();
                Box::pin(async move {
                    gate.notified().await;
                    let mut report = ok_report();
                    report.failures.push(IngestFailure {
                        source: STUCK,
                        reason: "one bad record".into(),
                        raw_excerpt: String::new(),
                        occurred_at: Utc::now(),
                    });
                    report
                })
            }
        };
        let lanes = vec![fake_lane(STUCK, "gated", &starts, cycle)];
        drive(lanes, |ctl, inbox| async move {
            ctl.send(Ctl::SetOnline(true)).expect("send");
            inbox
                .until("the fetch to start", |_| starts.get() == 1)
                .await;
            ctl.send(Ctl::SetOnline(false)).expect("send");
            inbox
                .until("the pause", |i| i.count(STUCK, PAUSED) == 1)
                .await;

            gate.notify_one();
            inbox
                .until("the batch", |i| i.batches.borrow().contains(&"gated"))
                .await;
            inbox.settle().await;
            let last = inbox.last(STUCK);
            assert_eq!(last.detail, PAUSED, "the status line stays paused");
            assert!(!last.online);
            assert_eq!(
                last.next_attempt_epoch_s, None,
                "no next attempt while paused"
            );
            assert!(
                last.last_success_epoch_s.is_some(),
                "the attempt is recorded"
            );
            assert_eq!(starts.get(), 1, "a paused source is not started again");
        });
    }
}
