//! Wikipedia's Portal:Current events, as a daily rundown of recorded events.
//!
//! Each UTC day Wikipedia's volunteer editors keep one page of short,
//! sourced items under fixed headings ("Armed conflicts and attacks",
//! "Disasters and accidents", …), nested under ongoing-story topics such as
//! "Myanmar civil war (2021–present)". That page covers long-running
//! conflicts that wire coverage and event datasets miss or publish late, so
//! it is what puts a war like Myanmar's on the map day to day.
//!
//! [`parse_day`] turns the page's wikitext into one JSON item per bullet,
//! keeping only the categories that are about events in a place;
//! [`normalize_item`] resolves each item to **one country** with a
//! [`CountryResolver`] and emits one country-precision record. Items carry no
//! coordinate anyone observed, so they shade the country and never draw a
//! point (CLAUDE.md rule 3). An item whose country cannot be named
//! unambiguously — two candidates tie, or the place has no bundled geometry —
//! is dropped, not guessed. The resolution policy is documented in the
//! `resolve` module.
//!
//! What is kept is metadata: the item's own one-sentence summary (bounded to
//! [`HEADLINE_MAX_CHARS`]), its topic names, and the URLs it cites. No cited
//! article is fetched. The text is CC BY-SA 4.0 and every record links back
//! to the day's page (docs/SAFETY_AND_PRIVACY.md).
//!
//! Parsing and normalization are pure and always compiled; only the `live`
//! module touches the network.

#[cfg(feature = "live")]
mod live;
#[cfg(feature = "live")]
pub use live::WikipediaSource;

mod resolve;
pub use resolve::{CountryResolver, Resolution, ResolvedCountry};

use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use core_types::{
    EventKind, GeoTemporalEvent, H3_RESOLUTION, LocationPrecision, LocationRole, NormalizeError,
    SignalFamily, SourceId, event_id,
};
use serde_json::{Value, json};

/// The marker comment that opens the day's items.
pub const ITEMS_START: &str = "<!-- All news items below this line -->";
/// The marker comment that closes them.
pub const ITEMS_END: &str = "<!-- All news items above this line -->";
/// Longest headline kept, in characters, before it is cut with an ellipsis.
pub const HEADLINE_MAX_CHARS: usize = 280;
/// Longest topic name kept as a theme, in characters.
const THEME_MAX_CHARS: usize = 80;
/// The theme every record from this source carries.
pub const THEME: &str = "wikipedia_current_events";

/// The day's page title, e.g. `Portal:Current_events/2026_November_26`.
pub fn page_title(day: NaiveDate) -> String {
    format!("Portal:Current_events/{}", day.format("%Y_%B_%-d"))
}

/// The day's human-readable page, linked from every record.
pub fn page_url(day: NaiveDate) -> String {
    format!("https://en.wikipedia.org/wiki/{}", page_title(day))
}

/// The Current events headings this source keeps. The others (business,
/// sports, arts) are dropped in [`parse_day`]: they are rarely about
/// something happening in a place. Science and technology is kept (about one
/// item every four days) but marked [`core_types::SCIENCE_TECH_TOPIC`], so it
/// is shown as its own science & tech lane and never counted with events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    ArmedConflicts,
    Disasters,
    LawAndCrime,
    Politics,
    InternationalRelations,
    HealthAndEnvironment,
    ScienceAndTechnology,
}

impl Category {
    /// Map a heading as written on the page. Unknown headings are `None`.
    pub fn parse(heading: &str) -> Option<Self> {
        match heading.trim().to_lowercase().as_str() {
            "armed conflicts and attacks" => Some(Self::ArmedConflicts),
            "disasters and accidents" => Some(Self::Disasters),
            "law and crime" => Some(Self::LawAndCrime),
            "politics and elections" => Some(Self::Politics),
            "international relations" => Some(Self::InternationalRelations),
            "health and environment" => Some(Self::HealthAndEnvironment),
            "science and technology" => Some(Self::ScienceAndTechnology),
            _ => None,
        }
    }

