//! The network path (feature `live`): one keyless SoQL count query per city.
//!
//! Politeness contract (same discipline as the other live sources): the
//! caller drives requests through its rate limiter and backoff scheduler;
//! this module maps 429s to [`SourceError::RateLimited`] (honoring
//! `Retry-After`) so that scheduler can back off. Cities are queried one
//! after another, never in parallel, and each query returns a few hundred
//! count rows, not incidents.
//!
//! Socrata works without credentials. An optional app token, sent only as
//! the `X-App-Token` header, raises the shared anonymous rate limit; it is
//! held in memory, never logged, and never placed in a URL.

use std::sync::Mutex;

use chrono::Utc;
use core_types::{
    GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
    SourceId, TimeWindow,
};
use serde_json::Value;
use url::Url;

use crate::{CITIES, City, ROW_LIMIT, aggregate, settled_days, soql_params};

/// The env var the optional app token is read from.
pub const TOKEN_ENV: &str = "SOCRATA_APP_TOKEN";

/// Env var that replaces every portal origin (tests point it at a mock).
pub const ENDPOINT_BASE_ENV: &str = "LES_CRIME_ENDPOINT_BASE";

/// Live city crime adapter. Always constructible: no key is required.
pub struct CityCrimeSource {
    http: reqwest::Client,
    token: Option<String>,
    /// When set, replaces each city's `https://<portal>` origin.
    base_override: Option<String>,
    /// `(failed, total)` cities from the last fetch, when it was partial.
    last_shortfall: Mutex<Option<(usize, usize)>>,
}

impl CityCrimeSource {
    /// Build from the given accessor. A blank token counts as unset.
    /// Split from [`CityCrimeSource::from_env`] so tests need not mutate
    /// process env (which is unsafe in Rust 2024).
    pub fn from_accessor(get: impl Fn(&str) -> Option<String>) -> Result<Self, SourceError> {
        let token = get(TOKEN_ENV).filter(|t| !t.trim().is_empty());
        let mut src = Self::new(token)?;
        if let Some(base) = get(ENDPOINT_BASE_ENV).filter(|b| !b.trim().is_empty()) {
            src = src.with_endpoint_base(base);
        }
        Ok(src)
    }

    /// Build from the process environment.
    pub fn from_env() -> Result<Self, SourceError> {
        Self::from_accessor(|name| std::env::var(name).ok())
    }

    /// Build against the production portals. Fails only if the HTTP client
    /// cannot be constructed.
    pub fn new(token: Option<String>) -> Result<Self, SourceError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("live-earth-signals/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| SourceError::Other(format!("building http client: {e}")))?;
        Ok(Self {
            http,
            token,
            base_override: None,
            last_shortfall: Mutex::new(None),
        })
    }

    /// Replace every portal origin (tests point this at a local server).
    pub fn with_endpoint_base(mut self, base: impl Into<String>) -> Self {
        self.base_override = Some(base.into().trim_end_matches('/').to_owned());
        self
    }

    /// `(failed, total)` cities when the last fetch returned some cities'
    /// counts but not all; `None` after a full fetch or a failed one.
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

    /// Whether an app token is configured (for status lines; never the value).
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// The query URL for one city and settled day range — pure, for tests.
    pub fn url_for(
        &self,
        city: &City,
        first: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> Result<Url, SourceError> {
        let origin = self.base_override.as_deref().unwrap_or(city.origin);
        let raw = format!("{origin}{}", city.resource_path());
        let mut url = Url::parse(&raw)
            .map_err(|e| SourceError::Other(format!("bad crime endpoint `{raw}`: {e}")))?;
        {
            let mut q = url.query_pairs_mut();
            for (k, v) in soql_params(city, first, end) {
                q.append_pair(k, &v);
            }
        }
        Ok(url)
    }

    async fn get_counts(&self, city: &City, url: &Url) -> Result<Vec<Value>, SourceError> {
        let mut req = self.http.get(url.clone());
        if let Some(token) = &self.token {
            req = req.header("X-App-Token", token);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| SourceError::Http(format!("{} crime portal: {e}", city.name)))?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SourceError::RateLimited {
                retry_after_secs: retry_after(&resp),
            });
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(SourceError::Http(format!(
                "{} crime portal returned {status} — check {TOKEN_ENV}, or leave it unset",
                city.name
            )));
        }
        if !status.is_success() {
            return Err(SourceError::Http(format!(
                "{} crime portal returned {status}",
                city.name
            )));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| SourceError::Http(format!("{} crime response: {e}", city.name)))?;
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(rows)) => Ok(rows),
            Ok(_) => Err(SourceError::Other(format!(
                "{} crime response was not a row array",
                city.name
            ))),
            Err(e) => Err(SourceError::Other(format!(
                "{} crime response was not JSON: {e}",
                city.name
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

impl SignalSource for CityCrimeSource {
    fn id(&self) -> SourceId {
        SourceId::CityCrime
    }

    /// Query every city for the settled days in `window`. One city failing
    /// does not drop the others' counts: the failure is logged and the rest
    /// are returned. A rate limit anywhere is returned as such, so the
    /// scheduler backs off; if every city fails, the first error is returned.
    /// A partial result is counted in [`CityCrimeSource::last_fetch_shortfall`].
    async fn fetch(
        &self,
        window: TimeWindow,
        _filters: &SourceFilters,
    ) -> Result<Vec<RawRecord>, SourceError> {
        self.set_shortfall(None);
        let Some((first, end)) = settled_days(window, Utc::now()) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut first_err = None;
        let mut ok_cities = 0usize;
        for city in &CITIES {
            let url = self.url_for(city, first, end)?;
            match self.get_counts(city, &url).await {
                Ok(rows) => {
                    if rows.len() as u32 >= ROW_LIMIT {
                        tracing::warn!(
                            city = city.key,
                            rows = rows.len(),
                            "crime count query hit its row cap; some days may be short"
                        );
                    }
                    ok_cities += 1;
                    out.extend(
                        aggregate(city, &rows, first, end)
                            .into_iter()
                            .map(RawRecord::CrimeJson),
                    );
                }
                Err(e @ SourceError::RateLimited { .. }) => return Err(e),
                Err(e) => {
                    tracing::warn!(city = city.key, error = %e, "crime portal failed");
                    first_err.get_or_insert(e);
                }
            }
        }
        if ok_cities == 0
            && let Some(e) = first_err
        {
            return Err(e);
        }
        let failed = CITIES.len() - ok_cities;
        self.set_shortfall((failed > 0).then_some((failed, CITIES.len())));
        tracing::info!(
            records = out.len(),
            cities = ok_cities,
            "city crime fetched"
        );
        Ok(out)
    }

    fn normalize(&self, raw: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
        match raw {
            RawRecord::CrimeJson(v) => crate::normalize_record(v).map(|e| vec![e]),
            other => Err(NormalizeError::InvalidValue {
                field: "record",
                detail: format!("city crime source received a foreign record: {other:?}"),
            }),
        }
    }
}
