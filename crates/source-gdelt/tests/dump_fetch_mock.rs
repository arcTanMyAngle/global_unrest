//! `lastupdate.txt` → dump fetch against a local mock GDELT file server.
//!
//! Reproduces the live failure where `lastupdate.txt` names a window whose
//! `export`/`gkg` file is not published yet (404) — observed in a live run as
//! "Events: HTTP status client error (404 Not Found)" on most cycles. The
//! fetcher must fall back to the newest *published* window and report that
//! window, not the one `lastupdate.txt` named. Also pins the root-cause fix:
//! dump files are read from the bucket origin, not the website host that
//! caches 404s. No real network.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use core_types::{RawRecord, SourceError};
use source_gdelt::GdeltSource;
use source_gdelt::events::MAX_PUBLISH_LAG_WINDOWS;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A canned response: status code plus raw body bytes.
type Reply = (u16, Vec<u8>);

/// Requested paths, in arrival order.
type RequestLog = Arc<Mutex<Vec<String>>>;

/// Serve canned replies on a loopback port. `routes` receives the server's
/// base URL (so `lastupdate.txt` can point back at it) and returns path →
/// reply; any other path is `404`. Returns the base URL and the request log.
async fn serve(routes: impl FnOnce(&str) -> HashMap<String, Reply>) -> (String, RequestLog) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let base = format!("http://{}", listener.local_addr().expect("mock addr"));
    let routes = Arc::new(routes(&base));
    let log: RequestLog = Arc::default();
    let log_srv = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
            let log = Arc::clone(&log_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let mut n = 0;
                while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(r) => n += r,
                    }
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                log.lock().unwrap().push(path.clone());
                let (status, body) = routes.get(&path).cloned().unwrap_or((404, Vec::new()));
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    403 => "Forbidden",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\
                     ETag: \"etag{}\"\r\nConnection: close\r\n\r\n",
                    body.len(),
                    path.replace('/', "-"),
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (base, log)
}

/// Zip `csv` as a single-entry GDELT `.CSV.zip`.
fn zipped(csv: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        w.start_file("dump.CSV", opts).unwrap();
        std::io::Write::write_all(&mut w, csv.as_bytes()).unwrap();
        w.finish().unwrap();
    }
    buf
}

/// The three-line `lastupdate.txt` GDELT publishes, naming window `stamp`.
fn lastupdate(base: &str, stamp: &str) -> Reply {
    let body = format!(
        "100 aa {base}/gdeltv2/{stamp}.export.CSV.zip\n\
         200 bb {base}/gdeltv2/{stamp}.mentions.CSV.zip\n\
         300 cc {base}/gdeltv2/{stamp}.gkg.csv.zip\n"
    );
    (200, body.into_bytes())
}

fn epoch(stamp: &str) -> i64 {
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp()
}

fn source(base: &str) -> GdeltSource {
    GdeltSource::new()
        .unwrap()
        .with_events_url(format!("{base}/gdeltv2/lastupdate.txt"))
}

/// Two placeholder rows; only the row count and record kind matter here.
const CSV: &str = "row-one\tx\nrow-two\tx\n";

const LISTED: &str = "20261219043000";
const PREV: &str = "20261219041500";
const PUBLISHED: &str = "20261219040000";

#[tokio::test]
async fn events_falls_back_to_newest_published_window_on_404() {
    // The live shape: lastupdate names 04:30, whose mentions file exists but
    // whose export (and the 04:15 export) is still 404; 04:00 is published.
    let (base, log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{LISTED}.mentions.CSV.zip"),
                (200, zipped(CSV)),
            ),
            (
                format!("/gdeltv2/{PUBLISHED}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
        ])
    })
    .await;

    let fetched = source(&base).fetch_events().await.expect("falls back");
    assert_eq!(fetched.rows.len(), 2);
    assert!(
        fetched
            .rows
            .iter()
            .all(|r| matches!(r, RawRecord::GdeltEventCsv(_)))
    );
    // The window reported is the one actually fetched, never the listed one.
    assert_eq!(fetched.window_start, epoch(PUBLISHED));
    assert_eq!(fetched.window_end, epoch(PUBLISHED) + 900);
    assert_eq!(
        fetched.etag.as_deref(),
        Some(format!("\"etag-gdeltv2-{PUBLISHED}.export.CSV.zip\"").as_str())
    );
    // Walked back newest-first and stopped at the first published file.
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "/gdeltv2/lastupdate.txt".to_owned(),
            format!("/gdeltv2/{LISTED}.export.CSV.zip"),
            format!("/gdeltv2/{PREV}.export.CSV.zip"),
            format!("/gdeltv2/{PUBLISHED}.export.CSV.zip"),
        ]
    );
}

