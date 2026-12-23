//! Writes: batch ingest, source purge, retention, and the bucket/baseline
//! rebuild that keeps derived rows in step with `events`.

use std::collections::HashSet;

use chrono::Utc;
use core_types::{GeoTemporalEvent, IngestFailure, bucket_start_epoch};
use duckdb::{Connection, params};

use crate::actor::{u64_from_db, u64_to_db};
use crate::briefing::NOT_SCIENCE_TECH;
use crate::mentions::prune_orphan_mentions;
use crate::queries::{parse_family, parse_kind, parse_precision, parse_role};
use crate::types::{IngestReport, StorageError};

/// Ids per `IN (...)` lookup chunk when deduplicating an ingest batch.
const DEDUP_LOOKUP_CHUNK: usize = 1000;

/// The subset of `events`' ids already stored, found by a batch-scoped
/// primary-key lookup rather than a scan of every stored id. The ids are
/// integers formatted into the query text, so there is nothing to escape.
fn existing_event_ids(
    conn: &Connection,
    events: &[GeoTemporalEvent],
) -> Result<HashSet<u64>, StorageError> {
    let mut ids: Vec<i64> = events.iter().map(|e| u64_to_db(e.id)).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut existing = HashSet::new();
    for chunk in ids.chunks(DEDUP_LOOKUP_CHUNK) {
        let list = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = conn.prepare(&format!("SELECT id FROM events WHERE id IN ({list})"))?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        for row in rows {
            existing.insert(u64_from_db(row?));
        }
    }
    Ok(existing)
}

pub(crate) fn do_ingest(
    conn: &Connection,
    events: &[GeoTemporalEvent],
    failures: &[IngestFailure],
    retention_days: Option<u32>,
) -> Result<IngestReport, StorageError> {
    // Idempotent re-ingest: drop events whose id is already present.
    // (The appender has no ON CONFLICT path, so dedup up front.) Only the
    // batch's own ids are looked up, never the whole events table.
    let existing = existing_event_ids(conn, events)?;

    let mut inserted = 0usize;
    let mut duplicates = 0usize;
    // Oldest genuinely new timestamp: everything scored at or after its
    // bucket can change, everything before it cannot.
    let mut oldest_new: Option<i64> = None;
    {
        let mut appender = conn.appender("events")?;
        let mut batch_seen: HashSet<u64> = HashSet::new();
        for ev in events {
            if existing.contains(&ev.id) || !batch_seen.insert(ev.id) {
                duplicates += 1;
                continue;
            }
            appender.append_row(params![
                u64_to_db(ev.id),
                ev.source.as_str(),
                ev.source_event_id,
                ev.family.as_str(),
                ev.kind.as_str(),
                ev.location_role.as_str(),
                serde_json::to_string(&ev.themes).unwrap_or_else(|_| "[]".into()),
                ev.ts_utc.timestamp(),
                ev.ingested_at.timestamp(),
                ev.lat,
                ev.lon,
                ev.location_precision.as_str(),
                ev.location_confidence,
                ev.country_iso,
                ev.admin1,
                u64_to_db(ev.h3_cell),
                ev.volume_count,
                ev.distinct_source_count,
                ev.severity,
                ev.headline,
                serde_json::to_string(&ev.outlet_domains).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&ev.urls).unwrap_or_else(|_| "[]".into()),
            ])?;
            inserted += 1;
            let ts = ev.ts_utc.timestamp();
            oldest_new = Some(oldest_new.map_or(ts, |m: i64| m.min(ts)));
        }
        appender.flush()?;
    }

    for failure in failures {
        conn.execute(
            "INSERT INTO ingest_log (ts_epoch_s, source, reason, raw_excerpt) VALUES (?, ?, ?, ?)",
            params![
                failure.occurred_at.timestamp(),
                failure.source.as_str(),
                failure.reason,
                failure.raw_excerpt,
            ],
        )?;
    }

    // Apply retention before rescoring so buckets/baselines are computed over
    // exactly the retained events (no dangling buckets for pruned days).
    let pruned = match retention_days {
        Some(days) => prune_events(conn, i64::from(days))?,
        None => 0,
    };

    if pruned > 0 {
        // Pruning moves the store's first data day, which re-clips the
        // trailing baselines of every bucket in the window after it. Only a
        // full rescore is correct here — the day-aligned cutoff in
        // `prune_events` is what keeps that to once a day.
        rebuild_buckets(conn, None)?;
    } else if let Some(oldest) = oldest_new {
        rebuild_buckets(conn, Some(bucket_start_epoch(oldest)))?;
    }
    // Otherwise nothing entered or left the table, so nothing derived can
    // have changed. Skipping is what keeps a quiet cadence tick cheap on a
    // large store; scoring reads no wall clock, only the data's own extent.

    tracing::info!(
        inserted,
        duplicates,
        failures = failures.len(),
        pruned,
        "ingest complete"
    );
    Ok(IngestReport {
        inserted,
        duplicates,
        failures: failures.len(),
        pruned,
    })
}

