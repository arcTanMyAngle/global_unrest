//! Offline resolver probe: resolve every item of saved Current events pages.
//!
//! Save pages as `<dir>/<YYYY>_<Month>_<D>.wikitext` (the raw wikitext from
//! `https://en.wikipedia.org/w/index.php?title=Portal:Current_events/<day>&action=raw`),
//! then run
//!
//! ```sh
//! cargo run -p source-wikipedia --example resolve_probe -- <dir>
//! ```
//!
//! Prints one tab-separated line per item: day, outcome (an ISO alpha-3, or
//! `UNPLACEABLE:<place>`, `TIED`, `NONE`), category, and the item text; the item-evidence
//! score of every candidate, and the topic targets; then a total. Pure and offline: it reads files and never touches the network.

use chrono::NaiveDate;
use source_wikipedia::{CountryResolver, Resolution, parse_day};

fn strings(v: &serde_json::Value, field: &str) -> Vec<String> {
    v[field]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: resolve_probe <dir of YYYY_Month_D.wikitext files>");
        std::process::exit(2);
    };
    let resolver = CountryResolver::bundled().expect("bundled gazetteer");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("readable dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "wikitext"))
        .collect();
    files.sort();
    let (mut total, mut placed) = (0usize, 0usize);
    for path in files {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let Ok(day) = NaiveDate::parse_from_str(&stem, "%Y_%B_%-d") else {
            eprintln!("skipping {}: not a <YYYY>_<Month>_<D> name", path.display());
            continue;
        };
        let text = std::fs::read_to_string(&path).expect("readable file");
        for item in parse_day(day, &text) {
            let outcome = resolver.resolve(
                &strings(&item, "topics"),
                &strings(&item, "topic_targets"),
                item["text"].as_str().unwrap_or(""),
                &strings(&item, "link_targets"),
            );
            let label = match outcome {
                Resolution::Country(c) => {
                    placed += 1;
                    c.iso_a3.clone()
                }
                Resolution::Unplaceable(p) => format!("UNPLACEABLE:{p}"),
                Resolution::Tied => "TIED".to_owned(),
                Resolution::NoCountry => "NONE".to_owned(),
            };
            total += 1;
            let scores = resolver
                .item_scores(
                    item["text"].as_str().unwrap_or(""),
                    &strings(&item, "link_targets"),
                )
                .iter()
                .map(|(c, s)| format!("{c}={s}"))
                .collect::<Vec<_>>()
                .join(",");
            println!(
                "{day}\t{label}\t{}\t{}\t[{scores}] topics={:?}",
                item["category"].as_str().unwrap_or(""),
                item["text"].as_str().unwrap_or(""),
                strings(&item, "topic_targets"),
            );
        }
    }
    println!("TOTAL items={total} placed={placed}");
}
