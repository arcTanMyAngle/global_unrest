//! `live`-feature integration tests against a local mock UCDP server:
//! token-header auth, version-sliced paged reads, unpublished candidate
//! versions, 401/403 auth errors, and 429 mapping. No real network, no credentials — run with
//! `cargo test -p source-ucdp --features live`.
#![cfg(feature = "live")]

use std::sync::Arc;

use core_types::{RawRecord, SignalSource, SourceError, SourceFilters, TimeWindow};
use serde_json::{Value, json};
use source_ucdp::UcdpSource;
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

/// One synthetic GED event as a GeoJSON feature.
fn feature(id: &str) -> Value {
    json!({
        "type": "Feature",
        "geometry": {"type": "Point", "coordinates": [30.2522, 1.5594]},
        "properties": {
            "id": id,
            "year": "2026",
            "type_of_violence": "1",
            "date_prec": "1",
            "date_start": "2026-03-10 00:00:00",
            "date_end": "2026-03-10 00:00:00",
            "where_prec": "1",
            "adm_1": "Ituri",
            "latitude": "1.5594",
            "longitude": "30.2522",
            "country": "DR Congo (Zaire)",
            "gwid": "490",
            "deaths_a": "2",
            "deaths_b": "5",
            "deaths_civilians": "0",
            "best": "8",
            "high": "11",
            "low": "6"
        }
    })
}

fn envelope(features: &[Value]) -> String {
    json!({
        "TotalCount": features.len(),
        "Page": 0,
        "PageSize": features.len(),
        "Result": features,
    })
    .to_string()
}

fn window() -> TimeWindow {
    TimeWindow::new(
        chrono::DateTime::parse_from_rfc3339("2026-03-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        chrono::DateTime::parse_from_rfc3339("2026-03-15T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    )
}

fn source_against(base: &str) -> UcdpSource {
    UcdpSource::new("token-abc")
        .unwrap()
        .with_read_url(format!("{base}/api/gedevents"))
}

#[tokio::test]
async fn reads_the_months_candidate_release_with_the_token_header() {
    let base = serve(move |target, req| {
        assert!(
            req.contains("x-ucdp-access-token: token-abc"),
            "read must carry the token header: {req}"
        );
        // A March 2026 window lies past the annual release, so it must read
        // March's candidate — reading only the annual is the bug that left
        // every 2026 conflict (Myanmar included) off the map.
        assert!(target.starts_with("GET /api/gedevents/26.0.3?"), "{target}");
        http_json(
            "200 OK",
            "",
            &envelope(&[feature("230814"), feature("230815")]),
        )
    })
    .await;

    let src = source_against(&base);
    let raws = src
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap();
    assert_eq!(raws.len(), 2);
    assert!(matches!(&raws[0], RawRecord::UcdpJson(_)));

    // The adapter's normalize handles what its fetch produced.
    let events = src.normalize(&raws[0]).unwrap();
    assert_eq!(events[0].source, core_types::SourceId::Ucdp);
    assert_eq!(events[0].country_iso, "COD");
    assert_eq!(events[0].kind, core_types::EventKind::Conflict);
}

#[tokio::test]
async fn unauthorized_names_the_env_var_never_the_token() {
    let base = serve(move |_target, _req| http_json("401 Unauthorized", "", "{}")).await;

    let src = source_against(&base);
    let err = src
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("UCDP_ACCESS_TOKEN"),
        "auth error should point at the env var: {text}"
    );
    assert!(!text.contains("token-abc"), "token must never leak: {text}");
}

#[tokio::test]
async fn forbidden_names_the_env_var_never_the_token() {
    let base = serve(move |_target, _req| http_json("403 Forbidden", "", "{}")).await;

    let src = source_against(&base);
    let err = src
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("UCDP_ACCESS_TOKEN"), "{text}");
    assert!(!text.contains("token-abc"), "token must never leak: {text}");
}

#[tokio::test]
async fn rate_limit_maps_to_rate_limited_with_retry_after() {
    let base = serve(move |_target, _req| {
        http_json("429 Too Many Requests", "retry-after: 120\r\n", "{}")
    })
    .await;

    let src = source_against(&base);
    let err = src
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            SourceError::RateLimited {
                retry_after_secs: Some(120)
            }
        ),
        "expected RateLimited(120), got {err:?}"
    );
}

#[test]
fn read_url_covers_the_window_inclusively() {
    let src = UcdpSource::new("token-abc").unwrap();
    let slices = UcdpSource::slices_for(window());
    assert_eq!(slices.len(), 1);
    let url = src.read_url_for(&slices[0], 0).unwrap();
    assert!(url.path().ends_with("/api/gedevents/26.0.3"), "{url}");
    let q = url.query().unwrap();
    // Half-open [Mar 1, Mar 15) → inclusive StartDate..EndDate Mar 1 .. Mar 14.
    assert!(q.contains("StartDate=2026-03-01"), "{q}");
    assert!(q.contains("EndDate=2026-03-14"), "{q}");
    assert!(q.contains("pagesize=1000"), "{q}");
    assert!(q.contains("page=0"), "{q}");
}

#[tokio::test]
async fn an_unpublished_candidate_is_empty_not_an_error() {
    let base = serve(move |_target, _req| http_json("404 Not Found", "", "{}")).await;
    let raws = source_against(&base)
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap();
    assert!(raws.is_empty());
}

#[tokio::test]
async fn a_failing_annual_release_is_still_an_error() {
    let base = serve(move |_target, _req| http_json("500 Internal Server Error", "", "{}")).await;
    let w = TimeWindow::new(
        chrono::DateTime::parse_from_rfc3339("2025-06-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        chrono::DateTime::parse_from_rfc3339("2025-06-10T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
    );
    let err = source_against(&base)
        .fetch(w, &SourceFilters::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("500"), "{err}");
}

#[tokio::test]
async fn pages_until_the_total_count_is_reached() {
    let base = serve(move |target, _req| {
        let page = if target.contains("page=0") { 0 } else { 1 };
        assert!(!target.contains("page=2"), "read past TotalCount: {target}");
        let ids: &[&str] = if page == 0 { &["1", "2"] } else { &["3"] };
        let feats: Vec<Value> = ids.iter().map(|i| feature(i)).collect();
        let body = json!({"TotalCount": 3, "Page": page, "PageSize": 2, "Result": feats});
        http_json("200 OK", "", &body.to_string())
    })
    .await;
    let raws = source_against(&base)
        .with_page_limit(2)
        .fetch(window(), &SourceFilters::default())
        .await
        .unwrap();
    assert_eq!(raws.len(), 3);
}

#[test]
fn missing_token_is_none_not_an_error() {
    // from_env's credential gate: absent means "off", never a startup
    // failure. Exercised through `from_accessor` so the test never mutates
    // process env (unsafe in Rust 2024).
    let built = UcdpSource::from_accessor(|_| None).unwrap();
    assert!(built.is_none());

    let built =
        UcdpSource::from_accessor(|name| (name == "UCDP_ACCESS_TOKEN").then(|| "   ".to_owned()))
            .unwrap();
    assert!(built.is_none(), "a blank token is also 'off'");
}
