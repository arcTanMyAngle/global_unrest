# Safety and privacy

Live Earth Signals is a situational-awareness tool, not a surveillance,
targeting, or ground-truth system. Its maps describe what particular sources
recorded and how those records relate; they do not locate people, prove a
claim, or establish that an area is safe.

## Hard rules

1. **No covert tracking or targeting.** Do not build features that locate,
   profile, follow, identify, or operationally target a person without their
   consent. Voluntary publishing by a contributor is a separate future
   capability and must remain under the publisher's control.
2. **Metadata, not article bodies.** The app stores normalized source
   metadata such as headlines, URLs, outlet domains, timestamps, and
   aggregate counts. It does not store article bodies. ACLED narratives are
   not stored.
3. **Attention is not truth.** Media attention, provider event data, official
   alerts, and aggregate chatter remain separate evidence classes. No single
   blended score is presented as a factual claim. This is enforced in the
   schema, not by convention: every record carries a `SignalFamily`, each
   family has its own volume unit, and which components a family may enter is
   a checked matrix ([SIGNAL_MODEL.md](SIGNAL_MODEL.md)).
4. **Do not invent precision.** Only city/exact records become point markers.
   Country/admin records shade regions. A centroid is never described as an
   observed location. Every record also carries a `LocationRole` saying what
   its coordinates *are* — an event site, a place merely mentioned, a
   publisher's origin, or a reporting jurisdiction — and a publisher-origin
   record is never drawn as though something happened there.
5. **Credentials stay local.** Keys and sessions come from environment
   variables or local, gitignored files. They are never committed, logged, or
   included in URLs. Keys saved from Settings → Set up keys live in
   `credentials.env` in the app's data directory, outside the repository, and
   the screen shows only whether each is set.
6. **Social chatter ingestion is aggregate-only.** Bluesky and Telegram
   normalize completed place/topic windows into counts before storage. The
   ingest path does not store or log post/message text, author identity,
   handles, identifiers, or URLs, and its normalized records never expose
   them. The narrowly scoped, user-directed Media lookup exception is defined
   below; it does not change the ingest, storage, map, or API boundary.
7. **Generated text is labelled, bounded, and never the record.** Daily
   Events is an opt-in interpretation aid. Its response schema has two
   separate fields, media attention and event data, rather than a combined
   significance judgement. Each section displays its record count, model, and
   generation time. Generated prose is not a news report, forecast, severity
   rating, event source, or map caption.

## Third-party processing (Google Gemini API)

Daily Events is the only feature that sends stored signals to a third party.
The user must select a UTC day and explicitly click Generate digest. No digest
is generated on startup, on a timer, or in the background.

### What leaves the device

- Bounded daily aggregates: record counts, article counts, distinct-outlet
  counts, and country-level totals.
- A bounded sample of permitted GDELT, NOAA, IODA, UCDP, Wikipedia current
  events, and city crime metadata, such
  as headlines/outlet domains or event source, label, kind, and severity.
- Counts for ACLED when relevant (worker-ingested data only; the desktop
  no longer ingests ACLED), but never its row-level data.

Aggregate chatter does not leave the device through this path **at all**: the
digest's fact queries select `family = 'media_attention'` for the attention
section and `family IN ('recorded_event', 'official_alert')` for the event
section, so chatter is excluded by the query rather than by a rule someone
must remember. Chatter is shown only in the app's own UI.

The request is capped by named limits in the daily-digest crate so it cannot
become a bulk export. Article bodies, ACLED rows, post/message text, author
identity, handles, user IDs, and URLs are not part of the digest facts type
and cannot be sent through this path.

### Credential and cache behavior

Google Gemini access uses GEMINI_API_KEY in the x-goog-api-key HTTP header,
not a query string. The application reports a missing key without echoing its
value. Treat every generation as a metered third-party API call and review the
applicable Google API terms, quota, and billing for the account in use before
enabling it.

One local cache row exists per UTC day. A requested regeneration explicitly
replaces that row; reopening a cached day makes no API request. The cache
stores generated prose, model, generation time, and its two record counts, not
the source rows that were considered.

## On-demand media lookup

