//! US city police-recorded crime counts.
//!
//! Four city open-data portals publish their police incident tables on
//! Socrata. Rather than download incidents, this source asks each portal to
//! count them: one SoQL query per city groups the table by day and by the
//! city's own offence category, so the response is a short list of
//! `(day, category, count)` rows. [`aggregate`] folds those categories into
//! four broad [`CrimeGroup`]s, drops the rows that are not crimes at all
//! (lost property, courtesy reports, missing persons, …), and
//! [`normalize_record`] turns each `(city, day, group)` total into one
//! city-level record at the city centre.
//!
//! What never reaches this process: an incident row, an address or block, a
//! victim or suspect attribute, or a narrative. The aggregation happens on
//! the portal, before the response is sent (docs/SAFETY_AND_PRIVACY.md).
//!
//! Counts are **police-recorded reports**, not a measure of how much crime
//! happened: reporting rates, recording practice, and category schemes
//! differ city to city, so a count compares a city with its own past, not
//! with another city. Portals keep adding late reports for days, and
//! storage keeps the first copy of a record, so only days at least
//! [`SETTLE_DAYS`] old are recorded (see [`settled_days`]).
//!
//! The catalog, classifier, and normalization are pure and always compiled;
//! only the `live` module touches the network.

#[cfg(feature = "live")]
mod live;
#[cfg(feature = "live")]
pub use live::CityCrimeSource;

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use core_types::{
    EventKind, GeoTemporalEvent, H3_RESOLUTION, LocationPrecision, LocationRole, NormalizeError,
    SignalFamily, SourceId, TimeWindow, event_id,
};
use serde_json::{Value, json};

/// Days a day's count is left to settle before it is recorded. Portals add
/// late-filed reports for days after the fact, and storage drops a re-ingest
/// of a record it already holds, so recording a day too early would freeze
/// an undercount.
pub const SETTLE_DAYS: i64 = 3;

/// How far back each poll asks. Wider than the poll interval so a failed
/// poll, or a portal that publishes in weekly batches, is caught up by the
/// next one; days already stored are dropped as duplicates.
pub const LOOKBACK_DAYS: i64 = 30;

/// Rows requested per city. A 30-day window is a few thousand
/// `(day, category)` rows at most; reaching this cap means a truncated
/// answer, which the live adapter logs rather than pages.
pub const ROW_LIMIT: u32 = 50_000;

/// How a portal stores its incident date, which decides the SoQL shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateMode {
    /// A real `floating_timestamp` column: group by `date_trunc_ymd(field)`
    /// and compare against `YYYY-MM-DDT00:00:00`.
    Timestamp,
    /// A text column holding `YYYY-MM-DD HH:MM:SS…` (Dallas). Socrata
    /// refuses `date_trunc_ymd` on text, so group by the field itself and
    /// compare lexically against `YYYY-MM-DD`, which orders the same way.
    Text,
}

/// One city in the catalog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct City {
    /// Stable key, used in record ids. Never change one: ids derive from it.
    pub key: &'static str,
    pub name: &'static str,
    /// Two-letter state code, stored as `admin1`.
    pub state: &'static str,
    /// Portal origin, e.g. `https://data.sf.gov`.
    pub origin: &'static str,
    /// Socrata dataset id (the `xxxx-xxxx` four-by-four).
    pub dataset: &'static str,
    /// The incident-date column to group and filter by.
    pub date_field: &'static str,
    pub date_mode: DateMode,
    /// The city's own offence-category column.
    pub category_field: &'static str,
    /// City-hall coordinates: where the city-wide count is drawn.
    pub lat: f64,
    pub lon: f64,
}

impl City {
    /// The resource path under the portal origin.
    pub fn resource_path(&self) -> String {
        format!("/resource/{}.json", self.dataset)
    }
}