pub(crate) fn do_purge_source(
    conn: &mut Connection,
    source: core_types::SourceId,
) -> Result<usize, StorageError> {
    let source_name = source.as_str();
    let deleted: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE source = ?",
        params![source_name],
        |r| r.get(0),
    )?;

    if deleted == 0 {
        conn.execute(
            "DELETE FROM ingest_log WHERE source = ?",
            params![source_name],
        )?;
        // No events of this source, so none of its mentions can stand.
        prune_orphan_mentions(conn)?;
        return Ok(0);
    }

    // DuckDB 1.5 can fail a large predicate DELETE against this table's
    // primary-key ART index ("Failed to delete all rows from index"). Build
    // a fully constrained shadow table and atomically swap it instead.
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS events_purged;
         CREATE TABLE events_purged (
            id BIGINT PRIMARY KEY,
            source VARCHAR NOT NULL,
            source_event_id VARCHAR NOT NULL,
            family VARCHAR NOT NULL,
            kind VARCHAR NOT NULL,
            location_role VARCHAR NOT NULL,
            themes VARCHAR NOT NULL,
            ts_epoch_s BIGINT NOT NULL,
            ingested_at_epoch_s BIGINT NOT NULL,
            lat DOUBLE NOT NULL,
            lon DOUBLE NOT NULL,
            location_precision VARCHAR NOT NULL,
            location_confidence REAL NOT NULL,
            country_iso VARCHAR NOT NULL,
            admin1 VARCHAR,
            h3_cell BIGINT NOT NULL,
            volume_count INTEGER NOT NULL,
            distinct_source_count INTEGER NOT NULL,
            severity REAL,
            headline VARCHAR,
            outlet_domains VARCHAR NOT NULL,
            urls VARCHAR NOT NULL
         );",
    )?;
    tx.execute(
        "INSERT INTO events_purged SELECT * FROM events WHERE source <> ?",
        params![source_name],
    )?;
    tx.execute_batch(
        "DROP TABLE events;
         ALTER TABLE events_purged RENAME TO events;
         CREATE INDEX idx_events_ts ON events (ts_epoch_s);
         CREATE INDEX idx_events_cell ON events (h3_cell);
         CREATE INDEX idx_events_country ON events (country_iso);",
    )?;

    // Ingest log is small, direct DELETE is fine.
    tx.execute(
        "DELETE FROM ingest_log WHERE source = ?",
        params![source_name],
    )?;
    // Mentions belong to GDELT events; purging GDELT clears them all.
    prune_orphan_mentions(&tx)?;

    // Keep the table swap and all derived analytics atomic.
    rebuild_buckets(&tx, None)?;
    tx.commit()?;

    let deleted = usize::try_from(deleted)
        .map_err(|_| StorageError::Corrupt("negative source row count".into()))?;
    tracing::info!(source = source_name, deleted, "source data purged");
    Ok(deleted)
}

/// Drop events older than `retention_days` relative to the newest event, so the
/// table stays bounded at online volumes (~100k/day). Retention ≥ the 28-day
/// baseline window (docs/SCORING.md) keeps recent baselines fully warm; shorter
/// windows are allowed but degrade the oldest retained buckets to cold start.
/// Returns the number of rows pruned.
///
/// The cutoff is floored to a UTC day, so retention means "at least
/// `retention_days`, enforced to the day". That is deliberate and it is what
/// makes ingest cheap: a raw cutoff advances every tick and therefore prunes
/// every tick, and pruning is the one thing that forces a full rescore
/// (docs/DATA_MODEL.md). Day-aligned, the store pays that once a day.
fn prune_events(conn: &Connection, retention_days: i64) -> Result<usize, StorageError> {
    let max_ts: Option<i64> =
        conn.query_row("SELECT max(ts_epoch_s) FROM events", [], |r| r.get(0))?;
    let Some(max_ts) = max_ts else {
        return Ok(0);
    };
    let cutoff = analytics::baseline::day_of(max_ts - retention_days.saturating_mul(86_400))
        * analytics::baseline::SECS_PER_DAY;
    let pruned = conn.execute("DELETE FROM events WHERE ts_epoch_s < ?", params![cutoff])?;
    if pruned > 0 {
        let mentions = prune_orphan_mentions(conn)?;
        tracing::info!(
            pruned,
            mentions,
            retention_days,
            "pruned events past retention"
        );
    }
    Ok(pruned)
}

