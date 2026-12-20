//! The network half (feature `live`): one GET per provider, per user action.
//!
//! **There is no cadence here.** Unlike every `source-*` crate, nothing polls:
//! a request happens only when a person presses the search button for a named
//! place. That is the whole privacy and bandwidth argument of this crate — see
//! the module docs in `lib.rs`.
//!
//! Telegram is not a leg of this type. Its search needs the authenticated
//! MTProto session that `source-telegram` already owns, so that leg lives
//! there and returns the same [`MediaHit`] type; making this crate depend on
//! `source-telegram` would cycle the graph.

use core_types::SourceError;

use crate::{MediaHit, MediaQuery, gdelt, merge};

/// On-demand media lookup against the keyless public API (GDELT DOC).
pub struct MediaSearch {
    http: reqwest::Client,
    gdelt_endpoint: String,
}

impl MediaSearch {
    pub fn new() -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!(
                "live-earth-signals/",
                env!("CARGO_PKG_VERSION"),
                " (civic-data research dashboard)"
            ))
            // Connect covers the TLS handshake, which takes ~9-10 s at
            // api.gdeltproject.org (ENGINEERING_NOTES). The 30 s total matches
            // the desktop's per-leg Media budget, which bounds a retry anyway.
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| SourceError::Other(format!("building http client: {e}")))?;
        Ok(Self {
            http,
            gdelt_endpoint: gdelt::DOC_ENDPOINT.to_owned(),
        })
    }

    /// Point the GDELT leg at another host (tests use a local server).
    pub fn with_gdelt_endpoint(mut self, url: impl Into<String>) -> Self {
        self.gdelt_endpoint = url.into();
        self
    }

    /// News video for the query's place and window.
    pub async fn gdelt(&self, query: &MediaQuery) -> Result<Vec<MediaHit>, SourceError> {
        let url = gdelt::request_url(
            &self.gdelt_endpoint,
            &query.place,
            &query.topic,
            query.start,
            query.end,
            query.limit,
        )?;
        gdelt::hits(&self.get(url.as_str()).await?)
    }

    /// Run the keyless leg and return its hits merged, plus any problem.
    ///
    /// A failure is returned as a named problem rather than an empty list, so
    /// a rate-limited API reads as "news is unavailable right now" and not as
    /// "nothing happened in this place". The desktop drives [`Self::gdelt`]
    /// directly alongside its Telegram leg; this is the one-call form for
    /// callers that only want the keyless half.
    pub async fn search(&self, query: &MediaQuery) -> (Vec<MediaHit>, Vec<String>) {
        if !query.is_valid() {
            return (
                Vec::new(),
                vec!["a media search needs a place and a time window".to_string()],
            );
        }
        match self.gdelt(query).await {
            Ok(found) => (merge(found), Vec::new()),
            Err(e) => (Vec::new(), vec![format!("news: {e}")]),
        }
    }

    /// GET a URL as text.
    ///
    /// `reqwest` is pinned workspace-wide without its `json` feature, so
    /// `Response::json()` does not exist here — bodies are read as text and
    /// handed to each provider's own parser, which is also what lets those
    /// parsers name a plain-text rejection instead of reporting a JSON error.
    async fn get(&self, url: &str) -> Result<String, SourceError> {
        // One retry, and only for a failure to connect at all. GDELT throttles
        // by dropping SYNs rather than answering 429 (live-verified
        // 2026-08-13: `curl` got a 429 body while a request seconds later timed
        // out during connect), so a single search can lose to a burst that has
        // already passed. A retry after an HTTP response would be a second
        // billable/rate-limited call for no new information, hence the
        // narrow condition.
        let mut response = self.http.get(url).send().await;
        if response.as_ref().is_err_and(reqwest::Error::is_connect) {
            tokio::time::sleep(CONNECT_RETRY_DELAY).await;
            response = self.http.get(url).send().await;
        }
        let response = response.map_err(|e| SourceError::Http(describe(&e)))?;
        let status = response.status();
        if status.as_u16() == 429 {
            let retry_after_secs = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            return Err(SourceError::RateLimited { retry_after_secs });
        }
        let body = response
            .text()
            .await
            .map_err(|e| SourceError::Http(format!("reading body: {e}")))?;
        if !status.is_success() {
            // Bodies here are API error payloads, not article text; truncated
            // so a stray HTML page cannot flood the UI or a log line.
            let excerpt: String = body.chars().take(200).collect();
            return Err(SourceError::Http(format!("HTTP {status}: {excerpt}")));
        }
        Ok(body)
    }
}

/// How long to wait before the single connect retry in [`MediaSearch::get`].
const CONNECT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

/// A short, human sentence for a transport failure.
///
/// This string is shown in the panel, so it must not be `reqwest`'s own
/// `Display`: that renders as "error sending request for url (…)" with the
/// whole query — several hundred characters of percent-encoded domain filter —
/// inlined, and it reads identically for a DNS failure, a TLS rejection, a
/// timeout, and a server dropping the connection. The classifier answers the
/// question a reader actually has, and the innermost cause keeps the detail.
fn describe(error: &reqwest::Error) -> String {
    let kind = if error.is_timeout() {
        "the provider did not answer in time"
    } else if error.is_connect() {
        "could not reach the provider (it may be rate-limiting this address)"
    } else if error.is_decode() {
        "the provider's response could not be read"
    } else {
        "the request failed"
    };
    // The innermost cause is the specific one; the outer layers just repeat
    // "error sending request" with the URL attached.
    let mut deepest: Option<String> = None;
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        deepest = Some(cause.to_string());
        source = cause.source();
    }
    match deepest {
        Some(cause) => format!("{kind} ({cause})"),
        None => kind.to_string(),
    }
}