/// The cities queried, each verified live against its portal (2026-11-28).
/// Adding one needs a licence check first: see the review checklist in
/// docs/SAFETY_AND_PRIVACY.md and the pending list in docs/ROADMAP.md.
pub const CITIES: [City; 4] = [
    City {
        key: "san_francisco",
        name: "San Francisco",
        state: "CA",
        origin: "https://data.sf.gov",
        dataset: "wg3w-h783",
        date_field: "incident_datetime",
        date_mode: DateMode::Timestamp,
        category_field: "incident_category",
        lat: 37.7793,
        lon: -122.4193,
    },
    City {
        key: "seattle",
        name: "Seattle",
        state: "WA",
        origin: "https://data.seattle.gov",
        dataset: "tazs-3rd5",
        date_field: "offense_date",
        date_mode: DateMode::Timestamp,
        category_field: "offense_category",
        lat: 47.6038,
        lon: -122.3301,
    },
    City {
        key: "austin",
        name: "Austin",
        state: "TX",
        origin: "https://data.austintexas.gov",
        dataset: "fdj4-gpfu",
        date_field: "occ_date",
        date_mode: DateMode::Timestamp,
        category_field: "crime_type",
        lat: 30.2650,
        lon: -97.7467,
    },
    City {
        key: "dallas",
        name: "Dallas",
        state: "TX",
        origin: "https://www.dallasopendata.com",
        dataset: "qv6i-rri7",
        date_field: "date1",
        date_mode: DateMode::Text,
        category_field: "nibrs_crime_category",
        lat: 32.7763,
        lon: -96.7969,
    },
];

/// Look a city up by its key.
pub fn city(key: &str) -> Option<&'static City> {
    CITIES.iter().find(|c| c.key == key)
}

/// The broad group a city's offence category folds into. Cities use
/// different schemes (Seattle publishes three buckets, Austin hundreds of
/// offence codes), so only these four are comparable at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrimeGroup {
    Violent,
    Property,
    Drugs,
    Other,
}

impl CrimeGroup {
    pub const ALL: [CrimeGroup; 4] = [
        CrimeGroup::Violent,
        CrimeGroup::Property,
        CrimeGroup::Drugs,
        CrimeGroup::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CrimeGroup::Violent => "violent",
            CrimeGroup::Property => "property",
            CrimeGroup::Drugs => "drugs",
            CrimeGroup::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.as_str() == s)
    }

    /// Plain-language name, as used in the record headline.
    pub fn label(self) -> &'static str {
        match self {
            CrimeGroup::Violent => "violent crime",
            CrimeGroup::Property => "property crime",
            CrimeGroup::Drugs => "drug offence",
            CrimeGroup::Other => "other offence",
        }
    }
}

/// Report types that are not a crime: service calls, administrative closes,
/// welfare matters. Checked first, so "LOST PROPERTY" never counts as
/// property crime.
const NOT_CRIME: &[&str] = &[
    "NON-CRIMINAL",
    "NON CRIMINAL",
    "LOST PROPERTY",
    "FOUND PROPERTY",
    "RECOVERED VEHICLE",
    "CASE CLOSURE",
    "COURTESY REPORT",
    "MISSING PERSON",
    "SUSPICIOUS",
    "VEHICLE IMPOUNDED",
    "VEHICLE MISPLACED",
    "FIRE REPORT",
    "TRAFFIC COLLISION",
    "WARRANT",
    "SUICIDE",
    "MISCELLANEOUS INVESTIGATION",
    "CIVIL SIDEWALKS",
];

const DRUGS: &[&str] = &["DRUG", "NARCOTIC", "CONTROLLED SUB", "MARIJUANA"];

const VIOLENT: &[&str] = &[
    "VIOLENT",
    "ASSAULT",
    "ASLT",
    "HOMICIDE",
    "MURDER",
    "MANSLAUGHTER",
    "ROBBERY",
    "RAPE",
    "SEX OFFENSE",
    "SEXUAL",
    "KIDNAP",
    "TRAFFICKING",
];

const PROPERTY: &[&str] = &[
    "PROPERTY",
    "BURGLARY",
    "THEFT",
    "LARCENY",
    "VANDALISM",
    "ARSON",
    "STOLEN",
    "FRAUD",
    "EMBEZZ",
    "FORGERY",
    "COUNTERFEIT",
    "SHOPLIFT",
    "MISCHIEF",
];

