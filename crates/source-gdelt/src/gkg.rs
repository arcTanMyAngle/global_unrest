//! GDELT GKG 2.1 15-minute CSV-zip dumps — the story-location attention path.
//!
//! DOC resolves only the *publisher's* country; GKG 2.1 is the dataset that
//! names the places each article actually mentions (`V2EnhancedLocations`),
//! with per-mention precision. See `docs/adr/0002-gdelt-gkg-over-geo.md` and the A2 finding
//! for why this replaces the GEO 2.0 aggregate (which no longer exists).
//!
//! Each row is one article. Only articles that pass the civic-attention gate
//! in [`crate::gkg_themes`] (theme allowlist, recurrence, tone) are kept, or,
//! failing that, the science & tech gate in [`crate::gkg_science`] (title
//! keywords, organisations), whose rows also carry
//! [`core_types::SCIENCE_TECH_TOPIC`] so no attention aggregate counts them.
//! An article is one or the other, never both. The rest are skipped, not
//! failed. A kept article becomes one
//! [`EventKind::NewsAttention`] record with [`LocationRole::MentionedPlace`]
//! per H3 cell it mentions, so attention shades the places a story is
//! *about* rather than the outlet's country, and an article that names a city
//! three ways still counts once there. Country-type mentions carry
//! centroid coordinates and are emitted at [`LocationPrecision::Country`] —
//! they shade a region, never render as a point (docs/SIGNAL_MODEL.md).
//!
//! Themes are a property of the article, not of any one place, so every
//! mention of an article carries the same document-level theme set — no
//! theme-to-location edge is invented (docs/adr/0002-gdelt-gkg-over-geo.md).
//!
//! Parsing and normalization are pure and offline-testable; only
//! [`crate::GdeltSource::fetch_gkg`] touches the network.

use std::collections::HashSet;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use core_types::{
    EventKind, GeoTemporalEvent, H3_RESOLUTION, LocationPrecision, LocationRole, NormalizeError,
    SignalFamily, SourceId, event_id,
};

use crate::{country, events, gkg_science, gkg_themes};

/// GKG 2.1 rows are tab-separated with 27 columns; these are the 0-based
/// indices this module reads (from the GKG 2.1 codebook, checked against the
/// committed live sample in `tests/data/spike-a2/gkg_sample.csv`).
const COL_GKGRECORDID: usize = 0;
const COL_DATE: usize = 1;
const COL_SOURCECOMMONNAME: usize = 3;
const COL_DOCUMENTIDENTIFIER: usize = 4;
const COL_THEMES: usize = 7;
const COL_V2ENHANCEDTHEMES: usize = 8;
const COL_V2ENHANCEDLOCATIONS: usize = 10;
/// `V1Organizations`: `;`-separated lowercase names, deduplicated by GDELT.
const COL_V1ORGANIZATIONS: usize = 13;
const COL_V15TONE: usize = 15;
/// `V2ExtrasXML`, the last column. An earlier revision read index 23
/// (`V2.1AllNames`), so live rows never yielded a headline.
const COL_V2EXTRASXML: usize = 26;
/// Minimum column count for a well-formed row (indices 0..=26).
const MIN_COLUMNS: usize = 27;

/// GKG `V1.5TONE`: seven comma-separated document-level scores. Tone is a
/// property of the article, like its themes, never of one place it names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    /// Positive minus negative score, −100..+100 (news sits mostly in ±10).
    pub tone: f64,
    /// Share of words with positive emotional connotation (0–100).
    pub positive: f64,
    /// Share of words with negative emotional connotation (0–100).
    pub negative: f64,
    /// How emotionally charged the text is, either way.
    pub polarity: f64,
    /// Share of active words.
    pub activity_density: f64,
    /// Share of pronouns.
    pub self_group_density: f64,
    /// Words in the article.
    pub word_count: u32,
}

