# Roadmap

This is the milestone record, the open operational items, and the optional
work after 1.0. Use the README and [DEVELOPMENT.md](DEVELOPMENT.md) for current
behavior and commands, [CHANGELOG.md](../CHANGELOG.md) and `git log` for what
changed when, and [ENGINEERING_NOTES.md](ENGINEERING_NOTES.md) for build and
source landmines.

**Versioning.** Releases were milestone-tied (`0.<milestone>.0`). The finish
line was released as **v1.0.0**, the first tag ever pushed. Work after it is
optional and versioned normally.

## Shipped

| Area | Status |
|---|---|
| M0–M7 | Scaffold, offline fixture pipeline, transparent scoring, live GDELT, worker/API/Compose services, ACLED + NOAA, CI/release/cargo-deny, API hardening. |
| V1–V3 | Timeline and anomaly reading, analytical views, layer identity, orientation, reading guidance. |
| Sources | IODA, Telegram aggregate chatter (Bluesky opt-in), UCDP GED, Wikipedia Portal:Current events, city crime counts (SF, Seattle, Austin, Dallas). ACLED is worker/API-only. |
| Daily Events, Media | Opt-in Gemini day digests; transient, user-directed public-video lookup with a Windows published-embed player. |
| M8 | Source attribution, Settings/About, CI benches, ingest-tick profiling (quiet tick 397 ms → 8 ms), chatter segmentation for unsegmented scripts, basemap Phases 1–2 ([BASEMAP.md](BASEMAP.md)). |
| M9, M9.1 A4 | The signal-family contract (below) and the GDELT coverage ledger with a bounded GKG backfill. |
| UI polish | In-app key setup, plain-language map controls, Natural Earth label anchors, left sidebar, visible Media failures, on-map source popup. |
| v1.0.0 | Released 2026-12-20 (tag dated 2026-12-19). |
| Unreleased (post-1.0) | UI rework and the agent build queue; see [CHANGELOG.md](../CHANGELOG.md) Unreleased. |

### M9: Truth — the signal contract

Closed. Media attention, discrete events, official alerts, and aggregate
chatter are separate families with their own units, location roles, and
scoring membership — see [SIGNAL_MODEL.md](SIGNAL_MODEL.md) before touching
any of them. GDELT uses GKG 2.1, not GEO 2.0, which is a dead endpoint
([ADR-0002](adr/0002-gdelt-gkg-over-geo.md)). No window-level DOC/GKG
pseudo-join ships; there is no shared record key.

## Released: v1.0.0

