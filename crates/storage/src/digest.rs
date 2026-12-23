//! Daily Events digest facts and its local cache.

use std::collections::HashSet;

use daily_digest::{
    AttentionFacts, DayDigest, DayKey, DigestFacts, EventFact, EventFacts, HeadlineFact,
    MAX_HEADLINES, MAX_NOTABLE, MAX_PLACES, PlaceCount, row_level_permitted,
};
use duckdb::{Connection, params};

use crate::briefing::NOT_SCIENCE_TECH;
use crate::queries::parse_source;
use crate::types::{
    DIGEST_FACTS_SCHEMA_VERSION, DigestDay, EpochWindow, MAX_DIGEST_OUTLET_ROWS, StorageError,
};

/// Drop cached Daily Events prose written from an older facts schema.
///
/// The prose is not regenerable from the row — it is what a model said about
/// facts we have since redefined. A digest written when chatter counted as
/// media attention describes a world this build no longer reports, so it is
/// deleted rather than shown with a caveat. `NULL` means "written before the
/// version existed" and is equally stale.
pub(crate) fn prune_stale_digests(conn: &Connection) -> Result<(), StorageError> {
    let dropped = conn.execute(
        "DELETE FROM daily_digest
         WHERE facts_schema_version IS NULL OR facts_schema_version < ?",
        params![DIGEST_FACTS_SCHEMA_VERSION],
    )?;
    if dropped > 0 {
        tracing::info!(
            dropped,
            version = DIGEST_FACTS_SCHEMA_VERSION,
            "dropped cached digests generated from an older facts schema"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Daily Events digest
//
// `family` splits every query below into its attention half and its event
// half. That predicate is the hard separation rule in SQL: a coverage
// observation cannot reach the event totals and an event cannot reach the
// coverage totals, whatever a caller or a prompt asks for. Both halves name
// the families they want, so `chatter` and `measurement` reach neither, and
// both drop science & tech news rows (`NOT_SCIENCE_TECH`), which are neither
// civic attention nor events.
// ---------------------------------------------------------------------------

/// Days with data, newest first, tagged with whether a digest is cached.
pub(crate) fn do_digest_days(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<DigestDay>, StorageError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT strftime(to_timestamp(ts_epoch_s), '%Y-%m-%d') AS day,
                count(*) FILTER (WHERE family = 'media_attention'),
                count(*) FILTER (WHERE family IN ('recorded_event', 'official_alert'))
         FROM events
         WHERE {NOT_SCIENCE_TECH}
         GROUP BY day
         ORDER BY day DESC
         LIMIT ?"
    ))?;
    let rows = stmt.query_map(params![limit as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;

    let cached: HashSet<String> = {
        let mut stmt =
            conn.prepare("SELECT day_utc FROM daily_digest WHERE facts_schema_version >= ?")?;
        let days = stmt.query_map(params![DIGEST_FACTS_SCHEMA_VERSION], |r| {
            r.get::<_, String>(0)
        })?;
        days.collect::<Result<_, _>>()?
    };

    let mut out = Vec::new();
    for row in rows {
        let (day_s, attention, events) = row?;
        let Some(day) = DayKey::parse(&day_s) else {
            return Err(StorageError::Corrupt(format!("unparseable day `{day_s}`")));
        };
        out.push(DigestDay {
            day,
            attention_records: attention.max(0) as u64,
            event_records: events.max(0) as u64,
            cached: cached.contains(&day_s),
        });
    }
    Ok(out)
}

/// The attention half's rows in a day window. The science & tech clause is
/// [`NOT_SCIENCE_TECH`] spelled out, because a `const` cannot be formatted.
const ATTENTION_WHERE: &str = "WHERE ts_epoch_s >= ? AND ts_epoch_s < ?
    AND family = 'media_attention' AND NOT contains(themes, '\"topic:science_tech\"')";

/// The event half's rows in a day window, science & tech news excluded.
const EVENTS_WHERE: &str = "WHERE ts_epoch_s >= ? AND ts_epoch_s < ?
    AND family IN ('recorded_event', 'official_alert')
    AND NOT contains(themes, '\"topic:science_tech\"')";

/// Daily Events place lists name only rows with a place and a known country:
/// an unlocated record, or a located one whose country is unknown, is still
/// counted in the totals but is never listed as a place.
const PLACE_KNOWN: &str = "AND location_precision <> 'unlocated' AND country_iso <> ''";

/// The country tag on a Daily Events headline or notable row. Spelled out,
/// not `???`, so the model is told the country is unknown rather than left
/// to guess one from the headline.
const COUNTRY_TAG: &str = "coalesce(nullif(country_iso, ''), 'country unknown')";

pub(crate) fn do_digest_facts(conn: &Connection, day: DayKey) -> Result<DigestFacts, StorageError> {
    let (from, to) = day.window();
    Ok(DigestFacts {
        day_utc: day,
        attention: digest_attention(conn, (from, to))?,
        events: digest_events(conn, (from, to))?,
    })
}

fn digest_attention(
    conn: &Connection,
    window: EpochWindow,
) -> Result<AttentionFacts, StorageError> {
    const WHERE: &str = ATTENTION_WHERE;

    let (records, articles): (i64, i64) = conn.query_row(
        &format!("SELECT count(*), coalesce(sum(volume_count), 0) FROM events {WHERE}"),
        params![window.0, window.1],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    // Unlocated articles (an unrecognised DOC `sourcecountry`) count in the
    // totals above and the outlet set below, but they name no place, so they
    // are not a "place" here. Neither is a located row with no known country
    // (a GKG mention whose FIPS code is unmapped).
    let mut top_places = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT country_iso, count(*), coalesce(sum(volume_count), 0)
             FROM events {WHERE} {PLACE_KNOWN}
             GROUP BY 1
             ORDER BY 3 DESC, 2 DESC, 1
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1, MAX_PLACES as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (country_iso, records, articles) = row?;
            top_places.push(PlaceCount {
                country_iso,
                records: records.max(0) as u64,
                articles: articles.max(0) as u64,
            });
        }
    }

    // Outlet domains live inside a JSON array column, so the distinct set is
    // built here rather than in SQL. Capped; see MAX_DIGEST_OUTLET_ROWS.
    let mut outlets: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT outlet_domains FROM events {WHERE} LIMIT ?"
        ))?;
        let rows = stmt.query_map(
            params![window.0, window.1, MAX_DIGEST_OUTLET_ROWS as i64],
            |r| r.get::<_, String>(0),
        )?;
        for row in rows {
            let domains: Vec<String> = serde_json::from_str(&row?).unwrap_or_default();
            outlets.extend(domains);
        }
    }

    // Headline metadata, from permitted sources only. Highest article counts
    // first: those are the stories the day's coverage actually concentrated on.
    let mut headlines = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COUNTRY_TAG}, source, headline, outlet_domains
             FROM events {WHERE} AND headline IS NOT NULL
             ORDER BY volume_count DESC, ts_epoch_s DESC
             LIMIT ?"
        ))?;
        // Over-fetch: the licence filter below is applied in Rust (it is a
        // per-source policy, not a SQL predicate), so some rows are dropped.
        let rows = stmt.query_map(
            params![window.0, window.1, (MAX_HEADLINES * 4) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        for row in rows {
            if headlines.len() >= MAX_HEADLINES {
                break;
            }
            let (country_iso, source_s, headline, domains_s) = row?;
            if !row_level_permitted(parse_source(&source_s)?) {
                continue;
            }
            let Some(headline) = headline else { continue };
            let domains: Vec<String> = serde_json::from_str(&domains_s).unwrap_or_default();
            headlines.push(HeadlineFact {
                country_iso,
                outlet_domain: domains.into_iter().next().unwrap_or_default(),
                headline,
            });
        }
    }

    Ok(AttentionFacts {
        records: records.max(0) as u64,
        articles: articles.max(0) as u64,
        distinct_outlets: outlets.len() as u32,
        top_places,
        headlines,
    })
}

