//! The network path (feature `live`): MTProto over a real Telegram account
//! session, polled on a fixed cadence like NOAA/IODA (not streamed — unlike
//! Bluesky, Telegram has no keyless public firehose).
//!
//! **Login is a one-time, out-of-band step.** Telegram's account login needs
//! a phone number and an SMS/app code, which cannot be automated from a
//! long-lived worker/desktop process. `examples/login_setup.rs` is a small
//! interactive tool: run it once, and it saves a local session file (see
//! [`crate::file_session`] for why that file is JSON and not SQLite).
//! Every subsequent run of the real source just opens that file — no further
//! interaction. If the file is missing or not yet authorized, [`fetch`]
//! returns a clear error naming the setup command rather than trying to
//! prompt for input from inside a GUI app or headless worker.
//!
//! **This module is deliberately thin.** Everything that decides *what* to
//! sweep, what to keep, and what to do when a channel fails lives in ungated
//! [`crate::ChannelOrchestrator`] / [`crate::search_all`], behind the
//! [`ChannelReader`] seam, where it is testable without a session. What is
//! left here is resolve, iterate, map — the part no fake could honestly
//! stand in for anyway.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};
use grammers_client::media::Media;
use grammers_client::session::types::PeerRef;
use grammers_client::tl::enums::MessagesFilter;
use grammers_client::{Client, InvocationError};
use grammers_mtsender::{AutoSleep, ConnectionParams, SenderPool};
use media_search::{MediaHit, MediaQuery};
use tokio::sync::OnceCell;

use crate::file_session::FileSession;
use crate::media::ChannelVideo;
use crate::{ChannelOrchestrator, ChannelReader, PeerCache, media};

/// The longest server flood wait the client sleeps through on its own.
///
/// grammers' default is 60 s, slept inline on the shared ingest thread. A
/// longer wait now comes back as an error instead, which the sweep already
/// logs and skips per channel, and [`crate::PER_CHANNEL_DEADLINE`] bounds
/// what short waits can add up to.
const FLOOD_SLEEP_THRESHOLD: Duration = Duration::from_secs(5);

/// grammers 0.12 dates are `jiff` timestamps; this crate's seam
/// ([`crate::ChannelReader`]) and every consumer speak `chrono`. Telegram
/// dates are whole Unix seconds, so this is lossless.
fn to_chrono(ts: jiff::Timestamp) -> DateTime<Utc> {
    DateTime::from_timestamp(ts.as_second(), 0).unwrap_or_default()
}

/// The inverse, for `search_messages`' `min_date`/`max_date`, which send
/// whole seconds anyway.
fn to_jiff(dt: DateTime<Utc>) -> Result<jiff::Timestamp, SourceError> {
    jiff::Timestamp::from_second(dt.timestamp())
        .map_err(|e| SourceError::Other(format!("media query date out of range: {e}")))
}

struct Conn {
    client: Client,
    /// Keeps the connection-driving task alive for as long as the source
    /// lives; never polled directly again after being spawned.
    _runner: tokio::task::JoinHandle<()>,
}

/// Live Telegram adapter: MTProto over a curated public-channel allowlist
/// ([`crate::ALLOWED_CHANNELS`]).
pub struct TelegramSource {
    api_id: i32,
    session_path: String,
    conn: OnceCell<Conn>,
    /// Usernames resolved this session; see [`PeerCache`].
    peers: PeerCache<PeerRef>,
    ingest: ChannelOrchestrator,
    /// Open the session file without writing it back. See
    /// [`TelegramSource::read_only`].
    read_only: bool,
    /// `(unread, total)` channels from the last fetch, when it was partial.
    /// See [`TelegramSource::last_fetch_shortfall`].
    last_shortfall: Mutex<Option<(usize, usize)>>,
}

