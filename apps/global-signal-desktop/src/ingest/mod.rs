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

use std::sync::mpsc;
use std::task::Poll;

use chrono::Duration as ChronoDuration;
use core_types::{GeoTemporalEvent, IngestFailure, SourceError, SourceId};
use source_gdelt::{GdeltSource, sched};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::time::{Instant, sleep_until};

mod lanes;
mod sources;

use lanes::{
    Cycle, CycleReport, Lane, Starter, fetch_promptly, first_due, gdelt_cycle, live_starter,
};
use sources::{bluesky, crime, ioda, noaa, telegram, ucdp, wikipedia};

/// Target for the cycle log lines [`Lane::finish`] writes from `lanes`: this
/// module's own path, so they read `global_signal_desktop::ingest: ...` as
/// before the split. scripts/live-report.ps1 matches on that prefix.
const LOG_TARGET: &str = module_path!();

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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::Utc;

    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    // ---- Control messages pre-empt due cycles ------------------------------

    /// The worker's `select!` must be `biased` with the control arm first,
    /// then finished cycles, then due ones: otherwise a pause can wait behind
    /// due cycles, and a lane could be started again before its finished
    /// cycle rescheduled it. The arm order is not observable from outside the
    /// macro, so this reads it from the source.
    #[test]
    fn the_control_arm_is_polled_first() {
        let src = include_str!("mod.rs");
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
