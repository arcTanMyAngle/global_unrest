//! Integration tests for the Telegram orchestration layer, driven through the
//! [`ChannelReader`] seam by a fake.
//!
//! These need **no features**: `chatter`, `media-search`, `core-types`,
//! `chrono`, and `tracing` are all non-optional dependencies of this crate, so
//! everything under test compiles and runs under plain
//! `cargo test -p source-telegram`. What is deliberately *not* covered here is
//! the grammers glue in `src/live.rs` — resolve, iterate, map — which only a
//! real MTProto session exercises honestly. See ROADMAP.md's scoping of this
//! gap for why a mock MTProto server was rejected.

use std::cell::RefCell;
use std::collections::HashMap;

use chatter::ChatterAccumulator;
use chrono::{DateTime, Utc};
use core_types::{RawRecord, SourceError};
use media_search::{MediaQuery, Provider};
use source_telegram::media::ChannelVideo;
use source_telegram::{
    ChannelOrchestrator, ChannelReader, FIRST_SWEEP_LIMIT, PER_CHANNEL_DEADLINE, PER_CYCLE_LIMIT,
    PeerCache, allowed_channels, search_all,
};

fn allowlist() -> Vec<source_telegram::Channel> {
    allowed_channels()
}

/// The nth allowlisted channel's name, as an owned `String` for `&str`-taking
/// helpers. Indexing inline (`allowlist()[0].name`) would drop the list while
/// the borrow is still in use.
fn channel_name(index: usize) -> String {
    allowlist()[index].name.clone()
}

const WINDOW_SECS: i64 = 300;
/// Inside a window that has closed by [`OPEN_WINDOW_NOW`].
const FINISHED_MESSAGE_TS: i64 = 1_000;
/// Inside the window still in progress at [`OPEN_WINDOW_NOW`].
const OPEN_MESSAGE_TS: i64 = 1_250;
const OPEN_WINDOW_NOW: i64 = 1_300;

fn ts(epoch_secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(epoch_secs, 0).unwrap()
}

fn orchestrator() -> ChannelOrchestrator {
    ChannelOrchestrator::new(ChatterAccumulator::from_bundled(WINDOW_SECS).unwrap())
}

fn query(limit: usize) -> MediaQuery {
    MediaQuery {
        place: "Kyiv".into(),
        topic: "protest".into(),
        start: ts(0),
        end: ts(FINISHED_MESSAGE_TS * 2),
        limit,
    }
}

/// One message as the fake hands it over: what `sweep_history` streams.
#[derive(Clone)]
struct Msg {
    id: i32,
    text: String,
    date: DateTime<Utc>,
}

fn msg(id: i32, text: &str, epoch_secs: i64) -> Msg {
    Msg {
        id,
        text: text.into(),
        date: ts(epoch_secs),
    }
}

/// What one channel does when the fake is asked to read it.
#[derive(Clone, Default)]
struct Channel {
    history: Vec<Msg>,
    videos: Vec<ChannelVideo>,
    /// Fail the read after streaming `history`, the way a mid-sweep network
    /// error does.
    fails: bool,
    /// Never finish the read after streaming `history`, the way a stalled
    /// connection or a long server flood wait does.
    stalls: bool,
}

/// What the orchestration actually asked for on one call.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SweepCall {
    channel: String,
    after: Option<i32>,
    limit: usize,
}

/// A [`ChannelReader`] with no network: canned per-channel replies plus a
/// recording of every request the layer above made.
#[derive(Default)]
struct FakeReader {
    channels: HashMap<String, Channel>,
    /// Every channel not named in `channels` behaves like this.
    default_channel: Channel,
    sweeps: RefCell<Vec<SweepCall>>,
    searches: RefCell<Vec<String>>,
}

impl FakeReader {
    fn with(mut self, channel: &str, spec: Channel) -> Self {
        self.channels.insert(channel.to_owned(), spec);
        self
    }

