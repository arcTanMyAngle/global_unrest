//! UCDP GED source adapter (M10). Live, token-gated ingestion of discrete
//! georeferenced conflict events — the desktop's geocoded armed-conflict
//! record (ongoing civil wars such as Myanmar's, the Sahel, the Great Lakes;
//! docs/ROADMAP.md § M10). Recent months come from UCDP's monthly candidate
//! releases, older ones from the annual release ([`version_slices`]).
//!
//! Access requires a personal access token (free, by email request to the
//! UCDP maintainer; 5,000 requests/day) and is **feature-gated behind
//! `live`** — the network path compiles out by default. The token travels
//! in the `x-ucdp-access-token` header; data comes from the paged
//! `gedevents` endpoint as GeoJSON features (see [`live::UcdpSource`]).
//!
//! Permitted use (docs/SAFETY_AND_PRIVACY.md): the dataset is openly
//! licensed for research reuse with attribution, so unlike ACLED its rows
//! are `row_level_permitted` in `daily-digest`. Normalization still keeps
//! only structural metadata — no free-text narrative field exists in the
//! API, and none is invented.
//!
//! [`normalize_event`] is pure and always compiled, so golden tests run
//! offline with no feature flags; only the `live` module touches the network.

pub mod iso3;

#[cfg(feature = "live")]
mod live;
#[cfg(feature = "live")]
pub use live::UcdpSource;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use core_types::{
    EventKind, GeoTemporalEvent, H3_RESOLUTION, LocationPrecision, LocationRole, NormalizeError,
    SignalFamily, SourceId, event_id,
};
use serde_json::Value;

/// The production GED events endpoint **without** a version segment; the
/// live adapter appends one per date slice (see [`version_for_month`]).
/// [`live::UcdpSource::with_read_url`] overrides this base so tests can point
/// at a local server.
pub const GED_BASE: &str = "https://ucdpapi.pcr.uu.se/api/gedevents";

/// The newest **annual** GED release and the last calendar year it covers.
/// The annual release is final data but lags a full year: `26.1` ends on
/// 2025-12-31. Anything later lives only in the monthly *candidate* releases
/// (docs/ENGINEERING_NOTES.md, "UCDP annual vs candidate"). Bump both when
/// UCDP publishes the next annual (mid-year, e.g. `27.1` covering 2026).
pub const ANNUAL_VERSION: &str = "26.1";
/// Last calendar year [`ANNUAL_VERSION`] covers.
pub const ANNUAL_THROUGH_YEAR: i32 = 2025;

/// Rows requested per page (the documented API cap).
pub const PAGE_LIMIT: u32 = 1000;

/// Upper bound on pages read per version slice, so a mis-sized window or a
/// misbehaving `TotalCount` cannot turn one poll into a request storm
/// (20 × 1,000 rows is far beyond any month of worldwide GED events).
pub const MAX_PAGES: u32 = 20;

/// The GED version that holds events for one calendar month: the annual
/// release for months it covers, otherwise that month's candidate release
/// `YY.0.M` (e.g. October 2026 → `26.0.10`). A candidate is published a few
/// weeks after its month ends, so the newest month's version may not exist
/// yet — the live adapter treats that as "nothing published", not an error.
pub fn version_for_month(year: i32, month: u32) -> String {
    if year <= ANNUAL_THROUGH_YEAR {
        ANNUAL_VERSION.to_owned()
    } else {
        format!("{}.0.{}", year.rem_euclid(100), month)
    }
}

/// One request slice: a GED version and the inclusive date range read from
/// it. Pure so the slicing is testable without the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSlice {
    /// Version path segment, e.g. `26.1` or `26.0.10`.
    pub version: String,
    /// First covered day (inclusive).
    pub start: NaiveDate,
    /// Last covered day (inclusive).
    pub end: NaiveDate,
    /// True for the annual release, whose absence is a real error; false for
    /// a candidate, which may simply not be published yet.
    pub annual: bool,
}