/// Parse `V1.5TONE`; `None` when the field is missing or malformed.
pub fn parse_tone(field: &str) -> Option<Tone> {
    let mut parts = field.split(',').map(str::trim);
    let mut next = || parts.next()?.parse::<f64>().ok();
    let tone = Tone {
        tone: next()?,
        positive: next()?,
        negative: next()?,
        polarity: next()?,
        activity_density: next()?,
        self_group_density: next()?,
        word_count: {
            let w = next()?;
            (w.is_finite() && w >= 0.0).then_some(w as u32)?
        },
    };
    tone.tone.is_finite().then_some(tone)
}

/// The GKG export URL among the `lastupdate.txt` dump refs (`*.gkg.csv.zip`).
/// `lastupdate.txt` lists all three 15-minute dumps (Events, Mentions, GKG);
/// this finds the GKG one.
pub fn gkg_url(refs: &[events::DumpRef]) -> Option<&str> {
    refs.iter()
        .map(|r| r.url.as_str())
        .find(|u| u.ends_with(".gkg.csv.zip"))
}

/// The URL of one historical GKG 2.1 15-minute file (English stream),
/// addressed directly by its window-start timestamp. GKG is static-file
/// addressed (docs/adr/0002-gdelt-gkg-over-geo.md "Historical addressability") — backfill
/// is a file fetch, not a search.
pub fn window_url(window_start: i64) -> String {
    let dt = DateTime::from_timestamp(window_start, 0).unwrap_or_default();
    format!(
        "http://data.gdeltproject.org/gdeltv2/{}.gkg.csv.zip",
        dt.format("%Y%m%d%H%M%S")
    )
}

/// Normalize one GKG row into zero or more attention records.
///
/// Returns one record per H3 cell the article mentions, or `Ok(vec![])` for
/// a row that is skipped rather than failed: off-topic by both the
/// [`gkg_themes::admits`] and [`gkg_science::admits`] gates (most rows), or
/// with no usable locations
/// (~21% of rows have no location field). `Err` is a genuinely malformed row.
pub fn normalize(row: &str) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
    let cols: Vec<&str> = row.split('\t').collect();
    if cols.len() < MIN_COLUMNS {
        return Err(NormalizeError::InvalidValue {
            field: "columns",
            detail: format!("{} columns, expected at least {MIN_COLUMNS}", cols.len()),
        });
    }
    let get = |i: usize| cols[i].trim();

    let record_id = get(COL_GKGRECORDID);
    if record_id.is_empty() {
        return Err(NormalizeError::MissingField("gkgrecordid"));
    }
    let ts_utc = parse_date(get(COL_DATE))?;
    let domain = get(COL_SOURCECOMMONNAME);
    let doc_url = get(COL_DOCUMENTIDENTIFIER);
    let headline = extract_page_title(get(COL_V2EXTRASXML));
    let mut themes = document_themes(get(COL_THEMES));
    let tone = parse_tone(get(COL_V15TONE));
    // Civic first, unchanged; the science gate sees only what it rejected.
    if !gkg_themes::admits(&themes, get(COL_V2ENHANCEDTHEMES), tone.map(|t| t.tone)) {
        if !gkg_science::admits(headline.as_deref(), get(COL_V1ORGANIZATIONS)) {
            return Ok(Vec::new());
        }
        themes.push(core_types::SCIENCE_TECH_TOPIC.to_owned());
    }

    let mentions = per_cell(parse_mentions(get(COL_V2ENHANCEDLOCATIONS)))?;
    if mentions.is_empty() {
        return Ok(Vec::new());
    }

    let outlet_domains = if domain.is_empty() {
        Vec::new()
    } else {
        vec![domain.to_owned()]
    };
    let urls = if doc_url.is_empty() {
        Vec::new()
    } else {
        vec![doc_url.to_owned()]
    };

    let mut out = Vec::with_capacity(mentions.len());
    for (i, (h3_cell, mention)) in mentions.into_iter().enumerate() {
        // `GKGRECORDID` alone collides across one article's cells, so the
        // per-cell index makes the event id (and its derived `id`) unique.
        let source_event_id = format!("{record_id}#{i}");
        let ev = GeoTemporalEvent {
            id: event_id(SourceId::Gdelt, &source_event_id),
            source: SourceId::Gdelt,
            source_event_id,
            family: SignalFamily::MediaAttention,
            kind: EventKind::NewsAttention,
            themes: themes.clone(),
            ts_utc,
            ingested_at: Utc::now(),
            lat: mention.lat,
            lon: mention.lon,
            location_role: LocationRole::MentionedPlace,
            location_precision: mention.precision,
            location_confidence: mention.confidence,
            country_iso: mention.country_iso,
            admin1: mention.admin1,
            h3_cell,
            // One record per (article, H3 cell); attention volume is
            // therefore counted in article-cell mentions (docs/DATA_MODEL.md).
            volume_count: 1,
            distinct_source_count: 1,
            severity: None,
            headline: headline.clone(),
            outlet_domains: outlet_domains.clone(),
            urls: urls.clone(),
        };
        ev.validate()?;
        out.push(ev);
    }
    Ok(out)
}