    fn everywhere(mut self, spec: Channel) -> Self {
        self.default_channel = spec;
        self
    }

    fn spec(&self, channel: &str) -> &Channel {
        self.channels.get(channel).unwrap_or(&self.default_channel)
    }

    fn sweeps(&self) -> Vec<SweepCall> {
        self.sweeps.borrow().clone()
    }

    fn sweep_of(&self, channel: &str) -> SweepCall {
        self.sweeps()
            .into_iter()
            .find(|call| call.channel == channel)
            .unwrap_or_else(|| panic!("{channel} was never swept"))
    }
}

impl ChannelReader for FakeReader {
    async fn sweep_history(
        &self,
        channel: &str,
        after: Option<i32>,
        limit: usize,
        on_message: &mut dyn FnMut(i32, &str, DateTime<Utc>),
    ) -> Result<(), SourceError> {
        self.sweeps.borrow_mut().push(SweepCall {
            channel: channel.to_owned(),
            after,
            limit,
        });
        let spec = self.spec(channel);
        for m in &spec.history {
            on_message(m.id, &m.text, m.date);
        }
        if spec.stalls {
            std::future::pending::<()>().await;
        }
        if spec.fails {
            return Err(SourceError::Other(format!("@{channel} went away")));
        }
        Ok(())
    }

    async fn search_videos(
        &self,
        channel: &str,
        _text: &str,
        _query: &MediaQuery,
    ) -> Result<Vec<ChannelVideo>, SourceError> {
        self.searches.borrow_mut().push(channel.to_owned());
        let spec = self.spec(channel);
        if spec.fails {
            return Err(SourceError::Other(format!("@{channel} went away")));
        }
        Ok(spec.videos.clone())
    }
}

fn video(id: i32, mime: Option<&str>, epoch_secs: i64) -> ChannelVideo {
    ChannelVideo {
        id,
        caption: "footage".into(),
        date: ts(epoch_secs),
        mime_type: mime.map(str::to_owned),
        file_name: None,
        has_document: true,
    }
}

// --- the sweep request itself ------------------------------------------

#[tokio::test]
async fn a_first_sweep_asks_for_the_recent_head_with_no_offset() {
    let reader = FakeReader::default();
    let core = orchestrator();

    core.sweep_all(&reader).await;

    assert_eq!(reader.sweeps().len(), allowlist().len());
    for call in reader.sweeps() {
        assert_eq!(call.after, None, "{} got an offset", call.channel);
        assert_eq!(call.limit, FIRST_SWEEP_LIMIT, "{}", call.channel);
    }
}

#[tokio::test]
async fn an_incremental_sweep_passes_the_stored_mark_and_the_larger_limit() {
    let channel = channel_name(0);
    let reader = FakeReader::default().with(
        &channel,
        Channel {
            history: vec![msg(7, "", FINISHED_MESSAGE_TS)],
            ..Channel::default()
        },
    );
    let core = orchestrator();

    core.sweep_all(&reader).await;
    assert_eq!(core.mark(&channel), Some(7));

    core.sweep_all(&reader).await;

    let second = reader.sweeps()[allowlist().len()].clone();
    assert_eq!(
        second,
        SweepCall {
            channel: channel.to_owned(),
            after: Some(7),
            limit: PER_CYCLE_LIMIT,
        }
    );
    // A channel that produced nothing on the first pass still has no mark, so
    // it asks for the head again rather than an offset of zero.
    assert_eq!(core.mark(&channel_name(1)), None);
    assert_eq!(reader.sweep_of(&channel_name(1)).after, None);
}

// --- the high-water mark ------------------------------------------------

