//! Place-scoped reads: the at-a-glance briefing and the four-family timeline.
//!
//! A place is either one H3 cell (a map click, or the cell a city sits in) or
//! a whole country, matched on the stored `country_iso`. Both queries keep the
//! families apart (CLAUDE.md product rule 1, docs/SIGNAL_MODEL.md): every
//! number here belongs to exactly one family and is in that family's own unit,
//! and nothing sums across them.
//!
//! Science & tech news rows ([`NOT_SCIENCE_TECH`]) are left out of every
//! count here too; they reach a place only as their own headline group.
//!
//! `PublisherOrigin` rows are left out everywhere. Their `country_iso` names
//! the outlet's home country, not the story's, so counting them would credit
//! a country with coverage written about somewhere else. The briefing reports
//! how many it left out rather than dropping them silently.

use core_types::{BUCKET_SECS, SignalFamily, SourceId, UNLOCATED_H3_CELL, bucket_start_epoch};
use duckdb::{Connection, params};

use crate::actor::u64_to_db;
use crate::mentions::gdelt_multi_outlet_events;
use crate::queries::{parse_family, parse_source};
use crate::types::{EpochWindow, StorageError};

/// SQL guard every place-scoped read adds: publisher-origin rows say where an
/// outlet is, not where its story is.
pub(crate) const NOT_PUBLISHER_ORIGIN: &str = "location_role <> 'publisher_origin'";

/// SQL guard every aggregate adds: a science & tech news row
/// ([`core_types::SCIENCE_TECH_TOPIC`], matched on its JSON encoding in the
/// `themes` array) is shown as its own markers and headlines, never counted
/// as attention or as an event (CLAUDE.md rule 1).
pub(crate) const NOT_SCIENCE_TECH: &str = "NOT contains(themes, '\"topic:science_tech\"')";

/// The same test, as a selected boolean column.
pub(crate) const IS_SCIENCE_TECH: &str = "contains(themes, '\"topic:science_tech\"')";

/// What one counted thing is. GDELT GKG writes one media-attention row per
/// place an article names, so several rows, even in one hex, can be the same
/// article: those group by the article's link (`urls`, its document URL).
/// Every other row is its own record and groups by `id`.
pub(crate) const COUNTED_KEY: &str = "CASE WHEN family = 'media_attention' AND urls <> '[]' \
     THEN urls ELSE CAST(id AS VARCHAR) END";

/// The families a place briefing reports, in display order. `Measurement` is
/// declared but has no source, so it has no row (docs/SIGNAL_MODEL.md).
pub const BRIEFING_FAMILIES: [SignalFamily; 4] = [
    SignalFamily::MediaAttention,
    SignalFamily::RecordedEvent,
    SignalFamily::OfficialAlert,
    SignalFamily::Chatter,
];

/// How many admin-1 names a briefing lists.
const MAX_ADMIN1: usize = 8;

/// What a place-scoped query covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PlaceScope {
    /// One H3 cell at storage resolution (`core_types::H3_RESOLUTION`).
    Cell(u64),
    /// Every record whose `country_iso` is this ISO 3166-1 alpha-3 code.
    /// Country-precision records sit at the country's centroid cell, so this
    /// is the only scope that gathers them together with the country's city
    /// records.
    Country(String),
}

impl From<u64> for PlaceScope {
    fn from(cell: u64) -> Self {
        PlaceScope::Cell(cell)
    }
}

impl PlaceScope {
    /// A country scope, or `None` for a code that names no country. An empty
    /// code would otherwise match every record that has no country at all.
    pub fn country(iso_a3: &str) -> Option<Self> {
        let iso = iso_a3.trim().to_ascii_uppercase();
        (iso.len() == 3 && iso != "UNK" && iso.bytes().all(|b| b.is_ascii_alphabetic()))
            .then_some(PlaceScope::Country(iso))
    }

    /// Predicate over `events` with exactly one `?`, bound by [`Self::param`].
    pub(crate) fn events_predicate(&self) -> &'static str {
        match self {
            PlaceScope::Cell(_) => "h3_cell = ?",
            PlaceScope::Country(_) => "country_iso = ?",
        }
    }

    pub(crate) fn param(&self) -> duckdb::types::Value {
        match self {
            PlaceScope::Cell(cell) => duckdb::types::Value::BigInt(u64_to_db(*cell)),
            PlaceScope::Country(iso) => duckdb::types::Value::Text(iso.clone()),
        }
    }
}