    /// Stable machine name, stored in the raw item and as a theme.
    pub fn slug(self) -> &'static str {
        match self {
            Self::ArmedConflicts => "armed_conflicts",
            Self::Disasters => "disasters",
            Self::LawAndCrime => "law_and_crime",
            Self::Politics => "politics",
            Self::InternationalRelations => "international_relations",
            Self::HealthAndEnvironment => "health_and_environment",
            Self::ScienceAndTechnology => "science_and_technology",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        [
            Self::ArmedConflicts,
            Self::Disasters,
            Self::LawAndCrime,
            Self::Politics,
            Self::InternationalRelations,
            Self::HealthAndEnvironment,
            Self::ScienceAndTechnology,
        ]
        .into_iter()
        .find(|c| c.slug() == slug)
    }

    /// The heading as people read it.
    pub fn label(self) -> &'static str {
        match self {
            Self::ArmedConflicts => "Armed conflicts and attacks",
            Self::Disasters => "Disasters and accidents",
            Self::LawAndCrime => "Law and crime",
            Self::Politics => "Politics and elections",
            Self::InternationalRelations => "International relations",
            Self::HealthAndEnvironment => "Health and environment",
            Self::ScienceAndTechnology => "Science and technology",
        }
    }

    /// The event kind a record of this category gets. Only the first two
    /// map to a specific kind; the rest are recorded as `Other` so they never
    /// inflate the conflict or disruption layers.
    pub fn kind(self) -> EventKind {
        match self {
            Self::ArmedConflicts => EventKind::Conflict,
            Self::Disasters => EventKind::Disruption,
            _ => EventKind::Other,
        }
    }
}

/// One cited source: its URL and the outlet label the editors wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cited {
    pub url: String,
    pub label: String,
}

/// A wikitext fragment reduced to plain text, plus what it linked to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub text: String,
    /// Targets of internal `[[links]]`, in order, de-duplicated.
    pub links: Vec<String>,
    /// External `[https://… (Label)]` citations, in order.
    pub sources: Vec<Cited>,
}

/// Reduce wikitext to plain text. Internal links keep their display text
/// and record their target; external links become [`Cited`] sources and
/// leave no text; templates, references, comments, HTML tags, and bold or
/// italic quote runs are dropped; common entities are decoded.
pub fn clean(s: &str) -> Cleaned {
    let mut out = Cleaned::default();
    let mut text = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if let Some(inner) = rest.strip_prefix("[[")
            && let Some(end) = inner.find("]]")
        {
            let body = &inner[..end];
            let (target, display) = body.split_once('|').unwrap_or((body, body));
            let target = target.trim().trim_start_matches(':');
            let lower = target.to_lowercase();
            let is_media = ["file:", "image:", "category:"]
                .iter()
                .any(|p| lower.starts_with(p));
            if !is_media {
                let target = target.split('#').next().unwrap_or("").replace('_', " ");
                let target = target.trim();
                if !target.is_empty() && !out.links.iter().any(|l| l == target) {
                    out.links.push(target.to_owned());
                }
                text.push_str(&clean(display).text);
            }
            i += 2 + end + 2;
            continue;
        }
        if (rest.starts_with("[http://")
            || rest.starts_with("[https://")
            || rest.starts_with("[//"))
            && let Some(end) = rest.find(']')
        {
            let inner = &rest[1..end];
            let (url, label) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
            let label = clean(label).text;
            let label = label
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .trim()
                .to_owned();
            out.sources.push(Cited {
                url: url.trim().to_owned(),
                label,
            });
            i += end + 1;
            continue;
        }
        if rest.starts_with("{{") {
            let (len, keep) = template(rest);
            if let Some(keep) = keep {
                let inner = clean(keep);
                text.push_str(&inner.text);
                out.links.extend(inner.links);
            }
            i += len;
            continue;
        }
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |e| e + 3);
            continue;
        }
        if rest.starts_with("<ref") {
            let open_end = rest.find('>').unwrap_or(rest.len() - 1);
            i += if rest[..=open_end].ends_with("/>") {
                open_end + 1
            } else {
                rest.find("</ref>").map_or(rest.len(), |e| e + 6)
            };
            continue;
        }
        if let Some(after) = rest.strip_prefix('<')
            && after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '/')
            && let Some(end) = rest.find('>')
        {
            i += end + 1;
            continue;
        }
        if rest.starts_with("''") {
            i += rest.len() - rest.trim_start_matches('\'').len();
            continue;
        }
        if let Some((entity, ch)) = ENTITIES.iter().find(|(e, _)| rest.starts_with(e)) {
            text.push(*ch);
            i += entity.len();
            continue;
        }
        let ch = rest.chars().next().expect("non-empty rest");
        text.push(ch);
        i += ch.len_utf8();
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    out.text = collapsed
        .replace(" ,", ",")
        .replace(" .", ".")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace("()", "")
        .trim()
        .to_owned();
    out
}