#[tokio::test]
async fn events_uses_the_listed_window_when_it_is_published() {
    let (base, log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{LISTED}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
        ])
    })
    .await;

    let fetched = source(&base).fetch_events().await.unwrap();
    assert_eq!(fetched.window_start, epoch(LISTED));
    assert_eq!(log.lock().unwrap().len(), 2, "no fallback requests");
}

#[tokio::test]
async fn gkg_falls_back_the_same_way() {
    let (base, _log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (format!("/gdeltv2/{PREV}.gkg.csv.zip"), (200, zipped(CSV))),
        ])
    })
    .await;

    let fetched = source(&base).fetch_gkg().await.expect("falls back");
    assert_eq!(fetched.window_start, epoch(PREV));
    assert!(
        fetched
            .rows
            .iter()
            .all(|r| matches!(r, RawRecord::GdeltGkgCsv(_)))
    );
}

#[tokio::test]
async fn bounded_walk_reports_not_published_when_every_window_is_404() {
    let (base, log) =
        serve(|base| HashMap::from([("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED))]))
            .await;

    let err = source(&base).fetch_events().await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, SourceError::Http(_)), "{msg}");
    assert!(msg.contains("not published yet"), "{msg}");
    assert!(msg.contains(&format!("{LISTED}.export.CSV.zip")), "{msg}");
    // lastupdate.txt plus the listed window plus the bounded walk-back.
    assert_eq!(log.lock().unwrap().len(), 2 + MAX_PUBLISH_LAG_WINDOWS);
}

#[tokio::test]
async fn non_404_failures_do_not_walk_the_archive() {
    // A 429 on the listed file is a back-off signal, not "not published":
    // surface it at once instead of hammering earlier windows.
    let (base, log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{LISTED}.export.CSV.zip"),
                (429, Vec::new()),
            ),
            (
                format!("/gdeltv2/{PREV}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
        ])
    })
    .await;

    let err = source(&base).fetch_events().await.unwrap_err();
    assert!(
        matches!(
            err,
            SourceError::RateLimited {
                retry_after_secs: None
            }
        ),
        "{err}"
    );
    assert_eq!(log.lock().unwrap().len(), 2);

    // A 5xx is likewise a hard error.
    let (base, log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{LISTED}.export.CSV.zip"),
                (503, Vec::new()),
            ),
        ])
    })
    .await;
    let err = source(&base).fetch_events().await.unwrap_err();
    assert!(err.to_string().contains("503"), "{err}");
    assert_eq!(log.lock().unwrap().len(), 2);
}

/// `lastupdate.txt` naming files under a "website host" prefix (`/cdn/`),
/// with the bucket origin served at `/origin/`.
fn lastupdate_cdn(base: &str, stamp: &str) -> Reply {
    let body = format!(
        "100 aa {base}/cdn/gdeltv2/{stamp}.export.CSV.zip\n\
         200 bb {base}/cdn/gdeltv2/{stamp}.mentions.CSV.zip\n\
         300 cc {base}/cdn/gdeltv2/{stamp}.gkg.csv.zip\n"
    );
    (200, body.into_bytes())
}

fn source_with_origin(base: &str) -> GdeltSource {
    source(base).with_dump_origin(format!("{base}/cdn/"), format!("{base}/origin/"))
}

