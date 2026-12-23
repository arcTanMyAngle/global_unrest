//! GDELT 2.0 Mentions 15-minute CSV-zip dumps — reporting breadth for the
//! events the Events path already stored.
//!
//! GDELT writes an Events row once, the first time it sees the event, so the
//! `NumSources` it carries is almost always 1 (see [`crate::events`]). The
//! Mentions file of every later window lists each article that mentions an
//! event again, by `GLOBALEVENTID`. About half of a window's mentions refer
//! to events first seen in earlier windows, so counting distinct outlets
//! across windows is how an event's breadth of reporting grows after first
//! sight (measured on real dumps, 2026-12-23: same-window mentions reproduce
//! the export's `NumSources` exactly).
//!
//! Only three things are kept per mention: the event id, the outlet name
//! (`MentionSourceName`, normalized), and the mention time. **No URL, tone,
//! offsets or text** — the mention's article identifier is never read past
//! the column split. Breadth is how many outlets reported an event, never
//! whether it happened.
//!
//! Parsing is pure and offline-testable; only
//! [`crate::GdeltSource::fetch_mentions_from`] touches the network.

use std::collections::HashSet;

use chrono::NaiveDateTime;

use crate::events::DumpRef;

/// GDELT 2.0 Mentions rows have 16 tab-separated columns. Column indices we
/// read (0-based), from the GDELT 2.0 Mentions codebook:
const COL_GLOBALEVENTID: usize = 0;
const COL_MENTIONTIMEDATE: usize = 2;
const COL_MENTIONSOURCENAME: usize = 4;
/// Columns a row must reach for the fields above to exist. Rows are
/// normally 16 wide; only the first five matter here.
const MIN_COLUMNS: usize = COL_MENTIONSOURCENAME + 1;

/// One outlet's mention of one GDELT event: no URL, no tone, no text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// GDELT `GLOBALEVENTID`, as written in the Events export (the
    /// `source_event_id` of the stored event).
    pub global_event_id: String,
    /// `MentionSourceName`, lowercased with any leading `www.` removed.
    pub outlet: String,
    /// `MentionTimeDate`, epoch seconds.
    pub seen_epoch_s: i64,
}

/// What one Mentions file yielded: the mentions, plus how many rows could
/// not be read (too few columns, no event id, outlet or time).
#[derive(Debug, Default)]
pub struct ParsedMentions {
    pub mentions: Vec<Mention>,
    pub skipped: usize,
}

/// The Mentions URL among the dump refs (`*.mentions.CSV.zip`).
pub fn mentions_url(refs: &[DumpRef]) -> Option<&str> {
    refs.iter()
        .map(|r| r.url.as_str())
        .find(|u| u.ends_with(".mentions.CSV.zip"))
}

/// Outlet name as stored: trimmed, lowercased, `www.` dropped. `None` when
/// nothing is left.
pub fn normalize_outlet(name: &str) -> Option<String> {
    let lower = name.trim().to_lowercase();
    let outlet = lower.strip_prefix("www.").unwrap_or(&lower).trim();
    (!outlet.is_empty()).then(|| outlet.to_owned())
}

/// Parse an unzipped Mentions file. Each (event, outlet) pair is kept once,
/// at its first row: a second article from the same outlet adds no breadth.
pub fn parse(csv: &str) -> ParsedMentions {
    let mut out = ParsedMentions::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for row in crate::events::rows(csv) {
        match parse_row(row) {
            Some(m) => {
                if seen.insert((m.global_event_id.clone(), m.outlet.clone())) {
                    out.mentions.push(m);
                }
            }
            None => out.skipped += 1,
        }
    }
    out
}