#[tokio::test]
async fn the_mark_advances_to_the_newest_id_and_never_regresses() {
    let channel = channel_name(0);
    let core = orchestrator();

    let first = FakeReader::default().with(
        &channel,
        Channel {
            history: vec![
                msg(11, "", FINISHED_MESSAGE_TS),
                msg(42, "", FINISHED_MESSAGE_TS),
                msg(30, "", FINISHED_MESSAGE_TS),
            ],
            ..Channel::default()
        },
    );
    core.sweep_all(&first).await;
    assert_eq!(core.mark(&channel), Some(42), "the newest id seen wins");

    // A later sweep that only turns up older messages must not walk it back.
    let older = FakeReader::default().with(
        &channel,
        Channel {
            history: vec![msg(12, "", FINISHED_MESSAGE_TS)],
            ..Channel::default()
        },
    );
    core.sweep_all(&older).await;
    assert_eq!(core.mark(&channel), Some(42));

    // Nor must a sweep that returns nothing at all.
    core.sweep_all(&FakeReader::default()).await;
    assert_eq!(core.mark(&channel), Some(42));
}

// --- one dead channel must not degrade the rest -------------------------

#[tokio::test]
async fn a_failing_channel_is_skipped_while_the_rest_still_roll_up() {
    let dead = channel_name(0);
    let live = channel_name(1);
    let reader = FakeReader::default()
        .with(
            &dead,
            Channel {
                fails: true,
                ..Channel::default()
            },
        )
        .with(
            &live,
            Channel {
                history: vec![msg(5, "protest in Kyiv", FINISHED_MESSAGE_TS)],
                ..Channel::default()
            },
        );
    let core = orchestrator();

    let report = core.sweep_all(&reader).await;

    assert_eq!(
        reader.sweeps().len(),
        allowlist().len(),
        "the sweep continued past the failure"
    );
    assert_eq!(core.mark(&dead), None);
    assert_eq!(core.mark(&live), Some(5));
    // Skipped is not silent: the report counts it for the status line.
    assert!(!report.all_unread());
    assert_eq!(report.shortfall(), Some((1, allowlist().len())));

    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));
    assert_eq!(records.len(), 1);
}

#[tokio::test]
async fn a_full_sweep_reports_no_shortfall() {
    let report = orchestrator().sweep_all(&FakeReader::default()).await;
    assert_eq!(report.total, allowlist().len());
    assert_eq!(report.unread, 0);
    assert!(!report.all_unread());
    assert_eq!(report.shortfall(), None);
}

/// Every channel failing must not read as a healthy empty cycle: the
/// report says nothing was read and carries the first error, which
/// `TelegramSource::fetch` returns so the scheduler degrades and backs off.
#[tokio::test]
async fn every_channel_failing_reports_nothing_read_with_the_first_error() {
    let reader = FakeReader::default().everywhere(Channel {
        fails: true,
        ..Channel::default()
    });
    let report = orchestrator().sweep_all(&reader).await;
    assert!(report.all_unread());
    assert_eq!(report.shortfall(), None, "nothing read is not partial");
    let err = report.into_error();
    assert!(
        err.to_string().contains(&channel_name(0)),
        "the first channel's error is kept: {err}"
    );
}

#[tokio::test]
async fn an_empty_channel_list_is_not_a_failure() {
    let core = ChannelOrchestrator::with_channels(
        ChatterAccumulator::from_bundled(WINDOW_SECS).unwrap(),
        Vec::new(),
    );
    let report = core.sweep_all(&FakeReader::default()).await;
    assert!(!report.all_unread());
    assert_eq!(report.shortfall(), None);
}

#[tokio::test]
async fn messages_seen_before_a_mid_sweep_failure_stay_counted() {
    let channel = channel_name(0);
    let reader = FakeReader::default().with(
        &channel,
        Channel {
            history: vec![msg(5, "protest in Kyiv", FINISHED_MESSAGE_TS)],
            fails: true,
            ..Channel::default()
        },
    );
    let core = orchestrator();

    core.sweep_all(&reader).await;

    // Re-reading the same message next cycle would double-count it, so the
    // mark advances even though the read ended badly.
    assert_eq!(core.mark(&channel), Some(5));
    assert_eq!(core.drain_completed(ts(OPEN_WINDOW_NOW)).len(), 1);
}