/// Fold one city category into a [`CrimeGroup`]; `None` when the category
/// is not a crime. A missing category counts as [`CrimeGroup::Other`]: the
/// row is still a recorded offence, just an unlabelled one.
///
/// Keyword order matters and is tested: not-a-crime first, then drugs, then
/// violent ("NONVIOLENT" excepted), then property, then other.
pub fn classify(category: Option<&str>) -> Option<CrimeGroup> {
    let Some(raw) = category else {
        return Some(CrimeGroup::Other);
    };
    let c = raw.trim().to_ascii_uppercase();
    let has = |words: &[&str]| words.iter().any(|w| c.contains(w));
    if has(NOT_CRIME) {
        return None;
    }
    if has(DRUGS) {
        return Some(CrimeGroup::Drugs);
    }
    if has(VIOLENT) && !c.contains("NONVIOLENT") && !c.contains("NON-VIOLENT") {
        return Some(CrimeGroup::Violent);
    }
    if has(PROPERTY) {
        return Some(CrimeGroup::Property);
    }
    Some(CrimeGroup::Other)
}

/// The settled days a window covers, as a half-open `[first, end)` pair of
/// dates, or `None` when nothing in it is old enough yet. The window's end
/// is pulled back to `now - SETTLE_DAYS` (see [`SETTLE_DAYS`]).
pub fn settled_days(window: TimeWindow, now: DateTime<Utc>) -> Option<(NaiveDate, NaiveDate)> {
    let first = window.start.date_naive();
    let cutoff = (now - Duration::days(SETTLE_DAYS)).date_naive();
    // A window ending exactly at midnight covers none of that day.
    let window_end = if window.end.time() == NaiveTime::MIN {
        window.end.date_naive()
    } else {
        window.end.date_naive() + Duration::days(1)
    };
    let end = window_end.min(cutoff);
    (first < end).then_some((first, end))
}

/// The SoQL parameters for one city and day range — pure, so the query
/// shape is tested without a network. Only counts come back: `$select`
/// names the day, the category, and `count(*)`, nothing else.
pub fn soql_params(city: &City, first: NaiveDate, end: NaiveDate) -> Vec<(&'static str, String)> {
    let (day_expr, lo, hi) = match city.date_mode {
        DateMode::Timestamp => (
            format!("date_trunc_ymd({})", city.date_field),
            format!("{first}T00:00:00"),
            format!("{end}T00:00:00"),
        ),
        DateMode::Text => (
            city.date_field.to_owned(),
            first.to_string(),
            end.to_string(),
        ),
    };
    vec![
        (
            "$select",
            format!(
                "{day_expr} as day, {} as c, count(*) as n",
                city.category_field
            ),
        ),
        (
            "$where",
            format!("{f} >= '{lo}' AND {f} < '{hi}'", f = city.date_field),
        ),
        ("$group", "day, c".to_owned()),
        ("$order", "day".to_owned()),
        ("$limit", ROW_LIMIT.to_string()),
    ]
}

/// Fold a portal's `(day, category, count)` rows into one record per
/// `(day, group)`. Days outside `[first, end)` are dropped (a text-date
/// portal can return a stray malformed row), as are rows with an
/// unparseable day or count and categories that are not crimes. The output
/// carries no category text — only the group.
pub fn aggregate(city: &City, rows: &[Value], first: NaiveDate, end: NaiveDate) -> Vec<Value> {
    let mut totals: BTreeMap<(NaiveDate, CrimeGroup), u64> = BTreeMap::new();
    for row in rows {
        let Some(day) = row
            .get("day")
            .and_then(Value::as_str)
            .and_then(|s| s.get(..10))
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        else {
            continue;
        };
        if day < first || day >= end {
            continue;
        }
        let Some(n) = row.get("n").and_then(u64_lenient) else {
            continue;
        };
        let Some(group) = classify(row.get("c").and_then(Value::as_str)) else {
            continue;
        };
        *totals.entry((day, group)).or_default() += n;
    }
    totals
        .into_iter()
        .filter(|&(_, n)| n > 0)
        .map(|((day, group), n)| {
            json!({
                "city": city.key,
                "day": day.to_string(),
                "group": group.as_str(),
                "count": n,
            })
        })
        .collect()
}

