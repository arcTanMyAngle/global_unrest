# Data model

## GeoTemporalEvent (core-types)

The single normalized record every source adapter produces.

| Field | Type | Notes |
|---|---|---|
| `id` | `u64` | Deterministic FNV-1a hash of `(source, source_event_id)` — re-ingesting the same record is idempotent. |
| `source` | `SourceId` | `Fixtures` \| `Gdelt` \| `Acled` \| `Noaa` \| `Ioda` \| `Bluesky` \| `Telegram` \| `Ucdp` \| `CityCrime` \| `Wikipedia`. |
| `source_event_id` | `String` | Source-native identifier. |
| `family` | `SignalFamily` | `MediaAttention` \| `Chatter` \| `RecordedEvent` \| `OfficialAlert` \| `Measurement`. **Ask this, never `kind`** — it decides scoring, digest, and display membership. See docs/SIGNAL_MODEL.md. |
| `kind` | `EventKind` | Within-family subtype, not an independent axis: `NewsAttention` \| `Chatter` \| `Protest` \| `Conflict` \| `Disruption` \| `Crime` \| `Alert` \| `Measurement` \| `Other`. Must satisfy `family.permits(kind)`; an off-matrix pair is a normalization error. |
| `themes` | `Vec<String>` | Coarse topic tags from the source. |
| `ts_utc` | `DateTime<Utc>` | Event/observation time. |
| `ingested_at` | `DateTime<Utc>` | Set at normalization. |
| `lat`, `lon` | `f64` | WGS84. `0.0` on an `Unlocated` record, where they mean nothing. |
| `location_role` | `LocationRole` | What the coordinates *mean*: `EventSite` \| `MentionedPlace` \| `PublisherOrigin` \| `ReportingJurisdiction`. A `PublisherOrigin` record says where a story was filed, not where anything happened. |
| `location_precision` | `LocationPrecision` | `Unlocated` \| `Country` \| `Admin1` \| `City` \| `Exact` (coarsest to finest). `Unlocated` = the source named no place this system can resolve; see the precision rendering contract. |
| `location_confidence` | `f32` | 0–1. |
| `country_iso` | `String` | ISO 3166-1 alpha-3; empty on an `Unlocated` record. |
| `admin1` | `Option<String>` | |
| `h3_cell` | `u64` | H3 cell at **resolution 3** (canonical); parents derived, never stored. `UNLOCATED_H3_CELL` (`0`, never a valid H3 index) on, and only on, an `Unlocated` record — `validate` enforces both directions. |
| `volume_count` | `u32` | How much of **the family's own unit** this record represents — articles, posts, records, alerts, or samples. Never summed across families. See counting semantics below. |
| `distinct_source_count` | `u32` | Distinct outlets behind this record. Meaningful for `MediaAttention` and for coverage *of* a `RecordedEvent`; **zero** for chatter, alerts, and measurements. |
| `severity` | `Option<f32>` | 0–1 when the source provides one. |
| `headline` | `Option<String>` | Metadata only — **never article bodies**, and never a string an adapter invented to fill the field. Chatter leaves it `None`; the UI composes its label at render time. |
| `outlet_domains` | `Vec<String>` | |
| `urls` | `Vec<String>` | Links back to sources. |

### Counting semantics — one unit per family

`volume_count` has no meaning on its own; its unit comes from `family`.
docs/SIGNAL_MODEL.md is the contract, enforced by `SignalFamily::permits`,
`SignalFamily::volume_unit`, and tests. Summary:

| Family | Kinds | Unit | Unrest | Generic spike | `combined_score` | Digest |
|---|---|---|:--:|:--:|:--:|---|
| `MediaAttention` | `NewsAttention` | articles | no | yes | yes (attention term) | attention section |
| `Chatter` | `Chatter` | posts | no | **no** | **no** | **excluded** |
| `RecordedEvent` | `Protest`/`Conflict`/`Disruption`/`Other`/`Crime` (`Crime` never enters scoring) | records | **yes** | yes | yes (unrest term) | event section |
| `OfficialAlert` | `Alert` | alerts | **no** | no | no | event section, labelled official |
| `Measurement` | `Measurement` | samples | no | no | no | excluded |

Three consequences worth stating in full, because each one was previously
false in the database:

- **Chatter is not media attention.** Rollups are their own family with their
  own unit. Post counts reach article totals, outlet diversity, attention
  source counts, unrest, the generic spike, the trailing baseline, and Daily
  Events **nowhere**. Chatter is surfaced in the app UI only.
- **An official alert is not unrest.** NOAA/NWS warnings are
  `OfficialAlert`/`Alert`, so they leave the unrest component and appear in
  the Daily Events event section *named as warnings*. A weather warning is a
  government message about a forecast, not a civil-unrest record.
- **A measured outage is a record.** IODA is `RecordedEvent`/`Disruption`, not
  an alert about one; `Measurement` is declared and currently unused (no
  adapter, no lane, no source).

`MediaAttention` records are attention observations (how much coverage a
place/topic got in a window), not discrete real-world events; `RecordedEvent`
records are discrete occurrences whose `distinct_source_count` describes
coverage *of that event*. Scoring keeps the two apart (attention_score vs
unrest_score) and the UI keeps "media attention" and "event data" visually
separated for the same reason.

### Precision rendering contract