// --- the per-channel deadline ---------------------------------------------

/// A read that never finishes must not hold the sweep — every other feed
/// shares its thread — and what it delivered before the deadline must be
/// counted exactly once.
#[tokio::test(start_paused = true)]
async fn a_stalled_channel_is_cut_off_at_the_deadline_without_double_counting() {
    let stalled = channel_name(0);
    let reader = FakeReader::default().with(
        &stalled,
        Channel {
            history: vec![
                msg(5, "protest in Kyiv", FINISHED_MESSAGE_TS),
                msg(6, "protest in Kyiv", FINISHED_MESSAGE_TS),
            ],
            stalls: true,
            ..Channel::default()
        },
    );
    let core = orchestrator();

    let started = tokio::time::Instant::now();
    core.sweep_all(&reader).await;
    let waited = started.elapsed();

    assert!(waited >= PER_CHANNEL_DEADLINE, "cut off early: {waited:?}");
    assert!(
        waited < PER_CHANNEL_DEADLINE * 2,
        "held too long: {waited:?}"
    );
    assert_eq!(
        reader.sweeps().len(),
        1,
        "a timeout ends the sweep instead of trying every later channel"
    );
    assert_eq!(core.mark(&stalled), Some(6), "the mark covers what arrived");

    // Next cycle the channel answers normally. It is asked only for what
    // came after the mark, so the two messages are not delivered again.
    let recovered = FakeReader::default();
    core.sweep_all(&recovered).await;
    assert_eq!(recovered.sweeps().len(), allowlist().len());
    assert_eq!(recovered.sweep_of(&stalled).after, Some(6));

    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));
    assert_eq!(records.len(), 1);
    let RawRecord::ChatterRollup(rollup) = &records[0] else {
        panic!("expected a chatter rollup");
    };
    assert_eq!(rollup.post_count, 2, "each message counted exactly once");
}

/// A stalled connection stalls every channel. The sweep must give up after
/// the first deadline rather than spend one deadline per channel on the
/// thread every other feed shares.
#[tokio::test(start_paused = true)]
async fn a_stalled_connection_costs_one_deadline_not_one_per_channel() {
    let reader = FakeReader::default().everywhere(Channel {
        stalls: true,
        ..Channel::default()
    });
    let core = orchestrator();

    let started = tokio::time::Instant::now();
    let report = core.sweep_all(&reader).await;
    let waited = started.elapsed();

    assert!(waited >= PER_CHANNEL_DEADLINE, "cut off early: {waited:?}");
    assert!(
        waited < PER_CHANNEL_DEADLINE * 2,
        "spent more than one deadline: {waited:?}"
    );
    let asked: Vec<String> = reader.sweeps().into_iter().map(|c| c.channel).collect();
    assert_eq!(asked, vec![channel_name(0)]);
    // The timed-out channel and every one it deferred are unread.
    assert!(report.all_unread(), "{report:?}");
    assert!(
        report
            .into_error()
            .to_string()
            .contains("no telegram channel answered")
    );
}

/// A channel that always stalls ends each sweep early, but the next sweep
/// starts just past it, so the channels listed after it still get read.
#[tokio::test(start_paused = true)]
async fn an_always_stalling_channel_does_not_starve_the_ones_after_it() {
    let stuck = channel_name(0);
    let after = channel_name(1);
    let reader = FakeReader::default().with(
        &stuck,
        Channel {
            stalls: true,
            ..Channel::default()
        },
    );
    let core = orchestrator();

    core.sweep_all(&reader).await;
    core.sweep_all(&reader).await;

    let asked: Vec<String> = reader.sweeps().into_iter().map(|c| c.channel).collect();
    let n = allowlist().len();
    // First sweep: only the stuck channel. Second: every other channel in
    // list order, then the stuck one last.
    assert_eq!(asked.len(), 1 + n);
    assert_eq!(asked[0], stuck);
    assert_eq!(asked[1], after);
    assert_eq!(asked[n], stuck);
}