/// Collapse an article's mentions to one per H3 cell, in first-seen order,
/// keeping the finest precision named there: an article that names
/// "Kharkiv" and "Kharkiv Oblast" in one cell is one record at city
/// precision. Distinct coordinates in the same cell would otherwise count the
/// same article several times in that cell.
fn per_cell(mentions: Vec<Mention>) -> Result<Vec<(u64, Mention)>, NormalizeError> {
    let mut out: Vec<(u64, Mention)> = Vec::with_capacity(mentions.len());
    for mention in mentions {
        let cell =
            geo_utils::cell_for_latlon(mention.lat, mention.lon, H3_RESOLUTION).map_err(|e| {
                NormalizeError::InvalidValue {
                    field: "v2enhancedlocations",
                    detail: format!("h3 assignment failed: {e}"),
                }
            })?;
        match out.iter_mut().find(|(c, _)| *c == cell) {
            Some((_, kept)) if mention.precision > kept.precision => *kept = mention,
            Some(_) => {}
            None => out.push((cell, mention)),
        }
    }
    Ok(out)
}

/// One resolved location mention.
struct Mention {
    precision: LocationPrecision,
    confidence: f32,
    lat: f64,
    lon: f64,
    country_iso: String,
    admin1: Option<String>,
}

/// Parse `V2EnhancedLocations`: `;`-separated mentions, each `#`-separated into
/// `type|fullname|countrycode|adm1code|adm2code|lat|lon|featureid|charoffset`.
///
/// Mentions without a usable type or coordinates are skipped, not errors. The
/// same place is listed once per character offset it appears at, so mentions
/// are deduped to distinct (lat, lon) pairs per article (the A2 spike measured
/// 6,827 raw mentions collapsing to 2,109 distinct article-place pairs).
fn parse_mentions(field: &str) -> Vec<Mention> {
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut out = Vec::new();
    for part in field.split(';') {
        let sub: Vec<&str> = part.split('#').collect();
        // Need through `lon` (index 6); `charoffset` (8) is optional.
        if sub.len() < 7 {
            continue;
        }
        let Some((precision, confidence)) = events::geo_precision(sub[0].trim()) else {
            continue;
        };
        let Ok(lat) = sub[5].trim().parse::<f64>() else {
            continue;
        };
        let Ok(lon) = sub[6].trim().parse::<f64>() else {
            continue;
        };
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            continue;
        }
        if !seen.insert((lat.to_bits(), lon.to_bits())) {
            continue;
        }
        let country_iso = country::iso3_from_fips(sub[2].trim())
            .unwrap_or("")
            .to_owned();
        let admin1 = match precision {
            LocationPrecision::Country => None,
            _ => {
                let code = sub[3].trim();
                (!code.is_empty()).then(|| code.to_owned())
            }
        };
        out.push(Mention {
            precision,
            confidence,
            lat,
            lon,
            country_iso,
            admin1,
        });
    }
    out
}