/// How far back scoring has to read to produce correct output for buckets at
/// or after `from`: a bucket's spike baseline is the trailing median of the
/// previous `BASELINE_WINDOW_DAYS`, so nothing older can reach it. Floored to
/// a UTC day because the baseline index counts whole days — a partial first
/// day would under-count one sample.
fn score_read_start(from: i64) -> i64 {
    let raw = from
        - i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * analytics::baseline::SECS_PER_DAY;
    analytics::baseline::day_of(raw) * analytics::baseline::SECS_PER_DAY
}

/// Recompute region_buckets and baselines from events by running the
/// analytics reference pipeline (`analytics::score_buckets`) and persisting
/// the result. One implementation, no SQL twin to keep in sync.
///
/// `from = None` rescores the whole table. `from = Some(t)` rescores only
/// buckets at or after `t`, reading events back to [`score_read_start`] — a
/// cadence tick then costs the baseline window, not the whole of retention,
/// which is what lets retention grow past it. `baselines` is a whole-store
/// "as of the newest data" snapshot and is always replaced in full; the
/// bounded read still carries every cell (see [`read_score_events_since`]).
fn rebuild_buckets(conn: &Connection, from: Option<i64>) -> Result<(), StorageError> {
    let events = read_score_events_since(conn, from.map(score_read_start))?;
    let scored = analytics::score_buckets(&events);

    match from {
        None => conn.execute("DELETE FROM region_buckets", [])?,
        Some(t) => conn.execute(
            "DELETE FROM region_buckets WHERE bucket_start >= ?",
            params![t],
        )?,
    };
    {
        let mut app = conn.appender("region_buckets")?;
        // The bounded read also produces buckets for the pre-window rows it
        // carries for bookkeeping; those are not ours to rewrite.
        for b in scored
            .buckets
            .iter()
            .filter(|b| from.is_none_or(|t| b.bucket_start >= t))
        {
            app.append_row(params![
                u64_to_db(b.h3_cell),
                b.bucket_start,
                b.event_count as i32,
                b.attention_count as i32,
                b.article_count as i64,
                b.source_count as i64,
                b.distinct_outlets as i32,
                b.attention_score,
                b.unrest_score,
                b.spike_score,
                b.combined_score,
                b.baseline,
                b.spike_cold_start,
            ])?;
        }
        app.flush()?;
    }

    match from {
        None => conn.execute("DELETE FROM family_buckets", [])?,
        Some(t) => conn.execute(
            "DELETE FROM family_buckets WHERE bucket_start >= ?",
            params![t],
        )?,
    };
    {
        let mut app = conn.appender("family_buckets")?;
        for f in scored
            .family_buckets
            .iter()
            .filter(|f| from.is_none_or(|t| f.bucket_start >= t))
        {
            app.append_row(params![
                u64_to_db(f.h3_cell),
                f.bucket_start,
                f.family.as_str(),
                f.record_count as i32,
                f.volume_count as i64,
            ])?;
        }
        app.flush()?;
    }

    let computed_at = Utc::now().timestamp();
    conn.execute("DELETE FROM baselines", [])?;
    {
        let mut app = conn.appender("baselines")?;
        for r in &scored.baselines {
            app.append_row(params![
                u64_to_db(r.h3_cell),
                i32::from(r.tod_bucket),
                r.baseline,
                r.sample_days as i32,
                computed_at,
            ])?;
        }
        app.flush()?;
    }

    conn.execute("DELETE FROM family_baselines", [])?;
    {
        let mut app = conn.appender("family_baselines")?;
        for r in &scored.family_baselines {
            app.append_row(params![
                u64_to_db(r.h3_cell),
                i32::from(r.tod_bucket),
                r.family.as_str(),
                r.baseline,
                r.sample_days as i32,
                computed_at,
            ])?;
        }
        app.flush()?;
    }

    clear_rebuild_marker(conn)?;
    Ok(())
}