/// Split an inclusive day range into version slices: one slice for the part
/// the annual release covers, then one per calendar month after it, each
/// clipped to the range.
pub fn version_slices(start: NaiveDate, end: NaiveDate) -> Vec<VersionSlice> {
    use chrono::Datelike;
    let mut out = Vec::new();
    if end < start {
        return out;
    }
    let annual_end = NaiveDate::from_ymd_opt(ANNUAL_THROUGH_YEAR, 12, 31).expect("valid date");
    if start <= annual_end {
        out.push(VersionSlice {
            version: ANNUAL_VERSION.to_owned(),
            start,
            end: end.min(annual_end),
            annual: true,
        });
    }
    let mut cursor = start.max(annual_end + chrono::Duration::days(1));
    while cursor <= end {
        let (y, m) = (cursor.year(), cursor.month());
        let next_month = if m == 12 {
            NaiveDate::from_ymd_opt(y + 1, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(y, m + 1, 1)
        }
        .expect("valid date");
        let slice_end = end.min(next_month - chrono::Duration::days(1));
        out.push(VersionSlice {
            version: version_for_month(y, m),
            start: cursor,
            end: slice_end,
            annual: false,
        });
        cursor = next_month;
    }
    out
}

/// Normalize one UCDP GED event (one GeoJSON feature's `properties` object)
/// → one discrete event.
///
/// Field reference (GED 26.x API): `id` (stable numeric id), `date_start`
/// (`YYYY-MM-DD HH:MM:SS`; `date_prec` says how real that date is, but every
/// event lands at 12:00 UTC, the same date-granular convention as ACLED),
/// `latitude`/`longitude` + `where_prec` (1–3 = city-or-finer, 4 = admin
/// capital, 5 = admin1 centroid, 6–7 = country or coarser),
/// `type_of_violence` (1 = state-based, 2 = non-state, 3 = one-sided),
/// `best` (best fatality estimate), `deaths_a`/`deaths_b`/
/// `deaths_civilians`, `adm_1`, and the numeric `gwid` (Gleditsch–Ward
/// country code) preferred over the free-text `country` name.
pub fn normalize_event(v: &Value) -> Result<GeoTemporalEvent, NormalizeError> {
    let source_event_id = req_str(v, "id")?.to_owned();
    let ts_utc = parse_event_date(req_str(v, "date_start")?)?;

    let lat = req_f64(v, "latitude")?;
    let lon = req_f64(v, "longitude")?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err(NormalizeError::InvalidCoordinates { lat, lon });
    }
    let h3_cell = geo_utils::cell_for_latlon(lat, lon, H3_RESOLUTION).map_err(|e| {
        NormalizeError::InvalidValue {
            field: "latitude/longitude",
            detail: format!("h3 assignment failed: {e}"),
        }
    })?;

    // `where_prec` is a *location* precision code, not a quality flag, and
    // the point-vs-region rendering contract keys off it (product rule 3):
    // only 1–4 have coordinates someone actually located; 5–6 are centroids
    // and must shade a region instead. 7 ("event in international waters or
    // airspace") has no region to shade either — the row is kept with the
    // coarsest bucket, same as a country record, never rendered as a point.
    let (location_precision, location_confidence) = match req_u64_lenient(v, "where_prec")? {
        1..=3 => (LocationPrecision::City, 0.9),
        4 => (LocationPrecision::Admin1, 0.65),
        5..=7 => (LocationPrecision::Country, 0.4),
        other => {
            return Err(NormalizeError::InvalidValue {
                field: "where_prec",
                detail: format!("{other} (expected 1..=7)"),
            });
        }
    };

    // UCDP's three types are all organized violence, so they all map onto
    // `EventKind::Conflict`; the type survives as a theme slug instead.
    let kind = EventKind::Conflict;
    let type_slug = match req_u64_lenient(v, "type_of_violence")? {
        1 => "state_based",
        2 => "non_state",
        3 => "one_sided",
        other => {
            return Err(NormalizeError::InvalidValue {
                field: "type_of_violence",
                detail: format!("{other} (expected 1..=3)"),
            });
        }
    };

    // Gleditsch–Ward numeric id → ISO alpha-3. Entries with no ISO 3166-1
    // equivalent resolve to `None` — the caller keeps the row's authoritative
    // lat/lon and leaves `country_iso` empty rather than guessing, the same
    // policy as the ACLED numeric-iso path.
    let country_iso = match v.get("gwid").and_then(u64_lenient) {
        Some(n) if n <= u64::from(u16::MAX) => iso3::alpha3(n as u16).unwrap_or("").to_owned(),
        _ => String::new(),
    };

    let mut themes = vec!["ucdp".to_owned(), type_slug.to_owned()];

    // `best` is the best estimate of total fatalities (the sum UCDP itself
    // derives from the side/civilian columns). Same transparent mapping as
    // ACLED: 25+ fatalities saturates severity.
    let fatalities = v.get("best").and_then(u64_lenient).unwrap_or(0);
    let severity = ((fatalities as f32) * 0.04).min(1.0);

    // Structural label only: the violence type plus admin1 when present
    // ("Non-state conflict, Ituri") — never a narrative (there is none in the
    // API), so `headline` carries the type phrase the kind alone loses.
    let type_label = match type_slug {
        "state_based" => "State-based conflict",
        "non_state" => "Non-state conflict",
        _ => "One-sided violence",
    };
    let admin1 = v
        .get("adm_1")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let headline = match &admin1 {
        Some(a) => format!("{type_label}, {a}"),
        None => type_label.to_owned(),
    };

    let deaths_a = v.get("deaths_a").and_then(u64_lenient).unwrap_or(0);
    let deaths_b = v.get("deaths_b").and_then(u64_lenient).unwrap_or(0);
    let deaths_civ = v.get("deaths_civilians").and_then(u64_lenient).unwrap_or(0);
    if deaths_a > 0 || deaths_b > 0 || deaths_civ > 0 {
        themes.push("fatalities_reported".to_owned());
    }

    let ev = GeoTemporalEvent {
        id: event_id(SourceId::Ucdp, &source_event_id),
        source: SourceId::Ucdp,
        source_event_id,
        family: SignalFamily::RecordedEvent,
        kind,
        themes,
        ts_utc,
        ingested_at: Utc::now(),
        lat,
        lon,
        location_role: LocationRole::EventSite,
        location_precision,
        location_confidence,
        country_iso,
        admin1,
        h3_cell,
        // GED is one curated event record — there is no corroborating-report
        // count, so the record is its own unit (docs/SIGNAL_MODEL.md on
        // family-relative volume).
        volume_count: 1,
        distinct_source_count: 1,
        severity: Some(severity),
        headline: Some(headline),
        outlet_domains: Vec::new(),
        urls: Vec::new(),
    };
    ev.validate()?;
    Ok(ev)
}

