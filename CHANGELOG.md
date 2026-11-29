# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning is
milestone-tied (`0.<milestone>.0`) per [docs/ROADMAP.md](docs/ROADMAP.md),
not strict [SemVer](https://semver.org/) — this is a portfolio/research
project with no published crate API to stabilize against.

## [Unreleased]

### Added

- **UCDP GED live source** (M10): `crates/source-ucdp` ingests curated
  georeferenced conflict events from the UCDP Georeferenced Event Dataset —
  the verified ACLED-analogue for regions ACLED covers thin or an account is
  date-restricted (DRC/Great Lakes, the Sahel, the Horn). Behind the
  `ucdp-live` feature (on by default on the desktop, opt-in on the worker)
  with `UCDP_ACCESS_TOKEN`, a free personal token sent as the
  `x-ucdp-access-token` header and never logged. `where_prec` maps onto the
  point-vs-region precision contract (centroid precisions shade regions,
  never render as points), Gleditsch–Ward numeric country ids resolve through
  a new table (historical states map to their ISO successor; unknown codes
  keep the row with an empty country rather than guessing), and the open
  research-reuse licence means UCDP rows — unlike ACLED's — are permitted
  into the Daily Events third-party request path. Polls daily (yearly freeze
  plus monthly candidates). Settings, About, the attribution table, and a
  fifth marker glyph (pentagon) landed with it, plus a mock-server test
  suite and a `ucdp-live-mock` CI leg.
- **Telegram classified channel catalog** (M10, ADR-0001 item 1): setting
  `LES_TELEGRAM_CHANNEL_CATALOG` to a TOML file replaces the compiled-in
  neutral allowlist for both Telegram ingest and the Media page lookup.
  Each `[[channel]]` row must declare `id`, `handle`, `class`
  (`monitor`/`outlet`/`partisan`/`combatant`/`state`), `region` (the
  channel's beat as provenance — never a post's geolocation), and
  `cadence_secs`; a file with a missing or blank class/region, an
  `unspecified` class, a malformed handle, or a duplicate id/handle fails to
  load rather than silently defaulting provenance. Volume from partisan,
  combatant, and state channels rolls up into its own claims lane, out of
  the neutral chatter aggregate, and their Media results carry the class in
  the attribution line (for example `@somechannel · Partisan`).
- GDELT GKG 2.1 story-location attention (M9.1), behind the opt-in `gkg-live`
  feature on both `global-signal-desktop` and `workers` (off by default: ~470
  MB/day of download when on). `source-gdelt::gkg` parses
  `V2EnhancedLocations` per-mention precision and emits `MediaAttention`
  records with `LocationRole::MentionedPlace` — attention at the places a
  story is *about*, not the outlet's country. Country-type mentions stay
  `Country` precision (they shade, never render as points), one record is
  emitted per distinct (article, place) mention, and themes stay
  document-level. `RawRecord::GdeltGkgCsv` and `GdeltSource::fetch_gkg` carry
  the new path, discovered through the existing `lastupdate.txt` pointer. DOC's
  `PublisherOrigin` quarantine stays in force (docs/SIGNAL_MODEL.md).
- A **coverage ledger** (M9.1 A4, migration `0005_coverage_ledger`): each
  GDELT leg (`doc`, `events`, `gkg`) records the windows it actually fetched,
  keyed by `(provider, config hash, adapter version, start, end, status)` with
  an ETag/filename `detail` — a scalar backfill marker cannot express gaps,
  failed windows, truncation, or a query change. Both fetch cycles record
  every window, and the worker gains a bounded, restartable GKG backfill pass
  (`LES_GKG_BACKFILL_START`/`LES_GKG_BACKFILL_MAX`, off by default) driven by
  `sched::backfill_windows` subtracting the ledger's `ok` windows.
- The Media page gains one-click **topic chips** (war, crime, protest, flood,
  earthquake, wildfire, storm) and a labelled **"search YouTube
  for this place"** link. Both feed the existing place-scoped, on-demand
  lookup — no new providers, no retention change — the chips narrow the topic
  field and the link is a browser escape hatch for when the bounded legs come
  back thin.
- The optional **terrain imagery** basemap layer now actually fetches tiles
  (M8 basemap Phase 2, behind `tiles-live`): a new `tiles` worker downloads
  static NASA GIBS `ASTER_GDEM_Color_Shaded_Relief` EPSG:4326 tiles (the
  `31.25m` matrix set, the finest static undated shaded relief GIBS serves)
  as the user pans, decodes the JPEG on the worker thread, and hands
  `egui::ColorImage`s back for upload — bounded to 2 concurrent fetches, 4
  texture uploads per frame, and 96 resident textures. The level choice
  allows up to 2× oversampling so the imagery stays crisp at the fixed zoom
  cap. A 429 from GIBS backs the worker off (doubling, capped at 60 s, or the
  provider's `Retry-After`), and a failing tile is retried on a 10 s delay
  rather than in a tight loop. The toggle stays off by default and is
  silenced by `LES_ONLINE=0` and by an unfocused window; imagery adds no
  records and is orientation only. Phase 1 (compositing, scrim, layer order)
  shipped in the same cycle.

### Changed

- The desktop's top-bar navigation is now a left sidebar: **Map**, **Timeline**,
  **Daily Events**, **Media**, **Settings**, and **About** are each one click
  away. **Timeline** is a full-page copy of the map's time-window strip (the
  map keeps its compact bottom strip), and **Settings** and **About** are
  pages rather than modal windows.
- Clicking a point on the map now opens a small popup over the point listing
  that record's source and outlet domains (the marker query now carries
  `outlet_domains`), instead of routing through the side inspector. Clicking
  empty map still selects the cell.
