//! Read-only queries behind the map, timeline, inspector and coverage ledger.

use std::collections::HashSet;

use chrono::Utc;
use core_types::{
    EventKind, LocationPrecision, LocationRole, RegionBucket, SignalFamily, SourceId,
    bucket_start_epoch,
};
use duckdb::{Connection, params};

use crate::actor::{u64_from_db, u64_to_db};
use crate::briefing::{
    COUNTED_KEY, IS_SCIENCE_TECH, NOT_PUBLISHER_ORIGIN, NOT_SCIENCE_TECH, PlaceScope,
};
use crate::ingest::read_theme_score_events;
use crate::mentions::OUTLETS_EXPR;
use crate::types::{
    AlertCell, BaselineDbRow, CoverageWindow, EpochWindow, EventPoint, HeadlineRow, IngestLogRow,
    LedgerRow, MAX_DETAIL_ROWS, MAX_POINT_ROWS, MAX_SOURCE_LINK_ROWS, RegionDetail,
    RegionEventsPage, RegionHistoryPoint, SourceLinkRow, StorageError, TimelineHistogramPoint,
};

/// Headlines kept per family in one drill-down, newest first.
const MAX_HEADLINES_PER_FAMILY: usize = 15;

/// The actor's memo of the theme-filtered map view: the full-history scoring
/// of one theme set, valid while the `events` table is at `generation`.
/// Scrubbing, playback and filter toggles then only trim this to a window.
pub(crate) struct ThemeScoreCache {
    themes: Vec<String>,
    generation: u64,
    buckets: Vec<RegionBucket>,
}

pub(crate) fn do_time_extent(conn: &Connection) -> Result<Option<EpochWindow>, StorageError> {
    let (min, max): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT min(ts_epoch_s), max(ts_epoch_s) FROM events",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(match (min, max) {
        (Some(a), Some(b)) => Some((a, b + 1)),
        _ => None,
    })
}

pub(crate) fn do_query_buckets(
    conn: &Connection,
    cache: &mut Option<ThemeScoreCache>,
    generation: u64,
    window: EpochWindow,
    themes: Option<&[String]>,
) -> Result<Vec<RegionBucket>, StorageError> {
    let Some(themes) = themes else {
        return select_buckets(conn, window, None);
    };
    // Theme-filtered view: run the scoring pipeline over only the events
    // carrying a selected theme (full history, so the theme's baselines and
    // spike stay meaningful), then trim to the window. The scoring depends
    // on the theme set and the table, never on the window, so it is memoized
    // until either changes.
    let mut key = themes.to_vec();
    key.sort_unstable();
    key.dedup();
    let fresh = cache
        .as_ref()
        .is_some_and(|c| c.generation == generation && c.themes == key);
    if !fresh {
        // Drop the stale memo first so a failed read cannot leave it behind.
        *cache = None;
        let events = read_theme_score_events(conn, &key)?;
        *cache = Some(ThemeScoreCache {
            themes: key,
            generation,
            buckets: analytics::score_buckets(&events).buckets,
        });
    }
    let from = bucket_start_epoch(window.0);
    Ok(cache
        .as_ref()
        .map_or(&[][..], |c| c.buckets.as_slice())
        .iter()
        .filter(|b| b.bucket_start >= from && b.bucket_start < window.1)
        .copied()
        .collect())
}

/// Distinct themes with usage counts, most-used first, counted in SQL.
///
/// `themes` holds a JSON string array. DuckDB's VARCHAR-to-list cast reads
/// that text (quotes stripped, commas inside quotes kept, `\"` and `\\`
/// unescaped), so the count never ships every row's theme list to Rust.
/// `TRY_CAST` makes a malformed row count nothing rather than fail the whole
/// vocabulary, as the old decode-in-Rust path did.
pub(crate) fn do_theme_vocab(conn: &Connection) -> Result<Vec<(String, u32)>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT theme, COUNT(*) AS n
         FROM (SELECT unnest(TRY_CAST(themes AS VARCHAR[])) AS theme FROM events)
         WHERE theme IS NOT NULL
         GROUP BY theme
         ORDER BY n DESC, theme",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut vocab = Vec::new();
    for row in rows {
        let (theme, n) = row?;
        vocab.push((theme, n.clamp(0, i64::from(u32::MAX)) as u32));
    }
    Ok(vocab)
}

/// Full-extent `(bucket_start, kind) -> count`, aggregated directly against
/// `events` (no `region_buckets` roll-up exists for this — it's per-cell).
/// Modulo, not integer division, floors each timestamp to its bucket start,
/// so this doesn't depend on DuckDB's integer/float division rules. Science &
/// tech news rows are not counted: they are no family's volume.
pub(crate) fn do_timeline_histogram(
    conn: &Connection,
) -> Result<Vec<TimelineHistogramPoint>, StorageError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT ts_epoch_s - (ts_epoch_s % ?) AS bucket_start, family, kind, COUNT(*) AS cnt
         FROM events
         WHERE {NOT_SCIENCE_TECH}
         GROUP BY 1, 2, 3
         ORDER BY 1"
    ))?;
    let rows = stmt.query_map(params![core_types::BUCKET_SECS], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (bucket_start, family, kind, count) = row?;
        out.push(TimelineHistogramPoint {
            bucket_start,
            family: parse_family(&family)?,
            kind: parse_kind(&kind)?,
            count: count.max(0) as u32,
        });
    }
    Ok(out)
}