/// UCDP serializes `date_start` as `YYYY-MM-DD HH:MM:SS` (a bare date also
/// parses); events land at 12:00 UTC, the same convention as ACLED — GED
/// dates are day-granular at best, and the `HH:MM:SS` is a padding artifact
/// of the serialization, not an observed time of day.
fn parse_event_date(date: &str) -> Result<DateTime<Utc>, NormalizeError> {
    let day = date.split(' ').next().unwrap_or(date);
    let d =
        NaiveDate::parse_from_str(day, "%Y-%m-%d").map_err(|e| NormalizeError::InvalidValue {
            field: "date_start",
            detail: format!("`{date}`: {e}"),
        })?;
    let noon = NaiveTime::from_hms_opt(12, 0, 0).expect("valid constant time");
    Ok(Utc.from_utc_datetime(&d.and_time(noon)))
}

fn req_str<'v>(v: &'v Value, field: &'static str) -> Result<&'v str, NormalizeError> {
    v.get(field)
        .and_then(Value::as_str)
        .ok_or(NormalizeError::MissingField(field))
}

/// UCDP serializes most numbers as strings; accept either representation.
fn f64_lenient(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn u64_lenient(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn req_f64(v: &Value, field: &'static str) -> Result<f64, NormalizeError> {
    v.get(field)
        .and_then(f64_lenient)
        .ok_or(NormalizeError::MissingField(field))
}

fn req_u64_lenient(v: &Value, field: &'static str) -> Result<u64, NormalizeError> {
    v.get(field)
        .and_then(u64_lenient)
        .ok_or(NormalizeError::MissingField(field))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A real-shaped UCDP GED feature's `properties` object (string-typed
    /// values, as the API serializes). Content is synthetic.
    fn sample_row() -> Value {
        // Built as a Map rather than one `json!` literal — the macro's
        // recursion limit bottoms out on a row this wide.
        let fields: [(&str, &str); 32] = [
            ("id", "230814"),
            ("relid", "COD-2026-03-001"),
            ("year", "2026"),
            ("active_year", "true"),
            ("code_status", "Clear"),
            ("type_of_violence", "1"),
            ("source_article", "https://example.test/synthetic"),
            ("source_office", "Example Bureau"),
            ("source_date", "2026-03-12"),
            ("source_headline", "[synthetic] Fighting in Ituri"),
            ("source_original", "Example Wire"),
            ("date_prec", "1"),
            ("date_start", "2026-03-10 00:00:00"),
            ("date_end", "2026-03-10 00:00:00"),
            ("where_prec", "1"),
            ("where_coordinates", "Bunia, Ituri"),
            (
                "where_description",
                "[synthetic description that is never stored]",
            ),
            ("adm_1", "Ituri"),
            ("adm_2", "Djugu"),
            ("latitude", "1.5594"),
            ("longitude", "30.2522"),
            ("geom_wkt", "POINT (30.2522 1.5594)"),
            ("priogrid_gid", "199343"),
            ("country", "DR Congo (Zaire)"),
            ("country_id", "490"),
            ("region", "Africa"),
            ("side_a", "Government of DR Congo"),
            ("side_b", "CODECO"),
            ("dyad_name", "Government of DR Congo - CODECO"),
            ("conflict_new_id", "328"),
            ("gwid", "490"),
            ("best", "8"),
        ];
        let mut map = serde_json::Map::new();
        for (k, v) in fields {
            map.insert(k.to_owned(), json!(v));
        }
        // The numeric columns the themes/severity logic reads.
        for (k, v) in [
            ("deaths_a", "2"),
            ("deaths_b", "5"),
            ("deaths_civilians", "0"),
            ("deaths_unknown", "1"),
            ("high", "11"),
            ("low", "6"),
        ] {
            map.insert(k.to_owned(), json!(v));
        }
        Value::Object(map)
    }

    #[test]
    fn golden_state_based_row() {
        let e = normalize_event(&sample_row()).unwrap();
        assert_eq!(e.id, event_id(SourceId::Ucdp, "230814"));
        assert_eq!(e.source, SourceId::Ucdp);
        assert_eq!(e.source_event_id, "230814");
        assert_eq!(e.family, SignalFamily::RecordedEvent);
        assert_eq!(e.kind, EventKind::Conflict);
        assert_eq!(
            e.ts_utc,
            Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap()
        );
        assert_eq!(e.location_role, LocationRole::EventSite);
        assert_eq!(e.location_precision, LocationPrecision::City);
        assert!((e.location_confidence - 0.9).abs() < 1e-6);
        assert_eq!(e.country_iso, "COD");
        assert_eq!(e.admin1.as_deref(), Some("Ituri"));
        assert_eq!(
            e.h3_cell,
            geo_utils::cell_for_latlon(1.5594, 30.2522, H3_RESOLUTION).unwrap()
        );
        // 8 fatalities × 0.04 = 0.32.
        assert!((e.severity.unwrap() - 0.32).abs() < 1e-6);
        assert_eq!(e.themes, vec!["ucdp", "state_based", "fatalities_reported"]);
        assert_eq!(e.headline.as_deref(), Some("State-based conflict, Ituri"));
        assert_eq!(e.volume_count, 1);
        assert_eq!(e.distinct_source_count, 1);
        assert!(e.outlet_domains.is_empty());
        assert!(e.urls.is_empty());
    }

    #[test]
    fn centroid_precision_shades_a_region_never_a_point() {
        for prec in ["5", "6", "7"] {
            let mut row = sample_row();
            row["where_prec"] = json!(prec);
            let e = normalize_event(&row).unwrap();
            assert_eq!(
                e.location_precision,
                LocationPrecision::Country,
                "where_prec {prec} must never render as a point"
            );
            assert!((e.location_confidence - 0.4).abs() < 1e-6);
        }
        let mut row = sample_row();
        row["where_prec"] = json!("4");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.location_precision, LocationPrecision::Admin1);
        assert!((e.location_confidence - 0.65).abs() < 1e-6);
    }

    #[test]
    fn out_of_range_where_prec_is_rejected() {
        let mut row = sample_row();
        row["where_prec"] = json!("9");
        assert!(normalize_event(&row).is_err());
    }

    #[test]
    fn violence_type_slug_survives_as_theme() {
        let mut row = sample_row();
        row["type_of_violence"] = json!("2");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.kind, EventKind::Conflict);
        assert!(e.themes.contains(&"non_state".to_owned()));
        assert_eq!(e.headline.as_deref(), Some("Non-state conflict, Ituri"));

        row["type_of_violence"] = json!("3");
        let e = normalize_event(&row).unwrap();
        assert!(e.themes.contains(&"one_sided".to_owned()));
        assert_eq!(e.headline.as_deref(), Some("One-sided violence, Ituri"));

        row["type_of_violence"] = json!("4");
        assert!(normalize_event(&row).is_err());
    }

    #[test]
    fn no_admin1_no_qualifier_in_headline() {
        let mut row = sample_row();
        row["adm_1"] = json!("");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.admin1, None);
        assert_eq!(e.headline.as_deref(), Some("State-based conflict"));
    }

    #[test]
    fn gwid_without_iso_keeps_coordinates_but_empty_country() {
        // A code absent from the table entirely (no Gleditsch–Ward 999): the
        // row is kept; country_iso stays empty rather than guessing (same
        // policy as the ACLED numeric-iso path).
        let mut row = sample_row();
        row["gwid"] = json!("999");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.country_iso, "");
        assert!(e.location_precision == LocationPrecision::City);
    }

    #[test]
    fn historical_gwid_maps_to_the_iso_heir() {
        // 265 = East Germany: a real Gleditsch–Ward code for an event before
        // 1990. ISO has no code for it; the successor state's code keeps the
        // region label rather than dropping the row (the
        // `iso3::historical_codes_resolve_to_their_iso_heir` test).
        let mut row = sample_row();
        row["gwid"] = json!("265");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.country_iso, "DEU");
    }

    #[test]
    fn missing_fields_are_errors() {
        for field in [
            "id",
            "date_start",
            "latitude",
            "longitude",
            "where_prec",
            "type_of_violence",
        ] {
            let mut row = sample_row();
            row.as_object_mut().unwrap().remove(field);
            assert!(
                normalize_event(&row).is_err(),
                "missing {field} must fail normalization"
            );
        }
    }

    #[test]
    fn zero_fatalities_score_zero_severity() {
        let mut row = sample_row();
        row["best"] = json!("0");
        row["deaths_a"] = json!("0");
        row["deaths_b"] = json!("0");
        row["deaths_civilians"] = json!("0");
        let e = normalize_event(&row).unwrap();
        assert_eq!(e.severity, Some(0.0));
        assert!(!e.themes.contains(&"fatalities_reported".to_owned()));
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn months_after_the_annual_use_their_candidate_release() {
        assert_eq!(version_for_month(2025, 7), ANNUAL_VERSION);
        assert_eq!(version_for_month(2026, 1), "26.0.1");
        assert_eq!(version_for_month(2026, 10), "26.0.10");
    }

    /// The bug this guards: reading only the annual release returned zero
    /// events for any window after its last covered year.
    #[test]
    fn a_window_spanning_the_annual_boundary_splits_by_month() {
        let s = version_slices(d(2025, 12, 20), d(2026, 2, 10));
        let got: Vec<_> = s
            .iter()
            .map(|v| (v.version.as_str(), v.start, v.end, v.annual))
            .collect();
        assert_eq!(
            got,
            vec![
                (ANNUAL_VERSION, d(2025, 12, 20), d(2025, 12, 31), true),
                ("26.0.1", d(2026, 1, 1), d(2026, 1, 31), false),
                ("26.0.2", d(2026, 2, 1), d(2026, 2, 10), false),
            ]
        );
    }

    #[test]
    fn a_recent_window_never_touches_the_annual() {
        let s = version_slices(d(2026, 8, 1), d(2026, 11, 28));
        assert_eq!(s.len(), 4);
        assert!(s.iter().all(|v| !v.annual));
        assert_eq!(s[3].version, "26.0.11");
        assert_eq!((s[3].start, s[3].end), (d(2026, 11, 1), d(2026, 11, 28)));
    }

    #[test]
    fn an_inverted_range_is_empty() {
        assert!(version_slices(d(2026, 3, 2), d(2026, 3, 1)).is_empty());
    }
}