v1.0.0 was tagged on 2026-12-19 and released on 2026-12-20. The `release.yml`
run passed all three stages: validate-tag, desktop-binaries, and
ghcr-images. The working tree was landed and pushed, the CI matrix legs were
fixed, and the Dependabot backlog of that time (#8, #9, #14, #17, #19) was
cleared. Correctness items F1–F5 shipped in the release; see
[CHANGELOG.md](../CHANGELOG.md).

Post-1.0 work on `main` is listed under Unreleased in CHANGELOG.md.

## Open operational items

- **GDELT dump stamp offset.** The dump stamped `T` is uploaded about 12
  minutes *before* `T`, so the coverage ledger's `[T, T+15m)` window may
  really describe `[T-15m, T)`. Record counts are unaffected, but the GKG
  backfill reads the ledger. Check `DATEADDED` against upload time before
  shifting it.
- **Live confirmations** (Sonnet, wall-clock only). Run the desktop with
  `RUST_LOG=info` and check the logs, because mock suites cover wire shapes,
  not real replies.
  - Wikipedia current events on a busy news day: check the country
    resolution rate. An offline 41-day replay (560 items) placed 541 (96.6%).
  - A short smoke: every source but Bluesky polls at start, and GDELT
    Events/GKG cycles log no 404. Fake-clock tests in the desktop
    `ingest/lanes.rs` already cover the cadences.
  - UCDP end to end stays **blocked until you request a token** (email the
    maintainer). Without `UCDP_ACCESS_TOKEN` the source stays off.

## After 1.0 (optional)

None of this is required to call the project finished. Each item is
independently shippable.

- **Performance** (Opus). Theme-filtered `query_buckets` is memoized in the
  storage actor per theme set and data generation, so window changes only
  trim it; the first query per theme set or per ingest still scores the
  theme's full history (rows pre-filtered in SQL), which keeps spike
  cold-start for young themes. The 28-day baseline is the per-tick floor (~4 s at 100k
  events/day); fixing it means seeding from `region_buckets`, an `analytics`
  API change. Both must tolerate out-of-order backfill (SIGNAL_MODEL.md).
  Storage `do_ingest` reads every stored event id per batch, and a restart
  re-polls every source at once (UCDP 120 d, crime 30 d lookbacks); start
  those two from their last success if restart loops become common.
- **Basemap Phase 3**: a bounded GIBS disk cache plus a Settings surface
  ([BASEMAP.md](BASEMAP.md)).
- **Crime cities** (probed live 2026-12-22; each needs an owner's decision on
  terms before it lands):
  - **Chicago** (`data.cityofchicago.org`, `ijzp-q8t2`, `date` timestamp,
    `primary_type`) fits the adapter. Its Data Terms of Use
    (chicago.gov/city/en/narr/foia/data_disclaimer.html) allow derivative
    apps, but require a fixed disclaimer wherever the app is downloaded and
    an indemnity of the City by the user. It publishes about seven days
    behind and its newest day is partial, so it needs a per-city settle
    window of about 10 days (the shared `SETTLE_DAYS` is 3). The classifier
    also needs `BATTERY`, `CRIMINAL DAMAGE` and `DECEPTIVE PRACTICE`.
  - **Los Angeles** has a replacement table, the LAPD NIBRS Offenses Dataset
    (`k7nn-b2ep`, `date_occ`, `nibr_description` or `crime_against`), one
    row per offense, about 11 days behind. The portal publishes no licence or
    terms page.
  - **New York** (`5uac-w243`) updates quarterly (latest day 2026-09-30),
    so a 30-day lookback finds nothing; it does not fit this adapter.
- **Telegram pack contents** (resistance/militia, junta, Thai deep south,
  narco). The catalog schema already exists. Each handle needs its terms and
  live status verified before it lands.
- **`source-feeds`**: a generic RSS/Atom/JSON adapter, configured as rows and
  reusing `PlaceMatcher`/`TOPICS`. Use Liveuamap or Deep South Watch only if
  they are machine-readable and their terms allow reuse; otherwise use the
  allowlisted `liveuamap` Telegram channel, and never scrape. Checked and
  rejected: ReliefWeb (410/403), EMM/Medisys (403), NewsAPI-class services
  (their terms forbid retention). Possible bounded layers: OCHA HDX and UNHCR
  ODP.
- **M11 silence zones**: a composite absence layer over A0's
  `family_buckets`/`family_baselines`. It needs a dense candidate universe
  built from warm baselines, and per-slot source health that suppresses on
  any deficit (failure must never read as silence). It must be
  precision-aware (a country centroid is not a country), have a minimum
  expected volume, and count only positive corroboration (an observed IODA
  outage counts; a missing weather alert does not). Render it hollow or
  hatched, and show "warming up" until `MIN_BASELINE_DAYS` of healthy
  collection exist.
- **Scheduler and SOCKS5 transport**: bounded concurrency, at most one
  in-flight job per source, cancellation. The proxy must fail closed via
  `LES_SOCKS5_PROXY`, and `.onion` needs `socks5h://` (proxy-side DNS).
  WebSockets must be handed the SOCKS stream, and Telegram needs the
  grammers `proxy` feature. Redact proxy credentials.
- **Nostr + fediverse chatter**, experimental. Dedup ids before counting,
  label relay/instance lists as sampled coverage, and verify Nostr
  signatures.

## Parked

- **M12 voluntary on-scene publishing.** It would start with a threat model
  and a safety-reviewed prototype. Requirements: publisher authentication and
  provenance; review states instead of a truth badge; approximate or delayed
  location by default; moderation and anti-impersonation;
  correction/retraction distribution; legal review before any hosted
  deployment. Covert tracking and location inference stay out of scope.
- **DrugsData**: needs written permission to reuse, and there are no new
  samples before 2027. The `Measurement` family is declared; no adapter will
  be built without permission.
- **Basemap Phase 4** (Web-Mercator warp) and **moving layers** (CelesTrak,
  AIS): build only on demand, with a thinning, precision, and privacy design
  first.
- **Telegram grammers glue test.** The seam has eleven fake-driven tests;
  `live.rs` is covered by `cargo check -p source-telegram --features live`
  and live runs. **Local `compose-smoke`** is covered by CI.

## Standing risks

1. Bundled DuckDB MSVC builds are slow. Mitigated by a workspace dependency,
   CI caching, and crate boundaries.
2. eframe/wgpu lockstep churn. Mitigated by pins and dedicated upgrade PRs.
3. The egui performance cliff. Mitigated by cached meshes and a perf smoke
   test.
4. DuckDB cross-process locking. Mitigated by the single-writer rule and the
   Parquet handoff.
5. Sources that geocode to centroids. Mitigated by the precision contract.
6. No GPU in CI. Mitigated by headless pipeline tests.
7. Coverage bias read as ground truth. Mitigated by component separation,
   confidence badges, and in-app disclosure.

## Quality bar

Every change keeps `scripts/gates.ps1 -Matrix` green (the gate list in
[DEVELOPMENT.md](DEVELOPMENT.md#common-commands) plus the feature union CI
runs). Fixtures remain the deterministic offline regression base; the desktop
remains live-data-only.
