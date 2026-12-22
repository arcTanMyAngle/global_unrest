//! Fixtures and helpers shared by more than one module's tests.

use chrono::{TimeZone, Utc};
use core_types::{
    EventKind, GeoTemporalEvent, LocationPrecision, LocationRole, SourceId, UNLOCATED_H3_CELL,
    event_id,
};
use daily_digest::DayKey;
use duckdb::{Connection, params};

// Crate items the per-module test suites reach through this module.
pub(crate) use crate::actor::{MIGRATIONS, StorageHandle, migrate};
pub(crate) use crate::ingest::{THEME_RESCORES, do_ingest, read_score_events_since};
pub(crate) use crate::types::{CoverageStatus, CoverageWindow};

pub(crate) fn sample_event(seq: u32, kind: EventKind, hour: u32, cell: u64) -> GeoTemporalEvent {
    let ts = Utc.with_ymd_and_hms(2026, 6, 1, hour, 30, 0).unwrap();
    GeoTemporalEvent {
        id: event_id(SourceId::Fixtures, &format!("evt-{seq}")),
        source: SourceId::Fixtures,
        source_event_id: format!("evt-{seq}"),
        family: kind.family(),
        location_role: LocationRole::EventSite,
        kind,
        themes: vec!["protest".into(), "labor".into()],
        ts_utc: ts,
        ingested_at: ts,
        lat: 48.85,
        lon: 2.35,
        location_precision: LocationPrecision::City,
        location_confidence: 0.85,
        country_iso: "FRA".into(),
        admin1: Some("Île-de-France".into()),
        h3_cell: cell,
        volume_count: 10,
        distinct_source_count: 4,
        severity: None,
        headline: Some(format!("[synthetic] headline {seq}")),
        outlet_domains: vec!["globalwire.example".into(), "worldpost.example".into()],
        urls: vec![],
    }
}

/// A NOAA-shaped alert: `Disruption`, Admin1 precision, optional severity.
pub(crate) fn noaa_alert(
    seq: u32,
    hour: u32,
    cell: u64,
    severity: Option<f32>,
) -> GeoTemporalEvent {
    let mut e = sample_event(seq, EventKind::Disruption, hour, cell);
    e.id = event_id(SourceId::Noaa, &format!("nws-{seq}"));
    e.source = SourceId::Noaa;
    e.source_event_id = format!("nws-{seq}");
    e.location_precision = LocationPrecision::Admin1;
    e.severity = severity;
    e
}

pub(crate) fn open_mem() -> StorageHandle {
    StorageHandle::open(None, Box::new(|| {})).unwrap()
}

pub(crate) fn coverage(provider: &str, start: i64, status: CoverageStatus) -> CoverageWindow {
    CoverageWindow {
        provider: provider.into(),
        config_hash: "cfghash".into(),
        adapter_version: "1".into(),
        window_start: start,
        window_end: start + 900,
        status,
        detail: Some("etag".into()),
    }
}

/// A GDELT DOC article whose `sourcecountry` was not recognised: kept,
/// but with no place (M9.1 A3).
pub(crate) fn unlocated_doc_article(seq: u32, hour: u32) -> GeoTemporalEvent {
    let mut e = sample_event(seq, EventKind::NewsAttention, hour, UNLOCATED_H3_CELL);
    e.id = event_id(SourceId::Gdelt, &format!("doc-{seq}"));
    e.source = SourceId::Gdelt;
    e.source_event_id = format!("doc-{seq}");
    e.location_role = LocationRole::PublisherOrigin;
    e.location_precision = LocationPrecision::Unlocated;
    e.location_confidence = 0.0;
    e.lat = 0.0;
    e.lon = 0.0;
    e.country_iso = String::new();
    e.admin1 = None;
    e.volume_count = 1;
    e.distinct_source_count = 1;
    e.validate().expect("a valid unlocated record");
    e
}

pub(crate) const DIGEST_DAY: &str = "2026-06-01";