/// Cells with NOAA alerts in a window, peak severity first so a caller that
/// truncates to a display cap keeps the most severe alerts.
///
/// `source = 'noaa'` is fixed here, in SQL, not passed in: the overlay this
/// feeds asserts "weather, not unrest", and a caller must not be able to
/// aim it at another source.
pub(crate) fn do_alert_cells(
    conn: &Connection,
    window: EpochWindow,
) -> Result<Vec<AlertCell>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT h3_cell, MAX(COALESCE(severity, 0.0)) AS sev, COUNT(*) AS cnt
         FROM events
         WHERE source = 'noaa' AND ts_epoch_s >= ? AND ts_epoch_s < ?
         GROUP BY h3_cell
         ORDER BY sev DESC, cnt DESC, h3_cell",
    )?;
    let rows = stmt.query_map(params![window.0, window.1], |r| {
        Ok((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, f64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (h3_cell, severity, alerts) = row?;
        out.push(AlertCell {
            h3_cell,
            severity: (severity as f32).clamp(0.0, 1.0),
            alerts: alerts.max(0) as u32,
        });
    }
    Ok(out)
}

/// Bucket rows in a window, optionally restricted to one cell.
fn select_buckets(
    conn: &Connection,
    window: EpochWindow,
    h3_cell: Option<u64>,
) -> Result<Vec<RegionBucket>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT h3_cell, bucket_start, event_count, attention_count, article_count, source_count,
                distinct_outlets, attention_score, unrest_score, spike_score, combined_score,
                baseline, spike_cold_start
         FROM region_buckets
         WHERE bucket_start >= ? AND bucket_start < ?
           AND h3_cell = coalesce(?, h3_cell)
         ORDER BY h3_cell, bucket_start",
    )?;
    // Include the bucket the window start falls into.
    let from = bucket_start_epoch(window.0);
    let rows = stmt.query_map(params![from, window.1, h3_cell.map(u64_to_db)], |r| {
        Ok(RegionBucket {
            h3_cell: u64_from_db(r.get(0)?),
            bucket_start: r.get(1)?,
            event_count: r.get::<_, i64>(2)? as u32,
            attention_count: r.get::<_, i64>(3)? as u32,
            article_count: r.get::<_, i64>(4)? as u64,
            source_count: r.get::<_, i64>(5)? as u64,
            distinct_outlets: r.get::<_, i64>(6)? as u32,
            attention_score: r.get(7)?,
            unrest_score: r.get(8)?,
            spike_score: r.get(9)?,
            combined_score: r.get(10)?,
            baseline: r.get(11)?,
            spike_cold_start: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub(crate) fn parse_family(s: &str) -> Result<SignalFamily, StorageError> {
    SignalFamily::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown family `{s}`")))
}

pub(crate) fn parse_role(s: &str) -> Result<LocationRole, StorageError> {
    LocationRole::parse(s)
        .ok_or_else(|| StorageError::Corrupt(format!("unknown location role `{s}`")))
}

pub(crate) fn parse_kind(s: &str) -> Result<EventKind, StorageError> {
    EventKind::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown kind `{s}`")))
}

pub(crate) fn parse_precision(s: &str) -> Result<LocationPrecision, StorageError> {
    LocationPrecision::parse(s)
        .ok_or_else(|| StorageError::Corrupt(format!("unknown precision `{s}`")))
}

pub(crate) fn parse_source(s: &str) -> Result<SourceId, StorageError> {
    SourceId::parse(s).ok_or_else(|| StorageError::Corrupt(format!("unknown source `{s}`")))
}

/// City/exact-precision points in a window for the map's marker layer.
///
/// The kind filter and a theme pre-filter run in SQL, ahead of the row
/// `LIMIT`, so a window crowded with one kind can no longer push the kinds
/// actually asked for past the cap, and filtered-out rows never leave
/// DuckDB. The `themes` column is read only when filtering by it.
///
/// Science & tech news rows answer to `science` alone, whatever their kind:
/// they are their own toggle, never "News attention" or "Other events".
pub(crate) fn do_query_points(
    conn: &Connection,
    window: EpochWindow,
    kinds: Option<&[EventKind]>,
    themes: Option<&[String]>,
    min_confidence: f32,
    video_only: bool,
    science: bool,
) -> Result<Vec<EventPoint>, StorageError> {
    let no_kinds = kinds.is_some_and(|k| k.is_empty());
    if (no_kinds && !science) || themes.is_some_and(|t| t.is_empty()) {
        return Ok(Vec::new());
    }
    let mut sql = format!(
        "SELECT id, lat, lon, family, kind, location_role, location_precision,
                location_confidence, ts_epoch_s, volume_count, headline, severity,
                source, urls, outlet_domains, {IS_SCIENCE_TECH}"
    );
    if themes.is_some() {
        sql.push_str(", themes");
    }
    sql.push_str(
        " FROM events
         WHERE ts_epoch_s >= ? AND ts_epoch_s < ?
           AND location_precision IN ('city', 'exact')
           AND location_confidence >= ?",
    );
    let mut args: Vec<Box<dyn duckdb::ToSql>> = vec![
        Box::new(window.0),
        Box::new(window.1),
        Box::new(min_confidence),
    ];
    // Civic rows by kind; science rows by their own toggle.
    let civic = match kinds {
        Some([]) => "FALSE".to_owned(),
        Some(kinds) => {
            args.extend(
                kinds
                    .iter()
                    .map(|k| Box::new(k.as_str()) as Box<dyn duckdb::ToSql>),
            );
            format!("kind IN ({})", vec!["?"; kinds.len()].join(", "))
        }
        None => "TRUE".to_owned(),
    };
    if science {
        sql.push_str(&format!(
            " AND (({NOT_SCIENCE_TECH} AND {civic}) OR {IS_SCIENCE_TECH})"
        ));
    } else {
        sql.push_str(&format!(" AND {NOT_SCIENCE_TECH} AND {civic}"));
    }
    if let Some(themes) = themes {
        let (clause, patterns) = crate::ingest::theme_like_filter(themes);
        sql.push_str(&format!(" AND ({clause})"));
        args.extend(
            patterns
                .into_iter()
                .map(|p| Box::new(p) as Box<dyn duckdb::ToSql>),
        );
    }
    sql.push_str(" ORDER BY ts_epoch_s LIMIT ?");
    args.push(Box::new(MAX_POINT_ROWS));
    let mut stmt = conn.prepare(&sql)?;
    let with_themes = themes.is_some();
    let rows = stmt.query_map(
        duckdb::params_from_iter(args.iter().map(|a| a.as_ref())),
        |r| {
            Ok((
                (
                    r.get::<_, i64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, f32>(7)?,
                ),
                (
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<f32>>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, String>(14)?,
                    r.get::<_, bool>(15)?,
                    if with_themes {
                        Some(r.get::<_, String>(16)?)
                    } else {
                        None
                    },
                ),
            ))
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        let (
            (id, lat, lon, family, kind, role, precision, confidence),
            (ts, volume, headline, severity, source_s, urls_s, outlet_s, science_tech, themes_s),
        ) = row?;
        if let (Some(filter), Some(themes_s)) = (themes, themes_s) {
            // The LIKE pre-filter can over-match; the decoded list decides.
            let event_themes: Vec<String> = serde_json::from_str(&themes_s).unwrap_or_default();
            if !event_themes.iter().any(|t| filter.contains(t)) {
                continue;
            }
        }
        let urls: Vec<String> = serde_json::from_str(&urls_s).unwrap_or_default();
        let has_video = urls.iter().any(|u| core_types::is_video_url(u));
        if video_only && !has_video {
            continue;
        }
        let outlet_domains: Vec<String> = serde_json::from_str(&outlet_s).unwrap_or_default();
        out.push(EventPoint {
            id: u64_from_db(id),
            lat,
            lon,
            family: parse_family(&family)?,
            kind: parse_kind(&kind)?,
            location_role: parse_role(&role)?,
            precision: parse_precision(&precision)?,
            confidence,
            ts_epoch_s: ts,
            volume_count: volume as u32,
            headline,
            outlet_domains,
            severity,
            source: parse_source(&source_s)?,
            has_video,
            science_tech,
        });
    }
    Ok(out)
}

pub(crate) fn do_region_history(
    conn: &Connection,
    h3_cell: u64,
    until_epoch_s: i64,
) -> Result<Vec<RegionHistoryPoint>, StorageError> {
    let span = i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * 86_400;
    let from = until_epoch_s - span;
    let mut stmt = conn.prepare(
        "SELECT bucket_start, event_count, attention_count, baseline, spike_cold_start
         FROM region_buckets
         WHERE h3_cell = ? AND bucket_start >= ? AND bucket_start < ?
         ORDER BY bucket_start",
    )?;
    let rows = stmt.query_map(params![u64_to_db(h3_cell), from, until_epoch_s], |r| {
        Ok(RegionHistoryPoint {
            bucket_start: r.get(0)?,
            event_count: r.get::<_, i64>(1)?.max(0) as u32,
            attention_count: r.get::<_, i64>(2)?.max(0) as u32,
            baseline: r.get(3)?,
            spike_cold_start: r.get(4)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn do_region_events(
    conn: &Connection,
    place: &PlaceScope,
    window: EpochWindow,
    offset: usize,
    limit: usize,
) -> Result<RegionEventsPage, StorageError> {
    // The event half is a *family* predicate, never "everything that is not
    // attention" — that inverted form is what let chatter rollups land in the
    // event list. Enforced here rather than in the UI so no caller can
    // accidentally opt out of it. See docs/SIGNAL_MODEL.md.
    let where_ = format!(
        "WHERE {} AND ts_epoch_s >= ? AND ts_epoch_s < ?
           AND family IN ('recorded_event', 'official_alert') AND {NOT_PUBLISHER_ORIGIN}
           AND {NOT_SCIENCE_TECH}",
        place.events_predicate()
    );
    let cell = place.param();

    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM events {where_}"),
        params![cell, window.0, window.1],
        |r| r.get(0),
    )?;

    // `id` breaks ties so paging can't show the same row twice or skip one
    // when several events share a timestamp. The page is cut first, so the
    // mention join only ever groups that page's rows.
    let mut stmt = conn.prepare(&format!(
        "WITH page AS (
             SELECT id, ts_epoch_s, kind, source, location_precision, location_confidence,
                    severity, headline, outlet_domains, urls, distinct_source_count
             FROM events {where_}
             ORDER BY ts_epoch_s DESC, id DESC
             LIMIT ? OFFSET ?
         )
         SELECT e.id, e.ts_epoch_s, e.kind, e.source, e.location_precision,
                e.location_confidence, e.severity, e.headline, e.outlet_domains, e.urls,
                {OUTLETS_EXPR}
         FROM page AS e LEFT JOIN event_mentions AS m ON m.event_id = e.id
         GROUP BY ALL
         ORDER BY e.ts_epoch_s DESC, e.id DESC"
    ))?;
    let rows = stmt.query_map(
        params![cell, window.0, window.1, limit as i64, offset as i64],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, f32>(5)?,
                r.get::<_, Option<f32>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, i64>(10)?,
            ))
        },
    )?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            ts,
            kind_s,
            source_s,
            precision_s,
            confidence,
            severity,
            headline,
            domains_s,
            urls_s,
            outlets,
        ) = row?;
        out.push(LedgerRow {
            id: u64_from_db(id),
            ts_epoch_s: ts,
            kind: parse_kind(&kind_s)?,
            source: parse_source(&source_s)?,
            precision: parse_precision(&precision_s)?,
            confidence,
            severity,
            headline,
            outlet_domains: serde_json::from_str(&domains_s).unwrap_or_default(),
            urls: serde_json::from_str(&urls_s).unwrap_or_default(),
            outlets: outlets.clamp(0, i64::from(u32::MAX)) as u32,
        });
    }
    Ok(RegionEventsPage {
        rows: out,
        total: total.max(0) as u64,
        offset,
    })
}

pub(crate) fn do_region_detail(
    conn: &Connection,
    place: &PlaceScope,
    window: EpochWindow,
) -> Result<RegionDetail, StorageError> {
    let pred = place.events_predicate();
    let mut detail = RegionDetail::default();

    // Exact totals first, so a busy country is not undercounted by the scan
    // cap below. Per family, in that family's own unit, never summed across.
    let mut stmt = conn.prepare(&format!(
        // Kind counts stay row counts; articles count each article once.
        "SELECT family, kind, CAST(SUM(n) AS BIGINT), CAST(SUM(v) AS BIGINT)
         FROM (
             SELECT family, kind, {COUNTED_KEY} AS k, COUNT(*) AS n,
                    MAX(volume_count) AS v
             FROM events
             WHERE {pred} AND ts_epoch_s >= ? AND ts_epoch_s < ? AND {NOT_PUBLISHER_ORIGIN}
               AND {NOT_SCIENCE_TECH}
             GROUP BY family, kind, k
         )
         GROUP BY family, kind
         ORDER BY kind"
    ))?;
    let totals = stmt.query_map(params![place.param(), window.0, window.1], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let mut n_total = 0u64;
    for row in totals {
        let (family_s, kind_s, count, volume) = row?;
        let family = parse_family(&family_s)?;
        let count = count.max(0) as u64;
        let volume = volume.unwrap_or(0).max(0) as u64;
        n_total += count;
        detail
            .counts_by_kind
            .push((parse_kind(&kind_s)?, count.min(u64::from(u32::MAX)) as u32));
        // Articles are attention-only and posts chatter-only: a chatter or
        // alert row's volume added here would restate posts as articles —
        // the artefact docs/SIGNAL_MODEL.md exists to stop.
        if family.enters_attention() {
            detail.total_articles += volume;
        }
        if family == SignalFamily::Chatter {
            detail.chatter_posts += volume;
        }
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT source, family, kind, themes, headline, outlet_domains, urls,
                location_confidence, location_precision, volume_count,
                ts_epoch_s, location_role, admin1, {IS_SCIENCE_TECH}
         FROM events
         WHERE {pred} AND ts_epoch_s >= ? AND ts_epoch_s < ? AND {NOT_PUBLISHER_ORIGIN}
         ORDER BY ts_epoch_s DESC, id DESC
         LIMIT ?"
    ))?;
    let rows = stmt.query_map(
        params![place.param(), window.0, window.1, MAX_DETAIL_ROWS],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, f32>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, bool>(13)?,
            ))
        },
    )?;

    let mut theme_counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut outlets: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    // GKG writes one row per map cell an article names, so a country's rows
    // repeat an article once per cell; list each article once per family.
    let mut seen_headlines: HashSet<(SignalFamily, bool, String)> = HashSet::new();
    // Keyed by (family, science & tech): science headlines are their own
    // group with their own cap, so they never crowd out a family's.
    let mut per_family: std::collections::HashMap<(SignalFamily, bool), usize> =
        std::collections::HashMap::new();
    let mut conf_sum = 0.0f64;
    let mut n_rows = 0u32;
    let mut n_coarse = 0u32;

    for row in rows {
        let (
            source_s,
            family_s,
            kind_s,
            themes_s,
            headline,
            domains_s,
            urls_s,
            confidence,
            precision_s,
            volume,
            ts,
            role_s,
            admin1,
            science_tech,
        ) = row?;
        let source = parse_source(&source_s)?;
        let family = parse_family(&family_s)?;
        let kind = parse_kind(&kind_s)?;
        let precision = parse_precision(&precision_s)?;
        let themes: Vec<String> = serde_json::from_str(&themes_s).unwrap_or_default();
        let domains: Vec<String> = serde_json::from_str(&domains_s).unwrap_or_default();
        let urls: Vec<String> = serde_json::from_str(&urls_s).unwrap_or_default();

        // A science & tech row is shown only as a headline in its own group:
        // it adds to no count, theme tally, outlet set or source list here.
        if !science_tech {
            n_coarse += u32::from(!precision.renders_as_point());
        for theme in themes {
            *theme_counts.entry(theme).or_insert(0) += 1;
        }
        if family.enters_attention() {
            for domain in &domains {
                outlets.insert(domain.clone());
            }
        }
        conf_sum += f64::from(confidence);
        n_rows += 1;

        if detail.source_links.len() < MAX_SOURCE_LINK_ROWS {
            let unique_urls: Vec<String> = urls
                .iter()
                .filter(|url| seen_urls.insert((*url).clone()))
                .cloned()
                .collect();
            if !unique_urls.is_empty() {
                detail.source_links.push(SourceLinkRow {
                    ts_epoch_s: ts,
                    source,
                    kind,
                    headline: headline.clone(),
                    urls: unique_urls,
                });
            }
        }
        }

        // Newest first, capped per family so a flood of one family cannot
        // push another family's headlines out of the drill-down.
        let taken = per_family.entry((family, science_tech)).or_insert(0);
        if let Some(headline) = headline
            && *taken < MAX_HEADLINES_PER_FAMILY
            && seen_headlines.insert((
                family,
                science_tech,
                urls.first().unwrap_or(&headline).clone(),
            ))
        {
            *taken += 1;
            detail.headlines.push(HeadlineRow {
                ts_epoch_s: ts,
                family,
                kind,
                source,
                headline,
                outlet_domains: domains,
                urls,
                confidence,
                precision,
                location_role: parse_role(&role_s)?,
                admin1: admin1.filter(|a| !a.trim().is_empty()),
                volume_count: volume.clamp(0, i64::from(u32::MAX)) as u32,
                science_tech,
            });
        }
    }

    detail.rows_scanned = n_rows;
    detail.truncated = u64::from(n_rows) < n_total;
    let mut themes: Vec<(String, u32)> = theme_counts.into_iter().collect();
    themes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    themes.truncate(12);
    detail.top_themes = themes;
    detail.distinct_outlets = outlets.len() as u32;
    detail.mean_confidence = if n_rows > 0 {
        (conf_sum / f64::from(n_rows)) as f32
    } else {
        0.0
    };
    detail.coarse_share = if n_rows > 0 {
        n_coarse as f32 / n_rows as f32
    } else {
        0.0
    };

    // Window-composed score components from the cell's stored buckets. A
    // country has no such thing: its cells' scores do not add up.
    if let PlaceScope::Cell(h3_cell) = place {
        let buckets = select_buckets(conn, window, Some(*h3_cell))?;
        detail.scores = analytics::compose_window(&buckets, window);
        detail.baseline_hint = buckets.last().map(|b| b.baseline);
    }
    Ok(detail)
}

pub(crate) fn do_ingest_log(
    conn: &Connection,
    limit: usize,
) -> Result<(u64, Vec<IngestLogRow>), StorageError> {
    let total: i64 = conn.query_row("SELECT count(*) FROM ingest_log", [], |r| r.get(0))?;
    let mut stmt = conn.prepare(
        "SELECT ts_epoch_s, source, reason, raw_excerpt
         FROM ingest_log ORDER BY ts_epoch_s DESC LIMIT ?",
    )?;
    let rows = stmt.query_map(params![limit], |r| {
        Ok(IngestLogRow {
            ts_epoch_s: r.get(0)?,
            source: r.get(1)?,
            reason: r.get(2)?,
            raw_excerpt: r.get(3)?,
        })
    })?;
    Ok((total.max(0) as u64, rows.collect::<Result<Vec<_>, _>>()?))
}

/// Persist one coverage window. Idempotent per (provider, config, version,
/// window, status): a retried fetch of an already-recorded outcome adds no
/// row, so the ledger can be refreshed without growing on every poll.
pub(crate) fn do_record_coverage(
    conn: &Connection,
    window: &CoverageWindow,
) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM coverage_ledger
         WHERE provider = ? AND config_hash = ? AND adapter_version = ?
           AND window_start = ? AND window_end = ? AND status = ?",
        params![
            window.provider.as_str(),
            window.config_hash.as_str(),
            window.adapter_version.as_str(),
            window.window_start,
            window.window_end,
            window.status.as_str(),
        ],
        |r| r.get(0),
    )?;
    if exists > 0 {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO coverage_ledger
            (provider, config_hash, adapter_version, window_start, window_end,
             status, detail, recorded_at_epoch_s)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            window.provider.as_str(),
            window.config_hash.as_str(),
            window.adapter_version.as_str(),
            window.window_start,
            window.window_end,
            window.status.as_str(),
            window.detail.as_deref(),
            Utc::now().timestamp(),
        ],
    )?;
    Ok(())
}

