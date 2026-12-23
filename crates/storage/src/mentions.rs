//! GDELT Mentions corroboration: which outlets reported a stored GDELT event,
//! counted across later 15-minute windows (migration 0007).
//!
//! This is reporting breadth, never truth. It never feeds scores, buckets,
//! baselines, spikes or media-attention counts; the only readers are the
//! event ledger's outlet count and the briefing's "reported by 2+ outlets"
//! tally. No URL, tone or text is stored, only the outlet name.

use duckdb::{Connection, params};

use crate::actor::u64_to_db;
use crate::briefing::{NOT_PUBLISHER_ORIGIN, PlaceScope};
use crate::types::{EpochWindow, StorageError};

/// One outlet's mention of one stored GDELT event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventMention {
    /// `events.id`: `core_types::event_id(SourceId::Gdelt, GLOBALEVENTID)`.
    pub event_id: u64,
    /// Normalized outlet name (lowercased, no `www.`).
    pub outlet: String,
    /// When GDELT saw the mention, epoch seconds.
    pub seen_epoch_s: i64,
}

/// Mentions per `INSERT` statement. Event ids and times are integers
/// formatted into the text; each outlet is one bound parameter.
const RECORD_CHUNK: usize = 500;

/// Per event, the number of distinct outlets on record: the larger of the
/// export's own `NumSources` (`distinct_source_count`) and the outlets
/// mentioning it. Same-window mentions reproduce `NumSources`, so the two
/// overlap and are never added together. `e` and `m` are the aliases the
/// callers give `events` and `event_mentions`.
pub(crate) const OUTLETS_EXPR: &str =
    "GREATEST(max(e.distinct_source_count), count(DISTINCT m.outlet))";