// ---- v3 -> v4: the signal-family migration (migrations/0004) ----------

/// The UTC day every seeded v3 row lands in.
pub(crate) const MIGRATION_DAY: &str = "2026-06-01";

/// Build a database in the shape v3 actually left behind: chatter written
/// as `news_attention` with post counts in `article_count`, a synthesized
/// headline and a claimed outlet domain; NOAA alerts written as
/// `disruption`; derived rows computed under those meanings; and a cached
/// digest describing them. Only migrations 1..=3 run here, by hand, so
/// this is genuinely the old schema rather than the new one holding
/// old-looking data.
pub(crate) fn seed_v3_database(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_version (
            version BIGINT PRIMARY KEY,
            applied_at_epoch_s BIGINT NOT NULL
        );",
    )
    .unwrap();
    for (version, sql) in MIGRATIONS.iter().take(3) {
        conn.execute_batch(sql).unwrap();
        conn.execute(
            "INSERT INTO schema_version (version, applied_at_epoch_s) VALUES (?, ?)",
            params![*version, 0i64],
        )
        .unwrap();
    }

    let day = DayKey::parse(MIGRATION_DAY).unwrap().window().0;
    // All rows share one 6-h bucket, so the rebuilt derived row is a
    // single bucket whose columns can be asserted exactly.
    let insert = |id: i64,
                  source: &str,
                  kind: &str,
                  hour: i64,
                  articles: i64,
                  sources: i64,
                  headline: &str,
                  domains: &str| {
        conn.execute(
            "INSERT INTO events VALUES
             (?, ?, ?, ?, '[\"protest\"]', ?, ?, 48.85, 2.35, 'city', 0.9,
              'FRA', 'Ile-de-France', 100, ?, ?, NULL, ?, ?, '[]')",
            params![
                id,
                source,
                format!("{source}-{id}"),
                kind,
                day + hour * 3600,
                day + hour * 3600,
                articles,
                sources,
                headline,
                domains,
            ],
        )
        .unwrap();
    };

    // Chatter, as v3 stored it: posts in an articles column, a headline
    // nobody wrote, and a domain the rollup never observed.
    insert(
        1,
        "bluesky",
        "news_attention",
        1,
        42,
        1,
        "42 posts mentioned Paris",
        "[\"bsky.app\"]",
    );
    insert(
        2,
        "telegram",
        "news_attention",
        2,
        17,
        1,
        "17 posts mentioned Paris",
        "[\"t.me\"]",
    );
    // Real media attention, from the same source id as the Events dump.
    insert(
        3,
        "gdelt",
        "news_attention",
        2,
        9,
        3,
        "Wire report on the march",
        "[\"globalwire.example\",\"worldpost.example\"]",
    );
    insert(
        4,
        "gdelt",
        "protest",
        3,
        1,
        1,
        "March through the 11th",
        "[]",
    );
    // NOAA, written as a disruption and therefore scored as unrest.
    insert(
        5,
        "noaa",
        "disruption",
        3,
        1,
        1,
        "Severe thunderstorm warning",
        "[]",
    );
    insert(6, "acled", "conflict", 4, 1, 1, "Clash reported", "[]");
    insert(7, "ioda", "disruption", 4, 1, 1, "Connectivity drop", "[]");

    // Derived rows computed under the old meanings, plus prose written
    // from them. Neither must survive as it is.
    conn.execute_batch(&format!(
        "INSERT INTO region_buckets VALUES
             (100, {day}, 999, 999, 999, 999, 9, 1.0, 1.0, 1.0, 1.0, 1.0, false);
         INSERT INTO baselines VALUES (100, 0, 999.0, 28, 0);
         INSERT INTO daily_digest VALUES
             ('{MIGRATION_DAY}', 'gemini-3.7-flash', 0,
              '68 media-attention records across zero identified outlets',
              'three events', 68, 3);"
    ))
    .unwrap();
}