/// One row, or `None` when it lacks an id, outlet or readable time.
fn parse_row(row: &str) -> Option<Mention> {
    let cols: Vec<&str> = row.splitn(MIN_COLUMNS + 1, '\t').collect();
    if cols.len() < MIN_COLUMNS {
        return None;
    }
    let id = cols[COL_GLOBALEVENTID].trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seen = NaiveDateTime::parse_from_str(cols[COL_MENTIONTIMEDATE].trim(), "%Y%m%d%H%M%S")
        .ok()?
        .and_utc()
        .timestamp();
    Some(Mention {
        global_event_id: id.to_owned(),
        outlet: normalize_outlet(cols[COL_MENTIONSOURCENAME])?,
        seen_epoch_s: seen,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16-column Mentions row shaped like the real files.
    fn row(id: &str, when: &str, outlet: &str) -> String {
        [
            id,
            "20261223101500",
            when,
            "1",
            outlet,
            "https://example.invalid/story/1",
            "3",
            "-1",
            "120",
            "88",
            "1",
            "50",
            "2412",
            "-4.21",
            "",
            "",
        ]
        .join("\t")
    }

    #[test]
    fn selects_the_mentions_file_from_lastupdate() {
        let refs = crate::events::parse_lastupdate(
            "1 a http://data.gdeltproject.org/gdeltv2/20261223101500.export.CSV.zip\n\
             2 b http://data.gdeltproject.org/gdeltv2/20261223101500.mentions.CSV.zip\n\
             3 c http://data.gdeltproject.org/gdeltv2/20261223101500.gkg.csv.zip",
        )
        .unwrap();
        assert_eq!(
            mentions_url(&refs),
            Some("http://data.gdeltproject.org/gdeltv2/20261223101500.mentions.CSV.zip")
        );
        assert_eq!(mentions_url(&refs[..1]), None);
    }

    #[test]
    fn parses_real_shaped_rows_keeping_no_url_or_tone() {
        let csv = format!(
            "{}\n{}\n",
            row("1283471234", "20261223103000", "WWW.Example-News.com"),
            row("1283471235", "20261223103000", "bbc.co.uk"),
        );
        let parsed = parse(&csv);
        assert_eq!(parsed.skipped, 0);
        assert_eq!(
            parsed.mentions,
            vec![
                Mention {
                    global_event_id: "1283471234".into(),
                    outlet: "example-news.com".into(),
                    seen_epoch_s: NaiveDateTime::parse_from_str("20261223103000", "%Y%m%d%H%M%S")
                        .unwrap()
                        .and_utc()
                        .timestamp(),
                },
                Mention {
                    global_event_id: "1283471235".into(),
                    outlet: "bbc.co.uk".into(),
                    seen_epoch_s: parsed.mentions[0].seen_epoch_s,
                },
            ]
        );
    }

    #[test]
    fn dedupes_event_outlet_pairs_across_case_and_www() {
        let csv = [
            row("7", "20261223103000", "example.com"),
            row("7", "20261223104500", "WWW.EXAMPLE.COM"),
            row("7", "20261223103000", "other.org"),
            row("8", "20261223103000", "example.com"),
        ]
        .join("\n");
        let parsed = parse(&csv);
        let pairs: Vec<(&str, &str)> = parsed
            .mentions
            .iter()
            .map(|m| (m.global_event_id.as_str(), m.outlet.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("7", "example.com"),
                ("7", "other.org"),
                ("8", "example.com")
            ]
        );
    }

    #[test]
    fn unreadable_rows_are_counted_not_kept() {
        let csv = [
            row("9", "20261223103000", "   "),          // empty outlet
            row("9", "20261223103000", "www."),         // nothing left
            row("", "20261223103000", "a.com"),         // no id
            row("x1", "20261223103000", "a.com"),       // not an id
            row("9", "not-a-time", "a.com"),            // bad time
            "9\t20261223101500\t20261223103000".into(), // too few columns
            row("9", "20261223103000", "a.com"),
        ]
        .join("\n");
        let parsed = parse(&csv);
        assert_eq!(parsed.skipped, 6);
        assert_eq!(parsed.mentions.len(), 1);
        assert_eq!(parsed.mentions[0].outlet, "a.com");
    }

    #[test]
    fn normalize_outlet_trims_lowercases_and_strips_www() {
        assert_eq!(normalize_outlet(" WWW.Foo.COM "), Some("foo.com".into()));
        assert_eq!(
            normalize_outlet("BBC Monitoring"),
            Some("bbc monitoring".into())
        );
        assert_eq!(normalize_outlet(""), None);
    }
}