Sources often geocode to country/admin centroids. Rendering a
`Country`/`Admin1`-precision record as a point paints a fake hotspot in the
middle of a country. The contract, enforced in the renderer: **only `City`
and `Exact` records render as point markers; `Country` and `Admin1` records
contribute to region-level shading only.** `Unlocated` records do neither:
bucket scoring skips the sentinel cell, so they create no region bucket,
family bucket, or baseline, and the point query (and so the API's `/events`)
never returns them. They are still stored and still count in location-free
totals (the timeline histogram, Daily Events attention records, articles, and
outlets), but Daily Events never lists them as a place, and tags their
headlines `country unknown`.

### Current source identifiers

The current SourceId enum includes Fixtures, Gdelt, Acled, Noaa, Ioda,
Bluesky, Telegram, Ucdp, CityCrime, and Wikipedia (`wikipedia`; raw record
`RawRecord::WikipediaItem`, one parsed Portal:Current events item). Acled
rows come only from the service worker; the desktop no longer ingests them. Fixtures are test/service-smoke input only; the
desktop removes legacy fixture rows and never loads them at runtime.

### Source attribution (core-types)

`AttributionSubject`/`SourceAttribution`/`attribution_for` in
`crates/core-types/src/attribution.rs` are a static data table, not I/O: one
row per `SourceId` ingest leg plus the non-source third-party legs that are
not a `SignalSource` — the Daily Events Google Gemini call, and the Media
page's on-demand GDELT/Telegram lookups, which run under different
terms and bounds than those providers' ingest use.

| Field | Type | Notes |
|---|---|---|
| `display_name` | `&'static str` | |
| `homepage_url` | `Option<&'static str>` | `None` only for the internal Fixtures entry. |
| `licence_label` | `&'static str` | Short human-readable terms summary. |
| `attribution_text` | `Option<&'static str>` | Verbatim upstream citation string when one is mandated (GDELT, ACLED, UCDP); `None` otherwise — never a paraphrase. ACLED's is a template carrying an access-date slot; see below. |
| `credentials_required` | `bool` | |
| `env_vars` | `&'static [&'static str]` | Env var **names** the credentialed path reads — never a value (product rule 5). |
| `feature_flag` | `Option<&'static str>` | Desktop Cargo feature gating the live network path (e.g. `ucdp-live`); `None` when unconditionally compiled. |

`SourceAttribution::is_configured()` reports whether the required env vars
are set and non-empty — the same check every live source's own `from_env`
already performs, exposed as a query. It is distinct from "compiled": that is
`feature_flag`, a build-time fact this type does not itself inspect. A
keyless leg is always "configured".

`ACCESS_DATE_SLOT` (`"[DATE]"`) is the slot ACLED's published citation
template leaves for the date the data was accessed. It is stored in the table
exactly as ACLED wrote it, because `attribution_text` is defined as verbatim;
substituting at table-definition time would make the stored string no longer
the upstream's. `SourceAttribution::citation(accessed)` is the render-time
accessor that fills it: it takes the UTC date of the fetch that produced the
rows on screen — read from the `SourceStatus` line the UI already polls, never
from the clock — and returns `Cow::Borrowed` for every row without a slot, so
only ACLED's row allocates. `citation_needs_access_date()` reports whether a
row still carries an unfilled slot. Passing `None` leaves `[DATE]` visible
rather than asserting an access that never happened; the About screen then
says so in place of the date. Both surfaces that print a citation — About and
the live-source panel — go through `citation()`.

`attribution_for_source` matches every `SourceId` variant with no wildcard
arm, so adding a variant without a row fails the build; `attribution.rs`'s
tests additionally check the table stays populated, exactly-once per
`SourceId`, and that no `env_vars` entry has a value's shape.

## GDELT normalization (M3)

Three independent `source-gdelt` paths produce `GeoTemporalEvent`s (all keyless,
fallible per record → `ingest_log`):

- **DOC 2.0 `artlist` JSON** → `MediaAttention`/`NewsAttention`. The DOC feed
  carries no per-article coordinates, so each article is geocoded to its
  **source country** at `Country` precision (confidence 0.4) and carries
  `LocationRole::PublisherOrigin`: the coordinates say where the story was
  filed, not where anything happened. Those rows are therefore **excluded from
  the spatial marker layer** and labelled "publisher-origin coverage" in Daily
  Events, rather than drawn as attention at a place no one reported on. This
  is honest about the feed's granularity and matches the precision rendering
  contract (country attention shades regions, never fake point hotspots).
  Restoring a story-located attention layer depends on the GDELT GEO/GKG
  spike, not on relabelling this one. `source_event_id` is
  the article URL (stable dedup key). Themes come from the query (a DOC query
  is usually *for* a theme), lower-cased. An absent, empty, or unrecognised
  source country is never guessed: the article is kept at `Unlocated`
  precision (no coordinates, no country, no region; the fetcher logs the
  distinct unknown names once per batch at info level). Only a `sourcecountry` of the wrong JSON type fails the
  record. See `source-gdelt::country`.
- **Events 2.0 15-minute CSV-zip dumps** → discrete events. Each 61-column row
  has real `ActionGeo` coordinates; the geo type maps to precision (1=Country,
  2/5=Admin1, 3/4=City). **Only unrest signals are kept**: CAMEO
  `EventRootCode` 14 → `Protest` and 18–20 → `Conflict`, and only rows with
  `IsRootEvent = 1` (the article's lead event). Every other root, including
  15–17 (force posture, reduced relations, coercion), and background events
  are *skipped* (not stored, not failed); about 40% of geocoded unrest rows
  survive. No `NumSources` floor is applied: GDELT writes each event once, at
  first sighting, so NumSources is 1 on about 99% of a fresh dump's rows
  (four live windows, 2026-12-22). `severity` is
  derived from the Goldstein scale (hostile half → [0,1]); `source_event_id`
  is `GLOBALEVENTID`; FIPS `ActionGeo_CountryCode` → ISO-A3 via
  `source-gdelt::country` (238 codes: Natural Earth's `FIPS_10` plus
  GDELT's own and territories; GKG `V2Locations` use the same table). Events dumps carry no GKG themes, so `themes` is
  empty. Dumps (Events and GKG) are fetched from
  `storage.googleapis.com/data.gdeltproject.org`; if the window
  `lastupdate.txt` names is not published yet, up to four earlier windows are
  tried, and the coverage-ledger row records the window actually fetched.
- **Mentions 2.0 15-minute CSV-zip dumps** → no records of their own; they
  corroborate the Events rows already stored. Each 16-column row is one
  article mentioning one `GLOBALEVENTID`; only the event id, the
  `MentionSourceName` (lower-cased, leading `www.` removed, empty skipped)
  and `MentionTimeDate` are kept, once per (event, outlet) per file. **No
  URL, tone, offsets or text.** Same-window mentions reproduce the export's
  `NumSources` exactly; about 55% of a window's mentions refer to events first
  seen in earlier windows, which is how an event's outlet count grows after
  first sight (real dumps, 2026-12-23). Storage keeps only mentions of stored
  GDELT events (`event_mentions`, migration 0007). This is reporting breadth,
  never confirmation, and it feeds no score, bucket, baseline, spike or
  attention count. The leg shares the cycle's `lastupdate.txt` read and the
  same four-window fallback; a failed Mentions leg makes the cycle `partial`
  ("Mentions: …") but never keeps it online when every record leg failed.
- **GKG 2.1 15-minute CSV-zip dumps** → `MediaAttention`/`NewsAttention` with
  `LocationRole::MentionedPlace`: the places a story names, from
  `V2EnhancedLocations`, with per-mention precision (country mentions carry
  centroids and shade regions only). An article enters only if it passes the
  civic-attention gate in `source-gdelt::gkg_themes`: one specific allowlisted
  theme or two broad ones (conflict, protest, disaster, health emergency,
  political crisis, infrastructure outage, crime, terror), the allowlisted
  themes recurring at least twice in `V2EnhancedThemes`, and a `V1.5TONE`
  document tone of −1 or lower. About one article in six passes; the rest are
  skipped, not failed. A kept article yields **one record per H3 cell** it
  mentions (the finest precision named in that cell wins), so `volume_count`
  is 1 per article-cell; `source_event_id` is `GKGRECORDID#n`. Themes are the
  article's document-level `V1Themes`, lower-cased; the headline is
  `V2ExtrasXML`'s `<PAGE_TITLE>`; the URL and outlet are the document
  identifier and source name. Tone is parsed (`gkg::Tone`) and used by the
  gate but not stored: `GeoTemporalEvent` has no field for it.

## IODA normalization

`source-ioda` polls the keyless `GET /outages/events?entityType=country`
endpoint (Internet Outage Detection and Analysis, Georgia Tech) and produces
one `RecordedEvent`/`Disruption` per outage record — a *measured* outage is a
discrete record, not an alert about one, so it counts as unrest-family
evidence rather than as an official warning. Two honesty rules distinguish
this source from the others:

- **Country-only geocoding, so never a point marker.** IODA identifies a
  location only as `country/<ISO alpha-2>` — no finer geometry exists to
  report. Events therefore normalize at `Country` precision and, per the
  precision rendering contract above, only ever shade a region on the map —
  they are excluded from marker rendering by design, not by bug. The
  centroid used for that shading is a real geometric centroid of the
  country's Natural Earth polygon (`geo::Centroid`, computed once from the
  bundled `ne_110m_admin_0_countries.geojson`, the same asset the basemap
  and click-to-inspect country lookup already use) — never a hand-typed
  coordinate. An ISO alpha-2 code IODA reports that isn't in that dataset
  fails normalization rather than guessing a location.
- **Unbounded severity, log-scaled.** IODA's `score` field is an
  unnormalized anomaly magnitude with no fixed range (observed live from
  ~700 for a brief blip to ~233,000 for a total national blackout).
  `source_ioda::severity_from_score` squashes it onto `[0, 1]` with a log
  scale anchored to two named constants,
  `source_ioda::weights::IODA_SCORE_FLOOR` (100.0) and `IODA_SCORE_CEIL`
  (100,000.0): at/below the floor reads as the severity floor (0.0), at/above
  the ceiling saturates at 1.0. This is the first continuous-range severity
  normalization in the codebase (NOAA's is a 4-bucket categorical match on a
  bounded NWS enum; GDELT Events derives severity from the bounded Goldstein
  scale) — golden-tested at the floor, the ceiling, and a real sampled
  midpoint.

`source_event_id` is a composite key (`{country}-{start}-{datasource}-
{method}`) since IODA's `codf` response format carries no explicit event id.
`themes` carries `["ioda", "internet_outage", <datasource>, <method>]` so
the existing theme filter doubles as provenance filtering (which detection
method/data source flagged the outage) without any new schema.

## Chatter normalization (Bluesky, and any future social stream)

Streaming social sources invert the usual ingest pipeline. Every other source
stores one `GeoTemporalEvent` per upstream record and lets
`storage::score_buckets` aggregate later; chatter sources aggregate
**before** storage and persist only the rollup. That inversion is required
by hard rule 6 in [SAFETY_AND_PRIVACY.md](SAFETY_AND_PRIVACY.md), not chosen
for performance. The separate, explicitly requested Media page is not part of
this pipeline; see [Transient media research](#transient-media-research).

`crates/chatter` owns the shared machinery used by both `source-bluesky`
and `source-telegram`:

- **`ChatterRollup` is the privacy boundary.** It is a count for a
  `(place, topic, channel class, window)` tuple — `place_name`,
  `country_iso`, lat/lon, precision, `topic`, `channel_class`,
  `window_start_epoch_s`, `window_secs`, `post_count`.
  There is deliberately no field for post text, author identity, or a URL,
  and `RawRecord::excerpt` formats the chatter line by hand rather than
  deriving `Debug`, so a future field cannot start leaking into
  `ingest_log`.
- **Matching requires a place *and* a topic.** Post text is tokenized into
  lowercase words and scanned with a 1..=N word window against a place
  table (Natural Earth country names + aliases + the 1:110m populated-places
  gazetteer) and a fixed topic-keyword table (`chatter::topic::TOPICS`,
  seeded from the same signal classes the GDELT DOC query tracks and widened
  2026-08-13 to storm / volcano / landslide / drought / displacement /
  explosion / outbreak / crime). Requiring
  both is the main false-positive defence — a place name alone matches
  recipes and given names. One place and one topic per post (leftmost,
  longest match), so a widely-shared multi-country post cannot inflate
  several aggregates at once. A pre-widening 5,918-post live sample matched
  16 posts (0.27%); it is a historical sanity sample, not an expected rate
  after vocabulary changes.
- **Scripts that do not delimit words get a second matcher.** Burmese, Thai,
  Lao, Khmer, Japanese, and Chinese put no spaces between words, so the word
  window above sees whole phrases and can never produce a token to match
  (12.1 Myanmar codepoints per whitespace token, measured — see
  [ENGINEERING_NOTES.md](ENGINEERING_NOTES.md)). `chatter::script` fixes this
  without a dictionary, a model file, or any new dependency: it splits text
  into maximal runs of one script class and substring-matches native-script
  keywords inside a run, leftmost-longest, exactly like the word path.
  `SCRIPT_TOPIC_KEYWORDS`, `SCRIPT_COUNTRY_TOKENS`, and `SCRIPT_CITY_TOKENS`
  hold the vocabulary; the word path is tried first and the script path only
  runs when it found nothing. `runs()` returns an empty, non-allocating vec
  for Latin/Cyrillic/Hangul text, which is the common case.
  - **A false hit is a wrong count, never a wrong place.** Substring matching
    in an unsegmented script can match across a word boundary — 中国 inside
    美中国际 ("US-China international") is a real cross-word hit and stays.
    Two things bound it. A cluster-boundary check rejects the large cheap
    class, a keyword that is a prefix or suffix of a longer cluster: ရေ
    ("water") does not match inside ရေး, and a subjoined consonant cannot
    start a match, so ဒ does not match inside ဆန္ဒ. And a post still needs a
    place *and* a topic, so a stray hit only counts if a second stray hit
    lands too. What survives inflates a `post_count` in a rollup already
    labelled attention volume with `location_confidence` 0.5; it cannot
    invent a place or move a point, because coordinates still come from the
    bundled gazetteer.
  - **What it deliberately does not catch.** Endonyms only — a Chinese post
    about Ukraine is unreachable, since a full CJK gazetteer is a different
    project. No Hangul, Tibetan, Dzongkha, or Javanese. No transliteration,
    no romanized Burmese, no misspellings. The topic table holds only terms
    whose common reading *is* the topic, not a translation of every
    `TOPICS` label. Syllable segmentation was considered and rejected: for a
    per-script keyword rule set it matches the same sequences the run scan
    already does, at more cost and more code.
  - **Cost, measured** (release, `chatter::tests::observe_cost`): the script
    path adds 0.5–2.6µs per post, worst case a CJK post that matches nothing
    and so is scanned end to end by both matchers. That is small next to
    `observe` as a whole (4–63µs, dominated by the word window's per-window
    `Vec<String>`), and small next to any chatter source's arrival rate.
- **Named judgment calls.** Countries beat cities on a token collision
  ("Panama" the country, not Panama City). `AMBIGUOUS_TOKENS` drops
  `male`/`chad`/`jordan`/`georgia` — real collisions with an English word
  and common given names. "us" is deliberately not a United States alias.
  Aliases add spellings only; coordinates always come from bundled geometry.
  Three spelling tables feed the place side: `COUNTRY_ALIASES` (including the
  names Natural Earth abbreviates for a map label — "S. Sudan", "Dem. Rep.
  Congo", "Bosnia and Herz." — which no post ever writes that way),
  `COUNTRY_ADJECTIVES` (demonyms, since chatter says "Sudanese army" more
  often than "the army in Sudan"), and a deliberately tiny `CITY_ALIASES` of
  exonyms. Demonyms that are also everyday English words, language or cuisine
  labels, or ambiguous between two countries are excluded by name and reason.
  Every entry in all three is pinned by a test, because an alias naming an ISO
  the bundled file does not carry inserts nothing at all, silently. The
  native-script tables follow the same rules and are pinned the same way:
  bare ລາວ is not a Laos token because it is also the everyday Lao pronoun
  "he/she", the direct parallel to "us" not being a United States alias.
- **Chatter is its own family — neither attention nor an event.** Rollups
  normalize to `SignalFamily::Chatter`/`EventKind::Chatter` with `post_count`
  in `volume_count`, counted in **posts**, so they enter the attention
  component, the unrest component, the generic spike, the trailing baseline
  and Daily Events *nowhere*; they get a per-family spike instead.
  `location_role` is `MentionedPlace` — a post naming Kyiv is not a record of
  something at Kyiv. **No headline is written**: a generated summary is a
  claim the row cannot support, so the UI composes "N posts mentioned X" at
  render time. `distinct_source_count` is 0 and `outlet_domains` is empty —
  bsky.app and t.me are not outlets. `location_confidence` is 0.5, stating in
  the number the UI already shows that keyword place-matching is crude.
  `themes` is `["chatter", <topic>]`.
- **Channel class is part of the aggregation key, not the rollup's decoration.**
  Telegram holds one accumulator for all channels, so a class field added at
  rollup time would arrive after partisan, combatant and monitor messages had
  already been summed together. `ChannelClass` (`Unspecified` \| `Monitor` \|
  `Outlet` \| `Partisan` \| `Combatant` \| `State`) therefore enters
  `observe()`, the accumulator key, and the derived `source_event_id`, so
  classes are never summed and two classes' rollups for the same
  place/topic/window cannot collide. It is a property of a *channel*, never of
  a person, so it does not touch the `ChatterRollup` privacy boundary. The
  default is `Unspecified`, never `Monitor` — defaulting would fabricate
  provenance.
- **Only completed windows are published.** `source_event_id` is
  `{place}-{topic}-{window_start}`, so publishing a half-counted window
  would claim that id and the remainder would then be dropped by
  dedup-by-id. `ChatterAccumulator::drain_completed(now)` leaves the
  in-progress window accumulating; every window is published exactly once
  with its full count, however often a drain is called.

### Telegram (`source-telegram`) — the same rollup, a different mechanism

Where Bluesky is a keyless public firehose, Telegram has none: reading a
public channel's history requires a real MTProto session (a phone-number
account — Telegram's Bot API only delivers messages from channels its own
admin added the bot to, which rules out reading a third party's channel).
`crates/source-telegram` uses `grammers-client` (pure Rust, no TDLib/C++
dependency) purely to *read*: it never posts, never joins a channel, and
never touches anything outside its configured channel list.

- **Poll-based, not streaming.** Unlike Bluesky's long-lived socket, each
  poll cycle (`TELEGRAM_POLL_SECS`, 15 minutes) sweeps
  `source_telegram::allowed_channels()` — a small, live-verified, curated
  allowlist, documented with excluded candidates and reasons right next to
  it — resolving each by username and walking new messages via MTProto's
  `iter_messages`. Setting `LES_TELEGRAM_CHANNEL_CATALOG` replaces that list
  with a validated TOML classified channel catalog (M10, ADR-0001):
  `[[channel]]` rows with mandatory `id`, `handle`, `class`, `region`, and
  `cadence_secs`, where a missing or blank class/region — or
  `class = "unspecified"` — fails the whole load rather than defaulting
  provenance. The catalog feeds both the ingest sweep and the on-demand
  Media lookup, and a non-neutral channel's class stays in the accumulator
  key and in the Media hit's visible attribution. A catalog `region` is
  channel provenance, never a post's geolocation.
- **A per-channel high-water mark, not a cursor.** Each channel tracks the
  highest message id already processed (in memory only, not persisted); a
  poll only walks messages newer than that. A restart re-sweeps a bounded
  number of recent messages per channel, but any chatter window that had
  already published re-derives the same `source_event_id` and is discarded
  by storage's dedup-by-id — safe, just occasionally redundant work, never
  double counted (the same corrections-reuse-ids behavior ACLED relies on).
- **Login is a one-time, out-of-band step.** Telegram account login needs a
  phone number and an SMS/app code — not something a long-lived worker or
  GUI app can do for itself. `examples/login_setup.rs` is a small
  interactive tool: run it once, it saves a local JSON session file at
  `LES_TELEGRAM_SESSION_FILE`. `TelegramSource` only ever *opens* that file;
  if it's missing or not yet authorized, `fetch` returns a clear error
  naming the setup command rather than trying to prompt for input from
  inside a GUI app. `TELEGRAM_API_HASH` is read only by that setup tool,
  never by the routine polling path.
- **The session store is this crate's own, not `grammers-session`'s.**
  `grammers-session`'s `SqliteSession` vendors a second static SQLite
  (`libsql-ffi`) alongside the one `rusqlite` already brings in for
  `storage`'s settings DB, and linking both into `global-signal-desktop`
  fails with duplicate `sqlite3_*` symbols. The crate is therefore pulled
  with `default-features = false`, and `source-telegram::file_session`
  implements the `Session` trait over a JSON file instead. The file holds a
  live login — treat it as a credential; it is gitignored.
- **Same ingest privacy boundary as Bluesky.** Message text goes straight into
  `ChatterAccumulator::observe` and is dropped in the same call; the ingest
  path returns no message text, sender identity, or message URL. The crate's
  separate, user-directed media module is the documented exception: it can
  return a public video-post URL, bounded label, and channel attribution to
  the transient Media page, but never a sender identity or a normalized event.
- **The boundary is a type signature, not a convention.** Both legs meet the
  network through the `ChannelReader` seam, and the two legs are shaped
  differently on purpose. The ingest leg's `sweep_history` hands each message
  to a `FnMut(i32, &str, DateTime<Utc>)` callback and returns nothing, so
  message text is borrowed and folded into the accumulator rather than
  collected — a returned `Vec<String>` there would materialize up to
  `PER_CYCLE_LIMIT` = 200 message bodies at once. The media leg's
  `search_videos` may return a `Vec<ChannelVideo>` because materialized
  results are already the documented exception; that struct carries id,
  caption, date, MIME type, file name, and an attachment flag, and
  deliberately no sender. Channel posts can carry a signing author, which is
  a named individual this project has no reason to surface.

## RegionBucket

Aggregate keyed by `(h3_cell res 3, bucket_start)` with a **6-hour** bucket.
Physical key is H3-only; country rollups are queries/views, never a second
physical table (the heatmap's world-zoom rollup to H3 res 1/2 derives
parents via `geo_utils::cell_parent` at display time). Carries:

- raw counts, all of which are now **family-scoped by construction**:
  `event_count` (`RecordedEvent` records only — an official alert is not
  unrest), `attention_count`, `article_count`, `source_count` (summed upper
  bound) and `distinct_outlets` (exact distinct outlet domains). The last
  three are **attention-only**: chatter posts contribute to article totals,
  outlet diversity and attention source counts nowhere;
- M2 score components, each in [0, 1], stored separately and shown
  separately: `attention_score`, `unrest_score`, `spike_score` (0.5 =
  neutral), `combined_score`, plus `baseline` (the spike denominator as of
  this bucket's day) and `spike_cold_start` (see SCORING.md).

## DuckDB schema (analytics store)

- `schema_version(version, applied_at)` — migration ledger. Migrations are
  applied by version from `crates/storage/migrations/`: `0001_init`,
  `0002_scores`, `0003_daily_digest`, `0004_signal_families`,
  `0005_coverage_ledger`, `0006_place_briefing`, `0007_event_mentions`.
- `storage_meta(key, value)` — small durable flags owned by the store itself,
  currently `derived_rebuild_required`. A migration that invalidates derived
  rows sets it rather than rebuilding inline; `StorageHandle::open` performs
  the rebuild before serving a query and then clears it, so a marker left set
  cannot make every open rescore the world.
- `events` — one row per `GeoTemporalEvent`; `themes`/`outlet_domains`/`urls`
  stored as JSON text; timestamps as epoch seconds (`BIGINT`). Under a
  **retention cap** (M3, online volumes ~100k/day) rows older than *N* days
  from the newest event are pruned on each ingest before rescoring; a cap ≥ the
  28-day baseline window keeps recent baselines warm. Default: keep everything.
  The cutoff is **floored to a UTC day**, so the cap means "at least *N* days,
  enforced to the day" — a store can hold up to one extra day. That is
  deliberate: a raw cutoff advances every tick and therefore prunes every
  tick, and pruning is the one thing that forces a full rescore (below).
- `region_buckets` — recomputed from `events` after every ingest by running
  `analytics::score_buckets` (the single reference implementation — there
  is deliberately no SQL twin to keep in sync). The rescore is **bounded to
  the buckets that can have changed**: ingest tracks the oldest genuinely new
  timestamp and rewrites only buckets at or after it. Three rules make that
  exact rather than approximate, and none of them may be relaxed without a new
  equivalence proof:
  1. Scoring reads back from `oldest_new − BASELINE_WINDOW_DAYS`, day-floored,
     because a bucket's spike baseline is the trailing median of the previous
     28 days and the baseline index counts whole days.
  2. That bounded read also carries the **oldest surviving event of every
     cell** older than the window. `BaselineIndex` clips trailing medians at
     the store's first data day and emits one persisted baseline row per cell
     the store ever saw, so both are store-wide facts that a recent-slice read
     would otherwise lose. Those tail rows land on days no trailing window
     reads, so they change no score.
  3. **Pruning forces a full rescore.** Dropping rows moves the store's first
     data day, which re-clips the trailing baselines of every bucket after it.
     Day-aligning the cutoff is what keeps that to once a day rather than once
     a tick.

  A tick that inserts nothing and prunes nothing skips the rescore entirely.
  This is exact because scoring reads no wall clock — only the data's own
  extent. `storage::tests::bounded_rescore_matches_a_full_rebuild` asserts the
  incremental path is bit-identical to a full rebuild across quiet ticks,
  duplicate ticks, and a backfill landing mid-history.
- `baselines` — per (h3_cell, time-of-day bucket): the current trailing
  28-day median and its `sample_days` (< `MIN_BASELINE_DAYS` ⇒ cold start).
- `family_buckets(h3_cell, bucket_start, family, record_count, volume_count)`
  and `family_baselines(h3_cell, tod_bucket, family, baseline, sample_days,
  computed_at_epoch_s)` — the per-family half of the same derived data,
  rebuilt by the same pass. **Long-form on purpose**: a sixth signal family
  must be a row, not a schema migration, and `family_baselines` is the shape
  the silence-zone work needs (one baseline per family per cell per slot,
  rather than one combined number that cannot say which signal went quiet).
  **Publisher-origin rows are left out of both** (a GDELT DOC article sits at
  its publisher's country, not the story's), so a family's baseline only ever
  measures records that are about that place.
- `ingest_log` — one row per failed/refused record: source, reason, raw
  excerpt, timestamp. Normalization failures are never silently dropped.
- `coverage_ledger` — one row per GDELT fetch *attempt* (`doc`, `events`,
  `gkg`), keyed by `(provider, config_hash, adapter_version, window_start,
  window_end, status)` with an ETag/filename/error `detail`. The `ok` rows are
  what the GKG backfill driver subtracts from its full tiling to learn what
  still needs fetching; `failed`/`truncated` rows are gaps, and a config or
  adapter-version change starts a fresh ledger line (docs/adr/0002-gdelt-gkg-over-geo.md).
  Insertion is idempotent per key.
- `event_mentions(event_id, outlet, first_seen_epoch_s)` — one row per
  (stored GDELT event, outlet) seen in a Mentions dump (below). Read only as
  an outlet count; never exported to Parquet snapshots or the API.

### Migration 0004 — signal families

`family` and `location_role` are NOT NULL columns on a table that already has
rows, and **DuckDB cannot add a NOT NULL column in place**. So 0004 uses a
shadow table: create `events_v4`, backfill it with a classifying `SELECT`,
swap the names, drop the old table. `article_count` is renamed to
`volume_count` in the same pass.

The backfill classifies **per record, not per source**, because `gdelt` is two
adapters writing to one `SourceId`:

| Rows | Family / role |
|---|---|
| `gdelt` + `news_attention` | `MediaAttention` / `PublisherOrigin` |
| other `news_attention` | `MediaAttention` / `MentionedPlace` |
| `gdelt` Events, `acled`, `ucdp` | `RecordedEvent` / `EventSite` |
| `wikipedia` | `RecordedEvent` / `EventSite`, country precision (kind `conflict`, `disruption`, or `other`) |
| `city_crime` | `RecordedEvent` / `ReportingJurisdiction` (city-hall point; kind `crime` never enters scoring) |
| `noaa` | `OfficialAlert` / `ReportingJurisdiction` (leaves the unrest count) |
| `ioda` | `RecordedEvent` / `EventSite` (a measured outage is a record) |
| `bluesky`, `telegram` | `Chatter` / `MentionedPlace`, class `Unspecified` |

Chatter rows also lose what v3 invented for them: the synthesized headline
becomes NULL, `outlet_domains` becomes `[]`, and `distinct_source_count`
becomes 0. All derived tables are dropped and recreated; the migration does
**not** rebuild them inline (that pass runs on ingest or purge) but sets
`storage_meta.derived_rebuild_required`, which `open` honours before serving
the first query. `daily_digest` gains `facts_schema_version` and is emptied,
because prose written from the old counts describes numbers that were never
true. Four tests in the storage crate (`actor.rs`, `digest.rs`) migrate a genuinely
v3-shaped database and assert the classification, the rebuilt counts, the
digest invalidation, and idempotence.

### Migration 0005 — coverage ledger

A plain `CREATE TABLE` (the `ingest_log` style of 0001, not the shadow-table
style of 0004 — there is no table to migrate). It records which GDELT windows
actually landed, because a scalar "backfilled" marker cannot express gaps,
failed windows, truncation, or a query change. The key is
`(provider, config_hash, adapter_version, window_start, window_end, status)`;
GKG/Events windows are the immutable 15-minute files (filename = window, ETag
= content hash), and DOC rows exist because of the measured 429/truncation
behaviour (docs/adr/0002-gdelt-gkg-over-geo.md). The GKG backfill driver reads the `ok`
windows to decide what still needs fetching.

### Migration 0006 — place briefing

Adds `idx_events_country ON events (country_iso)`, because a country briefing
filters on it. Non-unique, so retention `DELETE`s keep working; the source
purge's table swap recreates it alongside `idx_events_ts` and
`idx_events_cell`. It also sets `derived_rebuild_required`, because the
family tables now leave out publisher-origin rows and existing rows were
built with them.

### Migration 0007 — event mentions

A plain `CREATE TABLE event_mentions (event_id BIGINT, outlet VARCHAR,
first_seen_epoch_s BIGINT)` with a non-unique index on `event_id`, and
deliberately **no primary key**: its rows are deleted with their events, and
DuckDB's unique/primary-key ART index can fail large predicate `DELETE`s.
`StorageHandle::record_mentions` (fire-and-forget, like `set_retention`)
inserts, in 500-row statements, only mentions whose `event_id` is a stored
`source = 'gdelt'` event (semi-join) and whose (event, outlet) pair is not
already stored (anti-join), keeping the earliest mention time. The desktop
queues it right after the same batch's `ingest`; the actor is FIFO, so those
events exist first and the refresh that follows the ingest reply sees the
rows (no `data_generation` bump: no derived table reads it). A retention
prune and any source purge delete mentions whose event is gone.

Readers: `LedgerRow::outlets` is `GREATEST(distinct_source_count,
count(DISTINCT outlet))` per ledger row (never a sum: same-window mentions
already make up `NumSources`), and the place briefing's GDELT
`RecordedEvent` `SourceBrief::multi_outlet` counts that window's GDELT
recorded events with two or more outlets. Neither is a truth claim.

### Place-scoped reads (`crates/storage/src/briefing.rs`)

A `PlaceScope` is either `Cell(h3)` (a map click, or the hex a city sits in)
or `Country(iso_a3)` (every record whose `country_iso` matches, which is the
only way country-precision records join their country's city records).
`PlaceScope::country` refuses empty, `UNK`, and non-alphabetic codes, so a
country scope can never match the records that have no country.

- `place_briefing(place, window)` returns the four briefed families
  (`MediaAttention`, `RecordedEvent`, `OfficialAlert`, `Chatter`, in that
  order, even when empty). Each has exact `records` (rows) and `volume` in
  its own unit, media attention's being distinct articles (`COUNTED_KEY`:
  the `urls` link, else `id`), not rows, since GKG writes a row per place an
  article names; its latest timestamp, a per-source breakdown, and a `FamilySpike`.
  The spike is `observed` (that family's `family_buckets` over the place's
  hexes in the window) against `expected` (the sum of the same hexes'
  `family_baselines` medians, one per window bucket by time of day), with
  `sample_days` deciding cold start. A country's hexes are the hexes its
  records sit in. The briefing also lists admin-1 names and the count of
  publisher-origin rows it left out.
- `family_history(place, until)` is the same family tables over the trailing
  28 days: one row per (6-h bucket, family).
- `region_detail` and `region_events` take a `PlaceScope` too (a bare `u64`
  converts to a cell). Detail counts per kind (rows), articles (distinct, as
  above) and chatter posts are exact; headlines, themes, outlets and links come from the newest 5,000 rows
  (`rows_scanned`, `truncated`), ordered by time rather than volume, at most
  15 headlines per family, each article once per family (by its first URL,
  else its headline: GKG writes one row per cell an article names).
  `HeadlineRow` carries `source`, `urls`,
  `location_role` and `admin1`. Composed cell scores are `None` for a country:
  per-hex scores do not add up.

Every place-scoped read excludes `location_role = 'publisher_origin'`.

## Daily Events cache

Migration 0003 adds the local daily_digest cache for the Daily Events page.
It is keyed by a UTC calendar day and records the model, generation time,
separate media-attention and event-data prose, and the two record counts the
prose was generated from. An explicit regeneration replaces that day's row.
There is intentionally no combined-summary column.

Migration 0004 adds `facts_schema_version`, stamped when a digest is stored
and checked when one is loaded. Rows below the current version are pruned at
open and never returned, so prose written under an older meaning of the counts
cannot be presented as current — the alternative, showing it with a caveat, is
still showing a number that was never true.

The cache is not part of the worker-to-API snapshot contract. It belongs to
the desktop's local analytics store and is never exposed by services/api.

## Transient media research

The Media page uses `media_search::MediaQuery` and `MediaHit`, not
`GeoTemporalEvent` or `ChatterRollup`. It has no DuckDB table, migration,
Parquet export, worker snapshot, or API representation.

- A `MediaQuery` contains a required place, optional topic, start and end
  timestamps, and a 25-result per-provider limit. The UI offers only
  24-hour, 3-day, 7-day, and 30-day windows.
- A `MediaHit` contains a public URL, bounded single-line display
  title/caption, provider (`Gdelt` or `Telegram`), publication
  time, and public origin (outlet domain or Telegram
  channel — carrying the channel's class when a classified catalog marks it
  non-neutral, e.g. `@somechannel · Partisan`). It is temporary display
  data, not source metadata for the map.
- GDELT is queried only after the person presses Search. If a Telegram
  session is configured, `source-telegram` supplies a second, read-only
  allowlist leg. Its read-only session avoids a peer-cache writer race with
  scheduled ingest. `Provider` is never serialized or persisted, so removing
  the former `Bluesky` variant changed no stored data.
- Hits live only in desktop process memory until the next search replaces
  them or the app exits. They are never written to storage, an ingest log,
  Daily Events facts, a cache, or services/api.

This is the narrow exception described in
[SAFETY_AND_PRIVACY.md](SAFETY_AND_PRIVACY.md#on-demand-media-lookup). It does
not relax aggregate-before-storage behavior for Bluesky or Telegram ingest.

## Parquet session export (M4 handoff layout)

`StorageHandle::export_parquet` (UI: "export data") writes a session as:

```
session-<UTC stamp>/
  events/date=YYYY-MM-DD/*.parquet          (hive-partitioned, UTC dates)
  region_buckets/date=YYYY-MM-DD/*.parquet  (scores included)
  baselines.parquet
```

Re-readable with `read_parquet('…/**/*.parquet', hive_partitioning=1)`
(roundtrip-tested). This is the exact layout the M4 worker publishes —
DuckDB is single-writer per file, so Parquet partitions, never a shared
`.duckdb`, are the process boundary.

`events/` includes unlocated rows (`location_precision = 'unlocated'`) with
`h3_cell = 0`, `country_iso = ''`, and `lat`/`lon` of `0.0` that mean nothing.
Filter them out before any spatial use, or they plot at (0, 0). The app and
the API never draw or return them.

**M4 versioned publish** (`StorageHandle::publish_snapshot`, used by
`services/workers`) wraps this same export in an atomically-swapped snapshot:

```
{publish_root}/
  LATEST                  -- text pointer to the current version (atomic rename)
  v<millis>/
    manifest.json         -- {version, published_at_epoch_s, events, buckets, baselines}
    events/ region_buckets/ baselines.parquet   -- the export layout above
```

`services/api` reads only these snapshots (docs/API.md); older versions are
pruned past `keep_last`.

## SQLite (settings.sqlite)

App settings only: window geometry, last filters, data paths. Never analytics
data, and never a credential — keys stay in the process environment
(`docs/SAFETY_AND_PRIVACY.md`), and the Settings screen renders only the env
var *name* plus a configured yes/no.

The table is a schemaless `settings(key TEXT PRIMARY KEY, value TEXT)` with
serde_json values, so adding a key needs no migration; a changed value *shape*
gets a new `_v<n>` key instead, which is why the live-only rebuild reads
`filters_live_v1` rather than the fixture-era `filters`. The file runs in WAL
mode with `synchronous=NORMAL` (so `settings.sqlite-wal`/`-shm` sidecars may
sit beside it while the app runs), because the desktop writes it from the UI
thread. Filter changes are debounced: saved once a pointer button is released
and at most every 500 ms, with a flush when the app is dropped at exit.
Current keys:

| Key | Value | Written by |
|---|---|---|
| `filters_live_v1` | `Filters` | filter/heat-mode controls |
| `retention_days` | `Option<u32>` | the top bar's retention menu |
| `how_to_read_seen_v1` | `bool` | dismissing the reading guide |
| `disabled_sources_v1` | `Vec<SourceId>` | the Settings screen's per-source switch |

`disabled_sources_v1` stores the sources switched *off*, not the ones left on:
a source added in a later release then starts enabled rather than silently
dark for everyone who already has a settings file. The desktop replays it to
the ingest worker at startup, before going online, so a disabled source never
gets one fetch in ahead of the toggle.

## Fixtures

- `fixtures/gdelt_sample.json`, `fixtures/acled_sample.json` — small
  hand-readable samples documenting each shape (attention observations vs
  event records).
- `fixtures/generated/events_35d.json` — ~35 days of synthetic data from
  `cargo run -p source-fixtures --bin generate-fixtures`. 35 days exists so
  M2's 28-day baselines work against fixtures without regeneration. Includes
  deliberate `Country`-precision centroid records to exercise the precision
  rendering contract, and two deliberately malformed records (bad
  coordinates; missing shape) to exercise `ingest_log`.
- Synthetic outlets use reserved `.example` domains; nothing imitates a real
  publication.
