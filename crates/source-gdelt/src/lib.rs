//! GDELT source adapter (M3). Live, keyless ingestion of global media
//! attention and events.
//!
//! Two independent code paths, per the GDELT reality (see "GDELT
//! normalization" in docs/DATA_MODEL.md):
//! - [`doc`] — the DOC 2.0 `artlist` **JSON API**: media-attention
//!   observations, geocoded to the source country ([`GdeltSource::fetch`]).
//! - [`events`] — the 15-minute Events **CSV-zip dumps**: discrete CAMEO
//!   events with coordinates ([`GdeltSource::fetch_events`]).
//! - [`mentions`] — the 15-minute Mentions **CSV-zip dumps**: which outlets
//!   reported a stored event again in a later window
//!   ([`GdeltSource::fetch_mentions_from`]). Reporting breadth, never truth.
//!
//! GDELT is free to use **with attribution** (see README and the About panel).
//! Rate-limiting/backoff and the fetch scheduler arrive with the ingest loop;
//! this adapter is the fetch + normalize surface those will drive. Parsing and
//! normalization are pure and fully offline-testable; only the `fetch*` methods
//! touch the network.

pub mod country;
pub mod doc;
pub mod events;
pub mod gkg;
pub mod gkg_science;
pub mod gkg_themes;
pub mod mentions;
pub mod sched;

use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};

pub use doc::DocQuery;

/// The public DOC 2.0 endpoint (keyless).
pub const DOC_ENDPOINT: &str = "https://api.gdeltproject.org/api/v2/doc/doc";

/// Pointer to the current 15-minute Events dump (`<size> <md5> <url>` lines).
/// HTTPS directly: the `http://` form only answers a 301 to it. Served
/// `private, max-age=0`, so it is always fresh — unlike the files it names
/// (see [`GCS_ORIGIN`]).
pub const EVENTS_LASTUPDATE_URL: &str = "https://data.gdeltproject.org/gdeltv2/lastupdate.txt";

/// The URL prefixes under which `lastupdate.txt` names dump files.
pub const DUMP_PUBLISHED_PREFIXES: [&str; 2] = [
    "http://data.gdeltproject.org/",
    "https://data.gdeltproject.org/",
];

/// The same public bucket read through the Cloud Storage XML endpoint, which
/// dump files are fetched from instead of `data.gdeltproject.org`.
///
/// `data.gdeltproject.org` is the bucket's website endpoint behind Google's
/// edge cache, and it caches a **404** for `public, max-age=3600`. GDELT
/// rewrites `lastupdate.txt` (itself uncached) within minutes of uploading a
/// window, and any client anywhere that asks for a dump before it lands
/// poisons that edge for up to an hour: the file is on the bucket, yet this
/// host keeps answering `404 Not Found` (observed live: 22 of 29 Events
/// cycles failed this way while the origin served every file). The XML
/// endpoint caches only successes and answers a missing object with
/// `private, max-age=0`. Same objects, same bytes, same ETag (the MD5).
pub const GCS_ORIGIN: &str = "https://storage.googleapis.com/data.gdeltproject.org/";

/// Seconds in one GDELT 15-minute dump window.
pub const DUMP_WINDOW_SECS: i64 = 15 * 60;

/// Adapter version recorded in the coverage ledger (docs/ROADMAP.md § M9.1
/// A4). Bump when a leg's output shape changes in a way that would make
/// previously recorded coverage misleading (new columns, changed semantics),
/// not on every release.
///
/// Not bumped for M9.1 A3 (DOC now keeps unknown-country articles unlocated
/// instead of dropping them): only the GKG backfill reads the ledger, the
/// constant is shared by all legs, and a bump would force a GKG re-backfill.
pub const COVERAGE_ADAPTER_VERSION: &str = "1";

/// The coverage-ledger `provider` strings for the three GDELT legs. One
/// [`SourceId`] (`gdelt`) is three adapters, so the ledger keys by leg.
pub const COVERAGE_PROVIDER_DOC: &str = "doc";
pub const COVERAGE_PROVIDER_EVENTS: &str = "events";
pub const COVERAGE_PROVIDER_GKG: &str = "gkg";

