# Roadmap

This is the plan to finish the project and the milestone record. Use the
README and [DEVELOPMENT.md](DEVELOPMENT.md) for current behavior and commands,
[CHANGELOG.md](../CHANGELOG.md) and `git log` for what changed when, and
[ENGINEERING_NOTES.md](ENGINEERING_NOTES.md) for build and source landmines.

**Versioning.** Releases were milestone-tied (`0.<milestone>.0`). The finish
line below is released as **v1.0.0**, the first tag ever pushed; work after it
is optional and versioned normally.

## Shipped

| Area | Status |
|---|---|
| M0–M7 | Scaffold, offline fixture pipeline, transparent scoring, live GDELT, worker/API/Compose services, ACLED + NOAA, CI/release/cargo-deny, API hardening. |
| V1–V3 | Timeline and anomaly reading, analytical views, layer identity, orientation, reading guidance. |
| Sources | IODA, Bluesky and Telegram aggregate chatter, UCDP GED, Wikipedia Portal:Current events, city crime counts (SF, Seattle, Austin, Dallas). ACLED is worker/API-only. |
| Daily Events, Media | Opt-in Gemini day digests; transient, user-directed public-video lookup with a Windows published-embed player. |
| M8 | Source attribution, Settings/About, CI benches, ingest-tick profiling (quiet tick 397 ms → 8 ms), chatter segmentation for unsegmented scripts, basemap Phases 1–2 ([BASEMAP.md](BASEMAP.md)). |
| M9, M9.1 A4 | The signal-family contract (below) and the GDELT coverage ledger with a bounded GKG backfill. |
| UI polish | In-app key setup, plain-language map controls, Natural Earth label anchors, left sidebar, visible Media failures, on-map source popup. |

### M9: Truth — the signal contract

Closed. Media attention, discrete events, official alerts, and aggregate
chatter are separate families with their own units, location roles, and
scoring membership — see [SIGNAL_MODEL.md](SIGNAL_MODEL.md) before touching
any of them. GDELT uses GKG 2.1, not GEO 2.0, which is a dead endpoint
([ADR-0002](adr/0002-gdelt-gkg-over-geo.md)). No window-level DOC/GKG
pseudo-join ships; there is no shared record key.

## Finish line (v1.0.0)

Ordered; each phase ends at a green, committable checkpoint. Model routing
follows [.claude/MODEL_ROUTING.md](../.claude/MODEL_ROUTING.md). Every
code-changing step ends with `scripts/gates.ps1 -Matrix` exiting 0.

Helper scripts (all `powershell -ExecutionPolicy Bypass -File scripts/<name>.ps1`):
`status` one-screen state · `gates` quality gates with a compact table ·
`cleanup` merged worktrees/branches (`-Remote` for dead Dependabot branches) ·
`setup-signing` SSH commit signing · `release` version bump, CHANGELOG close,
signed commit and tag (never pushes).

### Phase 0 — land the working tree (you)

The M10 work is uncommitted (about 50 modified files plus new crates). As of
2026-12-15, all 14 gate steps pass after `cargo fmt` and a `serde_json`
1.0.157 bump (RUSTSEC-2026-0649/0650/0659) and lockfile bumps for two crates yanked upstream.

1. Optional: `setup-signing -Register` for SSH commit signing. The `main`
   ruleset (checked 2026-12-19) blocks deletion and force-pushes and runs a
   code-quality check; it does not require signed commits. Pushing uses HTTPS
   through `gh`.
2. Commit the tree (signed). Then push `main`.
3. Watch the first CI run. The last three `main` runs failed on cargo-deny
   (now fixed) and ten feature-matrix legs whose logs had expired. If a leg
   still fails, fix it before going further (**Opus**: feature wiring).

### Phase 1 — repository hygiene (Sonnet, ~30 min)

- `cleanup -Remote`: deletes three Dependabot branches whose PRs are closed.
- Open Dependabot PRs: close **#17** (zip 9 already landed on `main`); merge
  **#14** once the tree lands — the eframe/egui 0.36.2 bump is redone locally
  as a lockfile-only change (wgpu stays on 30; desktop builds, links, and
  tests pass), and the Phase 3 live run covers it at runtime; merge **#9** (checkout v7) and **#8** (release actions) only if they
  keep the SHA pins in `release.yml`; rebase **#19** (15-crate group) and
  merge it when CI is green.
- Done when `status` shows no open PRs, or only PRs you parked on purpose.

### Phase 2 — last correctness items (Opus)

- **F1 — done.** Media's dead Bluesky leg was removed; the page searches GDELT and, when configured, Telegram.
- **F2 — done.** An unrecognised DOC `sourcecountry` now keeps the article at `LocationPrecision::Unlocated` (no point, no region) instead of discarding it.
- **F3 — done.** The GDELT Events/GKG "404 Not Found" cycles (22 of 29 in one live run) are fixed: dumps come from `storage.googleapis.com`, past the edge's cached 404s, with a bounded step-back (ENGINEERING_NOTES).
- **F4 — done.** Wikipedia items are placed by a scored, tie-refusing country resolver instead of first-country-named.
- **F5 — done.** DOC yield and diagnosability: the connect timeout (which
  includes TLS) is 20 s, past DOC's measured 9-10 s handshake, and the status
  line keeps the error's cause chain. A shared in-app limiter was ruled out:
  there is one DOC call per cycle, and DOC sheds load server-side. GDELT's
  "54 of ~500 rows" is correct: only CAMEO root 14-20 rows with a geocode
  are kept (502 rows, 56 CAMEO, 54 geocoded in the measured dump).
- **Open (post-1.0 is fine):** the dump stamped `T` is uploaded about 12
  minutes *before* `T`, so the coverage ledger's `[T, T+15m)` window may
  really describe `[T-15m, T)`. It does not change record counts, but the GKG
  backfill reads the ledger. Check `DATEADDED` against upload time before
  shifting it.

### Phase 3 — live confirmation runs (Sonnet, wall-clock only)

Run the desktop with `RUST_LOG=info` and check the logs. Mock suites cover
wire shapes, not real replies.

- Wikipedia current events on a busy news day: country resolution rate. An
  offline 41-day replay (560 items) places 541 (96.6%); the rest are
  deliberate ties, unmappable places, or no country named. Confirm live.
- Cadences: **covered** by fake-clock tests in the desktop `ingest.rs`
  (crime at start and every 12 h, backoff, no starvation), so no 12-hour
  run is needed. A short live smoke suffices: every source but Bluesky polls
  at start, and GDELT Events/GKG cycles log no 404.
- UCDP end to end: **blocked until you request a token** (email to the
  maintainer). Ship without it if needed; the source stays off without
  `UCDP_ACCESS_TOKEN`.

### Phase 4 — release (you)

`release -Version 1.0.0 -Title "..."`, then push `main` and the tag. Done
when `release.yml` passes all three stages (validate-tag, desktop-binaries,
ghcr-images) and a GitHub release exists.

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
- **Crime cities**: add Chicago and New York once their data licences are
  confirmed. Los Angeles retired its dataset; add it only if a replacement
  appears.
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
