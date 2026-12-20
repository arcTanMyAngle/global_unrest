//! Golden test for the GDELT DOC 2.0 path against a committed **synthetic**
//! `artlist` response (`tests/data/doc_artlist_sample.json`). This is the
//! offline acceptance harness for M3 step 1 — it never touches the network.
//!
//! The fixture mirrors the real DOC 2.0 JSON shape (all synthetic; `.example`
//! domains, `[synthetic]` titles). One record carries an unmapped
//! `sourcecountry` ("Atlantis") to prove an unknown publisher country keeps
//! the article — ungeocoded, with no point and no region — rather than
//! discarding it (M9.1 A3). The test appends one genuinely malformed article
//! (a non-string `sourcecountry`) to prove a bad record still fails **alone**
//! rather than aborting the batch.

use core_types::{
    EventKind, LocationPrecision, LocationRole, NormalizeError, RawRecord, SignalFamily, SourceId,
    UNLOCATED_H3_CELL, event_id,
};
use source_gdelt::doc;

fn sample_body() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/doc_artlist_sample.json");
    std::fs::read_to_string(path).expect("committed DOC sample fixture")
}

#[test]
fn doc_artlist_normalizes_and_keeps_unknown_countries_unlocated() {
    let mut articles = doc::articles(&sample_body()).unwrap();
    assert_eq!(articles.len(), 5, "fixture has five articles");

    // One malformed record, placed mid-batch so the records after it prove
    // normalization carried on: a copy of the first article with a
    // `sourcecountry` of the wrong JSON type.
    let mut malformed = articles[0].clone();
    malformed["url"] = serde_json::json!("https://globalwire.example/a/malformed");
    malformed["sourcecountry"] = serde_json::json!(42);
    articles.insert(2, malformed);

    // Stamp a query theme onto every article, as the fetcher does, then
    // normalize each, partitioning successes from failures.
    let mut events = Vec::new();
    let mut failures = Vec::new();
    for mut article in articles {
        doc::stamp_themes(&mut article, &["PROTEST".into()]);
        match doc::normalize(&article) {
            Ok(e) => events.push(e),
            Err(e) => failures.push(e),
        }
    }

    // All five fixture articles normalize: an unknown publisher country is
    // not a malformed record. (Before M9.1 A3 the "Atlantis" record failed
    // here and the whole article was discarded.) The malformed one fails, on
    // its own, with the field named.
    assert_eq!(events.len(), 5);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(matches!(
        failures[0],
        NormalizeError::InvalidValue {
            field: "sourcecountry",
            ..
        }
    ));

    // Every event is a GDELT attention observation, never a point.
    for e in &events {
        assert_eq!(e.source, SourceId::Gdelt);
        assert_eq!(e.family, SignalFamily::MediaAttention);
        assert_eq!(e.kind, EventKind::NewsAttention);
        // DOC resolves the *publisher's* country, not the story's place.
        assert_eq!(e.location_role, LocationRole::PublisherOrigin);
        assert!(!e.location_precision.renders_as_point());
        assert_eq!(e.themes, vec!["protest"]);
        assert_eq!(e.volume_count, 1);
        assert_eq!(e.urls.len(), 1);
    }

    // The four mapped countries are country-precision; the fifth is
    // unlocated: no coordinates, no country, no region cell.
    let (located, unlocated): (Vec<_>, Vec<_>) = events
        .iter()
        .partition(|e| e.location_precision.is_located());
    assert_eq!(located.len(), 4);
    for e in &located {
        assert_eq!(e.location_precision, LocationPrecision::Country);
        assert_ne!(e.h3_cell, UNLOCATED_H3_CELL);
    }
    let [atlantis] = unlocated[..] else {
        panic!(
            "expected exactly one unlocated record, got {}",
            unlocated.len()
        );
    };
    assert_eq!(atlantis.location_precision, LocationPrecision::Unlocated);
    assert_eq!(atlantis.h3_cell, UNLOCATED_H3_CELL);
    assert_eq!((atlantis.lat, atlantis.lon), (0.0, 0.0));
    assert_eq!(atlantis.country_iso, "");
    assert_eq!(atlantis.outlet_domains, vec!["open-dispatch.example"]);
    assert_eq!(
        atlantis.headline.as_deref(),
        Some("[synthetic] Report from an unmapped territory")
    );

    // Spot-check the first record end to end.
    let paris = &events[0];
    assert_eq!(paris.country_iso, "FRA");
    assert_eq!(paris.source_event_id, "https://globalwire.example/a/1001");
    assert_eq!(paris.id, event_id(SourceId::Gdelt, &paris.source_event_id));
    assert_eq!(paris.outlet_domains, vec!["globalwire.example"]);

    // ISO codes across the batch (order preserved; the unlocated record has
    // none).
    let isos: Vec<&str> = events.iter().map(|e| e.country_iso.as_str()).collect();
    assert_eq!(isos, ["FRA", "KEN", "IDN", "USA", ""]);
}

#[test]
fn reingest_is_idempotent_by_url() {
    // The same article seen twice must produce the same stable id (dedup key).
    let articles = doc::articles(&sample_body()).unwrap();
    let a = doc::normalize(&articles[0]).unwrap();
    let b = doc::normalize(&articles[0]).unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(a.source_event_id, b.source_event_id);
}

#[test]
fn rejects_foreign_record() {
    // The trait dispatch handles GDELT DOC + Events rows, but must refuse a
    // record from another source entirely.
    use core_types::SignalSource;
    let src = source_gdelt::GdeltSource::new().unwrap();
    let err = src
        .normalize(&RawRecord::AcledJson(serde_json::json!({"x": 1})))
        .unwrap_err();
    assert!(matches!(
        err,
        NormalizeError::InvalidValue {
            field: "record",
            ..
        }
    ));
}
