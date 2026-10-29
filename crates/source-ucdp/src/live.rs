//! The network path (feature `live`): token-header auth and the paged
//! `gedevents` endpoint.
//!
//! Politeness contract (same discipline as `source-acled`): the caller drives
//! requests through a rate limiter + backoff scheduler; this module maps 429s
//! to [`SourceError::RateLimited`] (honoring `Retry-After`) so that scheduler
//! can behave. The token is held in memory only and never logged, and 401/403
//! errors name the env var, never the token.
//!
//! Unlike ACLED there is no OAuth dance — a personal access token sent as
//! `x-ucdp-access-token` — and at UCDP's volume (tens of thousands of events
//! a *year* worldwide) there is no page loop either: one page at the API's
//! 1,000-row cap always covers a 14-day window, so `fetch` is a single GET.

use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};
use serde_json::Value;
use url::Url;

use crate::{GED_URL, PAGE_LIMIT};

/// The env var the token is read from.
pub const TOKEN_ENV: &str = "UCDP_ACCESS_TOKEN";

/// Live UCDP GED adapter: token-gated, windowed, single-page reads.
///
/// Construct via [`UcdpSource::from_env`] (binaries) or [`UcdpSource::new`]
/// (tests). The endpoint is overridable so integration tests run against a
/// local mock server, like `AcledSource::with_read_url`.
pub struct UcdpSource {
    http: reqwest::Client,
    read_url: String,
    token: String,
    page_limit: u32,
}

impl UcdpSource {
    /// Build from the given accessor; `Ok(None)` when the token is unset or
    /// blank (the caller reports UCDP as disabled). `LES_UCDP_ENDPOINT`
    /// overrides the production endpoint for tests.
    ///
    /// Split from [`UcdpSource::from_env`] so the unset-token path is
    /// testable without mutating process env (which is unsafe in Rust 2024).
    pub fn from_accessor(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, SourceError> {
        let Some(token) = get(TOKEN_ENV) else {
            return Ok(None);
        };
        if token.trim().is_empty() {
            return Ok(None);
        }
        let mut src = Self::new(token)?;
        if let Some(u) = get("LES_UCDP_ENDPOINT") {
            src = src.with_read_url(u);
        }
        Ok(Some(src))
    }

    /// Build from `UCDP_ACCESS_TOKEN` in the process environment; `Ok(None)`
    /// when it is unset or blank (the caller reports UCDP as disabled).
    /// `LES_UCDP_ENDPOINT` overrides the production endpoint for tests.
    pub fn from_env() -> Result<Option<Self>, SourceError> {
        Self::from_accessor(|name| std::env::var(name).ok())
    }

    /// Build an adapter against the production endpoint. Fails only if the
    /// HTTP client cannot be constructed.
    pub fn new(token: impl Into<String>) -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("live-earth-signals/", env!("CARGO_PKG_VERSION")))
            // Bound stalls so a dead network degrades promptly instead of hanging.
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| SourceError::Other(format!("building http client: {e}")))?;
        Ok(Self {
            http,
            read_url: GED_URL.to_owned(),
            token: token.into(),
            page_limit: PAGE_LIMIT,
        })
    }

    /// Override the read endpoint (tests point this at a local server).
    pub fn with_read_url(mut self, url: impl Into<String>) -> Self {
        self.read_url = url.into();
        self
    }

    /// Rows requested in the single page (clamped to `1..=PAGE_LIMIT`).
    pub fn with_page_limit(mut self, limit: u32) -> Self {
        self.page_limit = limit.clamp(1, PAGE_LIMIT);
        self
    }

    /// The read URL for one window — pure, exposed for tests. UCDP filters
    /// on `StartDate`/`EndDate` (inclusive, date-granular), so the half-open
    /// window's end is clamped back one second to the last covered instant.
    pub fn read_url_for(&self, window: TimeWindow) -> Result<Url, SourceError> {
        let mut url = Url::parse(&self.read_url).map_err(|e| {
            SourceError::Other(format!("bad UCDP endpoint `{}`: {e}", self.read_url))
        })?;
        let end = (window.end - chrono::Duration::seconds(1)).max(window.start);
        url.query_pairs_mut()
            .append_pair("pagesize", &self.page_limit.to_string())
            .append_pair("page", "0")
            .append_pair("StartDate", &window.start.format("%Y-%m-%d").to_string())
            .append_pair("EndDate", &end.format("%Y-%m-%d").to_string());
        Ok(url)
    }

    /// GET the one page. The response is a paged envelope:
    /// `{"TotalCount": n, "Page": 0, "PageSize": n, "Result": [feature, …]}`
    /// where each `Result` entry is a GeoJSON feature whose `properties`
    /// object is one event row.
    async fn get_page(&self, url: &Url) -> Result<Vec<Value>, SourceError> {
        let resp = self
            .http
            .get(url.clone())
            // The token is a header value, never a URL query parameter — it
            // must not land in a server log or a coverage-ledger excerpt.
            .header("x-ucdp-access-token", &self.token)
            .send()
            .await
            .map_err(|e| SourceError::Http(e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SourceError::RateLimited {
                retry_after_secs: retry_after(&resp),
            });
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            // 401 = missing/invalid token; 403 = valid token, disallowed.
            // Neither names the token itself.
            return Err(SourceError::Http(format!(
                "ucdp gedevents returned {status} — check {TOKEN_ENV}"
            )));
        }
        if !status.is_success() {
            return Err(SourceError::Http(format!(
                "ucdp gedevents returned {status}"
            )));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| SourceError::Http(format!("ucdp read response: {e}")))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| SourceError::Other(format!("ucdp read response was not JSON: {e}")))?;
        match body.get("Result") {
            Some(Value::Array(items)) => Ok(items
                .iter()
                .filter_map(|feature| feature.get("properties").cloned())
                .collect()),
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(other) => Err(SourceError::Other(format!(
                "ucdp `Result` was not an array (got {})",
                match other {
                    Value::Object(_) => "object",
                    Value::String(_) => "string",
                    Value::Number(_) => "number",
                    Value::Bool(_) => "bool",
                    _ => "other",
                }
            ))),
        }
    }
}

fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

impl SignalSource for UcdpSource {
    fn id(&self) -> SourceId {
        SourceId::Ucdp
    }

    async fn fetch(
        &self,
        window: TimeWindow,
        _filters: &SourceFilters,
    ) -> Result<Vec<RawRecord>, SourceError> {
        let url = self.read_url_for(window)?;
        let items = self.get_page(&url).await?;
        let count = items.len();
        let out: Vec<RawRecord> = items.into_iter().map(RawRecord::UcdpJson).collect();
        if count as u32 >= self.page_limit {
            // A full page is the only signal a second page might exist. At
            // this source's volume that should never happen, but if a window
            // ever returns one the silent tail would be undercounted data —
            // say so loudly rather than paging an endpoint whose shape was
            // verified to be one-page (docs/ROADMAP.md § M10).
            tracing::warn!(
                count,
                "ucdp page was full; a second page may exist and was not fetched"
            );
        }
        tracing::info!(records = out.len(), "ucdp fetched");
        Ok(out)
    }

    fn normalize(&self, raw: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
        match raw {
            RawRecord::UcdpJson(v) => crate::normalize_event(v).map(|e| vec![e]),
            other => Err(NormalizeError::InvalidValue {
                field: "record",
                detail: format!("ucdp source received a foreign record: {other:?}"),
            }),
        }
    }
}