impl TelegramSource {
    /// Build from `TELEGRAM_API_ID` and `LES_TELEGRAM_SESSION_FILE`. Neither
    /// env var present means the source isn't configured — `Ok(None)`, same
    /// as ACLED's credential-gated pattern, not an error. `TELEGRAM_API_HASH`
    /// is deliberately not read here: it's needed only for the interactive
    /// login in `examples/login_setup.rs`, never for polling an
    /// already-authorized session.
    ///
    /// `LES_TELEGRAM_CHANNEL_CATALOG`, when set, points at the M10 classified
    /// channel catalog (see [`crate::catalog`]) and **replaces** the
    /// compiled-in neutral allowlist for both legs of this source: ingest
    /// sweeps exactly the file's channels under their asserted classes, and
    /// the media leg searches the same list with class-labelled attribution.
    /// A catalog that fails validation is a hard error here — starting on the
    /// built-in list instead would silently sweep a different set than the
    /// operator configured.
    ///
    /// This does not touch the network or open the session file yet — that
    /// happens lazily on the first [`SignalSource::fetch`], inside an async
    /// context (opening a grammers session is itself async). If the session
    /// turns out not to be logged in, that surfaces as a `fetch` error
    /// naming the setup command, not here.
    pub fn from_env() -> Result<Option<Self>, SourceError> {
        let (Ok(api_id_raw), Ok(session_path)) = (
            std::env::var("TELEGRAM_API_ID"),
            std::env::var("LES_TELEGRAM_SESSION_FILE"),
        ) else {
            return Ok(None);
        };
        if api_id_raw.trim().is_empty() || session_path.trim().is_empty() {
            return Ok(None);
        }
        let api_id = api_id_raw
            .trim()
            .parse::<i32>()
            .map_err(|e| SourceError::Other(format!("TELEGRAM_API_ID must be an integer: {e}")))?;
        let ingest = match std::env::var("LES_TELEGRAM_CHANNEL_CATALOG") {
            Ok(path) if !path.trim().is_empty() => {
                let entries = crate::catalog::load(std::path::Path::new(path.trim()))
                    .map_err(SourceError::Other)?;
                tracing::info!(
                    channels = entries.len(),
                    path = path.trim(),
                    "telegram channel catalog loaded; replacing the built-in allowlist"
                );
                ChannelOrchestrator::from_catalog(chatter::DEFAULT_WINDOW_SECS, &entries)?
            }
            _ => ChannelOrchestrator::from_bundled(chatter::DEFAULT_WINDOW_SECS)?,
        };
        Ok(Some(Self {
            api_id,
            session_path,
            conn: OnceCell::new(),
            peers: PeerCache::new(),
            ingest,
            read_only: false,
            last_shortfall: Mutex::new(None),
        }))
    }

    /// Use the login on disk without writing back to it.
    ///
    /// For the **second** client on one session file — the desktop runs this
    /// source twice: once polling chatter, once answering
    /// [`TelegramSource::search_media`]. Two writers would take turns
    /// overwriting each other's cached peers and pay for it in
    /// `resolve_username` flood waits, so the media instance reads only. See
    /// [`FileSession::load_read_only`] for why that costs nothing.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Open (or reuse) the MTProto connection. On failure the cell stays
    /// uninitialized, so the next `fetch` retries rather than being stuck.
    async fn ensure_conn(&self) -> Result<&Client, SourceError> {
        let conn =
            self.conn
                .get_or_try_init(|| async {
                    let session = if self.read_only {
                        FileSession::load_read_only(&self.session_path)
                    } else {
                        FileSession::load(&self.session_path)
                    }
                    .map_err(|e| {
                        SourceError::Other(format!(
                            "opening telegram session file `{}`: {e}",
                            self.session_path
                        ))
                    })?;
                    let session = Arc::new(session);
                    // grammers 0.12 moved the retry policy from the client
                    // to the sender pool. `tries: 1` keeps 0.10's behavior:
                    // at most one retry, and only for a short flood wait or
                    // an I/O error.
                    let SenderPool { runner, handle, .. } = SenderPool::with_configuration(
                        Arc::clone(&session),
                        self.api_id,
                        ConnectionParams {
                            retry_policy: Box::new(AutoSleep {
                                tries: std::num::NonZeroU32::MIN,
                                threshold: FLOOD_SLEEP_THRESHOLD,
                                io_errors_as_flood_of: Some(Duration::from_secs(1)),
                            }),
                            ..ConnectionParams::default()
                        },
                    );
                    let client = Client::new(handle);
                    let runner_task = tokio::spawn(runner.run());
                    let authorized = client.is_authorized().await.map_err(|e| {
                        SourceError::Other(format!("checking telegram session: {e}"))
                    })?;
                    if !authorized {
                        return Err(SourceError::Other(format!(
                            "telegram session `{}` is not logged in — run `cargo run -p \
                         source-telegram --features live --example login_setup` once to create it",
                            self.session_path
                        )));
                    }
                    Ok(Conn {
                        client,
                        _runner: runner_task,
                    })
                })
                .await?;
        Ok(&conn.client)
    }