/// Deterministic config identity for a leg, so the coverage ledger can tell
/// "this window was fetched with that query/config" from a changed one. FNV-1a
/// over the NUL-joined parts (the same stable hash as `core_types::event_id`).
pub fn config_hash(parts: &[&str]) -> String {
    let mut buf = Vec::new();
    for part in parts {
        buf.extend_from_slice(part.as_bytes());
        buf.push(0);
    }
    format!("{:016x}", core_types::fnv1a64(&buf))
}

/// One fetched 15-minute dump: the normalized rows plus the coverage window
/// they came from and the transport's ETag (the object MD5 for GDELT dumps).
/// The ETag lets the ledger verify a window's identity without re-parsing it
/// (docs/adr/0002-gdelt-gkg-over-geo.md).
#[derive(Debug)]
pub struct DumpFetch {
    pub rows: Vec<RawRecord>,
    /// Epoch seconds of the 15-minute window start (inclusive).
    pub window_start: i64,
    /// Epoch seconds of the window end (exclusive); `start + 900`.
    pub window_end: i64,
    /// The object ETag when the transport provided one.
    pub etag: Option<String>,
}

/// The newest published dump of one kind, unzipped, before its rows are
/// typed: the shared middle of [`GdeltSource::fetch_events`] and
/// [`GdeltSource::fetch_gkg`].
struct LatestDump {
    csv: String,
    window_start: i64,
    etag: Option<String>,
}

impl LatestDump {
    fn into_fetch(self, rows: Vec<RawRecord>) -> DumpFetch {
        DumpFetch {
            rows,
            window_start: self.window_start,
            window_end: self.window_start + DUMP_WINDOW_SECS,
            etag: self.etag,
        }
    }
}

/// A broad civic-attention default query. Callers can override it; theme
/// filters passed to [`SignalSource::fetch`] refine it further. Includes
/// drug-policy trafficking/overdose coverage alongside the general civic
/// terms — a topical widening of the query, not a new `EventKind`: DOC
/// results are always `EventKind::NewsAttention`, so this is exactly the
/// "media attention" half of the attention/event-data split (CLAUDE.md),
/// never a claim about ground-truth events.
///
/// **Every term must be a bare word.** DOC 2.0 documents `"exact phrase"`
/// syntax, and it does work in a query built only of phrases — but a quoted
/// phrase used as an alternative *inside* a parenthesized `OR` group is
/// rejected, and the rejection arrives as **HTTP 200 with a plain-text body**
/// ("One or more of your parenthetical clauses had an error in it."), not as
/// an error status. An earlier revision carried `"drug trafficking"` and
/// `"overdose crisis"` here and silently returned zero articles on every
/// call for as long as it stood: the whole media-attention half of the
/// dashboard was empty while the Events path kept working, so the app looked
/// merely quiet rather than broken. Probe any change to this constant against
/// the live endpoint — the documented syntax is not the accepted syntax.
pub const DEFAULT_QUERY: &str = "(protest OR unrest OR flood OR earthquake OR wildfire OR \
     election OR strike OR narcotics OR trafficking OR overdose)";

/// Live GDELT adapter over the DOC 2.0 JSON API.
///
/// Holds a configured [`reqwest::Client`] and the DOC query to run. `fetch`
/// maps the time window onto `startdatetime`/`enddatetime`; `normalize`
/// dispatches on [`RawRecord`]. The set of sources is closed, so the app uses
/// this concrete type (no trait objects).
pub struct GdeltSource {
    http: reqwest::Client,
    doc_endpoint: String,
    events_lastupdate_url: String,
    /// Dump-URL prefixes rewritten to `dump_origin` before fetching.
    dump_published_prefixes: Vec<String>,
    dump_origin: String,
    query: String,
    themes: Vec<String>,
    max_records: u32,
}