/// Store the mentions of events already in `events` (GDELT only), each
/// (event, outlet) pair once, keeping the first time it was seen. Mentions of
/// events that were never stored (skipped CAMEO roots, ungeocoded rows,
/// pruned or never-fetched windows) are dropped. Returns rows inserted.
pub(crate) fn do_record_mentions(
    conn: &Connection,
    mentions: &[EventMention],
) -> Result<usize, StorageError> {
    let mut inserted = 0;
    for chunk in mentions.chunks(RECORD_CHUNK) {
        let values = chunk
            .iter()
            .map(|m| {
                format!(
                    "({}, CAST(? AS VARCHAR), {})",
                    u64_to_db(m.event_id),
                    m.seen_epoch_s
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "INSERT INTO event_mentions (event_id, outlet, first_seen_epoch_s)
             SELECT v.event_id, v.outlet, min(v.seen)
             FROM (VALUES {values}) AS v(event_id, outlet, seen)
             SEMI JOIN (SELECT id FROM events WHERE source = 'gdelt') AS g
                 ON g.id = v.event_id
             ANTI JOIN event_mentions AS s
                 ON s.event_id = v.event_id AND s.outlet = v.outlet
             GROUP BY v.event_id, v.outlet"
        );
        inserted += conn.execute(
            &sql,
            duckdb::params_from_iter(chunk.iter().map(|m| m.outlet.as_str())),
        )?;
    }
    if !mentions.is_empty() {
        tracing::debug!(
            received = mentions.len(),
            inserted,
            "gdelt mentions recorded"
        );
    }
    Ok(inserted)
}

/// Drop mentions whose event is no longer stored (retention prune, source
/// purge). Returns rows deleted.
pub(crate) fn prune_orphan_mentions(conn: &Connection) -> Result<usize, StorageError> {
    Ok(conn.execute(
        "DELETE FROM event_mentions
         WHERE event_id NOT IN (SELECT id FROM events)",
        [],
    )?)
}

/// How many GDELT recorded events at `scope` in `window` were reported by two
/// or more distinct outlets ([`OUTLETS_EXPR`]). Publisher-origin rows are
/// left out, as everywhere in a briefing.
pub(crate) fn gdelt_multi_outlet_events(
    conn: &Connection,
    scope: &PlaceScope,
    window: EpochWindow,
) -> Result<u64, StorageError> {
    let n: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM (
                 SELECT e.id, {OUTLETS_EXPR} AS outlets
                 FROM events AS e LEFT JOIN event_mentions AS m ON m.event_id = e.id
                 WHERE {} AND e.ts_epoch_s >= ? AND e.ts_epoch_s < ?
                   AND e.source = 'gdelt' AND e.family = 'recorded_event'
                   AND {NOT_PUBLISHER_ORIGIN}
                 GROUP BY e.id
             ) WHERE outlets >= 2",
            scope.events_predicate()
        ),
        params![scope.param(), window.0, window.1],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use chrono::TimeZone;
    use core_types::{EventKind, SignalFamily, SourceId, event_id};

    const CELL: u64 = 100;

    /// A stored GDELT Events row at 2026-06-01 `hour`:30 in [`CELL`].
    fn gdelt_event(seq: u32, gid: &str, sources: u32) -> core_types::GeoTemporalEvent {
        let mut e = sample_event(seq, EventKind::Protest, 3, CELL);
        e.id = event_id(SourceId::Gdelt, gid);
        e.source = SourceId::Gdelt;
        e.source_event_id = gid.into();
        e.distinct_source_count = sources;
        e
    }

    fn mention(gid: &str, outlet: &str) -> EventMention {
        EventMention {
            event_id: event_id(SourceId::Gdelt, gid),
            outlet: outlet.into(),
            seen_epoch_s: 1_780_000_000,
        }
    }

    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn
    }

    fn stored(conn: &Connection) -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare("SELECT event_id, outlet FROM event_mentions ORDER BY event_id, outlet")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn day() -> (i64, i64) {
        let start = chrono::Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        (start, start + 86_400)
    }

    #[test]
    fn keeps_only_mentions_of_stored_gdelt_events_once() {
        let conn = mem_conn();
        // A non-GDELT row holding a GDELT-shaped id must not take mentions.
        let mut other = sample_event(2, EventKind::Protest, 3, CELL);
        other.id = event_id(SourceId::Gdelt, "2");
        do_ingest(&conn, &[gdelt_event(1, "1", 1), other], &[], None).unwrap();

        let batch = vec![
            mention("1", "a.com"),
            mention("1", "a.com"), // duplicate within the batch
            mention("1", "b.org"),
            mention("2", "a.com"), // not a GDELT event
            mention("3", "a.com"), // never stored
        ];
        assert_eq!(do_record_mentions(&conn, &batch).unwrap(), 2);
        // A later window repeating an outlet adds only the new one.
        let later = [mention("1", "b.org"), mention("1", "c.net")];
        assert_eq!(do_record_mentions(&conn, &later).unwrap(), 1);
        let id = u64_to_db(event_id(SourceId::Gdelt, "1"));
        assert_eq!(
            stored(&conn),
            vec![
                (id, "a.com".to_owned()),
                (id, "b.org".to_owned()),
                (id, "c.net".to_owned())
            ]
        );
        assert_eq!(do_record_mentions(&conn, &[]).unwrap(), 0);
    }

    #[test]
    fn large_batches_are_chunked() {
        let conn = mem_conn();
        do_ingest(&conn, &[gdelt_event(9, "9", 1)], &[], None).unwrap();
        let batch: Vec<EventMention> = (0..(RECORD_CHUNK * 2 + 7))
            .map(|i| mention("9", &format!("outlet{i}.example")))
            .collect();
        assert_eq!(do_record_mentions(&conn, &batch).unwrap(), batch.len());
    }

    #[test]
    fn retention_prune_and_purge_drop_orphaned_mentions() {
        let conn = mem_conn();
        let mut old = gdelt_event(1, "old", 1);
        old.ts_utc -= chrono::Duration::days(40);
        do_ingest(&conn, &[old, gdelt_event(2, "new", 1)], &[], None).unwrap();
        do_record_mentions(&conn, &[mention("old", "a.com"), mention("new", "a.com")]).unwrap();

        // The next ingest prunes the 40-day-old event, and its mention with it.
        do_ingest(&conn, &[], &[], Some(30)).unwrap();
        let new_id = u64_to_db(event_id(SourceId::Gdelt, "new"));
        assert_eq!(stored(&conn), vec![(new_id, "a.com".to_owned())]);

        // Purging GDELT clears the rest.
        let mut conn = conn;
        crate::ingest::do_purge_source(&mut conn, SourceId::Gdelt).unwrap();
        assert!(stored(&conn).is_empty());
    }

    #[test]
    fn ledger_and_briefing_count_the_larger_of_numsources_and_mentions() {
        let store = open_mem();
        let mut events = vec![
            gdelt_event(1, "1", 1), // mentions raise it to 3
            gdelt_event(2, "2", 4), // NumSources already above its mentions
            gdelt_event(3, "3", 1), // one outlet only
        ];
        events[1].ts_utc += chrono::Duration::minutes(1);
        events[2].ts_utc += chrono::Duration::minutes(2);
        let mut other = sample_event(4, EventKind::Protest, 3, CELL);
        other.distinct_source_count = 1;
        events.push(other);
        store.ingest(events, vec![]).wait().unwrap();
        store.record_mentions(vec![
            mention("1", "a.com"),
            mention("1", "b.org"),
            mention("1", "c.net"),
            mention("2", "a.com"),
            mention("3", "a.com"),
        ]);

        // FIFO: the read queued after the fire-and-forget write sees it.
        let page = store.region_events(CELL, day(), 0, 50).wait().unwrap();
        let outlets = |gid: &str| {
            page.rows
                .iter()
                .find(|r| r.id == event_id(SourceId::Gdelt, gid))
                .map(|r| r.outlets)
        };
        assert_eq!(outlets("1"), Some(3));
        assert_eq!(outlets("2"), Some(4));
        assert_eq!(outlets("3"), Some(1));

        let brief = store
            .place_briefing(PlaceScope::Cell(CELL), day())
            .wait()
            .unwrap();
        let recorded = brief.family(SignalFamily::RecordedEvent).unwrap();
        let by_source = |s: SourceId| recorded.sources.iter().find(|b| b.source == s).unwrap();
        assert_eq!(by_source(SourceId::Gdelt).records, 3);
        assert_eq!(by_source(SourceId::Gdelt).multi_outlet, 2);
        // Only GDELT has the count; another source's NumSources is not it.
        assert_eq!(by_source(SourceId::Fixtures).multi_outlet, 0);
    }
}