    fn reader<'a>(&'a self, client: &'a Client) -> GrammersReader<'a> {
        GrammersReader {
            client,
            peers: &self.peers,
        }
    }

    /// `(unread, total)` channels when the last fetch read some channels but
    /// not all; `None` after a full sweep or a failed fetch. A count, never a
    /// channel name, so a status line can say "partial" without naming one.
    pub fn last_fetch_shortfall(&self) -> Option<(usize, usize)> {
        *self
            .last_shortfall
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_shortfall(&self, value: Option<(usize, usize)>) {
        *self
            .last_shortfall
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
    }

    /// On-demand video lookup across the allowlist — the user-directed
    /// exception to this crate's aggregate-only rule. The bounds, and why
    /// they hold, are documented on [`crate::search_all`]; this only supplies
    /// the connection.
    pub async fn search_media(&self, query: &MediaQuery) -> Result<Vec<MediaHit>, SourceError> {
        // `search_all` rejects these too, but checking before `ensure_conn`
        // keeps an unusable query from opening a session for nothing.
        if !query.is_valid() || media::query_text(&query.place, &query.topic).is_none() {
            return Ok(Vec::new());
        }
        let client = self.ensure_conn().await?;
        crate::search_all(&self.reader(client), query).await
    }
}

impl SignalSource for TelegramSource {
    fn id(&self) -> SourceId {
        SourceId::Telegram
    }

    /// Sweep every allowlisted channel, then drain whatever chatter windows
    /// completed. `window` is ignored, like Bluesky: each channel's own
    /// high-water mark already bounds the sweep to new messages, so there's
    /// no separate query window to honor.
    ///
    /// A sweep that read no channel at all is a failed fetch (the first
    /// channel error, or the timeout), so the scheduler degrades and backs
    /// off instead of reporting a healthy empty cycle. Completed windows
    /// stay in the accumulator and drain on the next good sweep.
    async fn fetch(
        &self,
        _window: TimeWindow,
        _filters: &SourceFilters,
    ) -> Result<Vec<RawRecord>, SourceError> {
        self.set_shortfall(None);
        let client = self.ensure_conn().await?;
        let report = self.ingest.sweep_all(&self.reader(client)).await;
        if report.all_unread() {
            return Err(report.into_error());
        }
        self.set_shortfall(report.shortfall());
        Ok(self.ingest.drain_completed(chrono::Utc::now()))
    }

    fn normalize(&self, raw: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
        match raw {
            RawRecord::ChatterRollup(rollup) => {
                chatter::normalize_rollup(rollup, SourceId::Telegram)
            }
            other => Err(NormalizeError::InvalidValue {
                field: "record",
                detail: format!("telegram source received a foreign record: {other:?}"),
            }),
        }
    }
}

/// The grammers half of the seam.
struct GrammersReader<'a> {
    client: &'a Client,
    peers: &'a PeerCache<PeerRef>,
}

/// Whether a read failed because the cached address itself is no good (the
/// channel went private, was deleted, or its id no longer resolves), as
/// opposed to a timeout, a flood wait, or a dropped connection.
fn stale_peer(e: &InvocationError) -> bool {
    e.is("CHANNEL_*") || e.is("PEER_ID_INVALID")
}