/// One source's share of one family at a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBrief {
    pub source: SourceId,
    pub records: u64,
    /// In the family's own unit (articles, records, alerts, posts).
    pub volume: u64,
    pub latest_epoch_s: i64,
    /// Of `records`, how many two or more distinct outlets reported (GDELT
    /// recorded events only, counted with later Mentions; 0 otherwise).
    /// Reporting breadth, never confirmation.
    pub multi_outlet: u64,
}

/// A family's count in this window against that family's own trailing
/// median at this place (`family_baselines`), never against another
/// family's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FamilySpike {
    /// Records the family's own buckets hold for the place's cells.
    pub observed: u64,
    /// What the family's per-cell, per-time-of-day medians predict for the
    /// same buckets.
    pub expected: f64,
    /// Most days of history behind any of those medians.
    pub sample_days: u32,
}

impl FamilySpike {
    /// Too little history for "unusual" to mean anything.
    pub fn is_cold_start(&self) -> bool {
        self.sample_days < analytics::weights::MIN_BASELINE_DAYS
    }

    /// Observed over expected, smoothed the same way the spike score is so a
    /// quiet place does not divide by zero.
    pub fn ratio(&self) -> f64 {
        let eps = analytics::weights::SPIKE_EPSILON;
        (self.observed as f64 + eps) / (self.expected.max(0.0) + eps)
    }
}

/// One family at one place.
#[derive(Debug, Clone, PartialEq)]
pub struct FamilyBrief {
    pub family: SignalFamily,
    pub records: u64,
    pub volume: u64,
    pub latest_epoch_s: Option<i64>,
    /// Most records first.
    pub sources: Vec<SourceBrief>,
    /// `None` when the family has never been recorded at this place, so it
    /// has no baseline to compare against.
    pub spike: Option<FamilySpike>,
}

/// The at-a-glance answer to "what is reported here?".
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceBriefing {
    pub scope: PlaceScope,
    pub window: EpochWindow,
    /// Always the four [`BRIEFING_FAMILIES`], in that order, even when empty:
    /// "none recorded" is part of the answer.
    pub families: Vec<FamilyBrief>,
    /// Publisher-origin rows matching the place in the window, left out of
    /// every count above.
    pub publisher_origin_excluded: u64,
    /// Admin-1 names stored on the place's records, most records first.
    pub admin1: Vec<(String, u64)>,
}

impl PlaceBriefing {
    pub fn family(&self, family: SignalFamily) -> Option<&FamilyBrief> {
        self.families.iter().find(|f| f.family == family)
    }

    pub fn is_empty(&self) -> bool {
        self.families.iter().all(|f| f.records == 0)
    }
}

/// One family's records in one 6-h bucket of a place's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FamilyHistoryPoint {
    pub bucket_start: i64,
    pub family: SignalFamily,
    pub records: u32,
}

/// A place's trailing history, one row per (bucket, family) that has data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FamilyHistory {
    /// The span covered, so absent buckets can be drawn as gaps.
    pub span: EpochWindow,
    /// Sorted by bucket, then family.
    pub points: Vec<FamilyHistoryPoint>,
}

/// The H3 cells a place's family tables are read over. A cell is itself; a
/// country is every cell holding one of its (non-publisher-origin) records.
fn place_cells(conn: &Connection, scope: &PlaceScope) -> Result<Vec<i64>, StorageError> {
    match scope {
        PlaceScope::Cell(cell) => Ok(vec![u64_to_db(*cell)]),
        PlaceScope::Country(_) => {
            let mut stmt = conn.prepare(&format!(
                "SELECT DISTINCT h3_cell FROM events
                 WHERE {} AND {NOT_PUBLISHER_ORIGIN} AND h3_cell <> ?
                 ORDER BY h3_cell",
                scope.events_predicate()
            ))?;
            let rows = stmt
                .query_map(params![scope.param(), u64_to_db(UNLOCATED_H3_CELL)], |r| {
                    r.get::<_, i64>(0)
                })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        }
    }
}