/// The v4 migration leaves `derived_rebuild_required` set, because migrating
/// does not itself rescore. Honour it once at open: without this the app would
/// answer from empty derived tables and present that as "no signal".
pub(crate) fn rebuild_if_marked(conn: &Connection) -> Result<(), StorageError> {
    let marked: bool = conn
        .query_row(
            "SELECT count(*) FROM storage_meta
              WHERE key = 'derived_rebuild_required' AND value = '1'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)?;
    if marked {
        tracing::info!("derived tables marked stale by a migration; rebuilding");
        rebuild_buckets(conn, None)?;
    }
    Ok(())
}

fn clear_rebuild_marker(conn: &Connection) -> Result<(), StorageError> {
    conn.execute(
        "UPDATE storage_meta SET value = '0' WHERE key = 'derived_rebuild_required'",
        [],
    )?;
    Ok(())
}

/// The event columns scoring consumes, in the order both read paths bind.
const SCORE_EVENT_COLS: &str =
    "h3_cell, ts_epoch_s, family, kind, volume_count, distinct_source_count,
     location_confidence, severity, location_precision, themes, outlet_domains,
     location_role";

/// Read back the event columns that scoring consumes, science & tech news
/// rows excluded ([`NOT_SCIENCE_TECH`]): they never enter heat, spikes,
/// baselines or the family tables. Every leg filters, the tail's per-cell
/// minimum included, so a bounded read stays identical to a full one.
///
/// `since = None` reads the whole table. `since = Some(t)` reads events at or
/// after `t` **plus the oldest surviving event of every cell older than `t`**.
/// That tail is not decoration. `analytics::baseline::BaselineIndex` clips
/// trailing medians at the store's first data day and emits one baseline row
/// per cell it ever saw, so both of those have to be derived from the whole
/// table even when only a recent slice is being rescored. The tail rows are
/// real events landing on days older than any trailing window the caller
/// keeps, so they change no score: a bounded read is bit-identical to a full
/// one for every bucket at or after `t + BASELINE_WINDOW_DAYS`.
pub(crate) fn read_score_events_since(
    conn: &Connection,
    since: Option<i64>,
) -> Result<Vec<analytics::ScoreEvent>, StorageError> {
    let sql = match since {
        None => format!("SELECT {SCORE_EVENT_COLS} FROM events WHERE {NOT_SCIENCE_TECH}"),
        // Ties in the tail leg duplicate an old row, which is harmless: it
        // only doubles a count on a day no trailing window reads.
        Some(_) => format!(
            "SELECT {SCORE_EVENT_COLS} FROM events
             WHERE ts_epoch_s >= ? AND {NOT_SCIENCE_TECH}
             UNION ALL
             SELECT {SCORE_EVENT_COLS} FROM events
             SEMI JOIN (
                 SELECT h3_cell AS c, min(ts_epoch_s) AS t
                 FROM events WHERE ts_epoch_s < ? AND {NOT_SCIENCE_TECH} GROUP BY h3_cell
             ) ON h3_cell = c AND ts_epoch_s = t
             WHERE {NOT_SCIENCE_TECH}"
        ),
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = match since {
        None => stmt.query_map([], score_row)?,
        Some(t) => stmt.query_map(params![t, t], score_row)?,
    };
    let mut out = Vec::new();
    for row in rows {
        out.push(score_event(row?)?);
    }
    Ok(out)
}

/// One [`SCORE_EVENT_COLS`] row as read, before parsing.
type ScoreRow = (
    i64,
    i64,
    String,
    String,
    i64,
    i64,
    f32,
    Option<f32>,
    String,
    String,
    String,
    String,
);

fn score_row(r: &duckdb::Row<'_>) -> duckdb::Result<ScoreRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
    ))
}