const ENTITIES: [(&str, char); 7] = [
    ("&nbsp;", ' '),
    ("&amp;", '&'),
    ("&ndash;", '–'),
    ("&mdash;", '—'),
    ("&quot;", '"'),
    ("&#39;", '\''),
    ("&minus;", '−'),
];

/// Length of the template starting at `s` (which begins `{{`), counting
/// nested templates, and the text to keep from it, if any. Only wrapper
/// templates whose argument is ordinary prose keep it; everything else
/// (flags, `{{small|…}}` asides, conversions) is dropped.
fn template(s: &str) -> (usize, Option<&str>) {
    let mut depth = 0usize;
    let mut i = 0;
    let bytes = s.as_bytes();
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'}' && bytes[i + 1] == b'}' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                break;
            }
        } else {
            i += 1;
        }
    }
    if depth != 0 {
        return (s.len(), None);
    }
    let inner = &s[2..i - 2];
    let keep = inner.split_once('|').and_then(|(name, arg)| {
        matches!(name.trim().to_lowercase().as_str(), "nowrap" | "nobr").then_some(arg)
    });
    (i, keep)
}

/// A heading line: `'''Armed conflicts and attacks'''` or, on older pages,
/// `;Armed conflicts and attacks`.
///
/// Editors sometimes drop the closing quotes (2026-12-20:
/// `'''Disasters and accidents`). A non-bullet line that opens bold and has
/// no other quote run is still a heading; read otherwise, its items would
/// inherit the heading before it and be filed (or dropped) under that.
fn heading_of(line: &str) -> Option<String> {
    if let Some(rest) = line.strip_prefix(';') {
        return Some(clean(rest).text);
    }
    if line.len() >= 6 && line.starts_with("'''") && line.ends_with("'''") {
        return Some(clean(line).text);
    }
    let unclosed = line.strip_prefix("'''")?;
    (!unclosed.trim().is_empty() && !unclosed.contains("''")).then(|| clean(line).text)
}

