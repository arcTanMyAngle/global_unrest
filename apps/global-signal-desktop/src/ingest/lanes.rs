//! One [`Lane`] per live source: its schedule, backoff, status and the one
//! cycle it may have in flight, plus the cycle futures themselves
//! ([`live_cycle`], [`gdelt_cycle`]) and the status-line helpers they share.

use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use core_types::{
    GeoTemporalEvent, IngestFailure, SignalSource, SourceError, SourceFilters, SourceId, TimeWindow,
};
use source_gdelt::{GdeltSource, sched};
use tokio::time::Instant;

use super::{BLUESKY_POLL_SECS, IngestMsg, LOG_TARGET, SourceStatus, TELEGRAM_POLL_SECS};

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
pub(super) fn first_due(source: SourceId, now: Instant) -> Instant {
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
pub(super) fn fetch_promptly(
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

/// What one cycle of one source hands back to the worker loop.
///
/// A cycle future ([`live_cycle`], [`gdelt_cycle`]) builds this without
/// touching any worker state, so a source's backoff, schedule, `Retry-After`
/// floor and status change only when its own report is applied
/// ([`Lane::finish`]) — never from another source's completion.
pub(super) struct CycleReport {
    /// When the request went out (after the source's rate limiter).
    pub(super) started: DateTime<Utc>,
    /// The wait until the next cycle after a success: the nominal cadence,
    /// or for GDELT the time to the next feed slot.
    pub(super) cadence: std::time::Duration,
    /// The failure that degrades the source and drives its backoff; `None`
    /// for a full or partial success.
    pub(super) error: Option<SourceError>,
    /// The status line: counts (with any `partial:` suffix) or the error.
    pub(super) detail: String,
    /// A success that left part of a multi-request source unread.
    pub(super) partial: bool,
    pub(super) events: Vec<GeoTemporalEvent>,
    pub(super) failures: Vec<IngestFailure>,
    pub(super) coverage: Vec<storage::CoverageWindow>,
    /// GDELT Mentions (outlet breadth of stored events); empty elsewhere.
    pub(super) mentions: Vec<storage::EventMention>,
}

/// One cycle of one source, borrowed from the worker's locals.
pub(super) type Cycle<'a> = Pin<Box<dyn Future<Output = CycleReport> + 'a>>;
/// Builds a source's next [`Cycle`]. `None` in a [`Lane`] when the source is
/// not built, failed to start, or lacks its credentials.
pub(super) type Starter<'a> = Box<dyn Fn() -> Cycle<'a> + 'a>;

/// One source's slot in the worker: its switches, schedule, backoff, status,
/// and the one cycle it may have in flight.
///
/// `inflight` being an `Option` is what bounds a source to a single fetch at
/// a time: a lane is started only while it is `None`, and only its own
/// completion clears it.
pub(super) struct Lane<'a> {
    pub(super) id: SourceId,
    /// The `origin` this source's batches and log lines carry.
    pub(super) origin: &'static str,
    start: Option<Starter<'a>>,
    /// Publish this source's status on pause/resume even when it cannot run,
    /// so a built-but-unconfigured source still has a line in Settings.
    pub(super) listed: bool,
    /// The Settings switch. The UI replays its saved state at startup, so
    /// the default (on) only stands until then.
    pub(super) enabled: bool,
    pub(super) status: SourceStatus,
    pub(super) backoff: sched::Backoff,
    pub(super) next: Instant,
    /// The server's last `Retry-After` floor ([`server_floor`]): kept across
    /// Fetch now, pause/resume and the Settings switch, which reset only the
    /// backoff.
    pub(super) hold: Option<Instant>,
    pub(super) inflight: Option<Cycle<'a>>,
}

impl<'a> Lane<'a> {
    pub(super) fn new(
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

    pub(super) fn available(&self) -> bool {
        self.start.is_some()
    }

    /// Live updates are on, the source is switched on, and it can run.
    pub(super) fn active(&self, online: bool) -> bool {
        online && self.enabled && self.available()
    }

    /// When this lane should next start a cycle, if it may start one at all:
    /// active and with nothing in flight.
    pub(super) fn due_at(&self, online: bool) -> Option<Instant> {
        (self.active(online) && self.inflight.is_none()).then_some(self.next)
    }

    pub(super) fn begin(&mut self) {
        debug_assert!(self.inflight.is_none(), "{:?} already in flight", self.id);
        if let Some(start) = &self.start {
            self.inflight = Some(start());
        }
    }

    pub(super) fn publish(&self, tx: &mpsc::Sender<IngestMsg>) {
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
    pub(super) fn finish(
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
            mentions,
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
                tracing::info!(
                    target: LOG_TARGET,
                    records,
                    detail = %detail,
                    "gdelt cycle ok"
                );
            } else {
                tracing::info!(
                    target: LOG_TARGET,
                    records,
                    origin,
                    detail = %detail,
                    "live cycle ok"
                );
            }
        }
        if !events.is_empty()
            || !failures.is_empty()
            || !coverage.is_empty()
            || !mentions.is_empty()
        {
            let _ = tx.send(IngestMsg::Loaded {
                events,
                failures,
                coverage,
                mentions,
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
                        target: LOG_TARGET,
                        retry_in_s,
                        attempt,
                        detail = %detail,
                        "gdelt fetch failed; degraded, showing cached data"
                    );
                } else {
                    tracing::warn!(
                        target: LOG_TARGET,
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
                        target: LOG_TARGET,
                        detail = %detail,
                        "gdelt fetch failed while paused or switched off; not rescheduled"
                    );
                } else {
                    tracing::warn!(
                        target: LOG_TARGET,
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
pub(super) fn live_starter<'a, S: SignalSource>(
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
                mentions: Vec::new(),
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
            mentions: Vec::new(),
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

/// What one GDELT leg (DOC, Events, Mentions or GKG) contributed to a cycle.
#[derive(Default)]
struct LegOutput {
    events: Vec<GeoTemporalEvent>,
    failures: Vec<IngestFailure>,
    coverage: Vec<storage::CoverageWindow>,
    mentions: Vec<storage::EventMention>,
    /// The leg's status-line label and error, when its fetch failed.
    error: Option<(&'static str, SourceError)>,
    /// The leg adds no records of its own (Mentions), so its success alone
    /// does not keep the source online when every record leg failed.
    auxiliary: bool,
}

/// One GDELT cycle, as a [`CycleReport`] whose success cadence is the wait
/// to the feed's next 15-minute slot.
///
/// The legs run concurrently: the Events, Mentions and (with `gkg-live`) GKG
/// dumps share one read of `lastupdate.txt` and then download side by side from
/// Cloud Storage, while the opt-in DOC leg (`gdelt-doc-live`) talks to
/// `api.gdeltproject.org`, whose TLS handshake alone takes 8–10 s. Run in
/// sequence, the first markers waited on all of them.
pub(super) async fn gdelt_cycle(gdelt: &GdeltSource, limiter: &sched::Limiter) -> CycleReport {
    limiter.until_ready().await;
    let now = Utc::now();

    #[cfg(feature = "gdelt-doc-live")]
    let legs = {
        let (doc, mut legs) = tokio::join!(doc_leg(gdelt, now), dump_legs(gdelt));
        legs.insert(0, doc);
        legs
    };
    #[cfg(not(feature = "gdelt-doc-live"))]
    let legs = dump_legs(gdelt).await;

    finish_gdelt_cycle(now, legs)
}

/// The DOC attention leg (publisher-country attention, opt-in).
#[cfg(feature = "gdelt-doc-live")]
async fn doc_leg(gdelt: &GdeltSource, now: DateTime<Utc>) -> LegOutput {
    /// How far back each DOC poll looks. Overlapping successive windows
    /// guarantees no gaps at the 15-minute boundary; storage dedup absorbs
    /// the overlap.
    const DOC_LOOKBACK_MINS: i64 = 60;
    let window = TimeWindow::new(now - ChronoDuration::minutes(DOC_LOOKBACK_MINS), now);
    let filters = SourceFilters::default();
    let query = gdelt.doc_query(window, &filters).query;
    let config = source_gdelt::config_hash(&[source_gdelt::COVERAGE_PROVIDER_DOC, &query]);
    let mut out = LegOutput::default();
    let (status, detail) = match gdelt.fetch(window, &filters).await {
        Ok(raws) => {
            let (e, f) = storage::partition_normalized(gdelt, &raws);
            out.events = e;
            out.failures = f;
            (storage::CoverageStatus::Ok, None)
        }
        Err(e) => {
            out.failures.push(fetch_failure("doc", &e, query));
            let detail = e.to_string();
            out.error = Some(("DOC", e));
            (storage::CoverageStatus::Failed, Some(detail))
        }
    };
    out.coverage.push(cover(
        source_gdelt::COVERAGE_PROVIDER_DOC,
        &config,
        window.start.timestamp(),
        window.end.timestamp(),
        status,
        detail,
    ));
    out
}

/// The dump legs: read `lastupdate.txt` once, then fetch the Events export,
/// the Mentions file and, with `gkg-live`, the GKG file it names,
/// concurrently. A failed pointer read fails them all, reported as one
/// `lastupdate` leg.
async fn dump_legs(gdelt: &GdeltSource) -> Vec<LegOutput> {
    let refs = match gdelt.fetch_lastupdate().await {
        Ok(refs) => refs,
        Err(e) => {
            let failure = fetch_failure(
                "lastupdate",
                &e,
                source_gdelt::EVENTS_LASTUPDATE_URL.to_owned(),
            );
            return vec![LegOutput {
                failures: vec![failure],
                error: Some(("lastupdate", e)),
                ..LegOutput::default()
            }];
        }
    };
    let events = gdelt.fetch_events_from(&refs);
    let mentions = gdelt.fetch_mentions_from(&refs);
    #[cfg(feature = "gkg-live")]
    let (events, mentions, gkg) = tokio::join!(events, mentions, gdelt.fetch_gkg_from(&refs));
    #[cfg(not(feature = "gkg-live"))]
    let (events, mentions) = tokio::join!(events, mentions);

    let mut legs = vec![
        dump_leg(
            gdelt,
            source_gdelt::COVERAGE_PROVIDER_EVENTS,
            "Events",
            events,
        ),
        mentions_leg(mentions),
    ];
    #[cfg(feature = "gkg-live")]
    legs.push(dump_leg(
        gdelt,
        source_gdelt::COVERAGE_PROVIDER_GKG,
        "GKG",
        gkg,
    ));
    legs
}

/// Normalize one fetched dump into a [`LegOutput`]. `provider` is the
/// coverage-ledger key (`events`/`gkg`), `label` the status-line name.
fn dump_leg(
    gdelt: &GdeltSource,
    provider: &'static str,
    label: &'static str,
    fetched: Result<source_gdelt::DumpFetch, SourceError>,
) -> LegOutput {
    let mut out = LegOutput::default();
    match fetched {
        Ok(fetched) => {
            let (e, f) = storage::partition_normalized(gdelt, &fetched.rows);
            out.events = e;
            out.failures = f;
            out.coverage.push(cover(
                provider,
                &source_gdelt::config_hash(&[provider]),
                fetched.window_start,
                fetched.window_end,
                storage::CoverageStatus::Ok,
                fetched.etag,
            ));
        }
        Err(e) => {
            out.failures.push(fetch_failure(
                provider,
                &e,
                source_gdelt::EVENTS_LASTUPDATE_URL.to_owned(),
            ));
            out.error = Some((label, e));
        }
    }
    out
}

/// The Mentions leg: which outlets mentioned which GDELT events in the
/// newest window, keyed to stored event ids. Storage keeps only those of
/// events it holds. No coverage row: Mentions adds no records of its own.
fn mentions_leg(fetched: Result<Vec<source_gdelt::mentions::Mention>, SourceError>) -> LegOutput {
    match fetched {
        Ok(mentions) => LegOutput {
            mentions: mentions
                .into_iter()
                .map(|m| storage::EventMention {
                    event_id: core_types::event_id(SourceId::Gdelt, &m.global_event_id),
                    outlet: m.outlet,
                    seen_epoch_s: m.seen_epoch_s,
                })
                .collect(),
            auxiliary: true,
            ..LegOutput::default()
        },
        Err(e) => LegOutput {
            failures: vec![fetch_failure(
                "mentions",
                &e,
                source_gdelt::EVENTS_LASTUPDATE_URL.to_owned(),
            )],
            error: Some(("Mentions", e)),
            auxiliary: true,
            ..LegOutput::default()
        },
    }
}

/// Fold the legs into one report. The source is degraded only when every
/// record leg failed (an auxiliary Mentions leg alone keeps nothing online);
/// a cycle where some legs failed is `partial` and names them.
fn finish_gdelt_cycle(now: DateTime<Utc>, legs: Vec<LegOutput>) -> CycleReport {
    let record_legs = legs.iter().filter(|l| !l.auxiliary).count();
    let failed_record_legs = legs
        .iter()
        .filter(|l| !l.auxiliary && l.error.is_some())
        .count();
    let mut events = Vec::new();
    let mut failures = Vec::new();
    let mut coverage = Vec::new();
    let mut mentions = Vec::new();
    let mut errors = Vec::new();
    for leg in legs {
        events.extend(leg.events);
        failures.extend(leg.failures);
        coverage.extend(leg.coverage);
        mentions.extend(leg.mentions);
        errors.extend(leg.error);
    }

    // On success the "cadence" is the wait to the next feed slot.
    let slot = sched::until_next_slot(
        now.timestamp(),
        sched::FEED_INTERVAL_SECS,
        sched::FEED_LAG_SECS,
    );
    let summary = errors_summary(&errors);
    let (error, detail, partial) = if errors.is_empty() {
        (
            None,
            format!("online · {} records fetched", events.len()),
            false,
        )
    } else if failed_record_legs == record_legs {
        (
            Some(pick_backoff_error(errors)),
            format!("degraded — showing cached data · {summary}"),
            false,
        )
    } else {
        (
            None,
            format!(
                "online · {} records fetched · partial: {summary}",
                events.len()
            ),
            true,
        )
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
        mentions,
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
/// DOC query expression, or the dump pointer URL) — the thing you need to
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

/// Choose which leg's error drives backoff: a `RateLimited` (so its
/// `Retry-After` is honored) wins, otherwise the first. `errors` is never
/// empty: only a cycle where every leg failed calls this.
fn pick_backoff_error(mut errors: Vec<(&'static str, SourceError)>) -> SourceError {
    let i = errors
        .iter()
        .position(|(_, e)| matches!(e, SourceError::RateLimited { .. }))
        .unwrap_or(0);
    errors.swap_remove(i).1
}

/// `DOC: …; Events: …` for the legs that failed.
fn errors_summary(errors: &[(&'static str, SourceError)]) -> String {
    errors
        .iter()
        .map(|(label, e)| format!("{label}: {}", compact_error(e)))
        .collect::<Vec<_>>()
        .join("; ")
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
    use super::super::{CRIME_POLL_SECS, cadence_secs};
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

    fn failed_leg(label: &'static str, error: SourceError) -> LegOutput {
        LegOutput {
            error: Some((label, error)),
            ..LegOutput::default()
        }
    }

    #[test]
    fn one_failed_gdelt_leg_is_partial_and_named() {
        let report = finish_gdelt_cycle(
            Utc::now(),
            vec![
                LegOutput::default(),
                failed_leg("GKG", SourceError::Http("503 Service Unavailable".into())),
            ],
        );
        assert!(report.error.is_none());
        assert!(report.partial);
        assert!(
            report
                .detail
                .ends_with("partial: GKG: http error: 503 Service Unavailable"),
            "{}",
            report.detail
        );
    }

    #[test]
    fn every_gdelt_leg_failing_degrades_and_backs_off_on_a_rate_limit() {
        let report = finish_gdelt_cycle(
            Utc::now(),
            vec![
                failed_leg("Events", SourceError::Http("404".into())),
                failed_leg(
                    "GKG",
                    SourceError::RateLimited {
                        retry_after_secs: Some(120),
                    },
                ),
            ],
        );
        assert!(!report.partial);
        assert!(report.detail.starts_with("degraded"), "{}", report.detail);
        assert!(matches!(
            report.error,
            Some(SourceError::RateLimited {
                retry_after_secs: Some(120)
            })
        ));
    }

    #[test]
    fn a_clean_gdelt_cycle_is_online() {
        let report = finish_gdelt_cycle(Utc::now(), vec![LegOutput::default()]);
        assert!(report.error.is_none() && !report.partial);
        assert_eq!(report.detail, "online · 0 records fetched");
    }

    #[test]
    fn a_failed_mentions_leg_is_partial_and_named() {
        let mentions = mentions_leg(Err(SourceError::Http("404 Not Found".into())));
        assert!(mentions.auxiliary && mentions.mentions.is_empty());
        assert_eq!(mentions.failures.len(), 1);
        let report = finish_gdelt_cycle(Utc::now(), vec![LegOutput::default(), mentions]);
        assert!(report.error.is_none());
        assert!(report.partial);
        assert!(
            report
                .detail
                .ends_with("partial: Mentions: http error: 404 Not Found"),
            "{}",
            report.detail
        );
    }

    #[test]
    fn mentions_alone_do_not_keep_a_failed_cycle_online() {
        let mentions = mentions_leg(Ok(vec![source_gdelt::mentions::Mention {
            global_event_id: "1283471234".into(),
            outlet: "example.com".into(),
            seen_epoch_s: 1_780_000_000,
        }]));
        let report = finish_gdelt_cycle(
            Utc::now(),
            vec![
                failed_leg("Events", SourceError::Http("503".into())),
                mentions,
            ],
        );
        assert!(report.error.is_some() && !report.partial);
        assert!(report.detail.starts_with("degraded"), "{}", report.detail);
        // The mentions still ride the batch, keyed to the stored event id.
        assert_eq!(report.mentions.len(), 1);
        assert_eq!(
            report.mentions[0].event_id,
            core_types::event_id(SourceId::Gdelt, "1283471234")
        );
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
}