#[tokio::test]
async fn dumps_are_read_from_the_origin_not_the_404_caching_website_host() {
    // The live root cause: the website host keeps serving a cached 404 for a
    // file the bucket already holds. Reading the origin gets the named
    // window itself, with no walk-back and no request to the website host.
    let (base, log) = serve(|base| {
        HashMap::from([
            (
                "/gdeltv2/lastupdate.txt".into(),
                lastupdate_cdn(base, LISTED),
            ),
            (
                format!("/cdn/gdeltv2/{LISTED}.export.CSV.zip"),
                (404, Vec::new()),
            ),
            (
                format!("/origin/gdeltv2/{LISTED}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
        ])
    })
    .await;

    let fetched = source_with_origin(&base).fetch_events().await.unwrap();
    assert_eq!(fetched.window_start, epoch(LISTED));
    assert_eq!(fetched.rows.len(), 2);
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "/gdeltv2/lastupdate.txt".to_owned(),
            format!("/origin/gdeltv2/{LISTED}.export.CSV.zip"),
        ]
    );
}

#[tokio::test]
async fn origin_refusal_degrades_to_the_published_url() {
    // Should the bucket ever stop allowing anonymous reads at the origin,
    // the published URL is used as named rather than failing the cycle.
    let (base, log) = serve(|base| {
        HashMap::from([
            (
                "/gdeltv2/lastupdate.txt".into(),
                lastupdate_cdn(base, LISTED),
            ),
            (
                format!("/origin/gdeltv2/{LISTED}.export.CSV.zip"),
                (403, Vec::new()),
            ),
            (
                format!("/cdn/gdeltv2/{LISTED}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
        ])
    })
    .await;

    let fetched = source_with_origin(&base).fetch_events().await.unwrap();
    assert_eq!(fetched.window_start, epoch(LISTED));
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "/gdeltv2/lastupdate.txt".to_owned(),
            format!("/origin/gdeltv2/{LISTED}.export.CSV.zip"),
            format!("/cdn/gdeltv2/{LISTED}.export.CSV.zip"),
        ]
    );
}

#[tokio::test]
async fn one_lastupdate_read_serves_both_dumps() {
    // The desktop's cycle reads the pointer once and hands it to the Events
    // and GKG legs, which then download side by side.
    let (base, log) = serve(|base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{LISTED}.export.CSV.zip"),
                (200, zipped(CSV)),
            ),
            (format!("/gdeltv2/{LISTED}.gkg.csv.zip"), (200, zipped(CSV))),
        ])
    })
    .await;

    let src = source(&base);
    let refs = src.fetch_lastupdate().await.unwrap();
    let (events, gkg) = tokio::join!(src.fetch_events_from(&refs), src.fetch_gkg_from(&refs));
    assert_eq!(events.unwrap().window_start, epoch(LISTED));
    assert_eq!(gkg.unwrap().window_start, epoch(LISTED));
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter().filter(|p| p.ends_with("lastupdate.txt")).count(),
        1,
        "{log:?}"
    );
    assert_eq!(log.len(), 3, "{log:?}");
}

#[tokio::test]
async fn mentions_fall_back_like_events_and_keep_only_id_outlet_time() {
    // The listed window's Mentions file is late; the one before it is there.
    let row = |id: &str, outlet: &str| {
        format!(
            "{id}\t20261219034500\t20261219041500\t1\t{outlet}\thttps://x.invalid/a\t\
             1\t-1\t1\t1\t1\t50\t900\t-2.5\t\t"
        )
    };
    let csv = format!(
        "{}\n{}\n{}\n",
        row("1001", "WWW.Example.com"),
        row("1001", "example.com"),
        row("1002", "other.org"),
    );
    let (base, log) = serve(move |base| {
        HashMap::from([
            ("/gdeltv2/lastupdate.txt".into(), lastupdate(base, LISTED)),
            (
                format!("/gdeltv2/{PREV}.mentions.CSV.zip"),
                (200, zipped(&csv)),
            ),
        ])
    })
    .await;

    let src = source(&base);
    let refs = src.fetch_lastupdate().await.unwrap();
    let mentions = src.fetch_mentions_from(&refs).await.unwrap();
    let pairs: Vec<(&str, &str)> = mentions
        .iter()
        .map(|m| (m.global_event_id.as_str(), m.outlet.as_str()))
        .collect();
    assert_eq!(pairs, vec![("1001", "example.com"), ("1002", "other.org")]);
    assert!(mentions.iter().all(|m| m.seen_epoch_s == epoch(PREV)));
    assert_eq!(
        log.lock().unwrap().last().cloned(),
        Some(format!("/gdeltv2/{PREV}.mentions.CSV.zip"))
    );
}