/// Normalize one `(city, day, group)` total into a city-level record.
///
/// The record is a tally, not an incident: `volume_count` is the number of
/// reports, the location is the city centre with `City` precision and the
/// `ReportingJurisdiction` role (the police department's area, not a place
/// something happened), and the day lands at 12:00 UTC like the other
/// date-granular sources. The headline is structural, built from the city
/// and group — no portal text is carried through.
pub fn normalize_record(v: &Value) -> Result<GeoTemporalEvent, NormalizeError> {
    let key = req_str(v, "city")?;
    let city = city(key).ok_or_else(|| NormalizeError::InvalidValue {
        field: "city",
        detail: format!("`{key}` is not in the catalog"),
    })?;
    let day_text = req_str(v, "day")?;
    let day = NaiveDate::parse_from_str(day_text, "%Y-%m-%d").map_err(|e| {
        NormalizeError::InvalidValue {
            field: "day",
            detail: format!("`{day_text}`: {e}"),
        }
    })?;
    let group_text = req_str(v, "group")?;
    let group = CrimeGroup::parse(group_text).ok_or_else(|| NormalizeError::InvalidValue {
        field: "group",
        detail: format!("`{group_text}` is not a crime group"),
    })?;
    let count = v
        .get("count")
        .and_then(u64_lenient)
        .ok_or(NormalizeError::MissingField("count"))?;
    let noon = NaiveTime::from_hms_opt(12, 0, 0).expect("valid time");
    let ts_utc = Utc.from_utc_datetime(&day.and_time(noon));
    let h3_cell = geo_utils::cell_for_latlon(city.lat, city.lon, H3_RESOLUTION).map_err(|e| {
        NormalizeError::InvalidValue {
            field: "city",
            detail: format!("h3 assignment failed: {e}"),
        }
    })?;
    let source_event_id = format!("{}:{day}:{}", city.key, group.as_str());
    let ev = GeoTemporalEvent {
        id: event_id(SourceId::CityCrime, &source_event_id),
        source: SourceId::CityCrime,
        source_event_id,
        family: SignalFamily::RecordedEvent,
        kind: EventKind::Crime,
        themes: vec!["city_crime".to_owned(), group.as_str().to_owned()],
        ts_utc,
        ingested_at: Utc::now(),
        lat: city.lat,
        lon: city.lon,
        location_role: LocationRole::ReportingJurisdiction,
        location_precision: LocationPrecision::City,
        // The count is exactly city-wide; the point is only where it is drawn.
        location_confidence: 0.9,
        country_iso: "USA".to_owned(),
        admin1: Some(city.state.to_owned()),
        h3_cell,
        volume_count: u32::try_from(count).unwrap_or(u32::MAX),
        distinct_source_count: 1,
        severity: None,
        headline: Some(format!(
            "{} police-recorded {} reports (city-wide count)",
            city.name,
            group.label()
        )),
        outlet_domains: Vec::new(),
        urls: Vec::new(),
    };
    ev.validate()?;
    Ok(ev)
}

fn req_str<'v>(v: &'v Value, field: &'static str) -> Result<&'v str, NormalizeError> {
    v.get(field)
        .and_then(Value::as_str)
        .ok_or(NormalizeError::MissingField(field))
}