impl GdeltSource {
    /// Build an adapter with the default civic query against the live DOC
    /// endpoint. Fails only if the HTTP client cannot be constructed.
    pub fn new() -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("live-earth-signals/", env!("CARGO_PKG_VERSION")))
            // Bound stalls so a dead network degrades promptly instead of hanging.
            // reqwest's connect timeout covers TCP *and* the TLS handshake, and
            // api.gdeltproject.org's handshake measured 8.5-9.8 s: a 10 s budget
            // failed requests that would have succeeded (ENGINEERING_NOTES).
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(std::time::Duration::from_secs(45))
            .build()
            .map_err(|e| SourceError::Other(format!("building http client: {e}")))?;
        Ok(Self {
            http,
            doc_endpoint: DOC_ENDPOINT.to_owned(),
            events_lastupdate_url: EVENTS_LASTUPDATE_URL.to_owned(),
            dump_published_prefixes: DUMP_PUBLISHED_PREFIXES.map(str::to_owned).to_vec(),
            dump_origin: GCS_ORIGIN.to_owned(),
            query: DEFAULT_QUERY.to_owned(),
            themes: Vec::new(),
            max_records: doc::MAX_RECORDS,
        })
    }

    /// Override the GDELT query expression and the theme tags stamped onto
    /// results (query provenance recorded on each event).
    pub fn with_query(mut self, query: impl Into<String>, themes: Vec<String>) -> Self {
        self.query = query.into();
        self.themes = themes;
        self
    }

    /// Override the DOC endpoint base (tests point this at a local server).
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.doc_endpoint = endpoint.into();
        self
    }

    /// Override the Events `lastupdate.txt` URL (tests point this locally).
    pub fn with_events_url(mut self, url: impl Into<String>) -> Self {
        self.events_lastupdate_url = url.into();
        self
    }

    /// Override where dump files are fetched from: a dump URL beginning with
    /// `published_prefix` is fetched from `origin` + the rest instead (the
    /// default maps `data.gdeltproject.org` to [`GCS_ORIGIN`]; tests point
    /// both at a local server).
    pub fn with_dump_origin(
        mut self,
        published_prefix: impl Into<String>,
        origin: impl Into<String>,
    ) -> Self {
        self.dump_published_prefixes = vec![published_prefix.into()];
        self.dump_origin = origin.into();
        self
    }

    /// Cap the records requested per DOC call (clamped to `1..=MAX_RECORDS`).
    pub fn with_max_records(mut self, max: u32) -> Self {
        self.max_records = max;
        self
    }

    /// Fetch the newest published 15-minute Events dump: read
    /// `lastupdate.txt`, pull the `export.CSV.zip` it names, unzip it, and hand
    /// back one [`RawRecord::GdeltEventCsv`] per row, with the dump's 15-minute
    /// coverage window and ETag. This is the discrete-event path, independent
    /// of DOC. When the named file is not published yet (GDELT rewrites
    /// `lastupdate.txt` before every file of the window has landed), the
    /// newest of the preceding [`events::MAX_PUBLISH_LAG_WINDOWS`] windows is
    /// used instead, and the returned window is the one actually fetched.
    /// Backfill of older dumps is a scheduler concern.
    pub async fn fetch_events(&self) -> Result<DumpFetch, SourceError> {
        let refs = self.fetch_lastupdate().await?;
        self.fetch_events_from(&refs).await
    }

    /// [`fetch_events`](Self::fetch_events) against an already-read
    /// `lastupdate.txt` ([`fetch_lastupdate`](Self::fetch_lastupdate)), so
    /// one cycle reads the pointer once and shares it between the Events
    /// and GKG legs.
    pub async fn fetch_events_from(
        &self,
        refs: &[events::DumpRef],
    ) -> Result<DumpFetch, SourceError> {
        let fetched = self
            .fetch_latest_dump(refs, "events", events::export_url)
            .await?;
        let rows: Vec<RawRecord> = events::rows(&fetched.csv)
            .map(|r| RawRecord::GdeltEventCsv(r.to_owned()))
            .collect();
        tracing::info!(records = rows.len(), "gdelt events fetched");
        Ok(fetched.into_fetch(rows))
    }

    /// Fetch the newest published 15-minute GKG 2.1 dump: read
    /// `lastupdate.txt`, pull the `gkg.csv.zip` it names, unzip it, and hand
    /// back one [`RawRecord::GdeltGkgCsv`] per row, with the dump's 15-minute
    /// coverage window and ETag. This is the story-location attention path
    /// (M9.1), independent of DOC and Events. Falls back to earlier windows
    /// exactly as [`fetch_events`](Self::fetch_events) does.
    pub async fn fetch_gkg(&self) -> Result<DumpFetch, SourceError> {
        let refs = self.fetch_lastupdate().await?;
        self.fetch_gkg_from(&refs).await
    }

    /// [`fetch_gkg`](Self::fetch_gkg) against an already-read
    /// `lastupdate.txt`, as [`fetch_events_from`](Self::fetch_events_from).
    pub async fn fetch_gkg_from(&self, refs: &[events::DumpRef]) -> Result<DumpFetch, SourceError> {
        let fetched = self.fetch_latest_dump(refs, "gkg", gkg::gkg_url).await?;
        let rows: Vec<RawRecord> = events::rows(&fetched.csv)
            .map(|r| RawRecord::GdeltGkgCsv(r.to_owned()))
            .collect();
        tracing::info!(records = rows.len(), "gdelt gkg fetched");
        Ok(fetched.into_fetch(rows))
    }

    /// Fetch the newest published 15-minute Mentions dump named by an
    /// already-read `lastupdate.txt`, and parse it into one [`mentions::Mention`]
    /// per (event, outlet) pair: event id, outlet name and mention time only,
    /// no URL, tone or text. Falls back to earlier windows exactly as
    /// [`fetch_events`](Self::fetch_events) does. Storage keeps only the
    /// mentions of events it already holds.
    pub async fn fetch_mentions_from(
        &self,
        refs: &[events::DumpRef],
    ) -> Result<Vec<mentions::Mention>, SourceError> {
        let fetched = self
            .fetch_latest_dump(refs, "mentions", mentions::mentions_url)
            .await?;
        let parsed = mentions::parse(&fetched.csv);
        tracing::info!(
            mentions = parsed.mentions.len(),
            skipped = parsed.skipped,
            "gdelt mentions fetched"
        );
        Ok(parsed.mentions)
    }

    /// Read and parse `lastupdate.txt`: the current 15-minute window's dump
    /// files (Events export, Mentions, GKG). Uncached upstream, so a fresh
    /// read always names the newest window.
    pub async fn fetch_lastupdate(&self) -> Result<Vec<events::DumpRef>, SourceError> {
        let lastupdate = self.get(&self.events_lastupdate_url).await?;
        let txt = lastupdate
            .text()
            .await
            .map_err(|e| SourceError::Http(http_detail(&e)))?;
        events::parse_lastupdate(&txt)
    }

    /// From parsed `lastupdate.txt` refs, pick one dump kind's URL with
    /// `select`, and fetch the newest *published* file of that kind: the
    /// named window, or
    /// failing a `404`, each preceding window in turn up to
    /// [`events::MAX_PUBLISH_LAG_WINDOWS`]. Only `404` means "not published
    /// yet"; any other failure (429, 5xx, transport) is returned at once so
    /// the scheduler backs off instead of this walking the archive.
    async fn fetch_latest_dump(
        &self,
        refs: &[events::DumpRef],
        kind: &'static str,
        select: fn(&[events::DumpRef]) -> Option<&str>,
    ) -> Result<LatestDump, SourceError> {
        let listed = select(refs)
            .ok_or_else(|| SourceError::Other(format!("lastupdate.txt has no {kind} dump")))?;
        let candidates = events::fallback_urls(listed, events::MAX_PUBLISH_LAG_WINDOWS)?;

        for (lag, url) in candidates.iter().enumerate() {
            let Some(resp) = self.get_dump(url).await? else {
                continue;
            };
            if lag > 0 {
                tracing::info!(
                    kind,
                    lag_windows = lag,
                    listed,
                    fetched = %url,
                    "gdelt dump named by lastupdate.txt not published yet; using newest published window"
                );
            }
            let window_start = events::window_start(url)?;
            let etag = header_etag(&resp);
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| SourceError::Http(http_detail(&e)))?;
            let csv = events::unzip_csv(&bytes)?;
            return Ok(LatestDump {
                csv,
                window_start,
                etag,
            });
        }
        let file = listed.rsplit('/').next().unwrap_or(listed);
        Err(SourceError::Http(format!(
            "{kind} dump not published yet: {file} and the {} windows before it are 404 Not Found",
            candidates.len() - 1
        )))
    }

    /// Fetch one historical GKG 2.1 15-minute window (English stream) by its
    /// window-start timestamp. GKG is static-file addressed
    /// (docs/adr/0002-gdelt-gkg-over-geo.md "Historical addressability"), so backfill is a
    /// direct file fetch with no query API in the path. Returns the rows plus
    /// the window and its ETag.
    pub async fn fetch_gkg_window(&self, window_start: i64) -> Result<DumpFetch, SourceError> {
        let url = gkg::window_url(window_start);
        let resp = self.get_dump(&url).await?.ok_or_else(|| {
            SourceError::Http(format!("gkg window not published: {url} is 404 Not Found"))
        })?;
        let etag = header_etag(&resp);
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| SourceError::Http(http_detail(&e)))?;
        let csv = events::unzip_csv(&bytes)?;
        let rows: Vec<RawRecord> = events::rows(&csv)
            .map(|r| RawRecord::GdeltGkgCsv(r.to_owned()))
            .collect();
        Ok(DumpFetch {
            rows,
            window_start,
            window_end: window_start + DUMP_WINDOW_SECS,
            etag,
        })
    }

    /// GET a URL, mapping a 429 to [`SourceError::RateLimited`] (with any
    /// `Retry-After`) and other non-2xx to [`SourceError::Http`], so the
    /// scheduler can back off. Both fetch paths share this.
    async fn get(&self, url: &str) -> Result<reqwest::Response, SourceError> {
        self.send(url)
            .await?
            .error_for_status()
            .map_err(|e| SourceError::Http(http_detail(&e)))
    }

    /// GET one dump file, read from the bucket origin rather than the
    /// caching website host (see [`GCS_ORIGIN`]). A `404 Not Found` is
    /// `Ok(None)`: for a static dump that means "not published yet", not a
    /// failure. Should the origin ever refuse anonymous reads (401/403), the
    /// published URL is tried as is, so this degrades to the old path rather
    /// than failing outright.
    async fn get_dump(&self, url: &str) -> Result<Option<reqwest::Response>, SourceError> {
        if let Some(origin) =
            events::rebase_url(url, &self.dump_published_prefixes, &self.dump_origin)
        {
            let resp = self.send(&origin).await?;
            match resp.status() {
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                    tracing::warn!(
                        status = resp.status().as_u16(),
                        %origin,
                        "gdelt dump origin refused the read; using the published URL"
                    );
                }
                _ => return published(resp),
            }
        }
        published(self.send(url).await?)
    }

    /// Send a GET, mapping transport errors and a 429 (with any
    /// `Retry-After`) to [`SourceError`]; other statuses pass through.
    async fn send(&self, url: &str) -> Result<reqwest::Response, SourceError> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| SourceError::Http(http_detail(&e)))?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after_secs = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            return Err(SourceError::RateLimited { retry_after_secs });
        }
        Ok(resp)
    }

    /// The DOC query this fetch will issue for `window`, incorporating any
    /// theme filter. Exposed so the scheduler/tests can inspect the request
    /// without performing it.
    pub fn doc_query(&self, window: TimeWindow, filters: &SourceFilters) -> DocQuery {
        // A theme filter refines the query and becomes the results' tags;
        // otherwise the configured query and tags stand.
        let (query, themes) = match filters.themes.as_deref() {
            Some(themes) if !themes.is_empty() => (theme_query(themes), themes.to_vec()),
            _ => (self.query.clone(), self.themes.clone()),
        };
        DocQuery {
            query,
            window,
            max_records: self.max_records,
            themes,
        }
    }
}