The Media page is a deliberate, limited exception to hard rule 6. It supports
researching public video after a user explicitly asks for one named place, an
optional topic, and one bounded time window. It is not a SignalSource and does
not broaden the map's aggregate-data model.

The exception is constrained as follows:

- **No background collection.** Nothing polls, prefetches, follows accounts,
  or searches a place until the user clicks Search. There is no
  everywhere/everything query, and the UI offers only 24-hour, 3-day, 7-day,
  and 30-day windows with a 25-result per-provider cap.
- **Public video only.** GDELT is queried for video-hosting results;
  configured Telegram public-channel posts must carry video. Social results
  are visually marked as unverified public posts, not event evidence. The
  Media page does not search Bluesky: its keyless post-search leg was removed
  after Bluesky began requiring a login for `searchPosts` (2026-09-07), rather
  than widening scope with a login.
- **External fallback, not a provider.** The page may also show a labelled
  "search YouTube for this place" link that opens the OS browser. It performs
  no in-app retrieval, carries no result back into the app, and is not a
  widening of provider access.
- **Minimal display fields.** A temporary hit may include its public URL, a
  bounded one-line title/caption, timestamp, and public outlet or Telegram
  channel attribution. The Telegram lookup never reads or
  exposes a message sender.
- **No persistence or reuse.** Hits are held in process memory only until the
  next search replaces them or the app exits. They are not written to DuckDB,
  Parquet, a cache, logs, the services API, aggregate chatter rollups, or
  Daily Events facts.
- **No stream extraction.** The player uses a provider's published embed or a
  direct public media URL. It does not turn watch pages into stream URLs or
  scrape protected player data. In-app playback is available only where the
  Windows WebView2 implementation and the URL support it; a browser link
  remains available everywhere.

Any widening of the query scope, result fields, provider access, retention, or
playback mechanism requires a new privacy and terms review.

## API phone dashboard

The services API serves a read-only list page at `/`
(`services/api/src/dashboard.html`) for a phone on the same home network.
It is LAN-only by intent:

- The API has no authentication. It listens on `LES_API_BIND`, which
  defaults to `0.0.0.0:8080` (every interface; Docker Compose publishes
  8080). Restrict inbound 8080 to a private network profile, or bind to a
  specific address. Never port-forward it or expose it publicly.
- `LES_API_ALLOW_ACLED` must stay off for anything beyond a private machine
  (product rule 8). With it off, `/events`, and so the page, excludes ACLED
  rows; `/buckets` and `/meta` cannot filter ACLED out, so a reachable
  worker must not run with `acled-live`.
- The page reads only `/health` and `/events`, one request per family, and
  never merges families. `/events` returns only city/exact-precision rows.
  A row's detail shows its place (`admin1`, `country_iso`), time, themes,
  `outlet_domains`, and stored source `links` (metadata, never article
  bodies).
- It loads no external scripts, fonts, or CDNs and keeps only its family and
  time-window choice in the phone's `localStorage`. Its News, Videos, Web,
  and Map links go to Google News, YouTube, Google Search, and Google Maps
  only when the person taps one; the query is the row's headline (or place
  and kind; Web adds the date), and Map sends the row's coordinates. Neither the page nor the
  API contacts a third party on its own, and results there are unverified.

## Source licensing and handling