// --- the resolved-address cache --------------------------------------------

/// Resolves through a [`PeerCache`] the way `live.rs` does, recording every
/// lookup that actually went to the (fake) server.
#[derive(Default)]
struct ResolvingReader {
    peers: PeerCache<String>,
    resolves: RefCell<Vec<String>>,
    /// A channel the server reports as not found.
    missing: Option<String>,
}

impl ResolvingReader {
    fn resolves_of(&self, channel: &str) -> usize {
        self.resolves
            .borrow()
            .iter()
            .filter(|name| *name == channel)
            .count()
    }
}

impl ChannelReader for ResolvingReader {
    async fn sweep_history(
        &self,
        channel: &str,
        _after: Option<i32>,
        _limit: usize,
        _on_message: &mut dyn FnMut(i32, &str, DateTime<Utc>),
    ) -> Result<(), SourceError> {
        self.peers
            .get_or_resolve(channel, || async {
                self.resolves.borrow_mut().push(channel.to_owned());
                let found = self.missing.as_deref() != Some(channel);
                Ok(found.then(|| format!("peer:{channel}")))
            })
            .await?;
        Ok(())
    }

    async fn search_videos(
        &self,
        _channel: &str,
        _text: &str,
        _query: &MediaQuery,
    ) -> Result<Vec<ChannelVideo>, SourceError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn usernames_resolve_once_per_session_not_once_per_sweep() {
    let reader = ResolvingReader::default();
    let core = orchestrator();

    core.sweep_all(&reader).await;
    core.sweep_all(&reader).await;
    core.sweep_all(&reader).await;

    assert_eq!(reader.resolves.borrow().len(), allowlist().len());
}

#[tokio::test]
async fn a_forgotten_or_missing_channel_resolves_again_next_sweep() {
    let missing = channel_name(1);
    let reader = ResolvingReader {
        missing: Some(missing.clone()),
        ..ResolvingReader::default()
    };
    let core = orchestrator();
    let stale = channel_name(0);

    core.sweep_all(&reader).await;
    reader.peers.forget(&stale);
    core.sweep_all(&reader).await;

    assert_eq!(
        reader.resolves_of(&stale),
        2,
        "a stale address is re-resolved"
    );
    assert_eq!(reader.resolves_of(&missing), 2, "absence is not cached");
    assert_eq!(reader.resolves_of(&channel_name(2)), 1);
}

// --- draining ----------------------------------------------------------

#[tokio::test]
async fn only_completed_windows_drain_and_an_open_one_stays_pending() {
    let reader = FakeReader::default().with(
        &channel_name(0),
        Channel {
            history: vec![
                msg(1, "protest in Kyiv", FINISHED_MESSAGE_TS),
                msg(2, "flooding in Nairobi", OPEN_MESSAGE_TS),
            ],
            ..Channel::default()
        },
    );
    let core = orchestrator();

    core.sweep_all(&reader).await;
    // This is exactly what `SignalSource::fetch` does after `sweep_all`; it
    // differs only in passing `Utc::now()`, which a test cannot pin.
    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));

    assert_eq!(
        records.len(),
        1,
        "the in-progress window is not drained yet"
    );
    match &records[0] {
        RawRecord::ChatterRollup(rollup) => {
            assert_eq!(rollup.place_name, "Kyiv");
            assert_eq!(rollup.topic, "protest");
            assert_eq!(rollup.post_count, 1);
        }
        other => panic!("expected a chatter rollup, got {other:?}"),
    }

    // Once its window has closed, the second one comes through.
    let later = core.drain_completed(ts(OPEN_MESSAGE_TS + WINDOW_SECS * 2));
    assert_eq!(later.len(), 1);
}