/// A dump response as "published or not": `404` is `None`, other non-2xx an
/// error.
fn published(resp: reqwest::Response) -> Result<Option<reqwest::Response>, SourceError> {
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    resp.error_for_status()
        .map(Some)
        .map_err(|e| SourceError::Http(http_detail(&e)))
}

/// Flatten a `reqwest::Error` and its cause chain into one string.
///
/// `reqwest::Error`'s `Display` is only the outermost layer — "error sending
/// request" — and the cause that tells you *what* went wrong (DNS failure,
/// TLS handshake, connect timeout, connection reset) lives in `source()`.
/// This string is the whole of what an `ingest_log` row and a status badge
/// get to say, so drop nothing.
fn http_detail(e: &reqwest::Error) -> String {
    use std::error::Error as _;
    use std::fmt::Write as _;
    let mut s = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        let _ = write!(s, ": {c}");
        cause = c.source();
    }
    s
}

/// The `ETag` header off a dump response, if present and valid UTF-8. GDELT
/// dumps are immutable and their ETag is the object MD5, so this is what the
/// coverage ledger stores to verify a window without re-parsing it.
fn header_etag(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// GDELT theme-filter query: `(theme:PROTEST OR theme:FLOOD)`, upper-cased as
/// GDELT expects for GKG theme tokens.
fn theme_query(themes: &[String]) -> String {
    let terms: Vec<String> = themes
        .iter()
        .map(|t| format!("theme:{}", t.trim().to_ascii_uppercase()))
        .collect();
    format!("({})", terms.join(" OR "))
}

impl SignalSource for GdeltSource {
    fn id(&self) -> SourceId {
        SourceId::Gdelt
    }

    async fn fetch(
        &self,
        window: TimeWindow,
        filters: &SourceFilters,
    ) -> Result<Vec<RawRecord>, SourceError> {
        let query = self.doc_query(window, filters);
        let url = query.to_url(&self.doc_endpoint)?;
        tracing::info!(%url, "gdelt doc fetch");

        let body = self
            .get(url.as_str())
            .await?
            .text()
            .await
            .map_err(|e| SourceError::Http(http_detail(&e)))?;

        let mut out = Vec::new();
        let mut unknown_countries = std::collections::BTreeSet::new();
        let mut unlocated = 0usize;
        for mut article in doc::articles(&body)? {
            if let Some(name) = doc::unrecognized_source_country(&article) {
                unlocated += 1;
                unknown_countries.insert(name.to_owned());
            }
            doc::stamp_themes(&mut article, &query.themes);
            out.push(RawRecord::GdeltDocJson(article));
        }
        tracing::info!(records = out.len(), "gdelt doc fetched");
        if !unknown_countries.is_empty() {
            // Kept unlocated, not dropped (M9.1 A3); named so the country
            // table can be extended.
            tracing::info!(
                unlocated,
                names = ?unknown_countries,
                "gdelt doc: unrecognized sourcecountry, kept unlocated"
            );
        }
        Ok(out)
    }

    fn normalize(&self, raw: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
        match raw {
            RawRecord::GdeltDocJson(v) => doc::normalize(v).map(|e| vec![e]),
            RawRecord::GdeltEventCsv(row) => events::normalize(row),
            RawRecord::GdeltGkgCsv(row) => gkg::normalize(row),
            other => Err(NormalizeError::InvalidValue {
                field: "record",
                detail: format!("gdelt source received a foreign record: {other:?}"),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source() -> GdeltSource {
        GdeltSource::new().unwrap()
    }

    #[test]
    fn theme_filter_builds_gdelt_theme_query() {
        let src = source();
        let window = TimeWindow::new(chrono::Utc::now(), chrono::Utc::now());
        let filters = SourceFilters {
            themes: Some(vec!["protest".into(), "flood".into()]),
            ..Default::default()
        };
        let q = src.doc_query(window, &filters);
        assert_eq!(q.query, "(theme:PROTEST OR theme:FLOOD)");
        assert_eq!(q.themes, vec!["protest", "flood"]);
    }

    #[test]
    fn no_theme_filter_uses_default_query() {
        let src = source();
        let window = TimeWindow::new(chrono::Utc::now(), chrono::Utc::now());
        let q = src.doc_query(window, &SourceFilters::default());
        assert_eq!(q.query, DEFAULT_QUERY);
        assert!(q.themes.is_empty());
    }

    #[test]
    fn normalize_rejects_foreign_records() {
        let src = source();
        let err = src
            .normalize(&RawRecord::FixtureJson(json!({"shape": "gdelt_doc"})))
            .unwrap_err();
        assert!(matches!(
            err,
            NormalizeError::InvalidValue {
                field: "record",
                ..
            }
        ));
    }

    #[test]
    fn normalize_dispatches_doc_records() {
        let src = source();
        let mut article = json!({
            "url": "https://worldpost.example/a/1",
            "title": "[synthetic] Election commission announcement draws crowds",
            "seendate": "20260620T144000Z",
            "domain": "worldpost.example",
            "sourcecountry": "Kenya"
        });
        doc::stamp_themes(&mut article, &["elections".into()]);
        let evs = src.normalize(&RawRecord::GdeltDocJson(article)).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].country_iso, "KEN");
        assert_eq!(evs[0].themes, vec!["elections"]);
    }
}