| Source | Handling rule |
|---|---|
| GDELT | Public/keyless data used with attribution. Ingest stores metadata, not article bodies; treat coverage as a biased proxy. From Mentions dumps it stores only the names of outlets that later mentioned a stored event (no URLs, tone or text), counted as reporting breadth, never confirmation. The Media page may make an explicit, bounded GDELT video lookup and keeps the resulting link transient. |
| ACLED | Requires authorized access. Do not store notes or redistribute raw ACLED data. Public worker/API deployments must not ingest or serve it. |
| UCDP GED | Free personal access token (by email request; 5,000 requests/day), sent as the `x-ucdp-access-token` header and never logged. Openly licensed for research reuse with attribution to UCDP, Department of Peace and Conflict Research, Uppsala University — there is no ACLED-style redistribution restriction, so its rows are permitted into the Daily Events third-party request path (they carry no narrative text to begin with). |
| Wikipedia current events | Keyless. Text is CC BY-SA 4.0 by Wikipedia contributors; every record links to its day's Portal:Current events page and the About screen carries the licence. The raw wikitext of one day page is requested at a time with a generic `live-earth-signals/<version>` User-Agent, per Wikimedia's robot policy. Kept: each item's one-line summary (bounded), its story names, and its cited URLs. No cited article is fetched; no editor or account data is requested. |
| City crime | Keyless open city portals, each under its own licence: San Francisco (DataSF, PDDL 1.0), Seattle and Austin (public domain), Dallas (ODC-BY 1.0, attribution). Only server-side daily counts by broad group are requested — no incident rows, addresses, case numbers, or free text; the portal's category label is mapped to a group and discarded. Totals are placed at city hall as `ReportingJurisdiction`, never at an incident. The optional `SOCRATA_APP_TOKEN` is sent only as the `X-App-Token` header. Chicago and New York are held until their terms are confirmed. |
| NOAA/NWS active alerts | US government public-domain alerts. US and territory coverage only; alerts without usable geometry do not get guessed coordinates. |
| IODA | Keyless outage events from Georgia Tech's Internet Intelligence Research Lab. Country precision only; use as aggregate network signal, never person-level data. |
| Bluesky Jetstream | The ingest stream is processed only into aggregate chatter windows. The Media page does not search Bluesky; its former keyless post-search leg was removed after Bluesky closed `searchPosts` to keyless callers. A `bsky.app` link reached through another provider opens in the browser, never an in-app embed. |
| Telegram public channels | A dedicated account reads only the curated public-channel allowlist using a local MTProto session. Ingest aggregates before storage, keyed by channel class so classes are never summed together; a class describes a *channel's* provenance and never a person, and defaults to `unspecified` rather than claiming one. The explicit Media lookup uses the same allowlist and a read-only session, returning only temporary public video links, bounded labels, and channel attribution. When `LES_TELEGRAM_CHANNEL_CATALOG` names a classified channel catalog (M10), the same rules hold entry-for-entry: class and region are mandatory provenance, a catalog without them fails to load rather than defaulting, a catalog `region` is never a post's geolocation, non-neutral classes roll up into their own claims lane, and a non-neutral channel's class is shown in the Media attribution. |
| Published video embeds | Use provider-published embeds or direct public media files only. Do not resolve a watch page into an underlying stream. |
| Natural Earth | Public-domain basemap and gazetteer data, attributed in the application and README. |
| NASA GIBS tiles | Keyless static shaded-relief basemap imagery, used only behind the off-by-default terrain-imagery toggle. The app sends the tile coordinates for the map area in view and nothing else; Phase 2 keeps tiles in process memory only (no disk cache). Attribution is rendered per NASA's terms. Silenced by `LES_ONLINE=0` and by an unfocused window. |
| Fixtures | Fully synthetic test/service-smoke data using reserved example domains. Never loaded by the desktop. |

## Known limits and biases

- **Coverage bias:** media density varies by language, geography, and
  publisher. Attention can reflect what is indexed rather than what happened.
  The divergence layer visualizes this mismatch but cannot distinguish
  under-reporting from a source coverage gap.
- **Geocoding bias:** GDELT DOC attention is geocoded to a source country,
  which is not evidence that a publisher is at the event. Other feeds can
  also supply only country/admin precision.
- **Taxonomy mismatch:** event kinds and severities are source-specific
  normalizations, not a universal taxonomy.
- **Police-recorded crime:** these are crimes reported to and recorded by
  police, shaped by reporting rates, enforcement priorities, and each city's
  own category scheme. Compare a city with its own past, not cities with each
  other; the counts are kept out of unrest scoring for that reason.
- **Aggregate chatter matching:** place/topic keyword matching can miss or
  misclassify posts. It is media-attention data, not a claim about a person's
  location or a discrete event. Coverage is uneven by language: most of the
  vocabulary is English, and the native-script tables for Burmese, Thai, Lao,
  Khmer, Japanese, and Chinese carry endonyms and common topic words only, so
  a post in one of those scripts about a place elsewhere in the world does
  not count. In those scripts, where words are not space-separated, matching
  is substring-based within a script run and can occasionally match across a
  word boundary — that inflates a count, and cannot invent a place, since
  coordinates always come from the bundled gazetteer.