fn digest_events(conn: &Connection, window: EpochWindow) -> Result<EventFacts, StorageError> {
    const WHERE: &str = EVENTS_WHERE;

    let records: i64 = conn.query_row(
        &format!("SELECT count(*) FROM events {WHERE}"),
        params![window.0, window.1],
        |r| r.get(0),
    )?;

    let group_by = |column: &str| -> Result<Vec<(String, u64)>, StorageError> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {column}, count(*) FROM events {WHERE} GROUP BY 1 ORDER BY 2 DESC, 1"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, n) = row?;
            out.push((key, n.max(0) as u64));
        }
        Ok(out)
    };
    let by_kind = group_by("kind")?;
    let by_source = group_by("source")?;

    // Split out of the same set rather than queried separately, so the two
    // numbers can never disagree about which rows the section covers.
    let official_alerts: i64 = conn.query_row(
        &format!("SELECT count(*) FROM events {WHERE} AND family = 'official_alert'"),
        params![window.0, window.1],
        |r| r.get(0),
    )?;

    // Every source whose rows are withheld is named with its count, so the
    // digest can say the events happened without describing them.
    let mut counts_only_sources = Vec::new();
    for (source_s, n) in &by_source {
        if !row_level_permitted(parse_source(source_s)?) {
            counts_only_sources.push((source_s.clone(), *n));
        }
    }

    let mut top_places = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT country_iso, count(*)
             FROM events {WHERE} {PLACE_KNOWN}
             GROUP BY 1
             ORDER BY 2 DESC, 1
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(params![window.0, window.1, MAX_PLACES as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (country_iso, n) = row?;
            top_places.push(PlaceCount {
                country_iso,
                records: n.max(0) as u64,
                // Event records carry no article count, and a fabricated one
                // here would be the exact blend this project forbids.
                articles: 0,
            });
        }
    }

    // Rank by what the model can actually *name*, then by severity — and let
    // no one dataset own the sample.
    //
    // A flat `ORDER BY severity DESC` reads as neutral and is not: severity is
    // only comparable within a source. GDELT Events rows all land at 1.0 and
    // carry no label, so on a real day they took every slot and the model was
    // handed forty anonymous rows — which is why the event prose could only
    // recite totals. Labelled rows sort first, identical labels collapse (see
    // `EventFact::occurrences`), and the round-robin below keeps a source with
    // thousands of rows from crowding out one with nine.
    let mut notable = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {COUNTRY_TAG}, kind, source, headline,
                    max(severity), count(*)
             FROM events {WHERE}
             GROUP BY 1, 2, 3, 4
             ORDER BY (headline IS NOT NULL) DESC,
                      max(severity) DESC NULLS LAST,
                      count(*) DESC
             LIMIT ?"
        ))?;
        let rows = stmt.query_map(
            params![window.0, window.1, (MAX_NOTABLE * 20) as i64],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<f32>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        // Grouped, in rank order, per source. Withheld sources are dropped here
        // and not before: `row_level_permitted` stays the single gate.
        let mut per_source: Vec<(String, Vec<EventFact>)> = Vec::new();
        for row in rows {
            let (country_iso, kind, source, headline, severity, n) = row?;
            if !row_level_permitted(parse_source(&source)?) {
                continue;
            }
            let fact = EventFact {
                country_iso,
                kind,
                source: source.clone(),
                label: headline,
                severity,
                occurrences: n.max(1) as u64,
            };
            match per_source.iter_mut().find(|(s, _)| *s == source) {
                Some((_, queue)) => queue.push(fact),
                None => per_source.push((source, vec![fact])),
            }
        }
        let mut cursor = 0usize;
        while notable.len() < MAX_NOTABLE {
            let before = notable.len();
            for (_, queue) in &per_source {
                if notable.len() >= MAX_NOTABLE {
                    break;
                }
                if let Some(fact) = queue.get(cursor) {
                    notable.push(fact.clone());
                }
            }
            if notable.len() == before {
                break;
            }
            cursor += 1;
        }
        // Round-robin picks *which* entries survive; this puts the survivors
        // back in a rank order the prompt can read top-down.
        notable.sort_by(|a, b| {
            b.label
                .is_some()
                .cmp(&a.label.is_some())
                .then_with(|| {
                    b.severity
                        .unwrap_or(f32::MIN)
                        .total_cmp(&a.severity.unwrap_or(f32::MIN))
                })
                .then_with(|| b.occurrences.cmp(&a.occurrences))
        });
    }

    Ok(EventFacts {
        records: records.max(0) as u64,
        official_alerts: official_alerts.max(0) as u64,
        by_kind,
        by_source,
        top_places,
        notable,
        counts_only_sources,
    })
}

