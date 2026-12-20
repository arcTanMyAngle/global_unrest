//! The network path (feature `live`): token-header auth and the paged,
//! versioned `gedevents` endpoint.
//!
//! Politeness contract: the caller drives requests through a rate limiter +
//! backoff scheduler; this module maps 429s to [`SourceError::RateLimited`]
//! (honoring `Retry-After`) so that scheduler can behave. The token is held
//! in memory only and never logged, and 401/403 errors name the env var,
//! never the token.
//!
//! GED is published as versions, and the version sits in the URL path. The
//! annual release ends a year back, so a recent window is read from the
//! monthly *candidate* releases instead — one request slice per month
//! ([`crate::version_slices`]). The newest month's candidate usually does not
//! exist yet; a non-auth error on a candidate slice therefore means "not
//! published", logged at debug, not a failed poll. Each slice pages until
//! `TotalCount` is reached, bounded by [`crate::MAX_PAGES`].

use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};
use serde_json::Value;
use url::Url;

use crate::{GED_BASE, MAX_PAGES, PAGE_LIMIT, VersionSlice, version_slices};

/// The env var the token is read from.
pub const TOKEN_ENV: &str = "UCDP_ACCESS_TOKEN";

/// Live UCDP GED adapter: token-gated, windowed, version-sliced paged reads.
///
/// Construct via [`UcdpSource::from_env`] (binaries) or [`UcdpSource::new`]
/// (tests). The endpoint is overridable so integration tests run against a
/// local mock server.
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
            read_url: GED_BASE.to_owned(),
            token: token.into(),
            page_limit: PAGE_LIMIT,
        })
    }

    /// Override the endpoint base — everything before the version segment
    /// (tests point this at a local server).
    pub fn with_read_url(mut self, url: impl Into<String>) -> Self {
        self.read_url = url.into();
        self
    }

    /// Rows requested per page (clamped to `1..=PAGE_LIMIT`).
    pub fn with_page_limit(mut self, limit: u32) -> Self {
        self.page_limit = limit.clamp(1, PAGE_LIMIT);
        self
    }

    /// The version slices one window reads — pure, exposed for tests. UCDP
    /// filters on `StartDate`/`EndDate` (inclusive, date-granular), so the
    /// half-open window's end is clamped back one second to the last covered
    /// instant.
    pub fn slices_for(window: TimeWindow) -> Vec<VersionSlice> {
        let end = (window.end - chrono::Duration::seconds(1)).max(window.start);
        version_slices(window.start.date_naive(), end.date_naive())
    }

    /// The read URL for one page of one slice — pure, exposed for tests.
    pub fn read_url_for(&self, slice: &VersionSlice, page: u32) -> Result<Url, SourceError> {
        let raw = format!("{}/{}", self.read_url.trim_end_matches('/'), slice.version);
        let mut url = Url::parse(&raw)
            .map_err(|e| SourceError::Other(format!("bad UCDP endpoint `{raw}`: {e}")))?;
        url.query_pairs_mut()
            .append_pair("pagesize", &self.page_limit.to_string())
            .append_pair("page", &page.to_string())
            .append_pair("StartDate", &slice.start.format("%Y-%m-%d").to_string())
            .append_pair("EndDate", &slice.end.format("%Y-%m-%d").to_string());
        Ok(url)
    }

    /// GET one page. The response is a paged envelope:
    /// `{"TotalCount": n, "Page": 0, "PageSize": n, "Result": [feature, …]}`
    /// where each `Result` entry is a GeoJSON feature whose `properties`
    /// object is one event row. Returns the rows and `TotalCount`, or
    /// `Ok(None)` when `may_be_missing` and the server refused for a reason
    /// other than auth or rate limiting (an unpublished candidate version).
    async fn get_page(
        &self,
        url: &Url,
        may_be_missing: bool,
    ) -> Result<Option<(Vec<Value>, Option<u64>)>, SourceError> {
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
            if may_be_missing {
                return Ok(None);
            }
            return Err(SourceError::Http(format!(
                "ucdp gedevents returned {status}"
            )));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| SourceError::Http(format!("ucdp read response: {e}")))?;
        let body: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            // Some unknown-version replies are a 200 with a non-JSON body.
            Err(_) if may_be_missing => return Ok(None),
            Err(e) => {
                return Err(SourceError::Other(format!(
                    "ucdp read response was not JSON: {e}"
                )));
            }
        };
        let total = body.get("TotalCount").and_then(|t| {
            t.as_u64()
                .or_else(|| t.as_str().and_then(|s| s.trim().parse().ok()))
        });
        match body.get("Result") {
            Some(Value::Array(items)) => Ok(Some((
                items
                    .iter()
                    .filter_map(|feature| feature.get("properties").cloned())
                    .collect(),
                total,
            ))),
            None | Some(Value::Null) => Ok(Some((Vec::new(), total))),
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

/// Rows a slice has covered after `pages` full pages.
fn rows_in_slice(pages: u32, page_limit: u32) -> u64 {
    u64::from(pages) * u64::from(page_limit)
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
        let mut rows: Vec<Value> = Vec::new();
        for slice in Self::slices_for(window) {
            let mut page = 0;
            loop {
                let url = self.read_url_for(&slice, page)?;
                let Some((items, total)) = self.get_page(&url, !slice.annual).await? else {
                    // Candidates are published weeks after their month ends;
                    // the newest month normally has none yet.
                    tracing::debug!(version = %slice.version, "ucdp version not published yet");
                    break;
                };
                let got = items.len();
                rows.extend(items);
                page += 1;
                let reached_total =
                    total.is_some_and(|t| rows_in_slice(page, self.page_limit) >= t);
                if got < self.page_limit as usize || reached_total {
                    break;
                }
                if page >= MAX_PAGES {
                    tracing::warn!(
                        version = %slice.version,
                        pages = page,
                        "ucdp slice hit the page cap; later rows were not fetched"
                    );
                    break;
                }
            }
        }
        let out: Vec<RawRecord> = rows.into_iter().map(RawRecord::UcdpJson).collect();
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