/// Socrata returns `count(*)` as a string; accept a number too.
fn u64_lenient(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn classifier_folds_every_city_scheme() {
        use CrimeGroup::*;
        let cases: &[(&str, Option<CrimeGroup>)] = &[
            // Seattle's three buckets.
            ("VIOLENT CRIME", Some(Violent)),
            ("PROPERTY CRIME", Some(Property)),
            ("ALL OTHER", Some(Other)),
            // San Francisco.
            ("Assault", Some(Violent)),
            ("Larceny Theft", Some(Property)),
            ("Malicious Mischief", Some(Property)),
            ("Drug Offense", Some(Drugs)),
            ("Human Trafficking, Commercial Sex Acts", Some(Violent)),
            ("Weapons Offense", Some(Other)),
            ("Non-Criminal", None),
            ("Lost Property", None),
            ("Recovered Vehicle", None),
            ("Missing Person", None),
            ("Suspicious Occ", None),
            ("Warrant", None),
            ("Traffic Collision", None),
            // Austin offence codes.
            ("AGG ASSAULT", Some(Violent)),
            ("AGG ROBBERY/DEADLY WEAPON", Some(Violent)),
            ("BURGLARY OF VEHICLE", Some(Property)),
            ("POSS CONTROLLED SUB/NARCOTIC", Some(Drugs)),
            ("CRIMINAL MISCHIEF", Some(Property)),
            ("WARRANT ARREST NON TRAFFIC", None),
            // Dallas NIBRS categories.
            ("DRUG/ NARCOTIC VIOLATIONS", Some(Drugs)),
            ("HOMICIDE OFFENSES", Some(Violent)),
            ("MOTOR VEHICLE THEFT", Some(Property)),
            ("DESTRUCTION/ DAMAGE/ VANDALISM OF PROPERTY", Some(Property)),
            ("COUNTERFEITING / FORGERY", Some(Property)),
            ("EMBEZZELMENT", Some(Property)),
            ("FAMILY OFFENSES, NONVIOLENT", Some(Other)),
            ("DRIVING UNDER THE INFLUENCE", Some(Other)),
            ("MISCELLANEOUS", Some(Other)),
        ];
        for &(category, want) in cases {
            assert_eq!(classify(Some(category)), want, "{category}");
        }
        assert_eq!(classify(None), Some(Other), "unlabelled rows still count");
    }

    #[test]
    fn settled_days_hold_back_the_recent_tail() {
        let now = at("2026-11-28T15:00:00Z");
        let w = TimeWindow::new(at("2026-10-29T15:00:00Z"), now);
        // Cutoff is Nov 25: Nov 25 and later are still settling.
        assert_eq!(
            settled_days(w, now),
            Some((d("2026-10-29"), d("2026-11-25")))
        );

        // A window wholly inside the settling period yields nothing.
        let recent = TimeWindow::new(at("2026-11-26T00:00:00Z"), now);
        assert_eq!(settled_days(recent, now), None);

        // An old window ending at midnight excludes that day.
        let old = TimeWindow::new(at("2026-11-01T00:00:00Z"), at("2026-11-08T00:00:00Z"));
        assert_eq!(
            settled_days(old, now),
            Some((d("2026-11-01"), d("2026-11-08")))
        );
    }

    #[test]
    fn soql_asks_only_for_counts() {
        let sf = city("san_francisco").unwrap();
        let p = soql_params(sf, d("2026-11-01"), d("2026-11-25"));
        let get = |k: &str| p.iter().find(|(n, _)| *n == k).unwrap().1.clone();
        assert_eq!(
            get("$select"),
            "date_trunc_ymd(incident_datetime) as day, incident_category as c, count(*) as n"
        );
        assert_eq!(
            get("$where"),
            "incident_datetime >= '2026-11-01T00:00:00' AND incident_datetime < '2026-11-25T00:00:00'"
        );
        assert_eq!(get("$group"), "day, c");

        // Dallas stores the date as text: no date_trunc, a lexical compare.
        let dallas = city("dallas").unwrap();
        let p = soql_params(dallas, d("2026-11-01"), d("2026-11-25"));
        let get = |k: &str| p.iter().find(|(n, _)| *n == k).unwrap().1.clone();
        assert!(get("$select").starts_with("date1 as day, nibrs_crime_category as c"));
        assert_eq!(
            get("$where"),
            "date1 >= '2026-11-01' AND date1 < '2026-11-25'"
        );
    }

    #[test]
    fn aggregate_sums_categories_and_drops_non_crimes() {
        let sf = city("san_francisco").unwrap();
        let rows = vec![
            json!({"day": "2026-11-20T00:00:00.000", "c": "Assault", "n": "17"}),
            json!({"day": "2026-11-20T00:00:00.000", "c": "Robbery", "n": "3"}),
            json!({"day": "2026-11-20T00:00:00.000", "c": "Larceny Theft", "n": "40"}),
            json!({"day": "2026-11-20T00:00:00.000", "c": "Lost Property", "n": "9"}),
            json!({"day": "2026-11-21T00:00:00.000", "n": "2"}),
            // Outside the range, malformed day, malformed count: all dropped.
            json!({"day": "2026-11-25T00:00:00.000", "c": "Assault", "n": "5"}),
            json!({"day": "garbage", "c": "Assault", "n": "5"}),
            json!({"day": "2026-11-20T00:00:00.000", "c": "Assault", "n": "x"}),
        ];
        let out = aggregate(sf, &rows, d("2026-11-01"), d("2026-11-25"));
        assert_eq!(
            out,
            vec![
                json!({"city": "san_francisco", "day": "2026-11-20", "group": "violent", "count": 20}),
                json!({"city": "san_francisco", "day": "2026-11-20", "group": "property", "count": 40}),
                json!({"city": "san_francisco", "day": "2026-11-21", "group": "other", "count": 2}),
            ]
        );
        // No category text survives aggregation.
        assert!(!serde_json::to_string(&out).unwrap().contains("Larceny"));
    }

    #[test]
    fn aggregate_reads_text_dates() {
        let dallas = city("dallas").unwrap();
        let rows =
            vec![json!({"day": "2026-11-20 00:00:00.0000000", "c": "ASSAULT OFFENSES", "n": "25"})];
        let out = aggregate(dallas, &rows, d("2026-11-01"), d("2026-11-25"));
        assert_eq!(out[0]["day"], "2026-11-20");
        assert_eq!(out[0]["count"], 25);
    }

    #[test]
    fn normalizes_to_a_city_level_tally() {
        let v = json!({"city": "seattle", "day": "2026-11-20", "group": "property", "count": 142});
        let e = normalize_record(&v).unwrap();
        assert_eq!(e.source, SourceId::CityCrime);
        assert_eq!(e.kind, EventKind::Crime);
        assert_eq!(e.family, SignalFamily::RecordedEvent);
        assert_eq!(e.volume_count, 142);
        assert_eq!(e.location_precision, LocationPrecision::City);
        assert_eq!(e.location_role, LocationRole::ReportingJurisdiction);
        assert_eq!(e.country_iso, "USA");
        assert_eq!(e.admin1.as_deref(), Some("WA"));
        assert_eq!(e.ts_utc, at("2026-11-20T12:00:00Z"));
        assert_eq!(e.source_event_id, "seattle:2026-11-20:property");
        assert_eq!(e.themes, vec!["city_crime", "property"]);
        assert_eq!(
            e.headline.as_deref(),
            Some("Seattle police-recorded property crime reports (city-wide count)")
        );
        assert!(e.urls.is_empty() && e.severity.is_none());

        // Same key, same id: a re-poll of a stored day is a duplicate.
        assert_eq!(normalize_record(&v).unwrap().id, e.id);
    }

    #[test]
    fn rejects_unknown_cities_and_groups() {
        let bad_city = json!({"city": "gotham", "day": "2026-11-20", "group": "other", "count": 1});
        assert!(normalize_record(&bad_city).is_err());
        let bad_group =
            json!({"city": "austin", "day": "2026-11-20", "group": "arson", "count": 1});
        assert!(normalize_record(&bad_group).is_err());
        let no_count = json!({"city": "austin", "day": "2026-11-20", "group": "other"});
        assert!(matches!(
            normalize_record(&no_count),
            Err(NormalizeError::MissingField("count"))
        ));
    }

    #[test]
    fn catalog_keys_are_unique_and_located() {
        for (i, c) in CITIES.iter().enumerate() {
            assert!(CITIES[i + 1..].iter().all(|o| o.key != c.key), "{}", c.key);
            assert!(geo_utils::cell_for_latlon(c.lat, c.lon, H3_RESOLUTION).is_ok());
            assert!(c.origin.starts_with("https://"), "{}", c.origin);
        }
    }
}