/// The chatter boundary, asserted at the layer that could break it.
///
/// `ChatterRollup` carries `(place, topic, window) -> count` and nothing else
/// — never post text, author identity, message ids, or URLs (CLAUDE.md rule 2,
/// docs/SAFETY_AND_PRIVACY.md hard rule 6). The ingest leg streams message
/// text through a callback and drops it in the same call precisely so it
/// cannot end up here. If this test fails, a message body has leaked into an
/// aggregate, and that is a product-rule violation, not a failing assertion to
/// relax.
#[tokio::test]
async fn no_raw_message_text_reaches_a_rollup() {
    const BODY: &str = "protest in Kyiv, filmed by a named eyewitness at 12 Example Street";
    let reader = FakeReader::default().with(
        &channel_name(0),
        Channel {
            history: vec![msg(1, BODY, FINISHED_MESSAGE_TS)],
            ..Channel::default()
        },
    );
    let core = orchestrator();

    core.sweep_all(&reader).await;
    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));
    assert_eq!(records.len(), 1);

    let RawRecord::ChatterRollup(rollup) = &records[0] else {
        panic!("expected a chatter rollup");
    };
    // Debug covers every field, including any added later without reading this.
    let rendered = format!("{rollup:?}");
    for fragment in ["filmed", "eyewitness", "Example Street", "12"] {
        assert!(
            !rendered.contains(fragment),
            "message text leaked into a rollup: {rendered}"
        );
    }
    assert!(
        !rendered.contains(BODY),
        "message text leaked into a rollup"
    );
    // The place and topic labels are the aggregate; they come from the
    // gazetteer, not from the post.
    assert_eq!(rollup.place_name, "Kyiv");
    assert_eq!(rollup.topic, "protest");
    assert_eq!(rollup.post_count, 1);
    // And the ingest log excerpt is built by hand for the same reason.
    assert!(!records[0].excerpt(4_096).contains("eyewitness"));
}

// --- the media leg -----------------------------------------------------

#[tokio::test]
async fn the_server_filter_is_rechecked_before_a_row_promises_a_video() {
    let channel = channel_name(0);
    let reader = FakeReader::default().with(
        &channel,
        Channel {
            videos: vec![
                video(1, Some("video/mp4"), FINISHED_MESSAGE_TS),
                // Counted as video server-side, not playable in fact.
                video(2, Some("application/pdf"), FINISHED_MESSAGE_TS),
                ChannelVideo {
                    has_document: false,
                    ..video(3, Some("video/mp4"), FINISHED_MESSAGE_TS)
                },
            ],
            ..Channel::default()
        },
    );

    let hits = search_all(&reader, &query(10)).await.unwrap();

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].url, format!("https://t.me/{channel}/1"));
    assert_eq!(hits[0].origin, format!("@{channel}"));
    assert_eq!(hits[0].provider, Provider::Telegram);
}

#[tokio::test]
async fn media_hits_merge_across_channels_and_truncate_to_the_query_limit() {
    let reader = FakeReader::default().everywhere(Channel {
        videos: vec![
            video(1, Some("video/mp4"), FINISHED_MESSAGE_TS),
            video(2, Some("video/mp4"), FINISHED_MESSAGE_TS + 60),
        ],
        ..Channel::default()
    });

    let all = search_all(&reader, &query(1_000)).await.unwrap();
    assert_eq!(all.len(), allowlist().len() * 2);
    assert!(
        all.windows(2).all(|w| w[0].ts_utc >= w[1].ts_utc),
        "merged hits are newest-first"
    );

    let capped = search_all(&reader, &query(3)).await.unwrap();
    assert_eq!(capped.len(), 3);
}