/// The windows a provider/config/adapter identity has fully covered.
pub(crate) fn do_coverage_covered(
    conn: &Connection,
    provider: &str,
    config_hash: &str,
    adapter_version: &str,
) -> Result<Vec<EpochWindow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT window_start, window_end FROM coverage_ledger
         WHERE provider = ? AND config_hash = ? AND adapter_version = ?
           AND status = 'ok'
         ORDER BY window_start",
    )?;
    let rows = stmt.query_map(params![provider, config_hash, adapter_version], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn do_baselines(
    conn: &Connection,
    h3_cell: u64,
) -> Result<Vec<BaselineDbRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT tod_bucket, baseline, sample_days, computed_at_epoch_s
         FROM baselines WHERE h3_cell = ? ORDER BY tod_bucket",
    )?;
    let rows = stmt.query_map(params![u64_to_db(h3_cell)], |r| {
        Ok(BaselineDbRow {
            h3_cell,
            tod_bucket: r.get::<_, i32>(0)? as u8,
            baseline: r.get(1)?,
            sample_days: r.get::<_, i32>(2)?.max(0) as u32,
            computed_at_epoch_s: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use chrono::TimeZone;
    use core_types::{BUCKET_SECS, GeoTemporalEvent, UNLOCATED_H3_CELL, event_id};
    use daily_digest::DayKey;

    #[test]
    fn coverage_ledger_records_idempotently_and_lists_only_ok_windows() {
        let store = open_mem();

        // One ok window, one failed, one truncated, and a duplicate of the ok
        // window (idempotent re-record).
        store
            .record_coverage(coverage("gkg", 1000, CoverageStatus::Ok))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 1900, CoverageStatus::Failed))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 2800, CoverageStatus::Truncated))
            .wait()
            .unwrap();
        store
            .record_coverage(coverage("gkg", 1000, CoverageStatus::Ok))
            .wait()
            .unwrap();

        // Only the ok window is "covered"; failed/truncated windows are gaps.
        let covered = store
            .coverage_covered("gkg".into(), "cfghash".into(), "1".into())
            .wait()
            .unwrap();
        assert_eq!(covered, vec![(1000, 1900)]);

        // A different config hash sees none of the above.
        let other = store
            .coverage_covered("gkg".into(), "otherhash".into(), "1".into())
            .wait()
            .unwrap();
        assert!(other.is_empty());
    }

    #[test]
    fn coverage_windows_are_sorted_oldest_first() {
        let store = open_mem();
        for start in [3700, 1000, 2800, 1900] {
            store
                .record_coverage(coverage("events", start, CoverageStatus::Ok))
                .wait()
                .unwrap();
        }
        let covered = store
            .coverage_covered("events".into(), "cfghash".into(), "1".into())
            .wait()
            .unwrap();
        let starts: Vec<i64> = covered.iter().map(|(s, _)| *s).collect();
        assert_eq!(starts, vec![1000, 1900, 2800, 3700]);
    }

    /// The alert overlay's claim is "this is weather, not unrest". That holds
    /// only if nothing but NOAA can reach it, which is asserted in SQL — so a
    /// non-NOAA `Disruption` sitting in the same cell must not appear.
    #[test]
    fn alert_cells_are_noaa_only_and_report_peak_severity() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        store
            .ingest(
                vec![
                    noaa_alert(1, 1, 100, Some(0.5)),
                    noaa_alert(2, 3, 100, Some(0.9)), // peak in cell 100
                    noaa_alert(3, 5, 200, None),      // severity Unknown ⇒ 0.0
                    // Same kind, same cell, different source — IODA outages are
                    // Disruptions too, and must stay out of the weather layer.
                    {
                        let mut e = sample_event(4, EventKind::Disruption, 7, 100);
                        e.id = event_id(SourceId::Ioda, "ioda-4");
                        e.source = SourceId::Ioda;
                        e.severity = Some(1.0);
                        e
                    },
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let cells = store.alert_cells((day, day + 86_400)).wait().unwrap();
        assert_eq!(cells.len(), 2, "{cells:?}");
        // Ordered peak-severity first, so truncating to a display cap keeps
        // the most severe alerts.
        assert_eq!(cells[0].h3_cell, 100);
        assert!((cells[0].severity - 0.9).abs() < 1e-6, "{:?}", cells[0]);
        assert_eq!(cells[0].alerts, 2, "the IODA row must not be counted");
        assert_eq!(cells[1].h3_cell, 200);
        assert_eq!(cells[1].severity, 0.0, "unknown severity is not a claim");

        // Windowed: a range before the alerts returns nothing.
        assert!(
            store
                .alert_cells((day - 86_400, day))
                .wait()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn point_query_respects_precision_confidence_and_kind() {
        let store = open_mem();
        let mut country_precision = sample_event(10, EventKind::Protest, 3, 300);
        country_precision.location_precision = LocationPrecision::Country;
        let mut low_conf = sample_event(11, EventKind::Protest, 3, 300);
        low_conf.location_confidence = 0.2;
        let events = vec![
            sample_event(12, EventKind::Protest, 3, 300),
            sample_event(13, EventKind::NewsAttention, 3, 300),
            country_precision,
            low_conf,
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Precision contract: country-precision rows never come back as points.
        let all = store
            .query_points(window, None, None, 0.0, false, true)
            .wait()
            .unwrap();
        assert_eq!(all.len(), 3);

        // Confidence floor.
        let confident = store
            .query_points(window, None, None, 0.5, false, true)
            .wait()
            .unwrap();
        assert_eq!(confident.len(), 2);

        // Kind filter.
        let protests = store
            .query_points(window, Some(vec![EventKind::Protest]), None, 0.0, false, true)
            .wait()
            .unwrap();
        assert_eq!(protests.len(), 2);
        assert!(protests.iter().all(|p| p.kind == EventKind::Protest));
    }

    #[test]
    fn unlocated_records_are_neither_points_nor_regions() {
        let store = open_mem();
        let located = sample_event(50, EventKind::NewsAttention, 3, 500);
        store
            .ingest(
                vec![
                    located,
                    unlocated_doc_article(51, 3),
                    unlocated_doc_article(52, 4),
                ],
                vec![],
            )
            .wait()
            .unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Stored, not discarded.
        let histogram = store.timeline_histogram().wait().unwrap();
        assert_eq!(histogram.iter().map(|p| p.count).sum::<u32>(), 3);

        // No point: only the city-precision record comes back.
        let points = store
            .query_points(window, None, None, 0.0, false, true)
            .wait()
            .unwrap();
        assert_eq!(points.len(), 1);
        assert!(points.iter().all(|p| p.precision.is_located()));

        // No region, on the persisted path and the theme-filtered re-score
        // alike: one bucket for the located record's cell, nothing for the
        // sentinel, and the located bucket counts only its own record.
        for themes in [None, Some(vec!["protest".to_owned()])] {
            let buckets = store.query_buckets(window, themes).wait().unwrap();
            assert_eq!(buckets.len(), 1, "{buckets:?}");
            assert_eq!(buckets[0].h3_cell, 500);
            assert_eq!(buckets[0].attention_count, 1);
            assert!(buckets.iter().all(|b| b.h3_cell != UNLOCATED_H3_CELL));
        }

        // Daily Events: still media attention in the totals, but never a place.
        let facts = store
            .digest_facts(DayKey::parse(DIGEST_DAY).unwrap())
            .wait()
            .unwrap();
        assert_eq!(facts.attention.records, 3);
        assert!(
            facts
                .attention
                .top_places
                .iter()
                .all(|p| !p.country_iso.is_empty())
        );
        assert_eq!(
            facts
                .attention
                .top_places
                .iter()
                .map(|p| p.records)
                .sum::<u64>(),
            1
        );
        // Their headlines go to the model tagged as country-unknown, never
        // with an empty or cryptic country.
        assert!(
            facts
                .attention
                .headlines
                .iter()
                .any(|h| h.country_iso == "country unknown")
        );
        assert!(
            facts
                .attention
                .headlines
                .iter()
                .all(|h| !h.country_iso.is_empty())
        );
    }

    #[test]
    fn point_query_carries_severity_source_and_filters_by_video() {
        let store = open_mem();
        let mut with_video = sample_event(20, EventKind::Conflict, 3, 400);
        with_video.severity = Some(0.75);
        with_video.source = SourceId::Acled;
        with_video.source_event_id = "acled-20".into();
        with_video.id = event_id(SourceId::Acled, &with_video.source_event_id);
        with_video.urls = vec![
            "https://news.example.org/article".into(),
            "https://www.youtube.com/watch?v=onscene".into(),
        ];
        let no_video = sample_event(21, EventKind::Conflict, 3, 400);
        store
            .ingest(vec![with_video, no_video], vec![])
            .wait()
            .unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        let all = store
            .query_points(window, None, None, 0.0, false, true)
            .wait()
            .unwrap();
        assert_eq!(all.len(), 2);
        let video_row = all.iter().find(|p| p.has_video).unwrap();
        assert_eq!(video_row.severity, Some(0.75));
        assert_eq!(video_row.source, SourceId::Acled);
        let plain_row = all.iter().find(|p| !p.has_video).unwrap();
        assert_eq!(plain_row.severity, None);
        assert_eq!(plain_row.source, SourceId::Fixtures);

        let video_only = store
            .query_points(window, None, None, 0.0, true, true)
            .wait()
            .unwrap();
        assert_eq!(video_only.len(), 1);
        assert!(video_only[0].has_video);
    }

    #[test]
    fn region_detail_aggregates_one_cell() {
        let store = open_mem();
        let mut video = sample_event(20, EventKind::Protest, 1, 400);
        video.urls = vec!["https://www.youtube.com/watch?v=real-report".into()];
        let mut article = sample_event(21, EventKind::Protest, 2, 400);
        article.urls = vec!["https://news.example/report/21".into()];
        let events = vec![
            video,
            article,
            sample_event(22, EventKind::NewsAttention, 3, 400),
            sample_event(23, EventKind::Conflict, 3, 999), // other cell
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let detail = store
            .region_detail(400_u64, (day, day + 86_400))
            .wait()
            .unwrap();
        let total: u32 = detail.counts_by_kind.iter().map(|(_, c)| c).sum();
        assert_eq!(total, 3);
        assert_eq!(detail.distinct_outlets, 2);
        assert_eq!(detail.headlines.len(), 3);
        assert_eq!(detail.source_links.len(), 2);
        assert_eq!(detail.source_links[0].source, SourceId::Fixtures);
        assert_eq!(detail.source_links[0].urls.len(), 1);
        // Attention-only: one of the cell's three rows is media attention.
        assert_eq!(detail.total_articles, 10);
        assert!((detail.mean_confidence - 0.85).abs() < 1e-6);
        assert_eq!(detail.top_themes[0].1, 3); // protest & labor appear 3x each

        // Window-composed scores ride along: both components present, one
        // day of data ⇒ cold-start spike; all rows are city precision.
        let scores = detail.scores.expect("cell has buckets in window");
        assert!(scores.attention > 0.0);
        assert!(scores.unrest > 0.0);
        assert!(scores.spike_cold_start);
        assert_eq!(detail.coarse_share, 0.0);
        assert!(detail.baseline_hint.is_some());
    }

    /// The SQL count must agree with decoding each row's JSON in Rust, for
    /// the theme shapes the sources actually produce: GDELT codes, spaces,
    /// commas, brackets, apostrophes and non-ASCII names.
    #[test]
    fn theme_vocab_in_sql_matches_json_decoding() {
        let store = open_mem();
        let sets: [&[&str]; 4] = [
            &["ECON_TAXATION", "with space", "comma,inside"],
            &["ECON_TAXATION", "Île-de-France", "it's"],
            &["[bracketed]", "comma,inside", "ECON_TAXATION"],
            &[],
        ];
        let mut expected: std::collections::HashMap<String, u32> = Default::default();
        let events: Vec<_> = sets
            .iter()
            .enumerate()
            .map(|(i, themes)| {
                let mut e = sample_event(900 + i as u32, EventKind::Protest, 1, 700);
                e.themes = themes.iter().map(|t| t.to_string()).collect();
                for t in *themes {
                    *expected.entry(t.to_string()).or_insert(0) += 1;
                }
                e
            })
            .collect();
        store.ingest(events, vec![]).wait().unwrap();
        let mut expected: Vec<(String, u32)> = expected.into_iter().collect();
        expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        assert_eq!(store.theme_vocab().wait().unwrap(), expected);
    }

    /// JSON escapes inside a theme decode the way serde wrote them.
    #[test]
    fn theme_vocab_in_sql_decodes_json_escapes() {
        let store = open_mem();
        let mut e = sample_event(950, EventKind::Protest, 1, 700);
        e.themes = vec!["quote\"d".into(), "back\\slash".into()];
        store.ingest(vec![e], vec![]).wait().unwrap();
        let v = store.theme_vocab().wait().unwrap();
        assert_eq!(v, vec![("back\\slash".into(), 1), ("quote\"d".into(), 1)]);
    }

    /// Kinds are filtered in SQL: only the asked-for kinds come back, an
    /// empty kind or theme list matches nothing, and kinds and themes combine.
    #[test]
    fn query_points_filters_kinds_and_themes_in_sql() {
        let store = open_mem();
        let mut flood = sample_event(960, EventKind::NewsAttention, 1, 700);
        flood.themes = vec!["flood".into()];
        let events = vec![
            sample_event(961, EventKind::Protest, 1, 700),
            sample_event(962, EventKind::Conflict, 2, 700),
            flood,
        ];
        store.ingest(events, vec![]).wait().unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);
        let kinds = |k: Vec<EventKind>, themes: Option<Vec<String>>| {
            let mut got: Vec<EventKind> = store
                .query_points(window, Some(k), themes, 0.0, false, true)
                .wait()
                .unwrap()
                .into_iter()
                .map(|p| p.kind)
                .collect();
            got.sort_by_key(|k| k.as_str());
            got
        };
        assert_eq!(
            kinds(vec![EventKind::Protest, EventKind::NewsAttention], None),
            vec![EventKind::NewsAttention, EventKind::Protest]
        );
        assert!(kinds(vec![], None).is_empty());
        assert!(kinds(vec![EventKind::Protest], Some(vec![])).is_empty());
        assert_eq!(
            kinds(
                vec![EventKind::Protest, EventKind::Conflict],
                Some(vec!["labor".into()])
            ),
            vec![EventKind::Conflict, EventKind::Protest]
        );
        assert!(kinds(vec![EventKind::Protest], Some(vec!["flood".into()])).is_empty());
    }

    #[test]
    fn theme_vocab_and_theme_filtered_queries() {
        let store = open_mem();
        let mut flood = sample_event(40, EventKind::NewsAttention, 1, 700);
        flood.themes = vec!["flood".into()];
        let events = vec![
            sample_event(41, EventKind::Protest, 1, 700), // themes: protest, labor
            sample_event(42, EventKind::Protest, 8, 700),
            flood,
        ];
        store.ingest(events, vec![]).wait().unwrap();

        // Vocabulary comes from the data, most-used first.
        let vocab = store.theme_vocab().wait().unwrap();
        assert_eq!(
            vocab,
            vec![
                ("labor".into(), 2),
                ("protest".into(), 2),
                ("flood".into(), 1)
            ]
        );

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);

        // Theme-filtered buckets: only the flood record's bucket remains,
        // with counts recomputed over the filtered set.
        let buckets = store
            .query_buckets(window, Some(vec!["flood".into()]))
            .wait()
            .unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].attention_count, 1);
        assert_eq!(buckets[0].event_count, 0);

        // Theme-filtered points: both protest events match "labor".
        let points = store
            .query_points(window, None, Some(vec!["labor".into()]), 0.0, false, true)
            .wait()
            .unwrap();
        assert_eq!(points.len(), 2);
        assert!(points.iter().all(|p| p.kind == EventKind::Protest));
    }

    #[test]
    fn timeline_histogram_aggregates_by_bucket_and_kind_over_the_full_extent() {
        let store = open_mem();
        // Hours 1 and 5 share bucket 00–06; hour 7 falls in bucket 06–12.
        let events = vec![
            sample_event(60, EventKind::NewsAttention, 1, 100),
            sample_event(61, EventKind::Protest, 5, 200), // different cell, same bucket
            sample_event(62, EventKind::NewsAttention, 7, 100),
            sample_event(63, EventKind::Conflict, 7, 300),
        ];
        store.ingest(events, vec![]).wait().unwrap();

        let mut rows = store.timeline_histogram().wait().unwrap();
        rows.sort_by_key(|r| (r.bucket_start, r.kind.as_str()));

        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        // Each bucket holds two distinct kinds, so they group separately even
        // though the second bucket's two events share a bucket_start.
        let want = [
            (day, EventKind::NewsAttention, 1),
            (day, EventKind::Protest, 1),
            (day + BUCKET_SECS, EventKind::Conflict, 1),
            (day + BUCKET_SECS, EventKind::NewsAttention, 1),
        ];
        assert_eq!(rows.len(), want.len());
        for (row, &(bucket_start, kind, count)) in rows.iter().zip(&want) {
            assert_eq!(
                (row.bucket_start, row.kind, row.count),
                (bucket_start, kind, count)
            );
        }
    }

    /// The attention/event separation is a hard project rule, so it is
    /// enforced in the ledger's SQL rather than trusted to the caller.
    #[test]
    fn region_events_ledger_never_returns_attention_rows() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let mut acled = sample_event(70, EventKind::Conflict, 4, 100);
        acled.source = SourceId::Acled;
        acled.headline = Some("Armed clash".into()); // structural label only
        acled.severity = Some(0.4);
        store
            .ingest(
                vec![
                    sample_event(71, EventKind::NewsAttention, 1, 100),
                    sample_event(72, EventKind::NewsAttention, 2, 100),
                    sample_event(73, EventKind::Protest, 3, 100),
                    acled,
                    sample_event(74, EventKind::Conflict, 5, 200), // other cell
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let page = store
            .region_events(100_u64, (day, day + 86_400), 0, 50)
            .wait()
            .unwrap();
        assert_eq!(page.total, 2, "only the cell's discrete events count");
        assert!(
            page.rows
                .iter()
                .all(|r| r.kind.family() == SignalFamily::RecordedEvent)
        );
        // Newest first.
        assert_eq!(page.rows[0].kind, EventKind::Conflict);
        assert_eq!(page.rows[0].headline.as_deref(), Some("Armed clash"));
        assert_eq!(page.rows[0].source, SourceId::Acled);
        assert_eq!(page.rows[0].severity, Some(0.4));
        assert_eq!(page.rows[1].kind, EventKind::Protest);
    }

    #[test]
    fn region_events_paginates_without_repeating_or_skipping_rows() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        // All five share one timestamp, so ordering rests entirely on the
        // `id` tiebreak — exactly the case a naive ORDER BY would page wrong.
        let events: Vec<GeoTemporalEvent> = (0..5)
            .map(|i| sample_event(80 + i, EventKind::Protest, 4, 100))
            .collect();
        store.ingest(events, vec![]).wait().unwrap();

        let window = (day, day + 86_400);
        let mut seen = Vec::new();
        for offset in [0usize, 2, 4] {
            let page = store
                .region_events(100_u64, window, offset, 2)
                .wait()
                .unwrap();
            assert_eq!(page.total, 5);
            assert_eq!(page.offset, offset);
            seen.extend(page.rows.iter().map(|r| r.id));
        }
        assert_eq!(seen.len(), 5, "last page is short, not padded");
        let unique: HashSet<u64> = seen.iter().copied().collect();
        assert_eq!(unique.len(), 5, "a row appeared on two pages");

        // Past the end is empty, not an error.
        let past = store.region_events(100_u64, window, 99, 2).wait().unwrap();
        assert!(past.rows.is_empty());
        assert_eq!(past.total, 5);
    }

    #[test]
    fn region_history_returns_the_cells_own_buckets_within_the_trailing_window() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        store
            .ingest(
                vec![
                    sample_event(90, EventKind::NewsAttention, 1, 100),
                    sample_event(91, EventKind::Protest, 2, 100), // same bucket
                    sample_event(92, EventKind::Conflict, 8, 100), // next bucket
                    sample_event(93, EventKind::Conflict, 8, 200), // other cell
                ],
                vec![],
            )
            .wait()
            .unwrap();

        let hist = store.region_history(100, day + 86_400).wait().unwrap();
        assert_eq!(hist.len(), 2, "cell 200's bucket must not leak in");
        assert_eq!(hist[0].bucket_start, day);
        assert_eq!(hist[0].attention_count, 1);
        assert_eq!(hist[0].event_count, 1);
        assert_eq!(hist[0].records(), 2);
        assert!(hist[0].spike_cold_start, "one day of history is cold start");
        assert_eq!(hist[1].bucket_start, day + BUCKET_SECS);
        assert_eq!(hist[1].records(), 1);

        // A window that ends before the data holds nothing, rather than
        // silently falling back to "all history".
        let older = i64::from(analytics::weights::BASELINE_WINDOW_DAYS) * 86_400 + 86_400;
        assert!(
            store
                .region_history(100, day - older)
                .wait()
                .unwrap()
                .is_empty()
        );
    }

    /// Theme-filtered events for the memo tests: two days, three cells, a mix
    /// of theme sets (one with a LIKE wildcard character in it).
    fn themed_events(first_seq: u32) -> Vec<GeoTemporalEvent> {
        let theme_sets: [&[&str]; 4] = [
            &["protest", "labor"],
            &["flood"],
            &["civil_unrest", "protest"],
            &["labor"],
        ];
        let mut out = Vec::new();
        for i in 0..24u32 {
            let seq = first_seq + i;
            let mut e = sample_event(seq, EventKind::Protest, i % 24, 600 + u64::from(i % 3));
            if i >= 12 {
                e.ts_utc += chrono::Duration::days(1);
                e.ingested_at = e.ts_utc;
            }
            e.themes = theme_sets[(i % 4) as usize]
                .iter()
                .map(|t| (*t).to_owned())
                .collect();
            out.push(e);
        }
        out
    }

    /// The pre-memo implementation: full-table read, Rust-side filter, score,
    /// trim. The memoized path must agree with it exactly.
    fn theme_buckets_reference(
        conn: &Connection,
        window: EpochWindow,
        themes: &[String],
    ) -> Vec<RegionBucket> {
        let mut events = read_score_events_since(conn, None).unwrap();
        events.retain(|ev| ev.themes.iter().any(|t| themes.contains(t)));
        let from = bucket_start_epoch(window.0);
        let mut buckets = analytics::score_buckets(&events).buckets;
        buckets.retain(|b| b.bucket_start >= from && b.bucket_start < window.1);
        buckets
    }

    #[test]
    fn theme_buckets_are_memoized_per_theme_set_and_generation() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        do_ingest(&conn, &themed_events(0), &[], None).unwrap();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let windows = [(day, day + 43_200), (day + 43_200, day + 2 * 86_400)];
        let rescores = || THEME_RESCORES.with(std::cell::Cell::get);
        let mut cache = None;
        let mut generation = 0u64;

        let themes = vec!["protest".to_owned(), "civil_unrest".to_owned()];
        let start = rescores();
        for window in windows {
            let got =
                do_query_buckets(&conn, &mut cache, generation, window, Some(&themes)).unwrap();
            assert!(!got.is_empty());
            assert_eq!(got, theme_buckets_reference(&conn, window, &themes));
        }
        // Same set in another order (and with a duplicate) is the same key.
        let reordered = vec![
            "civil_unrest".to_owned(),
            "protest".to_owned(),
            "protest".to_owned(),
        ];
        do_query_buckets(&conn, &mut cache, generation, windows[0], Some(&reordered)).unwrap();
        assert_eq!(
            rescores() - start,
            1,
            "two windows, one theme set: one read"
        );

        // The wildcard character in a theme is matched literally, and a
        // different theme set recomputes.
        let unrest = vec!["civil_unrest".to_owned()];
        let got =
            do_query_buckets(&conn, &mut cache, generation, windows[1], Some(&unrest)).unwrap();
        assert_eq!(got, theme_buckets_reference(&conn, windows[1], &unrest));
        assert!(!got.is_empty());
        assert_eq!(rescores() - start, 2);

        // New rows bump the generation; the next query rereads and sees them.
        do_ingest(&conn, &themed_events(100), &[], None).unwrap();
        generation += 1;
        for window in windows {
            let got =
                do_query_buckets(&conn, &mut cache, generation, window, Some(&unrest)).unwrap();
            assert_eq!(got, theme_buckets_reference(&conn, window, &unrest));
        }
        assert_eq!(rescores() - start, 3, "one reread after the ingest");

        // No theme filter never touches the memo's read path.
        do_query_buckets(&conn, &mut cache, generation, windows[0], None).unwrap();
        assert_eq!(rescores() - start, 3);
    }

    #[test]
    fn theme_buckets_follow_ingest_and_purge_through_the_actor() {
        let store = open_mem();
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 2 * 86_400);
        let flood = || Some(vec!["flood".to_owned()]);
        let count = |b: &[RegionBucket]| b.iter().map(|b| b.event_count).sum::<u32>();

        store.ingest(themed_events(0), vec![]).wait().unwrap();
        let before = store.query_buckets(window, flood()).wait().unwrap();
        // A no-op tick keeps the memo and the answer.
        store.ingest(vec![], vec![]).wait().unwrap();
        assert_eq!(store.query_buckets(window, flood()).wait().unwrap(), before);

        // An ingest that inserts rows must invalidate it.
        store.ingest(themed_events(100), vec![]).wait().unwrap();
        let after = store.query_buckets(window, flood()).wait().unwrap();
        assert_eq!(count(&after), 2 * count(&before), "{before:?} vs {after:?}");

        // So must a purge that deletes rows.
        assert!(store.purge_source(SourceId::Fixtures).wait().unwrap() > 0);
        assert!(
            store
                .query_buckets(window, flood())
                .wait()
                .unwrap()
                .is_empty()
        );
    }

    /// Mark a sample event as science & tech news.
    fn science(mut e: GeoTemporalEvent) -> GeoTemporalEvent {
        e.themes.push(core_types::SCIENCE_TECH_TOPIC.into());
        e.headline = Some(format!("[synthetic] science {}", e.source_event_id));
        e.outlet_domains = vec!["space.example".into()];
        e
    }

    #[test]
    fn science_predicates_match_the_stored_json() {
        let json = serde_json::to_string(core_types::SCIENCE_TECH_TOPIC).unwrap();
        assert_eq!(NOT_SCIENCE_TECH, format!("NOT contains(themes, '{json}')"));
        assert_eq!(IS_SCIENCE_TECH, format!("contains(themes, '{json}')"));
    }

    /// Science & tech rows reach the map only as their own markers and the
    /// drill-down only as their own headline group: every aggregate reads
    /// as if they were not stored (CLAUDE.md rule 1).
    #[test]
    fn science_tech_rows_stay_out_of_every_aggregate() {
        let day = Utc
            .with_ymd_and_hms(2026, 6, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let window = (day, day + 86_400);
        let civic = vec![
            sample_event(1, EventKind::NewsAttention, 2, 400),
            sample_event(2, EventKind::Protest, 3, 400),
        ];
        let sci = vec![
            science(sample_event(3, EventKind::NewsAttention, 2, 400)),
            science(sample_event(4, EventKind::NewsAttention, 4, 400)),
            science(sample_event(5, EventKind::Other, 5, 400)),
        ];
        let both = open_mem();
        both.ingest(civic.iter().chain(&sci).cloned().collect(), vec![])
            .wait()
            .unwrap();
        let civic_only = open_mem();
        civic_only.ingest(civic.clone(), vec![]).wait().unwrap();

        // Heat, spikes and family tables: identical to the civic-only store.
        let buckets = |s: &StorageHandle| s.query_buckets(window, None).wait().unwrap();
        assert_eq!(buckets(&both), buckets(&civic_only));
        let themed = |s: &StorageHandle| {
            s.query_buckets(window, Some(vec!["labor".into()]))
                .wait()
                .unwrap()
        };
        assert_eq!(themed(&both), themed(&civic_only));
        let hist = |s: &StorageHandle| {
            s.timeline_histogram()
                .wait()
                .unwrap()
                .iter()
                .map(|p| (p.bucket_start, p.family, p.kind, p.count))
                .collect::<Vec<_>>()
        };
        assert_eq!(hist(&both), hist(&civic_only));
        let place = PlaceScope::Cell(400);
        let brief = |s: &StorageHandle| s.place_briefing(place.clone(), window).wait().unwrap();
        assert_eq!(brief(&both), brief(&civic_only));
        let fam = |s: &StorageHandle| s.family_history(place.clone(), day + 86_400).wait().unwrap();
        assert_eq!(fam(&both), fam(&civic_only));
        let ledger = |s: &StorageHandle| s.region_events(400u64, window, 0, 50).wait().unwrap().total;
        assert_eq!(ledger(&both), ledger(&civic_only));
        let key = daily_digest::DayKey::parse(DIGEST_DAY).unwrap();
        let facts = |s: &StorageHandle| daily_digest::render_facts(&s.digest_facts(key).wait().unwrap());
        assert_eq!(facts(&both), facts(&civic_only));
        let days = |s: &StorageHandle| {
            s.digest_days(10)
                .wait()
                .unwrap()
                .iter()
                .map(|d| (d.attention_records, d.event_records))
                .collect::<Vec<_>>()
        };
        assert_eq!(days(&both), days(&civic_only));

        // The drill-down: civic totals unchanged, science in its own group.
        let detail = both.region_detail(400u64, window).wait().unwrap();
        let plain = civic_only.region_detail(400u64, window).wait().unwrap();
        assert_eq!(detail.counts_by_kind, plain.counts_by_kind);
        assert_eq!(detail.total_articles, plain.total_articles);
        assert_eq!(detail.distinct_outlets, plain.distinct_outlets);
        assert_eq!(detail.top_themes, plain.top_themes);
        assert!(!detail.truncated);
        let sci_heads: Vec<_> = detail.headlines.iter().filter(|h| h.science_tech).collect();
        assert_eq!(sci_heads.len(), 3);
        assert_eq!(
            detail.headlines.iter().filter(|h| !h.science_tech).count(),
            plain.headlines.len()
        );

        // Markers: science answers to its own toggle, whatever the kinds.
        let points = |kinds: Option<Vec<EventKind>>, science: bool| {
            both.query_points(window, kinds, None, 0.0, false, science)
                .wait()
                .unwrap()
        };
        let on = points(Some(vec![EventKind::Protest]), true);
        assert_eq!(on.iter().filter(|p| p.science_tech).count(), 3);
        assert_eq!(on.iter().filter(|p| !p.science_tech).count(), 1);
        assert!(points(Some(vec![EventKind::NewsAttention]), false).iter().all(|p| !p.science_tech));
        assert_eq!(points(Some(vec![EventKind::NewsAttention]), false).len(), 1);
        assert_eq!(points(Some(vec![]), true).len(), 3);
        assert!(points(Some(vec![]), false).is_empty());
        assert_eq!(points(None, true).len(), 5);
    }
}