/// `IN (…)` over integer cell keys. Formatted from `i64`s, never from text,
/// so it cannot carry anything but numbers.
fn cell_list(cells: &[i64]) -> String {
    let parts: Vec<String> = cells.iter().map(i64::to_string).collect();
    format!("({})", parts.join(","))
}

pub(crate) fn do_place_briefing(
    conn: &Connection,
    scope: &PlaceScope,
    window: EpochWindow,
) -> Result<PlaceBriefing, StorageError> {
    let pred = scope.events_predicate();
    let mut families: Vec<FamilyBrief> = BRIEFING_FAMILIES
        .iter()
        .map(|&family| FamilyBrief {
            family,
            records: 0,
            volume: 0,
            latest_epoch_s: None,
            sources: Vec::new(),
            spike: None,
        })
        .collect();

    let mut stmt = conn.prepare(&format!(
        // Rows stay rows (`records`); volume counts each article once.
        "SELECT family, source, CAST(SUM(n) AS BIGINT), CAST(SUM(v) AS BIGINT), MAX(latest)
         FROM (
             SELECT family, source, {COUNTED_KEY} AS k, COUNT(*) AS n,
                    MAX(volume_count) AS v, MAX(ts_epoch_s) AS latest
             FROM events
             WHERE {pred} AND ts_epoch_s >= ? AND ts_epoch_s < ? AND {NOT_PUBLISHER_ORIGIN}
               AND {NOT_SCIENCE_TECH}
             GROUP BY family, source, k
         )
         GROUP BY family, source
         ORDER BY SUM(n) DESC, source"
    ))?;
    let rows = stmt.query_map(params![scope.param(), window.0, window.1], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    for row in rows {
        let (family_s, source_s, records, volume, latest) = row?;
        let family = parse_family(&family_s)?;
        let Some(brief) = families.iter_mut().find(|f| f.family == family) else {
            continue; // Measurement: declared, never briefed.
        };
        let records = records.max(0) as u64;
        let volume = volume.unwrap_or(0).max(0) as u64;
        brief.records += records;
        brief.volume += volume;
        brief.latest_epoch_s = Some(brief.latest_epoch_s.map_or(latest, |t| t.max(latest)));
        brief.sources.push(SourceBrief {
            source: parse_source(&source_s)?,
            records,
            volume,
            latest_epoch_s: latest,
            multi_outlet: 0,
        });
    }
    // Reporting breadth of GDELT's recorded events, read only when it has some.
    if let Some(gdelt) = families
        .iter_mut()
        .filter(|f| f.family == SignalFamily::RecordedEvent)
        .flat_map(|f| f.sources.iter_mut())
        .find(|s| s.source == SourceId::Gdelt)
    {
        gdelt.multi_outlet = gdelt_multi_outlet_events(conn, scope, window)?;
    }

    let cells = place_cells(conn, scope)?;
    if !cells.is_empty() {
        attach_spikes(conn, &cells, window, &mut families)?;
    }

    let publisher_origin_excluded: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM events
             WHERE {pred} AND ts_epoch_s >= ? AND ts_epoch_s < ?
               AND location_role = 'publisher_origin'"
        ),
        params![scope.param(), window.0, window.1],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(&format!(
        "SELECT admin1, COUNT(*) FROM events
         WHERE {pred} AND ts_epoch_s >= ? AND ts_epoch_s < ? AND {NOT_PUBLISHER_ORIGIN}
           AND {NOT_SCIENCE_TECH} AND admin1 IS NOT NULL AND admin1 <> ''
         GROUP BY admin1
         ORDER BY COUNT(*) DESC, admin1
         LIMIT ?"
    ))?;
    let admin1 = stmt
        .query_map(
            params![scope.param(), window.0, window.1, MAX_ADMIN1 as i64],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as u64)),
        )?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(PlaceBriefing {
        scope: scope.clone(),
        window,
        families,
        publisher_origin_excluded: publisher_origin_excluded.max(0) as u64,
        admin1,
    })
}