#[tokio::test]
async fn one_failing_channel_is_skipped_but_every_channel_failing_is_an_error() {
    let partial = FakeReader::default()
        .everywhere(Channel {
            videos: vec![video(1, Some("video/mp4"), FINISHED_MESSAGE_TS)],
            ..Channel::default()
        })
        .with(
            &channel_name(0),
            Channel {
                fails: true,
                ..Channel::default()
            },
        );
    let survivors = search_all(&partial, &query(1_000)).await.unwrap();
    assert_eq!(
        survivors.len(),
        allowlist().len() - 1,
        "a dead channel must not empty the panel"
    );

    let all_dead = FakeReader::default().everywhere(Channel {
        fails: true,
        ..Channel::default()
    });
    let err = search_all(&all_dead, &query(1_000)).await.unwrap_err();
    assert!(
        err.to_string().contains("every telegram channel search"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn an_unusable_query_never_reaches_a_channel() {
    let reader = FakeReader::default();

    // No place left after sanitising.
    let mut q = query(10);
    q.place = "***".into();
    assert!(search_all(&reader, &q).await.unwrap().is_empty());

    // End before start.
    let mut q = query(10);
    q.end = q.start;
    assert!(search_all(&reader, &q).await.unwrap().is_empty());

    assert!(
        reader.searches.borrow().is_empty(),
        "an invalid query must not be sent anywhere"
    );
}

// --- the classified catalog path (M10) -----------------------------------

/// An orchestrator built from a catalog sweeps exactly the file's channels,
/// not the built-in allowlist, and each channel's asserted class travels
/// with its messages into the rollup.
#[tokio::test]
async fn a_catalog_orchestrator_sweeps_its_own_channels_under_their_classes() {
    let channels = vec![
        source_telegram::Channel {
            name: "neutralmonitor".into(),
            class: core_types::ChannelClass::Monitor,
        },
        source_telegram::Channel {
            name: "staterun".into(),
            class: core_types::ChannelClass::State,
        },
    ];
    let core = ChannelOrchestrator::with_channels(
        ChatterAccumulator::from_bundled(WINDOW_SECS).unwrap(),
        channels,
    );
    let reader = FakeReader::default()
        .with(
            "neutralmonitor",
            Channel {
                history: vec![msg(1, "protest in Kyiv", FINISHED_MESSAGE_TS)],
                ..Channel::default()
            },
        )
        .with(
            "staterun",
            Channel {
                history: vec![msg(2, "protest in Kyiv", FINISHED_MESSAGE_TS)],
                ..Channel::default()
            },
        );

    core.sweep_all(&reader).await;

    assert_eq!(reader.sweeps().len(), 2, "exactly the catalog's channels");
    assert!(
        reader
            .sweeps()
            .iter()
            .all(|call| call.channel != channel_name(0))
    );

    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));
    let mut classes: Vec<_> = records
        .iter()
        .map(|record| match record {
            RawRecord::ChatterRollup(rollup) => rollup.channel_class,
            other => panic!("expected a chatter rollup, got {other:?}"),
        })
        .collect();
    classes.sort();
    assert_eq!(
        classes,
        vec![
            core_types::ChannelClass::Monitor,
            core_types::ChannelClass::State
        ],
        "the same place/topic/window rolls up per class lane, never summed"
    );
}

/// The catalog's `region` is provenance, never geolocation: a post is placed
/// only by its own text. A channel whose region is "ukraine" posting about
/// Nairobi lands in Nairobi.
#[tokio::test]
async fn a_channels_region_never_places_its_posts() {
    let core = ChannelOrchestrator::with_channels(
        ChatterAccumulator::from_bundled(WINDOW_SECS).unwrap(),
        vec![source_telegram::Channel {
            name: "regional".into(),
            class: core_types::ChannelClass::Monitor,
        }],
    );
    let reader = FakeReader::default().with(
        "regional",
        Channel {
            history: vec![msg(1, "flooding in Nairobi", FINISHED_MESSAGE_TS)],
            ..Channel::default()
        },
    );

    core.sweep_all(&reader).await;
    let records = core.drain_completed(ts(OPEN_WINDOW_NOW));
    assert_eq!(records.len(), 1);
    let RawRecord::ChatterRollup(rollup) = &records[0] else {
        panic!("expected a chatter rollup");
    };
    assert_eq!(rollup.place_name, "Nairobi");
}