/// A topic bullet holds only internal links and separators, e.g.
/// `*[[Myanmar civil war (2021–present)|Myanmar civil war]]` or
/// `*[[Gaza war]], [[Israel–Hamas conflict]]`. Anything citing a source is
/// an item.
fn is_topic_line(s: &str) -> bool {
    if s.contains("[http") || s.contains("[//") {
        return false;
    }
    let mut rest = s;
    let mut links = 0;
    let mut leftover = String::new();
    while let Some(start) = rest.find("[[") {
        leftover.push_str(&rest[..start]);
        match rest[start..].find("]]") {
            Some(end) => {
                links += 1;
                rest = &rest[start + end + 2..];
            }
            None => {
                leftover.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    leftover.push_str(rest);
    links > 0
        && leftover
            .split_whitespace()
            .all(|w| w == "and" || w.chars().all(|c| ",;/–-—()&:".contains(c)))
}

struct Topic {
    name: String,
    targets: Vec<String>,
}

/// Parse one day's page into raw items, in page order.
///
/// Each item is a JSON object with `day`, `category` (a [`Category::slug`]),
/// `topics` and `topic_targets` (the ongoing stories it sits under),
/// `text` (the cleaned sentence), `link_targets`, and `sources`
/// (`[{url, label}]`). Items under dropped headings are not returned.
pub fn parse_day(day: NaiveDate, wikitext: &str) -> Vec<Value> {
    let body = match (wikitext.find(ITEMS_START), wikitext.find(ITEMS_END)) {
        (Some(a), Some(b)) if a < b => &wikitext[a + ITEMS_START.len()..b],
        _ => wikitext,
    };
    let mut out = Vec::new();
    let mut category: Option<Category> = None;
    let mut stack: Vec<Topic> = Vec::new();
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("<!--") || line.starts_with("{{") {
            continue;
        }
        if let Some(heading) = heading_of(line) {
            category = Category::parse(&heading);
            stack.clear();
            continue;
        }
        let depth = line.chars().take_while(|c| *c == '*').count();
        if depth == 0 {
            continue;
        }
        let rest = line[depth..].trim();
        if rest.is_empty() {
            continue;
        }
        let cleaned = clean(rest);
        if is_topic_line(rest) {
            stack.truncate(depth - 1);
            stack.push(Topic {
                name: cleaned.text,
                targets: cleaned.links,
            });
            continue;
        }
        let Some(cat) = category else { continue };
        if cleaned.text.is_empty() {
            continue;
        }
        // An item at depth d closes every topic at depth d or deeper.
        stack.truncate(depth - 1);
        let topics = &stack[..];
        out.push(json!({
            "day": day.to_string(),
            "category": cat.slug(),
            "topics": topics.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
            "topic_targets": topics.iter().flat_map(|t| t.targets.clone()).collect::<Vec<_>>(),
            "text": cleaned.text,
            "link_targets": cleaned.links,
            "sources": cleaned
                .sources
                .iter()
                .map(|s| json!({"url": s.url, "label": s.label}))
                .collect::<Vec<_>>(),
        }));
    }
    out
}

fn str_list(v: &Value, field: &str) -> Vec<String> {
    v.get(field)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn req_str<'v>(v: &'v Value, field: &'static str) -> Result<&'v str, NormalizeError> {
    v.get(field)
        .and_then(Value::as_str)
        .ok_or(NormalizeError::MissingField(field))
}

/// The host of a URL, lowercased, without `www.` — parsed by hand so the
/// pure half of this crate needs no URL dependency.
fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("//"))?;
    let host = rest.split(['/', '?', '#', ':']).next()?.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    (!host.is_empty()).then_some(host)
}

/// 64-bit FNV-1a, for a stable per-day item key.
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The item's text led by its outermost ongoing-story topic, e.g.
/// "Myanmar civil war: A military airstrike ...". The editors' own topic
/// name is what tells a reader (and the Daily Events rundown, which sees
/// only the headline) which war a one-line item belongs to.
fn headline_text(topics: &[String], text: &str) -> String {
    match topics.first().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        Some(topic) => format!("{topic}: {text}"),
        None => text.to_owned(),
    }
}

