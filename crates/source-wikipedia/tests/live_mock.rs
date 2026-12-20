//! `live`-feature integration tests against a local mock wiki: the raw-page
//! request shape, unpublished (404) days, and 429 mapping. No real network —
//! run with `cargo test -p source-wikipedia --features live`.
#![cfg(feature = "live")]

use std::sync::Arc;

use chrono::{Duration, Utc};
use core_types::{RawRecord, SignalSource, SourceError, SourceFilters, TimeWindow};
use source_wikipedia::{WikipediaSource, page_title};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SAMPLE: &str = include_str!("data/sample_day.wikitext");

/// Serve canned HTTP responses. The handler sees `"METHOD /path?query"` and
/// returns a complete response via [`http_text`].
async fn serve<F>(handler: F) -> String
where
    F: Fn(&str) -> String + Send + Sync + 'static,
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
                let mut buf = vec![0u8; 16 * 1024];
                let mut n = 0;
                loop {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => break,
                        Ok(r) => n += r,
                    }
                    if String::from_utf8_lossy(&buf[..n]).contains("\r\n\r\n") || n == buf.len() {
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
                let resp = handler(&target);
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

fn http_text(status: &str, extra_headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn source(base: &str) -> WikipediaSource {
    let base = base.to_owned();
    WikipediaSource::from_accessor(move |k| (k == "LES_WIKIPEDIA_ENDPOINT").then(|| base.clone()))
        .expect("source builds")
}

/// The encoded title of today's page, as it appears in the query string.
fn encoded_title(day: chrono::NaiveDate) -> String {
    page_title(day).replace(':', "%3A").replace('/', "%2F")
}

#[tokio::test]
async fn fetches_today_and_skips_unpublished_days() {
    let today = Utc::now().date_naive();
    let want = format!("title={}&action=raw", encoded_title(today));
    let base = serve(move |target| {
        if target.starts_with("GET /w/index.php?") && target.contains(&want) {
            http_text("200 OK", "", SAMPLE)
        } else {
            http_text("404 Not Found", "", "")
        }
    })
    .await;
    let src = source(&base);
    let window = TimeWindow::new(Utc::now() - Duration::days(2), Utc::now());
    let raws = src
        .fetch(window, &SourceFilters::default())
        .await
        .expect("fetch succeeds");
    // The sample has five items in kept categories (business is dropped).
    assert_eq!(raws.len(), 5, "{raws:?}");
    assert_eq!(
        src.last_fetch_shortfall(),
        None,
        "an unpublished day is not a failure"
    );
    let events: Vec<_> = raws
        .iter()
        .flat_map(|r| src.normalize(r).expect("normalizes"))
        .collect();
    assert!(
        events.iter().any(|e| e.country_iso == "MMR"),
        "Myanmar items should land on Myanmar"
    );
    assert!(events.iter().all(|e| e.ts_utc.date_naive() == today));
}

#[tokio::test]
async fn rate_limit_maps_to_backoff() {
    let base = serve(|_| http_text("429 Too Many Requests", "Retry-After: 120\r\n", "")).await;
    let src = source(&base);
    let window = TimeWindow::new(Utc::now() - Duration::hours(1), Utc::now());
    let err = src
        .fetch(window, &SourceFilters::default())
        .await
        .expect_err("429 is an error");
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
async fn one_failing_day_is_counted_as_a_shortfall() {
    let today = Utc::now().date_naive();
    let want = format!("title={}&action=raw", encoded_title(today));
    let base = serve(move |target| {
        if target.contains(&want) {
            http_text("200 OK", "", SAMPLE)
        } else {
            http_text("503 Service Unavailable", "", "")
        }
    })
    .await;
    let src = source(&base);
    let window = TimeWindow::new(Utc::now() - Duration::days(1), Utc::now());
    let raws = src
        .fetch(window, &SourceFilters::default())
        .await
        .expect("partial success is still success");
    assert_eq!(raws.len(), 5, "{raws:?}");
    assert_eq!(src.last_fetch_shortfall(), Some((1, 2)));
}

#[tokio::test]
async fn every_day_failing_returns_the_error() {
    let base = serve(|_| http_text("503 Service Unavailable", "", "")).await;
    let src = source(&base);
    let window = TimeWindow::new(Utc::now() - Duration::days(1), Utc::now());
    let err = src
        .fetch(window, &SourceFilters::default())
        .await
        .expect_err("all days failed");
    assert!(matches!(err, SourceError::Http(_)), "{err:?}");
}

#[test]
fn items_missing_fields_are_rejected() {
    let src = WikipediaSource::new().unwrap();
    assert!(
        src.normalize(&RawRecord::WikipediaItem(serde_json::json!({})))
            .is_err()
    );
}