- **Media lookup:** a public video or post is a lead, not verification. Search
  results can be missing, removed, mislabelled, geographically ambiguous, or
  misleading; public social posts are explicitly marked unverified.
- **Generated prose:** a fluent model summary can sound more certain than its
  inputs. The page displays counts and keeps its two evidence sections
  separate so readers can inspect the underlying signal class.

## Retention

- The analytics store can prune events older than the configured
  LES_RETENTION_DAYS window. A window at least as long as the 28-day baseline
  period keeps recent baselines meaningful; unset keeps retained records.
- Derived buckets and local settings are local application data.
- Session Parquet exports are explicitly created local files.
- Daily Events cache rows are local, one per UTC day, and are replaceable by
  explicit regeneration.
- Media lookup hits are session-memory data, replaced by the next search and
  discarded when the application exits.
- Basemap tiles are fetched only while the terrain-imagery toggle is on and
  the window is focused; Phase 2 keeps them in process memory only (no disk
  cache), so quitting discards them.
- Fixture data is a permanent deterministic regression harness, not runtime
  desktop data.

## Future voluntary channels

If on-scene channels are built, the contributor controls whether exact
location and true-live timing are shared. Required foundations include
authentication and provenance, approximate location by default, optional
delay, emergency cutoff, expiration, metadata stripping, evidence states,
moderation, anti-impersonation controls, bystander privacy, and a correction
path. Emergency and local safety guidance remain authoritative.

## Review checklist

Before shipping a source, visual layer, API route, or interpretation feature,
ask:

1. Does it make a person easier to identify, locate, target, or harass?
2. Does it imply more geographical or temporal precision than the source
   supplies?
3. Does it blend media attention, events, alerts, or chatter into a claim the
   data cannot support?
4. Does it store, transmit, or expose content beyond the declared source
   terms and privacy boundary?
5. Does it add a lookup, result field, retention behavior, or player access
   path beyond the bounded Media exception?
6. Does it give a viewer more control over a contributor's disclosure than the
   contributor has?

If any answer is yes, redesign the feature or do not ship it.

## City crime review record

The city crime source was reviewed against the checklist above before it
shipped:

1. No. It requests only city-wide daily counts; no incident, address,
   victim, suspect, or case data is downloaded.
2. No. Each total is placed at city hall as a reporting jurisdiction with
   city precision, and only days at least three days old are fetched.
3. No. Crime is its own kind (`crime`), excluded from unrest and spike
   scoring and from the events heat measure, with its own filter and glyph.
4. No. Category text is discarded after grouping; only counts and the
   source licence attribution are stored. The app token stays in a header.
5. No. It is a scheduled aggregate source and does not touch the Media page.
6. No. There is no contributor-level data in the request or the result.

## Wikipedia current events review record

The Wikipedia current events source was reviewed against the checklist
above before it shipped:

1. No. It reads one public, editor-curated summary page per day; no editor,
   account, or contributor data is requested or stored.
2. No. Each item resolves to one country and shades it; nothing is drawn
   as a point, and an item whose country is ambiguous is dropped.
3. No. Items are recorded events from an encyclopedia's summary of cited
   reporting, labelled as such in the attribution and the Daily Events
   prompt; they are not media attention or official alerts.
4. No. Only the bounded one-line summary, story names, and cited URLs are
   stored, not article bodies; the CC BY-SA 4.0 attribution travels with them.
5. No. It is a scheduled source and does not touch the Media page.
6. No. Item text can name people in the news; the Daily Events prompt's
   rule against naming individuals still binds.

## Daily Events review record

Daily Events was reviewed as the first generative and third-party-processing
layer in the project. It may describe what the sources recorded, but it may
not assess importance, attribute cause, forecast, rank places, or produce a
single significance score. The two-section schema, bounded facts, withheld
source rows, explicit user action, and local cache are enforcement points, not
mere prompt wording.
