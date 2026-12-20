//! `live`-feature integration tests against a local mock Socrata portal:
//! per-city count queries, partial failure, the optional app-token header, and 429
//! mapping. No real network, no credentials — run with
//! `cargo test -p source-crime --features live`.
#![cfg(feature = "live")]

use std::sync::Arc;

use core_types::{RawRecord, SignalSource, SourceError, SourceFilters, TimeWindow};
use serde_json::json;
use source_crime::{CITIES, CityCrimeSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Serve canned HTTP responses. The handler sees `"METHOD /path?query"` plus
/// the raw request (headers + body) and returns a complete response body via
/// [`http_json`].
async fn serve<F>(handler: F) -> String
where
    F: Fn(&str, &str) -> String + Send + Sync + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                let mut n = 0;
                // Read until the header block and any Content-Length body arrive.
                loop {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => break,
                        Ok(r) => n += r,
                    }
                    let text = String::from_utf8_lossy(&buf[..n]);
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let body_len = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if n >= head_end + 4 + body_len {
                            break;
                        }
                    }
                    if n == buf.len() {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.rsplit_once(" HTTP/"))
                    .map(|(t, _)| t.to_owned())
                    .unwrap_or_default();
                let resp = handler(&target, &req);
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// A complete HTTP/1.1 response with a JSON body.
fn http_json(status: &str, extra_headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{extra_headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}
fn last_30_days() -> TimeWindow {
    let now = chrono::Utc::now();
    TimeWindow::new(now - chrono::Duration::days(30), now)
}

/// A settled day inside [`last_30_days`], as the portals format it.
fn settled_day() -> String {
    (chrono::Utc::now() - chrono::Duration::days(10))
        .format("%Y-%m-%dT00:00:00.000")
        .to_string()
}

fn source(base: &str, token: Option<&str>) -> CityCrimeSource {
    let base = base.to_owned();
    let token = token.map(str::to_owned);
    CityCrimeSource::from_accessor(move |name| match name {
        "LES_CRIME_ENDPOINT_BASE" => Some(base.clone()),
        "SOCRATA_APP_TOKEN" => token.clone(),
        _ => None,
    })
    .expect("build source")
}

#[tokio::test]
async fn queries_every_city_for_counts_and_aggregates() {
    let day = settled_day();
    let base = serve(move |target, _req| {
        assert!(target.starts_with("GET /resource/"), "{target}");
        // Only counts are asked for.
        assert!(target.contains("count%28*%29+as+n"), "{target}");
        let body = json!([
            {"day": day, "c": "Assault", "n": "4"},
            {"day": day, "c": "Lost Property", "n": "9"},
            {"day": day, "c": "Burglary", "n": "6"},
        ]);
        http_json("200 OK", "", &body.to_string())
    })
    .await;
    let src = source(&base, None);
    assert!(!src.has_token());
    let raws = src
        .fetch(last_30_days(), &SourceFilters::default())
        .await
        .expect("fetch");
    // Two groups (violent, property) per city; lost property dropped.
    assert_eq!(raws.len(), 2 * CITIES.len());
    assert_eq!(src.last_fetch_shortfall(), None, "every city answered");
    let events: Vec<_> = raws
        .iter()
        .flat_map(|r| src.normalize(r).expect("normalize"))
        .collect();
    assert!(
        events
            .iter()
            .all(|e| e.volume_count == 4 || e.volume_count == 6)
    );
    for r in &raws {
        let RawRecord::CrimeJson(v) = r else {
            panic!("foreign record")
        };
        assert!(v.get("c").is_none(), "no category text is kept");
    }
}

#[tokio::test]
async fn sends_the_app_token_only_as_a_header() {
    let base = serve(|target, req| {
        assert!(!target.contains("tok-123"), "token leaked into the URL");
        let has = req
            .lines()
            .any(|l| l.eq_ignore_ascii_case("x-app-token: tok-123"));
        assert!(has, "token header missing");
        http_json("200 OK", "", "[]")
    })
    .await;
    let src = source(&base, Some("tok-123"));
    assert!(src.has_token());
    let raws = src
        .fetch(last_30_days(), &SourceFilters::default())
        .await
        .expect("fetch");
    assert!(raws.is_empty());
}

#[tokio::test]
async fn blank_token_counts_as_unset() {
    let src = source("http://127.0.0.1:9", Some("   "));
    assert!(!src.has_token());
}

#[tokio::test]
async fn one_failing_city_does_not_drop_the_rest() {
    let day = settled_day();
    let failing = CITIES[0].dataset;
    let base = serve(move |target, _req| {
        if target.contains(failing) {
            return http_json("500 Internal Server Error", "", "{}");
        }
        let body = json!([{"day": day, "c": "VIOLENT CRIME", "n": "3"}]);
        http_json("200 OK", "", &body.to_string())
    })
    .await;
    let src = source(&base, None);
    let raws = src
        .fetch(last_30_days(), &SourceFilters::default())
        .await
        .expect("partial success is still success");
    assert_eq!(raws.len(), CITIES.len() - 1);
    // ...but it is counted, so the status line can say "partial".
    assert_eq!(src.last_fetch_shortfall(), Some((1, CITIES.len())));
}

#[tokio::test]
async fn all_cities_failing_is_an_error_without_the_token() {
    let base = serve(|_t, _r| http_json("403 Forbidden", "", "{}")).await;
    let err = source(&base, Some("secret-tok"))
        .fetch(last_30_days(), &SourceFilters::default())
        .await
        .expect_err("all failed");
    let msg = err.to_string();
    assert!(msg.contains("SOCRATA_APP_TOKEN"), "{msg}");
    assert!(!msg.contains("secret-tok"), "{msg}");
}

#[tokio::test]
async fn rate_limit_maps_with_retry_after() {
    let base =
        serve(|_t, _r| http_json("429 Too Many Requests", "retry-after: 120\r\n", "{}")).await;
    let err = source(&base, None)
        .fetch(last_30_days(), &SourceFilters::default())
        .await
        .expect_err("rate limited");
    assert!(
        matches!(
            err,
            SourceError::RateLimited {
                retry_after_secs: Some(120)
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_window_still_settling_makes_no_request() {
    let now = chrono::Utc::now();
    let recent = TimeWindow::new(now - chrono::Duration::days(1), now);
    // Port 9 (discard) is never contacted: nothing is settled yet.
    let raws = source("http://127.0.0.1:9", None)
        .fetch(recent, &SourceFilters::default())
        .await
        .expect("no request, no error");
    assert!(raws.is_empty());
}

#[test]
fn url_puts_soql_in_the_query() {
    let src = source("http://mock.test", None);
    let first = chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
    let end = chrono::NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let url = src.url_for(&CITIES[1], first, end).unwrap();
    assert_eq!(url.path(), "/resource/tazs-3rd5.json");
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    assert!(pairs.iter().any(|(k, v)| k == "$group" && v == "day, c"));
    assert!(pairs.iter().any(|(k, v)| k == "$limit" && v == "50000"));
}