fn score_event(row: ScoreRow) -> Result<analytics::ScoreEvent, StorageError> {
    let (cell, ts, family, kind, volume, sources, conf, severity, precision, themes, outlets, role) =
        row;
    Ok(analytics::ScoreEvent {
        h3_cell: u64_from_db(cell),
        ts_epoch_s: ts,
        family: parse_family(&family)?,
        kind: parse_kind(&kind)?,
        location_role: parse_role(&role)?,
        volume_count: volume.max(0) as u32,
        distinct_source_count: sources.max(0) as u32,
        location_confidence: conf,
        severity,
        renders_as_point: parse_precision(&precision)?.renders_as_point(),
        themes: serde_json::from_str(&themes).unwrap_or_default(),
        outlet_domains: serde_json::from_str(&outlets).unwrap_or_default(),
    })
}

/// Read the scoring columns of every event carrying one of `themes` (sorted,
/// deduplicated), across the whole table.
///
/// The `themes` column holds the JSON array `serde_json` wrote at ingest, so a
/// `LIKE` on each theme's own JSON encoding is a cheap superset pre-filter
/// pushed into DuckDB; the exact membership test runs after parsing. A
/// recompute therefore parses only candidate rows, not the whole table.
/// A SQL pre-filter for rows whose `themes` JSON mentions any of `themes`:
/// `(clause, LIKE patterns)`, one `?` per pattern. It can over-match (a
/// theme quoted inside another), so callers still check the decoded list.
pub(crate) fn theme_like_filter(themes: &[String]) -> (String, Vec<String>) {
    let clause = vec!["themes LIKE ? ESCAPE '\\'"; themes.len()].join(" OR ");
    let patterns = themes
        .iter()
        .map(|t| {
            let json = serde_json::to_string(t).unwrap_or_default();
            let mut pat = String::with_capacity(json.len() + 2);
            pat.push('%');
            for ch in json.chars() {
                if matches!(ch, '\\' | '%' | '_') {
                    pat.push('\\');
                }
                pat.push(ch);
            }
            pat.push('%');
            pat
        })
        .collect();
    (clause, patterns)
}