/// GKG `DATE`: 14-digit `YYYYMMDDHHMMSS` UTC.
fn parse_date(s: &str) -> Result<DateTime<Utc>, NormalizeError> {
    NaiveDateTime::parse_from_str(s, "%Y%m%d%H%M%S")
        .map(|naive| Utc.from_utc_datetime(&naive))
        .map_err(|e| NormalizeError::InvalidValue {
            field: "date",
            detail: format!("`{s}`: {e}"),
        })
}

/// Extract `<PAGE_TITLE>…</PAGE_TITLE>` from `V2EXTRASXML`; `None` when absent
/// or empty. The title is metadata the feed provides; never a string this
/// crate invents (docs/SAFETY_AND_PRIVACY.md).
fn extract_page_title(xml: &str) -> Option<String> {
    let start = xml.find("<PAGE_TITLE>")? + "<PAGE_TITLE>".len();
    let end = start + xml[start..].find("</PAGE_TITLE>")?;
    let title = decode_entities(xml[start..end].trim());
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

/// GKG titles arrive HTML-escaped (`Diplomacy &#x2013; Outlet`), sometimes
/// twice (`&amp;#x2013;`). Decode numeric references and the common named
/// ones; leave anything unrecognised as written rather than guess.
fn decode_entities(s: &str) -> String {
    let once = decode_entities_once(s);
    if once != s && once.contains('&') {
        decode_entities_once(&once)
    } else {
        once
    }
}

fn decode_entities_once(s: &str) -> String {
    const NAMED: [(&str, char); 14] = [
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", ' '),
        ("ndash", '–'),
        ("mdash", '—'),
        ("lsquo", '‘'),
        ("rsquo", '’'),
        ("ldquo", '“'),
        ("rdquo", '”'),
        ("hellip", '…'),
        ("laquo", '«'),
    ];
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        // An entity name is short; a far-off `;` belongs to other text.
        let decoded = tail.find(';').filter(|&semi| semi <= 10).and_then(|semi| {
            let name = &tail[..semi];
            let ch = if let Some(num) = name.strip_prefix('#') {
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => num.parse::<u32>().ok(),
                };
                code.and_then(char::from_u32)
                    .filter(|c| !c.is_control() || c.is_whitespace())
            } else {
                NAMED.iter().find(|(n, _)| *n == name).map(|&(_, c)| c)
            };
            ch.map(|c| (c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(if c.is_whitespace() { ' ' } else { c });
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Document-level `Themes` (`;`-separated), lowercased and deduped. Shared by
/// every mention of the article — a theme is a property of the document, not
/// of any one location.
fn document_themes(field: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    field
        .split(';')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a 27-column GKG row with only the fields this module reads.
    fn row(fields: &[(usize, &str)]) -> String {
        let mut cols = vec![""; MIN_COLUMNS];
        for (i, v) in fields {
            cols[*i] = v;
        }
        cols.join("\t")
    }

    /// An on-topic article: two specific themes, recurring, negative tone.
    fn article_fields() -> Vec<(usize, &'static str)> {
        vec![
            (COL_GKGRECORDID, "20260819041500-3"),
            (COL_DATE, "20260819041500"),
            (COL_SOURCECOMMONNAME, "regionalwire.example"),
            (
                COL_DOCUMENTIDENTIFIER,
                "https://regionalwire.example/2026/08/19/flood-evacuations/",
            ),
            (
                COL_THEMES,
                "TAX_FNCACT;NATURAL_DISASTER_FLOODING;EVACUATION;NATURAL_DISASTER_FLOOD",
            ),
            (
                COL_V2ENHANCEDTHEMES,
                "NATURAL_DISASTER_FLOODING,40;EVACUATION,212;NATURAL_DISASTER_FLOOD,530;TAX_FNCACT,90",
            ),
            (COL_V15TONE, "-5.21,1.02,6.23,7.25,24.1,0.4,412"),
            (
                COL_V2EXTRASXML,
                "<PAGE_TITLE>Floodwaters force evacuations across the region</PAGE_TITLE><PAGE_LINKS>https://regionalwire.example/</PAGE_LINKS>",
            ),
        ]
    }

    fn with_locations(locations: &'static str) -> String {
        let mut fields = article_fields();
        fields.push((COL_V2ENHANCEDLOCATIONS, locations));
        row(&fields)
    }

    #[test]
    fn city_mention_normalizes_as_mentioned_place_attention() {
        let evs = normalize(&with_locations(
            "4#Toowoomba, Queensland, Australia#AS#AS04#154695#-27.5606#151.954#-1605321#4031",
        ))
        .unwrap();
        assert_eq!(evs.len(), 1);
        let e = &evs[0];
        assert_eq!(e.family, SignalFamily::MediaAttention);
        assert_eq!(e.kind, EventKind::NewsAttention);
        assert_eq!(e.location_role, LocationRole::MentionedPlace);
        assert_eq!(e.location_precision, LocationPrecision::City);
        assert!(e.location_precision.renders_as_point());
        assert_eq!(e.country_iso, "AUS");
        assert_eq!(e.admin1.as_deref(), Some("AS04"));
        assert_eq!(e.source_event_id, "20260819041500-3#0");
        assert_eq!(
            e.headline.as_deref(),
            Some("Floodwaters force evacuations across the region")
        );
        assert_eq!(
            e.themes,
            vec![
                "tax_fncact",
                "natural_disaster_flooding",
                "evacuation",
                "natural_disaster_flood"
            ]
        );
        assert_eq!(e.outlet_domains, vec!["regionalwire.example"]);
        assert_eq!(
            e.urls,
            vec!["https://regionalwire.example/2026/08/19/flood-evacuations/"]
        );
        assert_eq!(e.volume_count, 1);
        assert_eq!(e.distinct_source_count, 1);
        assert_eq!(e.severity, None);
    }

    #[test]
    fn off_topic_retail_article_is_skipped() {
        // The committed spike sample's supermarket story: GKG tagged it
        // NATURAL_DISASTER_CHILL, which once let it in as civic attention.
        let r = row(&[
            (COL_GKGRECORDID, "20260819041500-4"),
            (COL_DATE, "20260819041500"),
            (
                COL_THEMES,
                "TAX_FNCACT;NATURAL_DISASTER_CHILL;TAX_ECON_PRICE",
            ),
            (
                COL_V2ENHANCEDTHEMES,
                "TAX_FNCACT,10;NATURAL_DISASTER_CHILL,300;TAX_ECON_PRICE,500",
            ),
            (COL_V15TONE, "4.46,5.51,1.04,6.56,31.2,4.19,355"),
            (
                COL_V2ENHANCEDLOCATIONS,
                "2#Colorado, United States#US#USCO##39.0646#-105.327#CO#13",
            ),
            (
                COL_V2EXTRASXML,
                "<PAGE_TITLE>King Soopers Credit Card Ending</PAGE_TITLE>",
            ),
        ]);
        assert!(normalize(&r).unwrap().is_empty());
    }

    #[test]
    fn on_topic_article_with_positive_tone_is_skipped() {
        let mut fields = article_fields();
        fields.retain(|(i, _)| *i != COL_V15TONE);
        fields.push((COL_V15TONE, "2.10,4.0,1.9,5.9,20.0,1.0,300"));
        fields.push((
            COL_V2ENHANCEDLOCATIONS,
            "1#United States#US#US##39.5#-98.35#US#0",
        ));
        assert!(normalize(&row(&fields)).unwrap().is_empty());
    }

    #[test]
    fn country_mention_shades_and_never_renders_as_point() {
        let evs = normalize(&with_locations("1#United States#US#US##39.5#-98.35#US#0")).unwrap();
        assert_eq!(evs.len(), 1);
        let e = &evs[0];
        assert_eq!(e.location_precision, LocationPrecision::Country);
        assert!(!e.location_precision.renders_as_point());
        assert_eq!(e.country_iso, "USA");
        assert_eq!(e.admin1, None);
    }

    #[test]
    fn admin1_mention_carries_admin_code() {
        let evs = normalize(&with_locations(
            "2#Colorado, United States#US#USCO##39.0646#-105.327#CO#13",
        ))
        .unwrap();
        assert_eq!(evs.len(), 1);
        let e = &evs[0];
        assert_eq!(e.location_precision, LocationPrecision::Admin1);
        assert!(!e.location_precision.renders_as_point());
        assert_eq!(e.country_iso, "USA");
        assert_eq!(e.admin1.as_deref(), Some("USCO"));
    }

    #[test]
    fn one_article_in_distinct_cells_yields_one_record_each() {
        let evs = normalize(&with_locations(
            "2#Kansas, United States#US#USKS##38.5111#-96.8005#KS#6;3#Kansas City, Kansas, United States#US#USKS#KS209#39.1142#-94.6275#478635#11",
        ))
        .unwrap();
        assert_eq!(evs.len(), 2);
        assert_ne!(evs[0].h3_cell, evs[1].h3_cell);
        assert_eq!(evs[0].source_event_id, "20260819041500-3#0");
        assert_eq!(evs[1].source_event_id, "20260819041500-3#1");
        assert_eq!(evs[0].location_precision, LocationPrecision::Admin1);
        assert_eq!(evs[1].location_precision, LocationPrecision::City);
    }

    #[test]
    fn duplicate_offsets_of_the_same_place_collapse() {
        let evs = normalize(&with_locations(
            "2#Colorado, United States#US#USCO##39.0646#-105.327#CO#13;2#Colorado, United States#US#USCO##39.0646#-105.327#CO#1591;2#Colorado, United States#US#USCO##39.0646#-105.327#CO#1800",
        ))
        .unwrap();
        assert_eq!(evs.len(), 1);
    }

    #[test]
    fn mentions_in_one_cell_collapse_to_the_finest() {
        // Kharkiv Oblast's centroid and Kharkiv city sit in one res-3 cell:
        // one article, one record there, at city precision.
        let locations = "5#Kharkiv, Kharkivs'ka Oblast', Ukraine#UP#UP07##49.9808#36.2527#-1036230#10;\
                         4#Kharkiv, Kharkivs'ka Oblast', Ukraine#UP#UP07#28430#50.0#36.25#-1036229#200";
        let cell_a = geo_utils::cell_for_latlon(49.9808, 36.2527, H3_RESOLUTION).unwrap();
        let cell_b = geo_utils::cell_for_latlon(50.0, 36.25, H3_RESOLUTION).unwrap();
        assert_eq!(cell_a, cell_b, "fixture must share a cell");
        let evs = normalize(&with_locations(locations)).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].location_precision, LocationPrecision::City);
        assert_eq!(evs[0].lat, 50.0);
        assert_eq!(evs[0].source_event_id, "20260819041500-3#0");
    }

    /// A live 2026-12-22 article the civic gate rejects (positive tone, no
    /// civic theme): kept by the science gate as ordinary per-cell attention
    /// rows that carry the science & tech marker.
    fn science_fields(title: &'static str, orgs: &'static str) -> Vec<(usize, &'static str)> {
        vec![
            (COL_GKGRECORDID, "20261222210000-41"),
            (COL_DATE, "20261222210000"),
            (COL_SOURCECOMMONNAME, "wbir.com"),
            (COL_DOCUMENTIDENTIFIER, "https://www.wbir.com/article/starship"),
            (COL_THEMES, "TAX_FNCACT;WB_133_INFORMATION_AND_COMMUNICATION_TECHNOLOGIES"),
            (COL_V2ENHANCEDTHEMES, "TAX_FNCACT,10;WB_133_INFORMATION_AND_COMMUNICATION_TECHNOLOGIES,90"),
            (COL_V15TONE, "2.1,4.0,1.9,5.9,20.0,1.0,300"),
            (COL_V1ORGANIZATIONS, orgs),
            (
                COL_V2ENHANCEDLOCATIONS,
                "2#Texas, United States#US#USTX##31.106#-97.6475#TX#749;4#Cape Canaveral, Florida, United States#US#USFL#FL009#28.3922#-80.6077#294906#40",
            ),
            (COL_V2EXTRASXML, title),
        ]
    }

    #[test]
    fn a_science_article_becomes_marked_attention_rows() {
        let evs = normalize(&row(&science_fields(
            "<PAGE_TITLE>SpaceX scores its first double catch of Starship in Elon Musk&#x27;s drive for full rocket reusability</PAGE_TITLE>",
            "kennedy space center;spacex",
        )))
        .unwrap();
        assert_eq!(evs.len(), 2, "one row per cell, as civic");
        for e in &evs {
            assert_eq!(e.family, SignalFamily::MediaAttention);
            assert_eq!(e.kind, EventKind::NewsAttention);
            assert!(core_types::is_science_tech(&e.themes), "{:?}", e.themes);
            assert_eq!(e.themes.last().unwrap(), core_types::SCIENCE_TECH_TOPIC);
        }
        assert_eq!(evs[1].location_precision, LocationPrecision::City);
    }

    #[test]
    fn science_gate_rejects_rocket_fire_and_market_news() {
        for (title, orgs) in [
            ("<PAGE_TITLE>Rocket attack hits town as satellites track launchers</PAGE_TITLE>", ""),
            (
                "<PAGE_TITLE>Nvidia Stock Just Had Its Second-Best Day of 2026. Is the Worst Over?</PAGE_TITLE>",
                "white house;nvidia",
            ),
            ("<PAGE_TITLE>76ers, Rockets want to right ship</PAGE_TITLE>", "houston rockets"),
        ] {
            assert!(normalize(&row(&science_fields(title, orgs))).unwrap().is_empty(), "{title}");
        }
    }

    #[test]
    fn a_civic_article_is_never_also_science() {
        // Passes the civic gate; its title would pass the science gate too.
        let mut fields = article_fields();
        fields.retain(|(i, _)| *i != COL_V2EXTRASXML);
        fields.push((
            COL_V2EXTRASXML,
            "<PAGE_TITLE>Researchers warn floods will worsen as evacuations continue</PAGE_TITLE>",
        ));
        fields.push((COL_V2ENHANCEDLOCATIONS, "1#United States#US#US##39.5#-98.35#US#0"));
        let evs = normalize(&row(&fields)).unwrap();
        assert_eq!(evs.len(), 1);
        assert!(!core_types::is_science_tech(&evs[0].themes));
    }

    #[test]
    fn row_without_a_location_field_is_skipped() {
        assert!(normalize(&with_locations("")).unwrap().is_empty());
    }

    #[test]
    fn malformed_row_fails_per_record() {
        assert!(matches!(
            normalize("just\tthree\tcols").unwrap_err(),
            NormalizeError::InvalidValue {
                field: "columns",
                ..
            }
        ));
    }

    #[test]
    fn tone_parses_all_seven_scores() {
        let t = parse_tone("-0.275862068965517,2.62068965517241,2.89655172413793,5.51724137931035,25.3793103448276,2.48275862068966,679").unwrap();
        assert!((t.tone + 0.275_862).abs() < 1e-5);
        assert!((t.positive - 2.620_689).abs() < 1e-5);
        assert!((t.negative - 2.896_551).abs() < 1e-5);
        assert!((t.polarity - 5.517_241).abs() < 1e-5);
        assert!((t.activity_density - 25.379_31).abs() < 1e-4);
        assert!((t.self_group_density - 2.482_758).abs() < 1e-5);
        assert_eq!(t.word_count, 679);
        assert_eq!(parse_tone(""), None);
        assert_eq!(parse_tone("-1.0,2.0"), None);
        assert_eq!(parse_tone("x,1,1,1,1,1,1"), None);
    }

    /// The committed live capture: 27 columns, the title in the last one, the
    /// tone at index 15. Guards the column map against the real layout rather
    /// than against fixtures built from the same constants.
    #[test]
    fn column_map_matches_the_live_capture() {
        let sample = include_str!("../tests/data/spike-a2/gkg_sample.csv");
        let mut rows = 0;
        for line in events::rows(sample) {
            let cols: Vec<&str> = line.split('\t').collect();
            assert_eq!(cols.len(), MIN_COLUMNS);
            assert!(extract_page_title(cols[COL_V2EXTRASXML]).is_some());
            assert!(parse_tone(cols[COL_V15TONE]).is_some());
            assert!(parse_date(cols[COL_DATE]).is_ok());
            rows += 1;
        }
        assert_eq!(rows, 8);
        // The gate skips seven of the eight sampled articles (an election
        // story with near-neutral tone, the supermarket story, sport, …). The
        // one it admits is a rural property listing whose text describes
        // flooded paddocks: plausible attention to a hazard, not a clean hit.
        // The gate is a noise filter, not a classifier (see gkg_themes).
        let admitted: Vec<String> = events::rows(sample)
            .filter_map(|r| normalize(r).unwrap().into_iter().next())
            .filter_map(|e| e.headline)
            .collect();
        assert_eq!(admitted.len(), 1, "{admitted:?}");
        assert!(admitted[0].starts_with("Turn Turn, Wittenburra"));
    }

    #[test]
    fn gkg_url_selects_the_gkg_dump() {
        let txt = "\
50551 899f8323b97e9beb34186e39f2971071 http://data.gdeltproject.org/gdeltv2/20260819041500.export.CSV.zip\n\
62209 dfa29b51b44296c142d98952a1e777ab http://data.gdeltproject.org/gdeltv2/20260819041500.mentions.CSV.zip\n\
3154021 0a99c4f241ef45f063308a00544b006b http://data.gdeltproject.org/gdeltv2/20260819041500.gkg.csv.zip\n";
        let refs = events::parse_lastupdate(txt).unwrap();
        assert_eq!(
            gkg_url(&refs),
            Some("http://data.gdeltproject.org/gdeltv2/20260819041500.gkg.csv.zip")
        );
    }

    #[test]
    fn window_url_addresses_a_window_by_timestamp() {
        let ts = chrono::DateTime::parse_from_rfc3339("2026-08-19T04:15:00Z")
            .unwrap()
            .timestamp();
        assert_eq!(
            window_url(ts),
            "http://data.gdeltproject.org/gdeltv2/20260819041500.gkg.csv.zip"
        );
    }

    #[test]
    fn page_titles_are_unescaped() {
        let title = |t: &str| extract_page_title(&format!("<PAGE_TITLE>{t}</PAGE_TITLE>"));
        // As seen live (2026-12-22): numeric references, sometimes escaped twice.
        assert_eq!(
            title("Regional Diplomacy &#x2013; Ghanamma.com").as_deref(),
            Some("Regional Diplomacy – Ghanamma.com")
        );
        assert_eq!(
            title("Ice &amp;#8217;s edge").as_deref(),
            Some("Ice ’s edge")
        );
        assert_eq!(
            title("Q&amp;A: &quot;why&quot; &lt;now&gt;").as_deref(),
            Some("Q&A: \"why\" <now>")
        );
        // Not an entity, or one we do not know: kept as written.
        assert_eq!(title("AT&T & co; ltd").as_deref(), Some("AT&T & co; ltd"));
        assert_eq!(title("&bogus; &#xZZ;").as_deref(), Some("&bogus; &#xZZ;"));
        // Control characters are never produced; whitespace collapses to a space.
        assert_eq!(title("a&#0;b&#10;c").as_deref(), Some("a&#0;b c"));
        assert_eq!(title("&nbsp;").as_deref(), None);
    }

    #[test]
    fn page_title_is_optional() {
        assert_eq!(extract_page_title(""), None);
        assert_eq!(
            extract_page_title("<PAGE_LINKS>https://k99.com/</PAGE_LINKS>"),
            None
        );
        assert_eq!(extract_page_title("<PAGE_TITLE></PAGE_TITLE>"), None);
    }
}