pub(crate) fn do_load_digest(
    conn: &Connection,
    day: DayKey,
) -> Result<Option<DayDigest>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT model, generated_at_epoch_s, media_attention, event_data,
                attention_records, event_records
         FROM daily_digest
         WHERE day_utc = ? AND facts_schema_version >= ?",
    )?;
    let mut rows = stmt.query_map(params![day.key(), DIGEST_FACTS_SCHEMA_VERSION], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let Some(row) = rows.next() else {
        return Ok(None);
    };
    let (model, generated_at_epoch_s, media_attention, event_data, attention, events) = row?;
    Ok(Some(DayDigest {
        day_utc: day,
        model,
        generated_at_epoch_s,
        media_attention,
        event_data,
        attention_records: attention.max(0) as u64,
        event_records: events.max(0) as u64,
    }))
}

pub(crate) fn do_store_digest(conn: &Connection, digest: &DayDigest) -> Result<(), StorageError> {
    // Delete-then-insert: DuckDB has no upsert on a plain PRIMARY KEY, and
    // regenerating a day must replace it rather than fail.
    conn.execute(
        "DELETE FROM daily_digest WHERE day_utc = ?",
        params![digest.day_utc.key()],
    )?;
    conn.execute(
        "INSERT INTO daily_digest
            (day_utc, model, generated_at_epoch_s, media_attention, event_data,
             attention_records, event_records, facts_schema_version)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            digest.day_utc.key(),
            digest.model,
            digest.generated_at_epoch_s,
            digest.media_attention,
            digest.event_data,
            digest.attention_records as i64,
            digest.event_records as i64,
            DIGEST_FACTS_SCHEMA_VERSION,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use core_types::{EventKind, GeoTemporalEvent, SignalFamily, SourceId, event_id};

    #[test]
    fn unlocated_event_records_are_never_a_daily_events_place() {
        // Defence in depth: only DOC emits `Unlocated` today, but the event
        // half filters it too, so a future source cannot list "" as a place.
        let store = open_mem();
        let mut unlocated = unlocated_doc_article(60, 3);
        unlocated.family = SignalFamily::RecordedEvent;
        unlocated.kind = EventKind::Protest;
        unlocated.source = SourceId::Fixtures;
        unlocated.validate().unwrap();
        store.ingest(vec![unlocated], vec![]).wait().unwrap();

        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        assert_eq!(facts.events.records, 1);
        assert!(
            facts.events.top_places.is_empty(),
            "{:?}",
            facts.events.top_places
        );
    }

    /// Retag a sample event onto a real source so the digest's licence filter
    /// has something to filter.
    fn from_source(mut e: GeoTemporalEvent, source: SourceId, seq: u32) -> GeoTemporalEvent {
        let sid = format!("{}-{seq}", source.as_str());
        e.id = event_id(source, &sid);
        e.source = source;
        e.source_event_id = sid;
        e
    }

    /// A day's worth of both halves: GDELT attention, ACLED protests (rows
    /// withheld), IODA disruptions (rows permitted).
    fn digest_day_fixture() -> StorageHandle {
        let store = open_mem();
        let mut events = vec![
            from_source(
                sample_event(1, EventKind::NewsAttention, 2, 100),
                SourceId::Gdelt,
                1,
            ),
            from_source(
                sample_event(2, EventKind::NewsAttention, 4, 100),
                SourceId::Gdelt,
                2,
            ),
            from_source(
                sample_event(3, EventKind::Protest, 6, 100),
                SourceId::Acled,
                3,
            ),
            from_source(
                sample_event(4, EventKind::Protest, 7, 100),
                SourceId::Acled,
                4,
            ),
            from_source(
                sample_event(5, EventKind::Disruption, 8, 100),
                SourceId::Ioda,
                5,
            ),
        ];
        // Distinguishable text so the row-level assertions cannot pass by
        // accident.
        events[2].headline = Some("[synthetic] acled row text".into());
        events[3].headline = Some("[synthetic] acled row text".into());
        events[4].headline = Some("[synthetic] ioda outage label".into());
        events[4].severity = Some(0.8);
        store.ingest(events, vec![]).wait().unwrap();
        store
    }

    #[test]
    fn digest_facts_split_attention_from_events() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();

        assert_eq!(facts.attention.records, 2);
        assert_eq!(facts.attention.articles, 20);
        assert_eq!(facts.events.records, 3);
        // Neither half leaks into the other's totals or place lists.
        assert_eq!(facts.attention.top_places[0].records, 2);
        assert_eq!(facts.events.top_places[0].records, 3);
        assert!(facts.events.top_places.iter().all(|p| p.articles == 0));
        assert!(!facts.is_empty());
    }

    #[test]
    fn digest_facts_count_acled_but_never_carry_its_rows() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();

        // Counted…
        assert!(facts.events.by_source.contains(&("acled".into(), 2)));
        assert_eq!(facts.events.counts_only_sources, vec![("acled".into(), 2)]);
        // …but no ACLED row survives into anything that gets sent.
        assert!(facts.events.notable.iter().all(|e| e.source != "acled"));
        assert_eq!(facts.events.notable.len(), 1);
        assert_eq!(facts.events.notable[0].source, "ioda");
        let rendered = daily_digest::render_facts(&facts);
        assert!(!rendered.contains("acled row text"), "{rendered}");
        assert!(rendered.contains("acled=2"), "{rendered}");
    }

    /// The failure this ranking exists to prevent: a source with thousands of
    /// unlabelled rows at a saturated severity took every notable slot, and the
    /// digest was handed nothing it could name.
    #[test]
    fn digest_notable_prefers_named_rows_and_collapses_repeats() {
        let store = open_mem();
        let mut events = Vec::new();
        // 60 unlabelled GDELT event rows, all at the top of the severity scale.
        for seq in 0..60u32 {
            let mut e = from_source(
                sample_event(seq, EventKind::Protest, 3, 100),
                SourceId::Gdelt,
                seq,
            );
            e.headline = None;
            e.severity = Some(1.0);
            events.push(e);
        }
        // Six NOAA alerts, lower severity, two labels repeated three times each.
        for seq in 0..6u32 {
            let mut e = noaa_alert(1000 + seq, 5, 200, Some(0.5));
            e.headline = Some(if seq < 3 {
                "Flood Warning".into()
            } else {
                "Winter Storm Warning".into()
            });
            events.push(e);
        }
        store.ingest(events, vec![]).wait().unwrap();

        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        let notable = &facts.events.notable;

        assert!(notable.len() <= MAX_NOTABLE);
        // Both named alerts survive the flood of higher-severity anonymous rows…
        let flood = notable
            .iter()
            .find(|e| e.label.as_deref() == Some("Flood Warning"))
            .expect("named alert crowded out by unlabelled rows");
        assert_eq!(flood.occurrences, 3, "repeats must collapse into a count");
        assert!(
            notable
                .iter()
                .any(|e| e.label.as_deref() == Some("Winter Storm Warning"))
        );
        // …and they sort ahead of the unlabelled rows, which are still present.
        assert!(notable[0].label.is_some());
        let gdelt = notable
            .iter()
            .find(|e| e.source == "gdelt")
            .expect("the busy source is dropped entirely");
        assert_eq!(gdelt.occurrences, 60);
    }

    #[test]
    fn digest_facts_for_an_empty_day_are_empty() {
        let store = digest_day_fixture();
        let facts = store
            .digest_facts(DayKey::parse("2026-06-02").unwrap())
            .wait()
            .unwrap();
        assert!(facts.is_empty());
    }

    #[test]
    fn digest_cache_round_trips_and_regenerating_replaces_the_day() {
        let store = digest_day_fixture();
        let day = DayKey::parse(DIGEST_DAY).unwrap();
        assert!(store.load_digest(day).wait().unwrap().is_none());

        let mut digest = DayDigest {
            day_utc: day,
            model: "gemini-3.7-flash".into(),
            generated_at_epoch_s: 1_786_500_000,
            media_attention: "first attention text".into(),
            event_data: "first event text".into(),
            attention_records: 2,
            event_records: 3,
        };
        store.store_digest(digest.clone()).wait().unwrap();
        let loaded = store.load_digest(day).wait().unwrap().unwrap();
        assert_eq!(loaded, digest);

        digest.media_attention = "second attention text".into();
        store.store_digest(digest.clone()).wait().unwrap();
        assert_eq!(store.load_digest(day).wait().unwrap().unwrap(), digest);
    }

    #[test]
    fn digest_days_lists_days_with_their_two_counts_and_cache_state() {
        let store = digest_day_fixture();
        let day = DayKey::parse(DIGEST_DAY).unwrap();

        let days = store.digest_days(10).wait().unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].day, day);
        assert_eq!(days[0].attention_records, 2);
        assert_eq!(days[0].event_records, 3);
        assert!(!days[0].cached);

        store
            .store_digest(DayDigest {
                day_utc: day,
                model: "gemini-3.7-flash".into(),
                generated_at_epoch_s: 0,
                media_attention: "a".into(),
                event_data: "b".into(),
                attention_records: 2,
                event_records: 3,
            })
            .wait()
            .unwrap();
        assert!(store.digest_days(10).wait().unwrap()[0].cached);
    }

    #[test]
    fn migration_invalidates_prose_written_from_the_old_facts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.duckdb");
        seed_v3_database(&path);

        let store = StorageHandle::open(Some(path), Box::new(|| {})).unwrap();
        let day = DayKey::parse(MIGRATION_DAY).unwrap();

        // The cached digest described 68 media-attention records. There were
        // never 68; it must be gone rather than shown with a caveat.
        assert!(store.load_digest(day).wait().unwrap().is_none());

        let facts = store.digest_facts(day).wait().unwrap();
        assert_eq!(facts.attention.records, 1);
        assert_eq!(facts.attention.articles, 9);
        assert_eq!(facts.attention.distinct_outlets, 2);
        assert_eq!(
            facts.events.records, 4,
            "three records plus the alert, which stays in the event section"
        );
        assert_eq!(facts.events.official_alerts, 1, "labelled, not silent");
    }
}