impl GrammersReader<'_> {
    /// Resolve a public username to something addressable, once per session
    /// (see [`PeerCache`]).
    ///
    /// `Ok(None)` means the channel is not there — renamed, deleted, or never
    /// public. That is absence, not failure, and the caller treats it as
    /// such; only a real error gets counted against a channel.
    async fn peer(&self, channel: &str) -> Result<Option<PeerRef>, SourceError> {
        self.peers
            .get_or_resolve(channel, || self.resolve(channel))
            .await
    }

    /// The uncached lookup: one `contacts.ResolveUsername` round trip.
    async fn resolve(&self, channel: &str) -> Result<Option<PeerRef>, SourceError> {
        let peer = self
            .client
            .resolve_username(channel)
            .await
            .map_err(|e| SourceError::Other(format!("resolving @{channel}: {e}")))?;
        let Some(peer) = peer else {
            tracing::warn!(channel, "telegram channel not found; skipping");
            return Ok(None);
        };
        let peer_ref = peer
            .to_ref()
            .await
            .map_err(|e| SourceError::Other(format!("addressing @{channel}: {e}")))?;
        if peer_ref.is_none() {
            tracing::warn!(
                channel,
                "telegram channel has no addressable peer; skipping"
            );
        }
        Ok(peer_ref)
    }
}

impl ChannelReader for GrammersReader<'_> {
    async fn sweep_history(
        &self,
        channel: &str,
        after: Option<i32>,
        limit: usize,
        on_message: &mut dyn FnMut(i32, &str, DateTime<Utc>),
    ) -> Result<(), SourceError> {
        let Some(peer_ref) = self.peer(channel).await? else {
            return Ok(());
        };
        let mut iter = self.client.iter_messages(peer_ref);
        iter = match after {
            Some(id) => iter.offset_id(id).reverse(true).limit(limit),
            None => iter.limit(limit),
        };
        // grammers 0.12 speaks API layer 233, where a post may carry its text
        // only as a `rich_message` (page blocks) and `text()` is then empty.
        // Such posts fold in as text-less; count them so a live run shows
        // whether that gap is real before anyone writes a block flattener.
        let mut rich_only = 0usize;
        loop {
            match iter.next().await {
                // Borrowed, folded into the accumulator, and gone — nothing
                // here accumulates message text.
                Ok(Some(msg)) => {
                    if msg.text().is_empty() && msg.rich_message().is_some() {
                        rich_only += 1;
                    }
                    on_message(msg.id(), msg.text(), to_chrono(msg.date()));
                }
                Ok(None) => {
                    if rich_only > 0 {
                        tracing::info!(
                            channel,
                            rich_only,
                            "telegram posts with rich-message text only; their text is not scanned"
                        );
                    }
                    return Ok(());
                }
                Err(e) => {
                    if stale_peer(&e) {
                        self.peers.forget(channel);
                    }
                    return Err(SourceError::Other(format!("reading @{channel}: {e}")));
                }
            }
        }
    }

    async fn search_videos(
        &self,
        channel: &str,
        text: &str,
        query: &MediaQuery,
    ) -> Result<Vec<ChannelVideo>, SourceError> {
        let Some(peer_ref) = self.peer(channel).await? else {
            return Ok(Vec::new());
        };

        // `min_date`/`max_date` want a `jiff` timestamp; the query carries
        // UTC, so this is a representation change, not a shift.
        let mut iter = self
            .client
            .search_messages(peer_ref)
            .query(text)
            .filter(MessagesFilter::InputMessagesFilterVideo)
            .min_date(to_jiff(query.start)?)
            .max_date(to_jiff(query.end)?)
            .limit(media::PER_CHANNEL_LIMIT);

        let mut found = Vec::new();
        loop {
            let msg = match iter.next().await {
                Ok(Some(m)) => m,
                Ok(None) => break,
                Err(e) => {
                    if stale_peer(&e) {
                        self.peers.forget(channel);
                    }
                    return Err(SourceError::Other(format!("searching @{channel}: {e}")));
                }
            };
            // Only the message id, its own caption, and its date are read —
            // never `sender()`.
            let document = match msg.media() {
                Some(Media::Document(doc)) => Some((
                    doc.mime_type().map(str::to_owned),
                    doc.name().map(str::to_owned),
                )),
                _ => None,
            };
            let has_document = document.is_some();
            let (mime_type, file_name) = document.unwrap_or((None, None));
            found.push(ChannelVideo {
                id: msg.id(),
                caption: msg.text().to_owned(),
                date: to_chrono(msg.date()),
                mime_type,
                file_name,
                has_document,
            });
        }
        Ok(found)
    }
}