/// Fill each family's spike from `family_buckets` (observed) and
/// `family_baselines` (expected), both read over the same cells so the two
/// sides of the ratio count the same thing.
fn attach_spikes(
    conn: &Connection,
    cells: &[i64],
    window: EpochWindow,
    families: &mut [FamilyBrief],
) -> Result<(), StorageError> {
    let in_cells = cell_list(cells);
    let from = bucket_start_epoch(window.0);

    // How many of the window's buckets fall in each time-of-day slot: a
    // baseline is a per-bucket median, so the window expects one per bucket.
    let mut per_tod = [0u32; 4];
    let mut b = from;
    while b < window.1 {
        per_tod[usize::from(analytics::baseline::tod_bucket(b))] += 1;
        b += BUCKET_SECS;
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT family, tod_bucket, SUM(baseline), MAX(sample_days)
         FROM family_baselines WHERE h3_cell IN {in_cells}
         GROUP BY family, tod_bucket"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i32>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i32>(3)?,
        ))
    })?;
    for row in rows {
        let (family_s, tod, baseline, sample_days) = row?;
        let family = parse_family(&family_s)?;
        let Some(brief) = families.iter_mut().find(|f| f.family == family) else {
            continue;
        };
        let n = per_tod.get(tod.clamp(0, 3) as usize).copied().unwrap_or(0);
        let spike = brief.spike.get_or_insert(FamilySpike {
            observed: 0,
            expected: 0.0,
            sample_days: 0,
        });
        spike.expected += baseline.max(0.0) * f64::from(n);
        spike.sample_days = spike.sample_days.max(sample_days.max(0) as u32);
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT family, SUM(record_count) FROM family_buckets
         WHERE h3_cell IN {in_cells} AND bucket_start >= ? AND bucket_start < ?
         GROUP BY family"
    ))?;
    let rows = stmt.query_map(params![from, window.1], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;
    for row in rows {
        let (family_s, observed) = row?;
        let family = parse_family(&family_s)?;
        if let Some(spike) = families
            .iter_mut()
            .find(|f| f.family == family)
            .and_then(|f| f.spike.as_mut())
        {
            spike.observed = observed.unwrap_or(0).max(0) as u64;
        }
    }
    Ok(())
}