pub(crate) fn read_theme_score_events(
    conn: &Connection,
    themes: &[String],
) -> Result<Vec<analytics::ScoreEvent>, StorageError> {
    #[cfg(test)]
    THEME_RESCORES.with(|n| n.set(n.get() + 1));
    if themes.is_empty() {
        return Ok(Vec::new());
    }
    let (clause, patterns) = theme_like_filter(themes);
    let sql =
        format!("SELECT {SCORE_EVENT_COLS} FROM events WHERE ({clause}) AND {NOT_SCIENCE_TECH}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(duckdb::params_from_iter(patterns.iter()), score_row)?;
    let mut out = Vec::new();
    for row in rows {
        let ev = score_event(row?)?;
        if ev.themes.iter().any(|t| themes.contains(t)) {
            out.push(ev);
        }
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// How many times the theme-filtered view re-read and re-scored events
    /// on this thread (tests call `do_query_buckets` on their own thread).
    pub(crate) static THEME_RESCORES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Convenience used by the ingest pipeline: normalize a batch of raw records
/// with a source, partitioning successes and failures.
pub fn partition_normalized<S: core_types::SignalSource>(
    source: &S,
    raws: &[core_types::RawRecord],
) -> (Vec<GeoTemporalEvent>, Vec<IngestFailure>) {
    let mut events = Vec::with_capacity(raws.len());
    let mut failures = Vec::new();
    for raw in raws {
        match source.normalize(raw) {
            Ok(mut evs) => events.append(&mut evs),
            Err(err) => failures.push(IngestFailure {
                source: source.id(),
                reason: err.to_string(),
                raw_excerpt: raw.excerpt(300),
                occurred_at: Utc::now(),
            }),
        }
    }
    (events, failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use chrono::TimeZone;
    use core_types::{BUCKET_SECS, EventKind, SourceId, event_id};

    fn failure() -> IngestFailure {
        IngestFailure {
            source: SourceId::Fixtures,
            reason: "coordinates out of range: lat=999, lon=0".into(),
            raw_excerpt: "{...}".into(),
            occurred_at: Utc::now(),
        }
    }

    #[test]
    fn ingest_query_roundtrip_and_idempotency() {
        let store = open_mem();
        let events = vec![
            sample_event(1, EventKind::NewsAttention, 1, 100),
            sample_event(2, EventKind::Protest, 2, 100),
            sample_event(3, EventKind::Conflict, 8, 200),
        ];
        let report = store
            .ingest(events.clone(), vec![failure()])
            .wait()
            .unwrap();
        assert_eq!(
            report,
            IngestReport {
                inserted: 3,
                duplicates: 0,
                failures: 1,
                pruned: 0,
            }
        );

        // Re-ingest: everything deduplicates, nothing double-counts.
        let report2 = store.ingest(events, vec![]).wait().unwrap();
        assert_eq!(report2.inserted, 0);
        assert_eq!(report2.duplicates, 3);

        let extent = store.time_extent().wait().unwrap().unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(extent.0, day + 3600 + 1800);

        // Buckets match the hand-computed aggregation: cell 100 bucket 0
        // holds 1 attention + 1 event; cell 200 bucket 1 holds 1 event.
        let buckets = store
            .query_buckets((day, day + 86_400), None)
            .wait()
            .unwrap();
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].h3_cell, 100);
        assert_eq!(buckets[0].attention_count, 1);
        assert_eq!(buckets[0].event_count, 1);
        // Attention-only: the protest record's volume is measured in records,
        // so only the one attention record's 10 articles land here.
        assert_eq!(buckets[0].article_count, 10);
        assert_eq!(buckets[1].h3_cell, 200);
        assert_eq!(buckets[1].bucket_start, day + BUCKET_SECS);

        // Scores were computed and persisted: mixed bucket has both
        // components; a single day of data is always spike-cold-start.
        assert!(buckets[0].attention_score > 0.0);
        assert!(buckets[0].unrest_score > 0.0);
        assert_eq!(buckets[0].distinct_outlets, 2);
        assert!(buckets[0].spike_cold_start);
        assert_eq!(buckets[0].spike_score, 0.5);

        // Baselines were persisted for every time-of-day slot of the cell:
        // one day of history, 2 records in the 00–06 slot, none elsewhere.
        let base = store.baselines(100).wait().unwrap();
        assert_eq!(base.len(), 4);
        assert_eq!(base[0].tod_bucket, 0);
        assert!((base[0].baseline - 2.0).abs() < 1e-9);
        assert!(base.iter().all(|r| r.sample_days == 1));
        assert!((base[1].baseline).abs() < 1e-9);

        // Ingest log kept the failure.
        let (total, rows) = store.ingest_log(10).wait().unwrap();
        assert_eq!(total, 1);
        assert!(rows[0].reason.contains("coordinates out of range"));
    }

    #[test]
    fn purge_source_removes_only_that_sources_rows_and_rebuilds_aggregates() {
        let store = open_mem();
        let fixture = sample_event(1, EventKind::Protest, 2, 100);
        let mut live = sample_event(2, EventKind::Conflict, 8, 200);
        live.source = SourceId::Gdelt;
        live.source_event_id = "gdelt-2".into();
        live.id = event_id(SourceId::Gdelt, &live.source_event_id);

        store
            .ingest(vec![fixture, live], vec![failure()])
            .wait()
            .unwrap();
        assert_eq!(store.purge_source(SourceId::Fixtures).wait().unwrap(), 1);

        let (min_ts, max_ts) = store.time_extent().wait().unwrap().unwrap();
        let buckets = store.query_buckets((min_ts, max_ts), None).wait().unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].h3_cell, 200);
        assert_eq!(buckets[0].event_count, 1);
        assert_eq!(store.ingest_log(10).wait().unwrap().0, 0);
        assert_eq!(store.purge_source(SourceId::Fixtures).wait().unwrap(), 0);
    }

    #[test]
    fn purge_source_handles_more_than_one_index_chunk() {
        let store = open_mem();
        let mut events = Vec::with_capacity(2_501);
        for seq in 0..2_500 {
            events.push(sample_event(
                seq,
                EventKind::Protest,
                seq % 24,
                100 + u64::from(seq % 4),
            ));
        }
        let mut live = sample_event(3_000, EventKind::Conflict, 8, 200);
        live.source = SourceId::Acled;
        live.source_event_id = "acled-live-row".into();
        live.id = event_id(SourceId::Acled, &live.source_event_id);
        events.push(live);
        store.ingest(events, vec![]).wait().unwrap();

        assert_eq!(
            store.purge_source(SourceId::Fixtures).wait().unwrap(),
            2_500
        );
        let extent = store.time_extent().wait().unwrap().unwrap();
        let buckets = store.query_buckets(extent, None).wait().unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].h3_cell, 200);
        assert_eq!(buckets[0].event_count, 1);
    }

    /// Every derived row of `region_buckets` as text, with floats printed by
    /// bits so a bounded rescore has to reproduce the reference exactly, not
    /// closely — and so a mismatch prints the offending row.
    fn dump_buckets(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT h3_cell, bucket_start, event_count, attention_count, article_count,
                        source_count, distinct_outlets, attention_score, unrest_score,
                        spike_score, combined_score, baseline, spike_cold_start
                 FROM region_buckets ORDER BY h3_cell, bucket_start",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(format!(
                    "{} {} {} {} {} {} {} {:08x} {:08x} {:08x} {:08x} {:08x} {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i32>(2)?,
                    r.get::<_, i32>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i32>(6)?,
                    r.get::<_, f32>(7)?.to_bits(),
                    r.get::<_, f32>(8)?.to_bits(),
                    r.get::<_, f32>(9)?.to_bits(),
                    r.get::<_, f32>(10)?.to_bits(),
                    r.get::<_, f32>(11)?.to_bits(),
                    r.get::<_, bool>(12)?,
                ))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn dump_baselines(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT h3_cell, tod_bucket, baseline, sample_days
                 FROM baselines ORDER BY h3_cell, tod_bucket",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(format!(
                    "{} {} {:016x} {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, f64>(2)?.to_bits(),
                    r.get::<_, i32>(3)?,
                ))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The bounded rescore is an optimisation, so it has to produce exactly
    /// what a full rescore produces — including the store-wide first data day
    /// that clips trailing medians and the one baseline row per cell the
    /// store ever saw, neither of which is visible in a recent slice. Drive
    /// both against raw connections: a single full rebuild as the reference,
    /// cadence-shaped ticks as the subject.
    #[test]
    fn bounded_rescore_matches_a_full_rebuild() {
        // 45 days across three cells, so history reaches well past the 28-day
        // baseline window; cell 300 falls silent after day 3 and must still
        // carry baseline rows the recent slice knows nothing about.
        let day0 = Utc.with_ymd_and_hms(2026, 4, 1, 3, 0, 0).unwrap();
        let mut events = Vec::new();
        let mut seq = 0u32;
        for d in 0..45i64 {
            for (cell, per_day) in [(100u64, 3usize), (200, 1), (300, 2)] {
                if cell == 300 && d > 3 {
                    continue;
                }
                for k in 0..per_day {
                    let kind = if (d as usize + k).is_multiple_of(3) {
                        EventKind::Protest
                    } else {
                        EventKind::NewsAttention
                    };
                    let mut e = sample_event(seq, kind, 3, cell);
                    e.ts_utc =
                        day0 + chrono::Duration::days(d) + chrono::Duration::hours(6 * k as i64);
                    e.id = event_id(SourceId::Fixtures, &format!("evt-{seq}"));
                    e.source_event_id = format!("evt-{seq}");
                    events.push(e);
                    seq += 1;
                }
            }
        }
        events.sort_by_key(|e| e.ts_utc);

        let full = Connection::open_in_memory().unwrap();
        migrate(&full).unwrap();
        do_ingest(&full, &events, &[], None).unwrap();
        rebuild_buckets(&full, None).unwrap();

        let incr = Connection::open_in_memory().unwrap();
        migrate(&incr).unwrap();
        for tick in events.chunks(11) {
            do_ingest(&incr, tick, &[], None).unwrap();
        }
        // A quiet tick and a duplicate tick both have to be no-ops.
        do_ingest(&incr, &[], &[], None).unwrap();
        do_ingest(&incr, &events, &[], None).unwrap();

        assert_eq!(dump_buckets(&full), dump_buckets(&incr));
        assert_eq!(dump_baselines(&full), dump_baselines(&incr));

        // Backfill: a source handing over a record two weeks old has to
        // re-score the history in front of it, not just the newest bucket.
        let mut late = sample_event(9_000, EventKind::Protest, 3, 100);
        late.ts_utc = day0 + chrono::Duration::days(30);
        late.id = event_id(SourceId::Fixtures, "evt-late");
        late.source_event_id = "evt-late".into();
        let backfilled: Vec<GeoTemporalEvent> = events
            .iter()
            .cloned()
            .chain(std::iter::once(late.clone()))
            .collect();

        do_ingest(&incr, std::slice::from_ref(&late), &[], None).unwrap();
        let full2 = Connection::open_in_memory().unwrap();
        migrate(&full2).unwrap();
        do_ingest(&full2, &backfilled, &[], None).unwrap();
        rebuild_buckets(&full2, None).unwrap();

        assert_eq!(dump_buckets(&full2), dump_buckets(&incr));
        assert_eq!(dump_baselines(&full2), dump_baselines(&incr));
    }

    #[test]
    fn ingest_dedup_is_batch_scoped_across_lookup_chunks() {
        let store = open_mem();
        let make = |seq: u32| {
            let mut e = sample_event(seq, EventKind::NewsAttention, 7, 100);
            e.id = event_id(SourceId::Fixtures, &format!("dedup-{seq}"));
            e.source_event_id = format!("dedup-{seq}");
            e
        };
        // More than one lookup chunk, plus an id with the high bit set (a
        // negative BIGINT once stored).
        let n = (DEDUP_LOOKUP_CHUNK + 5) as u32;
        let mut first: Vec<_> = (0..n).map(make).collect();
        let mut high = make(n);
        high.id = u64::MAX - 1;
        first.push(high.clone());
        let r = store.ingest(first.clone(), vec![]).wait().unwrap();
        assert_eq!(r.inserted, first.len());
        assert_eq!(r.duplicates, 0);

        // Mixed batch: every stored id, the high id again, an in-batch
        // repeat, and two genuinely new events.
        let mut second = first.clone();
        second.push(high);
        second.push(make(n + 1));
        second.push(make(n + 1));
        second.push(make(n + 2));
        let r2 = store.ingest(second, vec![]).wait().unwrap();
        assert_eq!(r2.inserted, 2);
        assert_eq!(r2.duplicates, first.len() + 2);
    }

    #[test]
    fn retention_prunes_old_events_but_keeps_recent_baselines_warm() {
        let store = open_mem();
        // 40 days of daily attention at one cell: 2 records/day in the 06–12
        // slot (07:00). Spread across days so pruning has something to remove.
        let mut events = Vec::new();
        let day0 = Utc.with_ymd_and_hms(2026, 6, 1, 7, 0, 0).unwrap();
        let mut seq = 0u32;
        for d in 0..40 {
            for _ in 0..2 {
                let mut e = sample_event(seq, EventKind::NewsAttention, 7, 100);
                e.ts_utc = day0 + chrono::Duration::days(d);
                e.id = event_id(SourceId::Fixtures, &format!("evt-{seq}"));
                e.source_event_id = format!("evt-{seq}");
                events.push(e);
                seq += 1;
            }
        }

        // No retention: all 80 events, nothing pruned.
        let r = store.ingest(events.clone(), vec![]).wait().unwrap();
        assert_eq!(r.inserted, 80);
        assert_eq!(r.pruned, 0);

        // Enable 30-day retention and re-ingest (all dedupe; prune then runs).
        // Newest event is day 39 (07:00); the cutoff floors to day 9 (00:00).
        // Days 0–8 are strictly older ⇒ 9 days × 2 = 18 events pruned.
        store.set_retention(Some(30));
        let r2 = store.ingest(events.clone(), vec![]).wait().unwrap();
        assert_eq!(r2.inserted, 0);
        assert_eq!(r2.duplicates, 80);
        assert_eq!(r2.pruned, 18);

        // Extent now starts at day 9; 62 events (31 days × 2) remain.
        let (min_ts, _max) = store.time_extent().wait().unwrap().unwrap();
        assert_eq!(min_ts, (day0 + chrono::Duration::days(9)).timestamp());

        // Baselines stay warm: with 31 retained days behind the newest bucket,
        // the trailing 28-day median for the 06–12 slot is still full (28) and
        // reads 2 records/6 h — retention ≥ 28 days preserves this.
        let base = store.baselines(100).wait().unwrap();
        let slot1 = base.iter().find(|r| r.tod_bucket == 1).unwrap();
        assert_eq!(slot1.sample_days, 28);
        assert!((slot1.baseline - 2.0).abs() < 1e-9);

        // Steady state: the online loop only re-sends recent (forward-moving)
        // data, never events already past the cap. Re-ingesting an in-window
        // slice dedupes and prunes nothing.
        let recent: Vec<_> = events
            .iter()
            .filter(|e| e.ts_utc >= day0 + chrono::Duration::days(35))
            .cloned()
            .collect();
        let r3 = store.ingest(recent, vec![]).wait().unwrap();
        assert_eq!(r3.inserted, 0);
        assert_eq!(r3.pruned, 0);
    }
}