/// Cut to at most [`HEADLINE_MAX_CHARS`] characters at a char boundary.
fn bounded(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Normalize one raw item into a country-precision record, or `None` when
/// no single country can be named for it.
///
/// Country choice is [`CountryResolver::resolve`]: the ongoing-story topics
/// first ("Myanmar civil war" → Myanmar), then the item's own weighted
/// evidence (names over demonyms, locative phrases, the leading place, wiki
/// links), and nothing at all on a tie.
pub fn normalize_item(
    v: &Value,
    resolver: &CountryResolver,
) -> Result<Option<GeoTemporalEvent>, NormalizeError> {
    let day_text = req_str(v, "day")?;
    let day = NaiveDate::parse_from_str(day_text, "%Y-%m-%d").map_err(|e| {
        NormalizeError::InvalidValue {
            field: "day",
            detail: format!("`{day_text}`: {e}"),
        }
    })?;
    let slug = req_str(v, "category")?;
    let category = Category::from_slug(slug).ok_or_else(|| NormalizeError::InvalidValue {
        field: "category",
        detail: format!("`{slug}` is not a kept category"),
    })?;
    let text = req_str(v, "text")?;
    let topics = str_list(v, "topics");
    let topic_targets = str_list(v, "topic_targets");
    let link_targets = str_list(v, "link_targets");
    let sources: Vec<(String, String)> = v
        .get("sources")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let url = s.get("url")?.as_str()?.to_owned();
                    let label = s.get("label").and_then(Value::as_str).unwrap_or("");
                    Some((url, label.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();

    let place = match resolver.resolve(&topics, &topic_targets, text, &link_targets) {
        Resolution::Country(c) => c,
        other => {
            tracing::debug!(day = day_text, outcome = ?other, "wikipedia item not placed; skipped");
            return Ok(None);
        }
    };

    let noon = NaiveTime::from_hms_opt(12, 0, 0).expect("valid time");
    let ts_utc = Utc.from_utc_datetime(&day.and_time(noon));
    let h3_cell = geo_utils::cell_for_latlon(place.lat, place.lon, H3_RESOLUTION).map_err(|e| {
        NormalizeError::InvalidValue {
            field: "country",
            detail: format!("h3 assignment failed: {e}"),
        }
    })?;
    // Keyed on the first cited URL where there is one: editors reword items
    // through the day, and a reworded item should not become a second record.
    let key_basis = sources.first().map_or(text, |(u, _)| u.as_str());
    let source_event_id = format!("{day}:{:016x}", fnv1a(key_basis));

    let mut outlet_domains: Vec<String> = Vec::new();
    for (url, _) in &sources {
        if let Some(h) = host_of(url)
            && !outlet_domains.contains(&h)
        {
            outlet_domains.push(h);
        }
    }
    let mut urls: Vec<String> = sources.iter().map(|(u, _)| u.clone()).collect();
    urls.push(page_url(day));
    let mut themes = vec![THEME.to_owned(), category.slug().to_owned()];
    if category == Category::ScienceAndTechnology {
        themes.push(core_types::SCIENCE_TECH_TOPIC.to_owned());
    }
    themes.extend(topics.iter().map(|t| bounded(t, THEME_MAX_CHARS)));

    let ev = GeoTemporalEvent {
        id: event_id(SourceId::Wikipedia, &source_event_id),
        source: SourceId::Wikipedia,
        source_event_id,
        family: SignalFamily::RecordedEvent,
        kind: category.kind(),
        themes,
        ts_utc,
        ingested_at: Utc::now(),
        lat: place.lat,
        lon: place.lon,
        location_role: LocationRole::EventSite,
        location_precision: LocationPrecision::Country,
        // The country is resolved from editors' prose, not given as a field.
        location_confidence: 0.5,
        country_iso: place.iso_a3.clone(),
        admin1: None,
        h3_cell,
        volume_count: 1,
        distinct_source_count: u32::try_from(outlet_domains.len().max(1)).unwrap_or(u32::MAX),
        severity: None,
        headline: Some(bounded(&headline_text(&topics, text), HEADLINE_MAX_CHARS)),
        outlet_domains,
        urls,
    };
    ev.validate()?;
    Ok(Some(ev))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../tests/data/sample_day.wikitext");

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()
    }

    fn matcher() -> CountryResolver {
        CountryResolver::bundled().unwrap()
    }

    fn items() -> Vec<Value> {
        parse_day(day(), SAMPLE)
    }

    #[test]
    fn page_title_uses_unpadded_day_and_month_name() {
        let d = NaiveDate::from_ymd_opt(2026, 3, 5).unwrap();
        assert_eq!(page_title(d), "Portal:Current_events/2026_March_5");
        assert_eq!(
            page_url(d),
            "https://en.wikipedia.org/wiki/Portal:Current_events/2026_March_5"
        );
    }

    #[test]
    fn clean_handles_links_sources_templates_and_quotes() {
        let c = clean(
            "The [[Tatmadaw|military]] bombs a village in [[Sagaing Region]],&nbsp;[[Myanmar]]. \
             [https://example.org/a ''The Irrawaddy'' {{small|in Burmese}}] [https://www.bbc.com/x (BBC)]",
        );
        assert_eq!(
            c.text,
            "The military bombs a village in Sagaing Region, Myanmar."
        );
        assert_eq!(c.links, ["Tatmadaw", "Sagaing Region", "Myanmar"]);
        assert_eq!(c.sources.len(), 2);
        assert_eq!(c.sources[0].label, "The Irrawaddy");
        assert_eq!(c.sources[1].label, "BBC");
        assert_eq!(c.sources[1].url, "https://www.bbc.com/x");
    }

    #[test]
    fn clean_drops_refs_comments_and_media_links() {
        let c =
            clean("A<ref name=x>cite</ref> b<ref name=y/> <!-- note -->c [[File:X.jpg|thumb]]d");
        assert_eq!(c.text, "A b c d");
        assert!(c.links.is_empty());
    }

    #[test]
    fn topic_lines_are_link_only() {
        assert!(is_topic_line(
            "[[Myanmar civil war (2021–present)|Myanmar civil war]]"
        ));
        assert!(is_topic_line("[[Gaza war]], [[Israel–Hamas conflict]]"));
        assert!(is_topic_line("[[A]] and [[B]]"));
        assert!(!is_topic_line(
            "Troops enter [[Kharkiv]]. [https://x.org (X)]"
        ));
        assert!(!is_topic_line("plain text"));
    }

    #[test]
    fn parse_keeps_event_categories_only() {
        let items = items();
        let cats: Vec<&str> = items
            .iter()
            .map(|i| i["category"].as_str().unwrap())
            .collect();
        assert!(cats.contains(&"armed_conflicts"));
        assert!(cats.contains(&"disasters"));
        assert!(
            !items
                .iter()
                .any(|i| i["text"].as_str().unwrap().contains("quarterly"))
        );
    }

    #[test]
    fn parse_nests_items_under_their_topics() {
        let items = items();
        let mmr = items
            .iter()
            .find(|i| i["text"].as_str().unwrap().contains("airstrike"))
            .expect("the Myanmar item");
        let topics: Vec<&str> = mmr["topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap())
            .collect();
        assert_eq!(topics, ["Myanmar civil war", "Sagaing offensive"]);
        // A sibling at the shallower depth gets only the outer topic.
        let sibling = items
            .iter()
            .find(|i| i["text"].as_str().unwrap().contains("Arakan Army"))
            .unwrap();
        assert_eq!(sibling["topics"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_depth_one_item_has_no_topic() {
        let items = items();
        let item = items
            .iter()
            .find(|i| i["text"].as_str().unwrap().contains("ferry"))
            .unwrap();
        assert!(item["topics"].as_array().unwrap().is_empty());
        assert_eq!(item["category"], "disasters");
    }

    #[test]
    fn countries_resolve_from_topics_first() {
        let m = matcher();
        let by_text = |needle: &str| {
            let item = items()
                .into_iter()
                .find(|i| i["text"].as_str().unwrap().contains(needle))
                .unwrap();
            normalize_item(&item, &m).unwrap()
        };
        let mmr = by_text("airstrike").expect("placed");
        assert_eq!(mmr.country_iso, "MMR");
        assert_eq!(mmr.kind, EventKind::Conflict);
        assert_eq!(mmr.location_precision, LocationPrecision::Country);
        assert!(mmr.themes.iter().any(|t| t == "Myanmar civil war"));
        assert!(
            mmr.headline
                .as_deref()
                .unwrap()
                .starts_with("Myanmar civil war: A military airstrike"),
            "{:?}",
            mmr.headline
        );
        assert_eq!(by_text("Houthi").unwrap().country_iso, "YEM");
        // Two topic countries: the one the item names wins.
        assert_eq!(by_text("Port Sudan").unwrap().country_iso, "SDN");
        // No topic: the item's own first country.
        let ferry = by_text("ferry").unwrap();
        assert_eq!(ferry.country_iso, "PHL");
        assert_eq!(ferry.kind, EventKind::Disruption);
        // No topic, no prefix.
        assert!(
            ferry
                .headline
                .as_deref()
                .unwrap()
                .starts_with("A ferry capsizes")
        );
    }

    /// Items from live Current events pages (2026-12-09..18) that the
    /// first-mention resolver got wrong or left unplaced, with citations
    /// replaced. `None` means the item must stay unresolved: no bundled
    /// geometry (Gibraltar, Dominica) or no single country (a tie).
    #[test]
    fn live_probe_regressions() {
        const PAGE: &str = include_str!("../tests/data/resolver_regressions.wikitext");
        let m = matcher();
        let items = parse_day(day(), PAGE);
        let place = |needle: &str| -> Option<String> {
            let item = items
                .iter()
                .find(|i| i["text"].as_str().unwrap().contains(needle))
                .unwrap_or_else(|| panic!("no item contains {needle:?}"));
            normalize_item(item, &m).unwrap().map(|e| e.country_iso)
        };
        let cases: &[(&str, Option<&str>)] = &[
            // Was BOL: the first country named, in "between Bolivia and Brazil".
            ("Mato Grosso", Some("BRA")),
            // Was CUB: Colombia is the country common to both topics.
            ("severs diplomatic relations", Some("COL")),
            // Was unresolved: the demonym is the only place word.
            ("Bell-412EP", Some("IDN")),
            // No 1:110m geometry: unresolved, never Spain or the UK.
            ("chief minister of Gibraltar", None),
            // Dominica, not the Dominican Republic, and unplaceable.
            ("Dominicans vote", None),
            // A flag state is not where a tanker sank.
            ("Dominica-flagged", Some("DJI")),
            // The subject outranks a passing mention of somewhere else.
            ("presidential pardons", Some("CUB")),
            ("Woolwich Crown Court", Some("GBR")),
            ("Kazungula", Some("ZMB")),
            // A locative phrase outranks the parties named first.
            ("Gomel", Some("BLR")),
            ("drone attack on Kyiv", Some("UKR")),
            ("arrives in Beijing", Some("CHN")),
            // The filing names Iran twice, but the item happened in the UK.
            ("RAF Mildenhall", Some("GBR")),
            // Two countries, equal evidence: left unresolved (rule 3).
            ("sign a trade treaty", None),
        ];
        let failures: Vec<String> = cases
            .iter()
            .filter_map(|(needle, want)| {
                let got = place(needle);
                (got.as_deref() != *want).then(|| format!("{needle}: got {got:?}, want {want:?}"))
            })
            .collect();
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn a_demonym_ranks_below_where_it_happened() {
        let m = matcher();
        let item = json!({
            "day": "2026-11-26", "category": "armed_conflicts",
            "topics": ["Russo-Ukrainian war"], "topic_targets": ["Russo-Ukrainian war"],
            "text": "Russian drones strike Kharkiv, Ukraine.", "link_targets": ["Kharkiv"],
            "sources": [],
        });
        assert_eq!(
            normalize_item(&item, &m).unwrap().unwrap().country_iso,
            "UKR"
        );
        let none = json!({
            "day": "2026-11-26", "category": "politics", "topics": [], "topic_targets": [],
            "text": "European ministers meet.", "link_targets": [], "sources": [],
        });
        assert!(normalize_item(&none, &m).unwrap().is_none());
    }

    #[test]
    fn record_carries_sources_and_a_link_back() {
        let m = matcher();
        let item = items()
            .into_iter()
            .find(|i| i["text"].as_str().unwrap().contains("airstrike"))
            .unwrap();
        let ev = normalize_item(&item, &m).unwrap().unwrap();
        assert_eq!(ev.outlet_domains, ["irrawaddy.com", "bbc.com"]);
        assert_eq!(ev.distinct_source_count, 2);
        assert_eq!(ev.urls.last().unwrap(), &page_url(day()));
        assert_eq!(ev.ts_utc.to_rfc3339(), "2026-11-26T12:00:00+00:00");
        assert!(ev.source_event_id.starts_with("2026-11-26:"));
        // Stable across a reworded item with the same citation.
        let mut reworded = item.clone();
        reworded["text"] = json!("Reworded: an airstrike in Myanmar.");
        let again = normalize_item(&reworded, &m).unwrap().unwrap();
        assert_eq!(again.id, ev.id);
    }

    #[test]
    fn headlines_are_bounded() {
        let long = "x".repeat(400);
        let b = bounded(&long, HEADLINE_MAX_CHARS);
        assert_eq!(b.chars().count(), HEADLINE_MAX_CHARS);
        assert!(b.ends_with('…'));
    }

    /// The 2026-12-21 page's one Science and technology item: kept, placed at
    /// country precision like any other, and marked as science & tech so it
    /// stays out of every event count.
    #[test]
    fn science_and_technology_items_are_kept_and_marked() {
        let text = "'''Science and technology'''\n\
*[[SpaceX Starship]] launches [[Starship flight 16|Flight 16]] from the [[Boca Chica, Texas|Boca Chica]] [[spaceport]] in [[Texas]], United States, and successfully recovers the [[Booster (rocketry)|booster]] by propulsive landing tower catch, with a planned Starship catch the following day. [https://www.space.com/space-exploration/launches-spacecraft/spacex-starship-flight-16-super-heavy-catch-starlink-satellites (Space.com)]\n";
        let items = parse_day(day(), text);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["category"], "science_and_technology");
        let ev = normalize_item(&items[0], &matcher()).unwrap().expect("placed");
        assert_eq!(ev.country_iso, "USA");
        assert_eq!(ev.family, SignalFamily::RecordedEvent);
        assert_eq!(ev.kind, EventKind::Other);
        assert_eq!(ev.location_precision, LocationPrecision::Country);
        assert!(core_types::is_science_tech(&ev.themes), "{:?}", ev.themes);
        // Other categories never carry the marker.
        assert_eq!(items_marked(&parse_day(day(), SAMPLE)), 0);
    }

    fn items_marked(items: &[Value]) -> usize {
        let m = matcher();
        items
            .iter()
            .filter_map(|i| normalize_item(i, &m).unwrap())
            .filter(|e| core_types::is_science_tech(&e.themes))
            .count()
    }

    /// The 2026-12-20 page, as published: the disasters heading lost its
    /// closing quotes, and its items used to land under "Arts and culture"
    /// (a dropped heading), so all three were lost.
    #[test]
    fn an_unclosed_bold_heading_still_starts_its_section() {
        let text = "'''Arts and culture'''\n\
*[[Censorship in Iran]]\n\
**[[Iran]] bans the sale of a video game. [https://www.cnn.com/x (CNN)]\n\
\n\
'''Disasters and accidents\n\
*Nine people are killed and a firefighter is injured in a fire at a warehouse in [[Surat]], [[Gujarat]], [[India]]. [https://www.tribuneindia.com/news/india/9-dead-after-fire-breaks-out-at-furniture-warehouse-in-gujarats-surat/ (''The Tribune'')]\n";
        let items = parse_day(day(), text);
        assert_eq!(items.len(), 1, "{items:#?}");
        assert_eq!(items[0]["category"], "disasters");
        assert!(items[0]["text"].as_str().unwrap().contains("Surat"));
        assert_eq!(
            heading_of("'''Disasters and accidents").as_deref(),
            Some("Disasters and accidents")
        );
        // Bold that closes mid-line is prose, not a heading.
        assert_eq!(heading_of("'''Bold''' and then text"), None);
        assert_eq!(heading_of("'''"), None);
    }

    #[test]
    fn missing_markers_fall_back_to_whole_text() {
        let text = "'''Disasters and accidents'''\n*A ferry sinks off the [[Philippines]]. [https://x.org (X)]";
        assert_eq!(parse_day(day(), text).len(), 1);
    }
}