/// A place's per-family 6-h record counts over the trailing
/// `BASELINE_WINDOW_DAYS` ending at `until_epoch_s`.
pub(crate) fn do_family_history(
    conn: &Connection,
    scope: &PlaceScope,
    until_epoch_s: i64,
) -> Result<FamilyHistory, StorageError> {
    let span_secs = i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * 86_400;
    let span = (until_epoch_s - span_secs, until_epoch_s);
    let cells = place_cells(conn, scope)?;
    if cells.is_empty() {
        return Ok(FamilyHistory {
            span,
            points: Vec::new(),
        });
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT bucket_start, family, SUM(record_count) FROM family_buckets
         WHERE h3_cell IN {} AND bucket_start >= ? AND bucket_start < ?
         GROUP BY bucket_start, family
         ORDER BY bucket_start, family",
        cell_list(&cells)
    ))?;
    let rows = stmt.query_map(params![span.0, span.1], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
        ))
    })?;
    let mut points = Vec::new();
    for row in rows {
        let (bucket_start, family_s, records) = row?;
        let family = parse_family(&family_s)?;
        if !BRIEFING_FAMILIES.contains(&family) {
            continue;
        }
        points.push(FamilyHistoryPoint {
            bucket_start,
            family,
            records: records.unwrap_or(0).clamp(0, i64::from(u32::MAX)) as u32,
        });
    }
    Ok(FamilyHistory { span, points })
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};
    use core_types::{EventKind, GeoTemporalEvent, LocationRole, SignalFamily, SourceId, event_id};

    use super::PlaceScope;
    use crate::test_support::{open_mem, sample_event};

    const PARIS: u64 = 400;
    const LYON: u64 = 401;
    const BERLIN: u64 = 900;

    fn day0() -> i64 {
        Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp()
    }

    fn at(
        seq: u32,
        kind: EventKind,
        source: SourceId,
        cell: u64,
        iso: &str,
        day: i64,
    ) -> GeoTemporalEvent {
        let mut e = sample_event(seq, kind, 1, cell);
        e.id = event_id(source, &format!("brief-{seq}"));
        e.source = source;
        e.source_event_id = format!("brief-{seq}");
        e.ts_utc += Duration::days(day);
        e.ingested_at = e.ts_utc;
        e.country_iso = iso.into();
        e
    }

    /// A GDELT DOC row: attention placed at its publisher's country.
    fn publisher_row(seq: u32, cell: u64, iso: &str, day: i64) -> GeoTemporalEvent {
        let mut e = at(
            seq,
            EventKind::NewsAttention,
            SourceId::Gdelt,
            cell,
            iso,
            day,
        );
        e.location_role = LocationRole::PublisherOrigin;
        e
    }

    #[test]
    fn country_briefing_keeps_families_and_sources_apart() {
        let store = open_mem();
        let mut lyon_alert = at(3, EventKind::Alert, SourceId::Noaa, LYON, "FRA", 0);
        lyon_alert.admin1 = Some("Auvergne-Rhône-Alpes".into());
        lyon_alert.ts_utc += Duration::hours(5);
        let events = vec![
            at(
                1,
                EventKind::NewsAttention,
                SourceId::Gdelt,
                PARIS,
                "FRA",
                0,
            ),
            at(2, EventKind::Protest, SourceId::Wikipedia, PARIS, "FRA", 0),
            lyon_alert.clone(),
            at(4, EventKind::Protest, SourceId::Ucdp, LYON, "FRA", 0),
            at(5, EventKind::Protest, SourceId::Ucdp, PARIS, "FRA", 0),
            at(6, EventKind::Chatter, SourceId::Bluesky, PARIS, "FRA", 0),
            publisher_row(7, PARIS, "FRA", 0),
            at(8, EventKind::Protest, SourceId::Ucdp, BERLIN, "DEU", 0),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let window = (day0(), day0() + 86_400);
        let place = PlaceScope::country("fra").unwrap();
        let b = store.place_briefing(place.clone(), window).wait().unwrap();
        assert_eq!(b.scope, PlaceScope::Country("FRA".into()));
        let records = |f| b.family(f).unwrap().records;
        // The publisher-origin row is reported, not counted.
        assert_eq!(records(SignalFamily::MediaAttention), 1);
        assert_eq!(b.publisher_origin_excluded, 1);
        // Germany's protest stays in Germany; Lyon's and Paris's both count.
        assert_eq!(records(SignalFamily::RecordedEvent), 3);
        assert_eq!(records(SignalFamily::OfficialAlert), 1);
        assert_eq!(records(SignalFamily::Chatter), 1);
        // The chatter rollup's posts are its own volume, not articles.
        assert_eq!(b.family(SignalFamily::Chatter).unwrap().volume, 10);

        let events_fam = b.family(SignalFamily::RecordedEvent).unwrap();
        assert_eq!(events_fam.sources[0].source, SourceId::Ucdp);
        assert_eq!(events_fam.sources[0].records, 2);
        assert_eq!(events_fam.sources[1].source, SourceId::Wikipedia);
        let alerts = b.family(SignalFamily::OfficialAlert).unwrap();
        assert_eq!(alerts.latest_epoch_s, Some(lyon_alert.ts_utc.timestamp()));
        // Every record carries the fixture's Île-de-France except the alert.
        assert_eq!(b.admin1[0].0, "Île-de-France");
        assert!(
            b.admin1
                .iter()
                .any(|(a, n)| a == "Auvergne-Rhône-Alpes" && *n == 1)
        );

        // A cell is just that cell.
        let lyon = store.place_briefing(LYON.into(), window).wait().unwrap();
        assert_eq!(lyon.family(SignalFamily::RecordedEvent).unwrap().records, 1);
        assert_eq!(
            lyon.family(SignalFamily::MediaAttention).unwrap().records,
            0
        );
        assert!(!lyon.is_empty());
    }

    #[test]
    fn spike_compares_each_family_with_its_own_baseline() {
        let store = open_mem();
        let mut events = Vec::new();
        let mut seq = 0;
        // Ten quiet days: one event a day, and a steady 3 articles a day.
        for day in 0..10 {
            seq += 1;
            events.push(at(
                seq,
                EventKind::Protest,
                SourceId::Ucdp,
                PARIS,
                "FRA",
                day,
            ));
            for _ in 0..3 {
                seq += 1;
                events.push(at(
                    seq,
                    EventKind::NewsAttention,
                    SourceId::Gdelt,
                    PARIS,
                    "FRA",
                    day,
                ));
            }
        }
        // Day 10: events jump to 6, attention stays at 3.
        for _ in 0..6 {
            seq += 1;
            events.push(at(
                seq,
                EventKind::Protest,
                SourceId::Ucdp,
                PARIS,
                "FRA",
                10,
            ));
        }
        for _ in 0..3 {
            seq += 1;
            events.push(at(
                seq,
                EventKind::NewsAttention,
                SourceId::Gdelt,
                PARIS,
                "FRA",
                10,
            ));
        }
        store.ingest(events, vec![]).wait().unwrap();

        let start = day0() + 10 * 86_400;
        let b = store
            .place_briefing(PlaceScope::Country("FRA".into()), (start, start + 86_400))
            .wait()
            .unwrap();
        let ev = b
            .family(SignalFamily::RecordedEvent)
            .unwrap()
            .spike
            .unwrap();
        assert!(!ev.is_cold_start(), "{ev:?}");
        assert_eq!(ev.observed, 6);
        assert!((ev.expected - 1.0).abs() < 1e-9, "{ev:?}");
        assert!(ev.ratio() > 3.0);
        let att = b
            .family(SignalFamily::MediaAttention)
            .unwrap()
            .spike
            .unwrap();
        assert_eq!(att.observed, 3);
        assert!((att.ratio() - 1.0).abs() < 1e-9, "{att:?}");
        // Never recorded here, so nothing to compare against.
        assert!(b.family(SignalFamily::Chatter).unwrap().spike.is_none());
    }

    #[test]
    fn spike_is_cold_until_the_family_has_history() {
        let store = open_mem();
        let events = vec![
            at(1, EventKind::Protest, SourceId::Ucdp, PARIS, "FRA", 0),
            at(2, EventKind::Protest, SourceId::Ucdp, PARIS, "FRA", 1),
        ];
        store.ingest(events, vec![]).wait().unwrap();
        let b = store
            .place_briefing(PARIS.into(), (day0() + 86_400, day0() + 2 * 86_400))
            .wait()
            .unwrap();
        let spike = b
            .family(SignalFamily::RecordedEvent)
            .unwrap()
            .spike
            .unwrap();
        assert!(spike.is_cold_start(), "{spike:?}");
    }

    #[test]
    fn family_history_is_a_four_family_timeline_for_the_place() {
        let store = open_mem();
        let events = vec![
            at(
                1,
                EventKind::NewsAttention,
                SourceId::Gdelt,
                PARIS,
                "FRA",
                0,
            ),
            at(2, EventKind::NewsAttention, SourceId::Gdelt, LYON, "FRA", 0),
            at(3, EventKind::Protest, SourceId::Ucdp, PARIS, "FRA", 1),
            at(4, EventKind::Chatter, SourceId::Bluesky, LYON, "FRA", 2),
            at(5, EventKind::Protest, SourceId::Ucdp, BERLIN, "DEU", 1),
            publisher_row(6, PARIS, "FRA", 2),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let until = day0() + 3 * 86_400;
        let h = store
            .family_history(PlaceScope::Country("FRA".into()), until)
            .wait()
            .unwrap();
        assert_eq!(h.span.1, until);
        let got: Vec<(i64, SignalFamily, u32)> = h
            .points
            .iter()
            .map(|p| ((p.bucket_start - day0()) / 86_400, p.family, p.records))
            .collect();
        assert_eq!(
            got,
            vec![
                // Paris and Lyon land in one bucket, summed within the family.
                (0, SignalFamily::MediaAttention, 2),
                (1, SignalFamily::RecordedEvent, 1),
                // No day-2 attention: that row is publisher-origin.
                (2, SignalFamily::Chatter, 1),
            ]
        );

        let unknown = store
            .family_history(PlaceScope::Country("NOR".into()), until)
            .wait()
            .unwrap();
        assert!(unknown.points.is_empty());
    }

    #[test]
    fn country_drilldown_is_newest_first_and_carries_links() {
        let store = open_mem();
        let mut old = at(
            1,
            EventKind::NewsAttention,
            SourceId::Gdelt,
            PARIS,
            "FRA",
            0,
        );
        old.volume_count = 500;
        old.urls = vec!["https://news.example/old".into()];
        let mut new = at(2, EventKind::Protest, SourceId::Wikipedia, LYON, "FRA", 0);
        new.ts_utc += Duration::hours(6);
        new.urls = vec!["https://news.example/new".into()];
        let events = vec![
            old,
            new,
            publisher_row(3, PARIS, "FRA", 0),
            at(4, EventKind::Protest, SourceId::Ucdp, BERLIN, "DEU", 0),
        ];
        store.ingest(events, vec![]).wait().unwrap();
        let window = (day0(), day0() + 86_400);
        let place = PlaceScope::Country("FRA".into());

        let d = store.region_detail(place.clone(), window).wait().unwrap();
        // Newest first, not loudest first.
        assert_eq!(d.headlines[0].source, SourceId::Wikipedia);
        assert_eq!(
            d.headlines[0].urls,
            vec!["https://news.example/new".to_string()]
        );
        assert_eq!(d.headlines[0].location_role, LocationRole::EventSite);
        assert_eq!(d.headlines[0].admin1.as_deref(), Some("Île-de-France"));
        assert_eq!(d.headlines.len(), 2, "publisher-origin row is left out");
        assert_eq!(d.total_articles, 500);
        assert!(!d.truncated);
        assert!(d.scores.is_none(), "a country has no composed cell score");

        let ledger = store.region_events(place, window, 0, 10).wait().unwrap();
        assert_eq!(ledger.total, 1);
    }

    #[test]
    fn an_article_in_three_cells_counts_once_at_every_scope() {
        const MARSEILLE: u64 = 402;
        let store = open_mem();
        // One GKG article naming three French places, one row per place;
        // it names Paris twice (two places inside one hex).
        let row = |seq, cell| {
            let mut e = at(
                seq,
                EventKind::NewsAttention,
                SourceId::Gdelt,
                cell,
                "FRA",
                0,
            );
            e.urls = vec!["https://news.example/one".into()];
            e.volume_count = 1;
            e
        };
        let rows = vec![
            row(1, PARIS),
            row(2, LYON),
            row(3, MARSEILLE),
            row(4, PARIS),
        ];
        store.ingest(rows, vec![]).wait().unwrap();
        let window = (day0(), day0() + 86_400);

        let country = PlaceScope::Country("FRA".into());
        let b = store
            .place_briefing(country.clone(), window)
            .wait()
            .unwrap();
        let attention = b.family(SignalFamily::MediaAttention).unwrap();
        assert_eq!(attention.volume, 1, "one article");
        assert_eq!(attention.records, 4, "four place mentions");
        assert_eq!(attention.sources[0].volume, 1);
        let d = store.region_detail(country, window).wait().unwrap();
        assert_eq!(d.total_articles, 1);
        assert_eq!(d.headlines.len(), 1, "listed once");
        assert_eq!(d.rows_scanned, 4);

        for cell in [PARIS, LYON, MARSEILLE] {
            let b = store.place_briefing(cell.into(), window).wait().unwrap();
            let attention = b.family(SignalFamily::MediaAttention).unwrap();
            assert_eq!(attention.volume, 1, "cell {cell}");
            let d = store.region_detail(cell, window).wait().unwrap();
            assert_eq!(d.total_articles, 1, "cell {cell}");
            assert_eq!(d.headlines.len(), 1, "cell {cell}");
        }
    }

    #[test]
    fn distinct_records_keep_their_own_unit() {
        let store = open_mem();
        // Two GDELT events read from one article are two events.
        let event = |seq| {
            let mut e = at(seq, EventKind::Protest, SourceId::Gdelt, PARIS, "FRA", 0);
            e.urls = vec!["https://news.example/two-events".into()];
            e
        };
        store
            .ingest(vec![event(1), event(2)], vec![])
            .wait()
            .unwrap();
        let window = (day0(), day0() + 86_400);
        let b = store
            .place_briefing(PlaceScope::Country("FRA".into()), window)
            .wait()
            .unwrap();
        assert_eq!(b.family(SignalFamily::RecordedEvent).unwrap().records, 2);
    }

    #[test]
    fn country_scope_rejects_codes_that_name_no_country() {
        assert_eq!(
            PlaceScope::country(" deu "),
            Some(PlaceScope::Country("DEU".into()))
        );
        assert_eq!(PlaceScope::country(""), None);
        assert_eq!(PlaceScope::country("UNK"), None);
        assert_eq!(PlaceScope::country("FR"), None);
        assert_eq!(PlaceScope::country("F'A"), None);
    }
}
