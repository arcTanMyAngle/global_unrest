//! The network path (feature `live`): one keyless raw-wikitext request per
//! UTC day.
//!
//! Politeness contract (same discipline as the other live sources): the
//! caller drives requests through its rate limiter and backoff scheduler;
//! this module maps 429s to [`SourceError::RateLimited`] (honoring
//! `Retry-After`). Days are fetched one after another, never in parallel,
//! and only the last [`MAX_DAYS`] UTC days are ever asked for — the pages
//! are small (tens of kilobytes) and change only by editors' revisions.
//! Requests carry the project's generic User-Agent, as Wikimedia's policy
//! asks of automated clients; nothing identifying the person is sent.

use std::sync::Mutex;

use chrono::{Duration, NaiveDate, Utc};
use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};
use url::Url;

use crate::{CountryResolver, normalize_item, page_title, parse_day};

/// Env var that replaces `https://en.wikipedia.org` (tests point it at a mock).
pub const ENDPOINT_ENV: &str = "LES_WIKIPEDIA_ENDPOINT";
const DEFAULT_BASE: &str = "https://en.wikipedia.org";
/// How many UTC days back (today included) a fetch may reach. Older pages
/// are settled history already stored; re-asking for them is wasted load.
pub const MAX_DAYS: i64 = 3;

/// Live Portal:Current events adapter. Keyless; always constructible.
pub struct WikipediaSource {
    http: reqwest::Client,
    base: String,
    resolver: CountryResolver,
    /// `(failed, total)` days from the last fetch, when it was partial.
    last_shortfall: Mutex<Option<(usize, usize)>>,
}

impl WikipediaSource {
    /// Build from the given accessor. Split from [`WikipediaSource::from_env`]
    /// so tests need not mutate process env (which is unsafe in Rust 2024).
    pub fn from_accessor(get: impl Fn(&str) -> Option<String>) -> Result<Self, SourceError> {
        let mut src = Self::new()?;
        if let Some(base) = get(ENDPOINT_ENV).filter(|b| !b.trim().is_empty()) {
            src.base = base.trim().trim_end_matches('/').to_owned();
        }
        Ok(src)
    }

    /// Build from the process environment.
    pub fn from_env() -> Result<Self, SourceError> {
        Self::from_accessor(|name| std::env::var(name).ok())
    }

    /// Build against en.wikipedia.org. Fails only if the HTTP client or the
    /// bundled country gazetteer cannot be built.
    pub fn new() -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("live-earth-signals/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| SourceError::Other(format!("building http client: {e}")))?;
        let resolver = CountryResolver::bundled()
            .map_err(|e| SourceError::Other(format!("loading country gazetteer: {e}")))?;
        Ok(Self {
            http,
            base: DEFAULT_BASE.to_owned(),
            resolver,
            last_shortfall: Mutex::new(None),
        })
    }

    /// `(failed, total)` days when the last fetch read some days' pages but
    /// not all; `None` after a full fetch or a failed one. A page not
    /// published yet is not a failure.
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

    /// The raw-wikitext URL for one day's page.
    pub fn url_for(&self, day: NaiveDate) -> Result<Url, SourceError> {
        Url::parse_with_params(
            &format!("{}/w/index.php", self.base),
            [("title", page_title(day).as_str()), ("action", "raw")],
        )
        .map_err(|e| SourceError::Other(format!("building wikipedia url: {e}")))
    }

    /// One day's wikitext, or `None` when the page does not exist yet.
    async fn get_day(&self, url: &Url) -> Result<Option<String>, SourceError> {
        let resp = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|e| SourceError::Http(e.without_url().to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SourceError::RateLimited {
                retry_after_secs: retry_after(&resp),
            });
        }
        if !status.is_success() {
            return Err(SourceError::Http(format!("wikipedia returned {status}")));
        }
        resp.text()
            .await
            .map(Some)
            .map_err(|e| SourceError::Http(e.without_url().to_string()))
    }
}

/// The UTC days of `window` that fall within the last [`MAX_DAYS`] days.
pub fn fetch_days(window: TimeWindow, today: NaiveDate) -> Vec<NaiveDate> {
    let floor = today - Duration::days(MAX_DAYS - 1);
    let first = window.start.date_naive().max(floor);
    let last = window.end.date_naive().min(today);
    first.iter_days().take_while(|d| *d <= last).collect()
}

fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse().ok())
}

impl SignalSource for WikipediaSource {
    fn id(&self) -> SourceId {
        SourceId::Wikipedia
    }

    /// Fetch and parse each recent day in `window`. A day that is not
    /// published yet (404) is skipped quietly. One day failing does not drop
    /// the others; a rate limit is returned as such so the scheduler backs
    /// off; if every requested day fails, the first error is returned.
    /// A partial result is counted in [`WikipediaSource::last_fetch_shortfall`].
    async fn fetch(
        &self,
        window: TimeWindow,
        _filters: &SourceFilters,
    ) -> Result<Vec<RawRecord>, SourceError> {
        self.set_shortfall(None);
        let days = fetch_days(window, Utc::now().date_naive());
        let mut out = Vec::new();
        let mut first_err = None;
        let mut ok_days = 0usize;
        for day in &days {
            let url = self.url_for(*day)?;
            match self.get_day(&url).await {
                Ok(Some(text)) => {
                    ok_days += 1;
                    out.extend(
                        parse_day(*day, &text)
                            .into_iter()
                            .map(RawRecord::WikipediaItem),
                    );
                }
                Ok(None) => {
                    ok_days += 1;
                    tracing::debug!(%day, "current events page not published yet");
                }
                Err(e @ SourceError::RateLimited { .. }) => return Err(e),
                Err(e) => {
                    tracing::warn!(%day, error = %e, "wikipedia current events fetch failed");
                    first_err.get_or_insert(e);
                }
            }
        }
        if ok_days == 0
            && let Some(e) = first_err
        {
            return Err(e);
        }
        let failed = days.len() - ok_days;
        self.set_shortfall((failed > 0).then_some((failed, days.len())));
        tracing::info!(
            items = out.len(),
            days = ok_days,
            "wikipedia current events fetched"
        );
        Ok(out)
    }

    fn normalize(&self, raw: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
        match raw {
            RawRecord::WikipediaItem(v) => {
                normalize_item(v, &self.resolver).map(|o| o.into_iter().collect())
            }
            other => Err(NormalizeError::InvalidValue {
                field: "record",
                detail: format!("wikipedia source received a foreign record: {other:?}"),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn fetch_days_clips_to_the_recent_days() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let w = TimeWindow::new(
            Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 28, 9, 0, 0).unwrap(),
        );
        let days = fetch_days(w, today);
        assert_eq!(days.len(), 3);
        assert_eq!(days[0], NaiveDate::from_ymd_opt(2026, 11, 26).unwrap());
        assert_eq!(days[2], today);
        let old = TimeWindow::new(
            Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 10, 2, 0, 0, 0).unwrap(),
        );
        assert!(fetch_days(old, today).is_empty());
    }

    #[test]
    fn url_encodes_the_title() {
        let src = WikipediaSource::new().unwrap();
        let url = src
            .url_for(NaiveDate::from_ymd_opt(2026, 11, 26).unwrap())
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://en.wikipedia.org/w/index.php?title=Portal%3ACurrent_events%2F2026_November_26&action=raw"
        );
    }
}