- Daily Events now reads like a newspaper. The Gemini brief asks for a
  long-form overnight-wire column (12-18 sentences per section, named
  specifics carried through instead of a summary), with the token budget
  raised to match (`MAX_TOKENS` 4 096 → 12 288, thinking `low` → `medium`).
  The page itself is re-set as a print edition — nameplate, dateline, a
  stat band, and the two sections as headed cards with drop caps — in
  immediate-mode egui with no textures, so the per-frame cost stays at the
  handful of painter calls the layout was already making. The two-section
  separation, record counts, and generated-by framing are unchanged.

### Fixed

- Country labels are now placed at Natural Earth's hand-placed `LABEL_X`/
  `LABEL_Y` anchors instead of the raw geometric centroid, which lands in the
  ocean for multi-part countries (USA + Alaska/Hawaii, Norway + Svalbard,
  Indonesia, New Zealand, …). Labels also no longer get drawn once per
  wrapped world copy when the view is panned across the antimeridian.
- The Media page no longer reports "no video found" when the search actually
  failed: an all-provider failure reads "no results for X — all N sources
  failed", and a single failure is named in the status line.
- The embedded player's swallowed webview errors (`set_bounds`, `set_visible`,
  `load_url`, `load_html`) are now logged instead of dropped, and an HLS
  (`.m3u8`) result renders a visible "open in browser" note instead of a dead
  `<video>` that WebView2 cannot decode.
- The Media page's Bluesky leg now names the closure of keyless post search
  ("Bluesky now requires a login for post search…") instead of printing the
  raw HTML `403 — Request forbidden by administrative rules` page Bluesky now
  returns for `searchPosts` on both public hosts (live-verified 2026-09-07).

### Security

- Cleared every `cargo deny check advisories` finding (31 RustSec items).
  The fixes came from lockfile updates for rustls/rustls-webpki,
  webpki-roots, tokio, url, cookie, and ctutils. The workspace pins also
  moved: `duckdb` 1.10504.0 → 1.10506.1 (DuckDB 1.5.6), `rusqlite` 0.40 →
  0.41, and `zip` 8 → 9, which retires all eight zip advisories. Three yanked crates were replaced: async-executor,
  chacha20, and clipboard-win. Four unmaintained-only advisories have no
  patched release and are now ignored, each justified in `deny.toml`:
  chrono (RUSTSEC-2026-0543) and the Linux-only zvariant/zbus_names
  accessibility crates (RUSTSEC-2026-0370/0371/0372). eframe/egui/wgpu and
  the grammers stack are unchanged.

## [0.9.0] — 2026-09-02 — M9: Truth — the signal contract

M9 turns product rule 1 into a machine-checked contract
([docs/SIGNAL_MODEL.md](docs/SIGNAL_MODEL.md)): aggregate chatter becomes its
own signal family, NOAA alerts leave the unrest score, attention rows carry a
`LocationRole`, and the A2 spike settles GKG 2.1 as GDELT's spatial
replacement ([docs/GDELT_GEO_GKG.md](docs/GDELT_GEO_GKG.md)). Item-by-item
state is recorded in
[docs/ROADMAP.md](docs/ROADMAP.md#m9-truth--the-signal-contract).

### Added

- `LES_SEED_FIXTURES` for `services/workers`: default on, preserving today's
  behaviour. Set to `0` for a live-only worker that neither ingests the
  offline fixture base nor publishes the snapshot that used to follow it, so
  the first snapshot the API sees is a live one instead of a fixture one.
  With it off the fixtures directory is never resolved, so the worker no
  longer refuses to start over a resource it was told not to use.
  `LES_ONLINE=0` with `LES_SEED_FIXTURES=0` is rejected at startup rather
  than running as a worker that silently publishes nothing.
- `docs/SIGNAL_MODEL.md`: the signal contract. Product rule 1 says media
  attention, discrete events, official alerts, aggregate chatter, generated
  prose, and transient media research stay separate; this page is the
  machine-checkable form of that rule — the family matrix, volume units,
  location roles, score membership, digest membership, and the long-form
  bucket/baseline storage shape.
- `core-types::SignalFamily`: the top-level observation axis
  (`MediaAttention`, `RecordedEvent`, `OfficialAlert`, `Chatter`,
  `Measurement`). `EventKind` is demoted to the within-family subtype, and the
  pair is validated at normalization by `SignalFamily::permits`, so a
  family/kind pair outside the matrix is a normalization error rather than a
  column that drifts.
- `core-types::LocationRole` (`EventSite`, `MentionedPlace`,
  `PublisherOrigin`, `ReportingJurisdiction`): what a record's coordinates are
  a statement about. GDELT DOC resolves the *publisher's* country, so DOC rows
  are `PublisherOrigin` and are excluded from the spatial attention layer
  until the GDELT geography question is settled.
- `core-types::ChannelClass`: chatter-source provenance (monitor, partisan,
  combatant, state, `Unspecified` by default — never `Monitor`, which would
  fabricate provenance a source never asserted). It enters the chatter
  accumulator *key* and the derived rollup id, not `ChatterRollup`: by rollup
  time the counts are already summed, and class-specific rollups for the same
  place/topic/window would otherwise collide in storage. Class is a property
  of a channel, not a person, so the aggregate-before-storage boundary is
  unchanged.
- Long-form per-family derived tables:
  `family_buckets(h3_cell, bucket_start, family, record_count, volume_count)`
  and `family_baselines(h3_cell, tod_bucket, family, baseline, sample_days)`.
  Long-form rather than a column per family so a sixth family is not a schema
  migration, and because per-family baselines are exactly the shape silence
  detection needs.
- `storage::DIGEST_FACTS_SCHEMA_VERSION`: cached Daily Events prose is tagged
  with the facts schema it was generated from, so prose written when chatter
  counted as media attention can never be presented as current.
- `docs/GDELT_GEO_GKG.md` and `crates/source-gdelt/tests/data/spike-a2/`: the
  A2 spike finding and the raw captures backing it. **GDELT GEO 2.0 no longer
  exists** — it returns 404 for every mode, format, scheme and path, from two
  networks, while its sibling endpoints serve — so the spike's decision is
  GKG 2.1 for real article/location/domain linkage. Measured on one 15-minute
  window: 781 articles across 173 domains, 676 distinct places, 1,639 distinct
  (domain, place) edges, headlines on 100% of rows, geography on 78.7%, and a
  precision mix of 30.7% city-or-finer / 17.2% admin / 52.1% country. GKG
  enters as `MediaAttention` with `MentionedPlace` locations, per-mention
  precision, and document-level themes — it exposes no theme-to-location edge,
  so none is invented. No window-level pseudo-join ships. This closes M9.

### Changed

- `docker-compose.yml`: the worker's `LES_RETENTION_DAYS` moves from `35` to
  `90`. Analytics takes a trailing 28-day median clipped to the store's first
  retained day, so at 35 days a steady-state store held roughly 7 warm days,
  21 truncated ones, and 7 cold ones with no spike signal at all — three
  regimes mixed into any distribution sampled across it. At 90 the warm region
  is 62 days. (`LES_RETENTION_DAYS=0` is still unbounded, not zero-retention.)
- **Corrected three GDELT DOC assumptions the roadmap recorded as settled.**
  Explicit historical `startdatetime`/`enddatetime` windows *do* work (verified
  60 days and 2 years back; the 7-day ceiling is on the relative `TIMESPAN`
  parameter only). The 250-result cap bites at a one-hour window, not a
  six-hour one, and the truncated response silently returns a single
  15-minute slot that can fall *outside* the requested window. And DOC 429s
  are server-side load shedding rather than rate limiting — six of eight
  requests spaced 20 s apart were rejected — so backfill cost cannot be
  modelled as "N requests x 5 s". Details in
  [docs/GDELT_GEO_GKG.md](docs/GDELT_GEO_GKG.md) and
  [docs/ENGINEERING_NOTES.md](docs/ENGINEERING_NOTES.md).
- **Aggregate chatter is no longer stored as media attention.** Bluesky and
  Telegram rollups were normalized as `EventKind::NewsAttention` with post
  count in `article_count` and a synthetic headline that the row-level licence
  check then stripped — which is what produced Daily Events prose reading "16
  media-attention records across zero identified outlet domains, with no
  headline metadata available". Chatter is now its own family, writes no
  synthetic headline and no outlet domains, and contributes nothing to unrest,
  the generic spike baseline, `combined_score`, article totals, outlet
  diversity, or attention source counts. Asserted field-by-field, not inferred
  from weights.
- **NOAA alerts leave the unrest score.** They normalized to `Disruption` and
  scored as civil unrest; they are now `OfficialAlert`, count in their own
  family bucket, and still appear in the Daily Events event section, labelled
  official. This visibly lowers US-heavy unrest scores.
- `GeoTemporalEvent.article_count` is now `volume_count`, measured in the
  family's own unit (articles, records, alerts, posts, samples) and never
  summed across families. IODA, NOAA, and chatter stop claiming articles they
  do not have. `RegionBucket.article_count`, `source_count`,
  `distinct_outlets`, and `RegionDetail.total_articles` are attention-only by
  construction.
- Analytics no longer branches on "attention, or else". `EventKind::is_attention`
  and `is_discrete_event` are gone — the latter was literally `!is_attention()`,
  so any third kind of observation fell into the event branch and contributed
  event count, recency, severity, and precision to the unrest score. Every
  scoring decision now asks `SignalFamily`, exhaustively and with no catch-all
  arm, so a new family fails to compile wherever a decision is required.
- Storage queries split on `family` instead of `kind = 'news_attention'`. Both
  halves name the families they want, so chatter and measurement reach
  neither.
- **Media search runs its providers concurrently.** GDELT, Bluesky, and
  Telegram were sequential legs under a single 30 s total-request timeout, so
  one slow provider delayed every result and the page could sit blank until
  everything finished. The three legs now run together, each under its own
  deadline: a slow-provider notice at 10 s, a per-provider cutoff at 30 s, and
  a hard completion deadline at 45 s after which the stragglers are cancelled
  and reported as timed out. Results merge as they arrive, and the selected
  hit is tracked by URL rather than list position so it survives a late
  arrival re-ordering the list.
- **Every media search carries a generation id.** Clicking Search again
  supersedes the one in flight rather than queueing behind it: the old legs
  are dropped, the page is told that generation finished, and results that
  arrive late from a superseded search are discarded instead of being merged
  into the new list.
- **Switching Bluesky off closes the firehose socket.** The stream was started
  once at ingest startup and detached, so "off" only stopped the draining, not
  the counting — the socket kept arriving and the accumulator kept growing
  behind a switch that read as off, with only the cadence arm's drain-and-
  discard keeping it bounded. `BlueskySource::start_stream`/`stop_stream` now
  run from the same two switches as every other source (live updates on, and
  the source enabled in Settings). Stopping closes the connection, waits for
  the task to actually be gone, and discards the partly-counted window so
  nothing counted before the switch is published after it comes back on. The
  reconnect backoff is cancellable, so a source switched off during a
  five-minute wait stops then and not five minutes later.

### Migration

- `crates/storage/migrations/0004_signal_families.sql`. `events` gains NOT NULL
  `family` and `location_role` columns, which DuckDB cannot add in place, so
  the migration builds a shadow table inside one transaction, backfills per
  record (not per source), swaps, and drops. Derived tables are dropped and
  recreated. Migration does not itself trigger a bucket rebuild — that runs on
  ingest or purge — so it sets a `storage_meta` marker that forces the rebuild
  before any query is served. Cached digests are invalidated.

## [0.8.0] — 2026-08-17 — M8: source attribution, Settings and About, CI benches, retention profiling, and chatter segmentation

### Added

- `core-types::attribution`: an exhaustive `SourceAttribution` table (one row
  per source: mandated citation, licence, upstream terms link, the Cargo
  feature and environment variable that gate it) that the Settings and About
  screens below and the live-source panel's attribution line all read from
  instead of each keeping its own copy.
- `docs/BASEMAP.md`: a design-only pass settling the slippy-tile basemap's
  open questions — the existing equirectangular/affine projection stays, NASA
  GIBS' keyless EPSG:4326 WMTS tiles composite over the current vector
  basemap so a missing tile degrades to today's map, the tile cache is
  bounded and lives outside the DuckDB store, and the toggle defaults off
  with its network cost stated. Ends with a phased, independently-shippable
  implementation plan; none of the phases has started.
- Aggregate chatter now reads scripts that do not put spaces between words —
  Burmese, Thai, Lao, Khmer, Japanese, Chinese. The word-window matcher could
  never see inside them (a whitespace token there is a whole phrase), so
  `crates/chatter/src/script.rs` adds a second matcher: text is split into
  maximal runs of one script class and native-script keywords are matched as
  substrings inside a run, leftmost-longest, rejected when they would land
  mid-cluster. Native-script place tokens ship with it — the bundled
  gazetteer is Latin-only, and a post needs a place as well as a topic.
  Endonyms and common topic words only; a post in one of these scripts about
  a place elsewhere still does not count. No new dependency, no dictionary or
  model file, and no change to the `(place, topic, window)` rollup: text is
  still borrowed for one `observe` call and dropped.
- `apps/global-signal-desktop/tests/retention_profile.rs`, an `#[ignore]`d
  two-axis timing harness for the store: every `events_*.json` fixture run
  through the real ingest path, and a synthesized online-rate axis at
  ~100k events/day across ~1,500 res-3 cells, which the fixture generator's
  23 fixed spots cannot exercise. It reports ingest, re-ingest, incremental
  and empty-tick latency, the six UI query paths, and database size per case.
  Like `chatter::observe_cost` it is a measurement, not a gate — CI never
  times it. See docs/DEVELOPMENT.md for the environment knobs.
- Settings and About screens, reachable from the top bar on every page
  (`apps/global-signal-desktop/src/settings_screen.rs`,
  `apps/global-signal-desktop/src/about.rs`). Settings shows, per source,
  whether it was compiled into this build, whether its credentials are
  configured, whether it is switched on, its cadence, last success, last
  attempt, next poll, and the worker's own summary of the last cycle — and
  names the single next thing that would have to change when a source is
  dark, in the order those things actually gate it (missing Cargo feature
  before missing credential before the switch). The on-demand Gemini and
  Media legs are listed separately, without a cadence or a switch, because
  they only ever run when a person asks. About renders every mandated
  citation verbatim from `core_types`' attribution table, plus the licence,
  the version, upstream terms links, and the bundled Natural Earth credit.
  No credential value reaches the settings database or the screen in any
  form — not a value, not a masked prefix, not a length; only the
  environment variable's name and a configured yes/no, pinned by a test that
  fails if `credential_line` ever renders anything else.
- A per-source on/off switch, persisted as `disabled_sources_v1` in the
  settings database and replayed to the ingest worker before it goes online,
  so a disabled source never gets one fetch in first. It is distinct from
  the global live-updates pause and survives a pause/resume cycle. The
  worker keeps sole ownership of every source, limiter, and backoff: the
  toggle travels over the existing `Ctl` channel, and the screen reads only
  the `SourceStatus` lines the UI already polls, so it issues no query and
  blocks no frame. The set stored is the *off* set, so a source added in a
  later release starts enabled rather than silently dark.
- CI now runs `analytics`' criterion benches as a compile-and-smoke gate
  (`.github/workflows/ci.yml`, `analytics-bench`). It is deliberately not a
  performance gate — the runner has no stable perf baseline and no GPU, so a
  wall-clock threshold would flake and get ignored — so it only fails if the
  bench harness stops compiling or a bench panics, via `cargo bench -p
  analytics -- --quick`. Verified locally: build 7.8s, `score_buckets` 10k ≈
  11.2 ms, 100k ≈ 58.3 ms, `compose_window_7d` ≈ 297 ns, full job ≈ 15.3s
  warm. See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for the command.

- `source-telegram`'s sweep and media-search orchestration is now tested
  without a Telegram session. A `ChannelReader` trait seam in ungated
  `lib.rs` covers the handful of grammers calls the two paths make, the
  decision-making above it moved to an ungated `ChannelOrchestrator` /
  `search_all`, and `crates/source-telegram/tests/orchestration.rs` drives it
  through a fake: first-sweep-vs-incremental limits and offsets, a high-water
  mark that advances and never regresses, one dead channel not degrading the
  rest, `fetch` draining only completed chatter windows, server-filter false
  positives dropped before a row promises a video, hits merging and
  truncating to the query limit, every-channel-failed as an error against a
  partial failure that still returns survivors, and a boundary test asserting
  no raw message text reaches a rollup. Eleven tests, no features required.
  Two shapes here are product rules rather than style: the ingest leg streams
  through a per-message callback and returns no `Vec` (rule 2), and the media
  leg's `ChannelVideo` carries no sender (rule 7). What is left in `live.rs`
  is resolve, iterate, map — still uncovered by tests, and still verified
  only by a live run. This closes the tracked "no mock-server suite for
  `source-telegram`" gap; see [docs/ROADMAP.md](docs/ROADMAP.md) for why a
  seam rather than a mock MTProto server.

### Changed

- Ingest no longer rescores the whole events table on every tick. A profiling
  pass at 1x/2x/4x/10x the current data volume found the retention ceiling
  was ingest-tick query time — not memory (1.68 GiB peak at 1M events), frame
  time (12.5 ms for a 12,000-cell heatmap), or disk (118 MiB) — and that the
  cost was a full rescore of everything retained, so a tick's cost tracked
  retention rather than what arrived. `storage` now tracks the oldest
  genuinely new timestamp per ingest and rewrites only the buckets at or
  after it, reading back the 28-day baseline window plus a per-cell tail so
  the result stays bit-identical to a full rebuild
  (`storage::tests::bounded_rescore_matches_a_full_rebuild`). A tick that
  inserts nothing and prunes nothing now skips scoring entirely. Measured on
  the fixture axis at 10x retention: an incremental tick 517 ms → 102 ms, and
  a tick that brings nothing new 397 ms → 8 ms. At 1,000,000 events the quiet
  tick goes 3.2 s → 94 ms. Rendering, analytics scoring, and the storage
  actor's single-connection ownership are unchanged — the fix is entirely
  inside `crates/storage`.
- The events retention cap is now enforced to the UTC day, making it a lower
  bound: a 90-day cap keeps at least 90 days and may hold up to one day more.
  Pruning is the one operation that forces a full rescore (it moves the
  store's first data day, which re-clips every trailing baseline after it),
  and a raw cutoff advances every tick and therefore pruned every tick.
  Day-aligning it pays that cost once a day instead.

- The live-source panel's per-source attribution line now comes from
  `core_types`' attribution table instead of a local `match` on the display
  name that carried its own copies of the GDELT, ACLED, NOAA, and IODA
  strings. `SourceStatus` gained a `SourceId` so the join is on the id
  rather than on matching display text across two crates.

- Upgraded `criterion` 0.7 → 0.8.2 for `analytics`' scoring benches. The
  budgeted harness migration did not materialize either: 0.8's breaking
  changes are the removal of `criterion::black_box` (the bench already used
  `std::hint::black_box`, stable since 1.66) and the `async`/`plotters`
  feature reshuffle (neither used here). `criterion_group!`,
  `criterion_main!`, `benchmark_group`, `sample_size`, `bench_function`, and
  `iter` all carried over unchanged, and the saved baselines in
  `target/criterion` still compare. No source edits. Verified by running the
  benches, not just `--no-run` — `score_buckets` 10k ≈ 11 ms, 100k ≈ 57 ms,
  `compose_window_7d` ≈ 291 ns.

- Upgraded `zip` 6 → 8.6 in `source-gdelt`'s Events CSV-zip dump path. The
  migration this was budgeted for did not materialize: `deflate-flate2` is
  spelled identically in both majors and still pulls `flate2` without a
  backend, so the workspace's default `rust_backend` (miniz_oxide) keeps
  selecting it, and the reader calls `unzip_csv` makes — `ZipArchive::new`,
  `is_empty`, `by_index`, `size`, `read_to_end` — all carried over unchanged.
  No source edits. `typed-path` is the one new transitive dependency and is
  pure Rust. Note that `libduckdb-sys` keeps a `zip` 6 **build**-dependency,
  so two `zip` majors legitimately coexist in `Cargo.lock` and `cargo tree -i
  zip` is ambiguous; cargo-deny's `bans` check is fine with it.

### Fixed

- ACLED's mandated citation no longer renders its template's literal
  `[DATE]`. The table in `core-types` still stores the string verbatim, as
  its contract requires; the new `SourceAttribution::citation(accessed)`
  fills the slot at render time from the last successful ACLED fetch, and
  both places that print a citation — the About screen and the live-source
  side panel — now go through it. The date is the fetch's, not today's: a
  citation asserts when the data was obtained, so with no successful fetch
  yet the slot stays visible and About says who has to fill it instead of
  inventing a date. Rows without a slot still borrow, so the common case
  allocates nothing. Caught by looking at the running app; every test was
  green with `[DATE]` on screen.

- `analytics` now sets `[lib] bench = false`. Cargo was building the lib's
  own (empty) libtest bench target and running it first, so any criterion
  flag — `cargo bench -p analytics -- --quick` being the obvious one — died
  on the lib target with `Unrecognized option` before `scoring` ever ran.
  Working around it needed `--bench scoring`; now the package-level command
  works.

## [0.7.0] — 2026-08-17 — M7: service hardening, Daily Events, Media, and aggregate chatter

### Changed

- Upgraded eframe/egui 0.35 → 0.36.1, which moves wgpu 29 → 30 transitively
  along with egui's text stack (harfrust, skrifa, glifo). No workspace source
  changes were needed; `Context::egui_wants_keyboard_input`, `Painter::galley`
  and the cached-galley country labels all carried over unchanged. Verified by
  a real desktop link and a live run, not just `cargo check` — see
  `docs/ENGINEERING_NOTES.md`.
- Dependabot no longer bundles migrations with routine patches. Cargo updates
  are split into `egui-stack` (eframe/egui/epaint/wgpu, version-locked and
  migration-sized), `archive` (zip/flate2), `benchmarks` (criterion), and a
  `cargo-dependencies` catch-all; GitHub Actions updates are split into
  `release-actions` (GHCR push, artifact up/download, provenance, release
  body — none of which a pull request's own CI exercises) and `ci-actions`.
  The inert `ignore: wgpu` entry is gone: grouping wgpu with eframe enforces
  the lockstep rule that the ignore only approximated.
- Documentation consolidation. `HANDOFF.md` and `docs/PLAN.md` are removed;
  their durable content moved to a new `docs/ENGINEERING_NOTES.md` (build and
  linking traps, source behavior that looks like a bug, verification
  discipline) and to `docs/ROADMAP.md` (milestone record, standing risks, and
  a new "Open operational items" section covering release-workflow defects,
  branch protection, and pending dependency upgrades). The quality-gate
  command list is now canonical in `docs/DEVELOPMENT.md`; README and
  CONTRIBUTING link to it instead of restating a drifted copy.
- `workspace.package.version` bumped from 0.6.0 to 0.7.0.

### Fixed

- `release.yml`: added a `validate-tag` job that rejects a non-semver `v*`
  tag and checks it against `workspace.package.version`, a matching
  CHANGELOG heading, and ancestry from `main`; fixed the release body to
  reference the real unprefixed image tags; pointed the CHANGELOG link at
  the tagged ref instead of moving `main`; SHA-pinned every third-party
  action; added a top-level read-only `permissions: contents: read` with
  jobs escalating only what they use; made `ghcr-images` wait on
  `desktop-binaries` so GHCR publishing can't outrun a failing platform
  build; and added a `.sha256` checksum plus a build provenance attestation
  per desktop archive, with `provenance: true` on the GHCR image builds.

- Media player: a Bluesky post's own page (not `embed.bsky.app`) is now the
  hit URL and never claimed as an in-app embed. `embed.bsky.app` renders a
  post card whose play button is a link back to `bsky.app` rather than a
  player, so the previous mapping opened a dead click inside the webview;
  affected native-video hits now open in the OS browser, where playback
  works.

### Added

- Daily Events: a separate, opt-in desktop page that writes a model-generated
  digest for a selected UTC day only after an explicit user action. Digests
  have separate media-attention and event-data sections, display their record
  counts/model/generation time, and cache locally by day.
- daily-digest: bounded fact construction and an optional Google Gemini
  generateContent transport, plus a local mock-server suite. ACLED and
  Bluesky/Telegram row-level data are withheld from third-party processing;
  only permitted aggregate counts reach the digest path.
- Storage migration 0003 for the local daily_digest cache.
- Chatter coverage widening: country-name aliases, selected unambiguous
  demonyms, and small city-exonym mappings now resolve only through bundled
  geography; the topic table also covers additional hazard, violence,
  displacement, health, and crime terms. The output remains aggregate
  place/topic/window counts, with no raw social content stored.
- Media page: an explicit, place-scoped public-video lookup with optional
  topic and 24-hour, 3-day, 7-day, or 30-day windows. Results are temporary,
  split between news video and unverified public posts, and never enter map
  ingest, DuckDB, Parquet snapshots, the API, a cache, or Daily Events.
- media-search: feature-gated, on-demand GDELT and Bluesky video lookup,
  with the configured Telegram allowlist as a read-only third leg. A Windows
  WebView2 player can use supported providers' published embeds; every
  platform and unsupported link retains a browser fallback.
- M7 service hardening: request middleware, snapshot ETags and conditional
  GET, events pagination, OpenAPI, Prometheus metrics, health staleness, and
  committed integration snapshot coverage.
- V2/V3 map work: attention-vs-unrest divergence, top movers, regional
  sparklines, paged event ledger, source-shaped markers, NOAA alert overlay,
  legend, graticule/country labels, focus dimming, reading guide, now-follow,
  and typed UTC ranges.

- `source-bluesky`: a new optional live source (feature `bluesky-live`,
  keyless, desktop default) for the Bluesky Jetstream firehose — the first
  **streaming** source in the workspace. It publishes **aggregate chatter
  volume only**: counts of posts mentioning both a known place and a known
  topic in a 5-minute window, as a media-attention signal alongside GDELT's
  article counts. The ingest path stores and logs no post text, author
  identity, post id, or URL, and exposes none in normalized source data
  (docs/SAFETY_AND_PRIVACY.md hard rule 6). A local mock-Jetstream-server
  suite (`tests/live_mock.rs`) drives the real `spawn_stream`/`fetch` path
  over a WebSocket, covering scanned/matched counts, malformed-frame
  tolerance, and the completed-vs-pending window boundary — no real network
  or keys needed.
- `chatter`: the shared aggregate-before-storage machinery both Bluesky and
  Telegram use — gazetteer place matching, a
  fixed topic keyword table, an in-memory accumulator, and `ChatterRollup`
  normalization. Requires a place *and* a topic in the same post; a
  pre-widening live sample matched 0.27% of 5,918 posts.
- `source-telegram`: a new optional live source (feature `telegram-live`,
  credential-gated, desktop default) for public Telegram channels — the
  second aggregate-chatter source. MTProto (`grammers-client`, pure Rust) is
  the only mechanism that can read a third-party public channel's history
  without that channel's owner cooperating; poll-based (not streamed) like
  NOAA/IODA, sweeping a small live-verified curated allowlist of 11 channels
  every 15 minutes. Login is a one-time interactive step
  (`examples/login_setup.rs`) that saves a local session file; the source
  itself only ever opens it. Its ingest path has the same **aggregate chatter
  volume only** guarantee as Bluesky; the separate, explicit Media lookup is
  the documented transient public-video exception.
- `geo-utils`: bundles Natural Earth's 1:110m populated-places gazetteer
  (243 major cities) behind a new `CityIndex`, plus
  `CountryIndex::iter_with_centroid`.

- The region inspector now exposes real source URLs for the selected area,
  identifies direct/known-host video candidates, and offers an opt-in external
  YouTube search using the area and event context. Nothing is fetched or
  opened until the user clicks, and search results are labeled unverified.
- V1 visualization batch (docs/VISUALIZATION.md): a timeline histogram strip
  (stacked per-kind bars, an attention-count line on its own scale, a
  draggable playhead) replaces the bare time-window slider; pulsing spike
  halos on cells whose spike score clears a named threshold; marker size now
  interpolates with severity when a source provides one; marker opacity
  fades with age during playback (full detail while paused). Also added a
  "has video" marker filter, sharing a new `core_types::is_video_url`
  classifier with the region inspector's existing source-link list.
- `source-ioda`: a new optional live source (feature `ioda-live`, keyless,
  desktop default) for IODA (Internet Outage Detection and Analysis,
  Georgia Tech) — near-real-time internet-outage events, country precision,
  severity log-scaled from IODA's unbounded anomaly score. Country
  centroids resolve via a new `geo_utils::CountryIndex::centroid_by_iso_a2`
  (real Natural Earth geometry, never a hand-typed coordinate table).

### Changed

- The desktop default feature set now includes ACLED, NOAA, IODA, Bluesky,
  Telegram, Gemini-backed Daily Events, on-demand media search, and the
  Windows video-embed path. Credentials still gate ACLED, Telegram, and
  digest generation at runtime.

- Desktop runtime is live-data-only: live polling defaults on, ACLED/NOAA are
  default features, `.env` is loaded automatically, and synthetic fixtures are
  retained solely as test assets.
- Startup removes legacy `source=fixtures` rows and rebuilds derived buckets
  while preserving live records; an empty database now waits for live data.
- Source status distinguishes partial GDELT success, abbreviates request
  errors, reports last-ingest inserts/duplicates accurately, resets fixture-era
  theme filters, and shows unavailable confidence as N/A.
- End-user documentation now distinguishes shipped live-source capabilities
  from the planned voluntary on-scene channel system, documents source refresh
  cadence and evidence classes, and removes the stale synthetic-default claim.
- Safety policy now explicitly supports consent-based field publishing while
  requiring publisher-controlled location, delay, provenance, corroboration,
  and correction states; it continues to prohibit covert tracking and
  targeting.

## [0.6.0] — 2026-07-18 — M6: repo hygiene, CI depth, releases

### Added

- CI: feature-matrix job covering `acled-live`/`noaa-live`/both on the
  desktop app and worker binary, plus a dedicated job for
  `source-acled`'s mock-OAuth-server suite (`--features live`).
- CI: `docker compose` smoke-test job — builds both service images, runs
  the stack fixtures-only (`LES_ONLINE=0`), and asserts `/health` reports
  a published snapshot with events > 0. Closes the M4 verification gap
  (no local Docker on the dev machine).
- CI: `cargo-deny` job (security advisories + license allowlist).
- Dependabot config for the `cargo` and `github-actions` ecosystems
  (weekly, grouped; `wgpu` excluded from automated bumps since it's
  version-locked to `eframe`).
- Tag-driven release workflow: desktop binaries for Windows/Linux/macOS
  attached to GitHub Releases, worker/api images pushed to GHCR.
- `CHANGELOG.md`, `CONTRIBUTING.md`.
- Portfolio README: badges, architecture diagram, ethics/attribution
  section.

### Changed

- `docker-compose.yml`: the worker's `LES_ONLINE` is now shell-overridable
  (`${LES_ONLINE:-1}`) so CI can force fixtures-only mode without editing
  the compose file.

## [0.5.0] — 2026-07-16 — M5: ACLED + NOAA live sources

### Added

- `source-acled`: live ACLED adapter behind the `acled-live` feature —
  myACLED OAuth password/refresh grant (API keys retired in 2025), paged
  windowed reads, pure `normalize_event` with a full ISO-3166 numeric →
  alpha-3 table, `LES_ACLED_WINDOW` override for date-restricted accounts.
  Never stores ACLED `notes` (no redistribution of raw data).
- `source-noaa`: live NOAA/NWS active-alerts adapter behind the
  `noaa-live` feature (keyless) — polygon alerts become `Disruption`
  events at the polygon centroid; zone-only alerts (no geometry) yield
  zero events by design.
- Both ingest loops (desktop, `services/workers`) wired to the new
  sources; desktop status indicator became per-source.
- Live-verified end-to-end: NOAA against the real feed (612 alerts → 122
  events); ACLED against a mock OAuth server plus 17,560 real events via
  an authorized institutional account.

## [0.4.0] — 2026-07-16 — M4: Dockerized services

### Added

- `storage`: versioned Parquet snapshot publish (atomic `LATEST` pointer).
- `services/workers`: ingest worker binary — owns its own DuckDB, ingests
  fixtures + live GDELT, publishes snapshots every cycle.
- `services/api`: read-only axum API over published Parquet
  (`/health`, `/meta`, `/buckets`, `/events`) — never opens a `.duckdb`
  file (DuckDB is single-writer-per-file; Parquet is the only handoff).
- `docker-compose.yml` + per-service Dockerfiles.

## [0.3.0] — 2026-07-14 — M3: live GDELT ingestion

### Added

- `source-gdelt`: DOC 2.0 JSON attention client, Events 2.0 CSV-zip dump
  path, country/FIPS → ISO-A3 resolution, rate limiting + backoff +
  fetch-cadence scheduling.
- Desktop live mode: online toggle, incremental ingest loop, retention
  cap, per-source status indicator with graceful degradation (cached data
  shown on network loss).

## [0.2.0] — 2026-07-14 — M2: transparent scoring

### Added

- `analytics`: score components (attention/unrest/spike-vs-baseline),
  28-day trailing-median baselines with cold-start badges.
- Inspector: per-component score bars (never a bare combined number),
  theme filters, source-diversity heat metric, heatmap rollup at world
  zoom.
- Parquet session export (the layout M4's snapshot handoff later reused).
- criterion scoring benches.

## [0.1.0] — 2026-07-13 — M1: offline fixture pipeline

### Added

- Cargo workspace scaffold (`core-types`, `geo-utils`, `source-fixtures`,
  `analytics`, `storage`, `renderer`), CI, dual MIT/Apache-2.0 licensing.
- Deterministic 35-day synthetic fixture generator.
- DuckDB storage actor thread (the connection is `!Sync`).
- eframe desktop shell: cached-mesh basemap/heatmap/marker layers, time
  slider, region inspector, E2E pipeline test.

[Unreleased]: https://github.com/arcTanMyAngle/global_unrest/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/arcTanMyAngle/global_unrest/releases/tag/v0.9.0
[0.8.0]: https://github.com/arcTanMyAngle/global_unrest/releases/tag/v0.8.0
[0.7.0]: https://github.com/arcTanMyAngle/global_unrest/releases/tag/v0.7.0
