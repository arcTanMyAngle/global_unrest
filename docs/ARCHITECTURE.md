# Architecture

Live Earth Signals is a desktop-first Rust workspace for examining media
attention, reported events, official alerts, and aggregate chatter without
collapsing them into a claim of ground truth. The desktop is live-data-only;
fixtures support tests and the worker's fixture-based smoke path.

## Desktop runtime

~~~mermaid
flowchart LR
    subgraph Sources["Live ingest sources"]
        GDELT["GDELT: attention + events"]
        UCDP["UCDP GED: token-gated conflict events"]
        CRIME["City crime: keyless daily counts"]
        WIKI["Wikipedia current events: keyless daily items"]
        NOAA["NOAA/NWS: official alerts"]
        IODA["IODA: outage events"]
        BSKY["Bluesky: aggregate chatter"]
        TG["Telegram: aggregate chatter"]
    end

    subgraph App["global-signal-desktop"]
        INGEST["ingest worker"]
        UI["egui UI: map, timeline, inspector"]
        STORAGE[("storage actor: DuckDB")]
        FACTS["daily facts query"]
        DIGEST["Daily Events page"]
        CACHE["local digest cache"]
        QUERY["place + topic + time window"]
        MEDIA["media-search worker"]
        PLAYER["media page + player"]
        TILE["tile worker: GIBS imagery"]
    end

    Sources --> INGEST --> STORAGE
    STORAGE --> UI
    STORAGE --> FACTS
    FACTS -->|"explicit Generate click"| GEMINI["Google Gemini API"]
    GEMINI --> DIGEST
    DIGEST --> CACHE --> STORAGE

    QUERY --> MEDIA --> PLAYER
    GDELT -. "on-demand video lookup" .-> MEDIA
    TG -. "configured allowlist only" .-> MEDIA
    GIBS["NASA GIBS (keyless, off by default)"]
    UI -. "visible tile list (replacement)" .-> TILE
    TILE -. "decoded tiles" .-> UI
    GIBS -.-> TILE
~~~

The desktop enables all live-source feature paths by default. Keyless sources
can start immediately; ACLED requires authorized OAuth credentials, UCDP GED
requires its free personal access token, Telegram
requires a pre-created local MTProto session, and Daily Events needs
GEMINI_API_KEY only when the user requests a digest. The keyless Media page
queries GDELT only after an explicit search; its Telegram leg is
available only with that same configured local session. The desktop never
switches to fixtures when a source is unavailable.

### Threading model

- **UI thread:** owns egui state and never blocks. It sends storage commands
  and polls replies each frame, and asks storage for as little as a change
  needs (`app/map_queries.rs`):
  - Each map window query (buckets, points, alerts) keeps one request in
    flight. A newer want waits for it rather than dropping it, so a drag
    still shows results. The confidence slider fires after 150 ms of rest,
    or every 300 ms at most mid-drag.
  - Layer visibility toggles only repaint, and the heat metric re-aggregates
    the buckets already held.
  - Region buckets for the whole 7-day reach are read once per ingest and
    sliced locally for scrubbing, playback and arrow keys.
  - Queued ingest batches go to storage as one command, and their metadata
    and map refresh waits for the queue to stay empty for 2 s.
  - Once the map rests for 600 ms, the top three movers' region detail is
    read ahead into a small LRU, dropped on every ingest refresh.
- **Storage actor:** one OS thread owns the DuckDB connection, applies
  migrations, inserts normalized records, rebuilds buckets, serves queries,
  exports Parquet, and persists the Daily Events cache. DuckDB connections are
  not shared between threads. Commands run in order, but a read-only command
  whose `Reply` the caller has already dropped (the UI replacing a pending
  query) is skipped unrun, and once the handle is dropping the actor skips
  every queued read and finishes only the queued writes before exiting.
- **Ingest worker:** a long-lived current-thread Tokio runtime. It receives
  online/fetch-now/enable-source control messages and polls or drains sources
  at their own cadence. Each source is a lane with at most one cycle in
  flight, and every cycle runs as its own future on that one runtime, so a
  slow or stalled source holds only itself. It sends normalized batches and
  source status back to the UI; only the UI hands batches to storage. Ownership does not move for
  the Settings screen's per-source switch: the worker still owns every source,
  limiter, and backoff, and the switch travels as one more message on the
  control channel that already carries the online pause. The Settings screen
  itself reads only the status lines the UI already polls — no query of its
  own, and nothing synchronous.
- **Digest worker:** a separate background task. It calls Google Gemini only
  after an explicit Generate click, returns a parsed two-section digest to the
  UI, and never opens storage itself.
- **Media-search worker:** a separate current-thread Tokio task with no
  cadence. It handles one explicit, place-scoped query at a time and returns
  transient hits to the UI. It never opens storage. Results remain in process
  memory until the next search replaces them or the app exits.
- **Tile worker:** a separate current-thread Tokio task with no cadence. It
  receives the wanted-tile list as a replacement (never a queue), fetches the
  corresponding NASA GIBS EPSG:4326 tiles, and decodes the JPEG. It never
  opens storage and never writes the disk — Phase 2 is session-only. The UI
  thread's only work is uploading the returned images as textures, bounded per
  frame, so no fetch, decode, or filesystem read happens on the UI thread.

The ingest worker keeps cached data visible if a request fails. GDELT runs on
its feed cadence; NOAA every 10 minutes; IODA and Telegram every 15 minutes;
Wikipedia current events hourly; city crime every 12 hours; UCDP every 24
hours; Bluesky continuously accumulates and drains completed five-minute
windows. ACLED is worker-only: the desktop does not build or poll it. Media lookup has no background cadence.
Every poll time comes from one pure decision in `ingest/lanes.rs` — `next_due`
(success → cadence, failure → backoff or `Retry-After`, never under 5 s),
`first_due` (Bluesky waits one window), and `backoff_for` (Telegram, whose
sweep fails only when no channel answers, never retries sooner than its
cadence) — covered by
fake-clock tests rather than long live runs. A server `Retry-After` also
leaves a per-source floor (`server_floor`) that Fetch now, resume, and the
Settings switch respect (`fetch_promptly`): pausing resets the backoff, Fetch
now and switching on only bring the next run forward, and none of them
cancels a standing `Retry-After`; a held source shows as degraded until its
floor passes. The worker loop (`run_lanes`) selects, in this order, on
control messages, finished cycles, and due lanes, so a pause, source switch,
or shutdown never waits on a fetch, and one source's slow fetch never delays
another's cycle. A source's backoff, schedule, `Retry-After` floor, and status
change only when its own cycle finishes. A lane starts only with nothing in
flight, so Fetch now, resume, or switching a source back on during a fetch
waits for that fetch instead of adding a second. Pausing or switching a
source off starts nothing new and lets an in-flight cycle finish: its batch
is still delivered (cancelling a Telegram sweep mid-channel would count the
same messages twice), but it is not rescheduled and the status line stays
paused or off. Shutdown drops in-flight cycles, closing their requests, and
returns without waiting. Telegram keeps its own fetch bounded: each channel's read is cut off after 20 s (what it delivered stays
counted and advances the mark), the first timeout ends that sweep and the
next one starts just past the stalled channel, the client sleeps through
server flood waits of at most 5 s, and usernames resolve once per session
rather than once per sweep. The connect and authorization check before the
sweep are not yet bounded. GDELT Events/Mentions/GKG dumps are read
from `storage.googleapis.com/data.gdeltproject.org`, not the host named in
`lastupdate.txt`. Inside the GDELT lane's one cycle the legs run concurrently
on the worker's current-thread runtime (`tokio::join!`): `lastupdate.txt` is
read once and shared by the Events, Mentions and GKG downloads, and the opt-in
DOC query runs beside them, so the cycle takes as long as its slowest leg.
Mentions ride the same `IngestMsg::Loaded` batch; the UI queues
`record_mentions` right after that batch's `ingest`, so the FIFO storage
actor stores the events before the mentions that refer to them.

## Data flow and evidence boundaries

Each ingest source converts its payload into a RawRecord, normalizes records
individually, then sends successful GeoTemporalEvent values and failures
separately. Failures are recorded in the ingest log rather than silently
dropped.

The storage actor turns events into H3 resolution-3, six-hour RegionBucket
rows plus long-form per-family rows (`family_buckets`, `family_baselines`).
Every normalized record carries a `SignalFamily` and a `LocationRole`, and
scoring membership is decided by family, not by kind: media attention feeds
the attention component, recorded events feed unrest, official alerts feed
neither, and aggregate chatter feeds no shared score at all. The contract is
[SIGNAL_MODEL.md](SIGNAL_MODEL.md). Country/admin precision records shade
regions; only city/exact records can become point markers, and
publisher-origin records are kept off the marker layer entirely because their
coordinates locate an outlet rather than an event.

Daily Events is intentionally outside the ingest flow. It reads a selected
UTC day from storage, sends only bounded facts to Google Gemini when explicitly
requested, and caches one generated digest per UTC day locally. A later
explicit regeneration replaces that cache row. The output schema has separate
media-attention and event-data fields; the attention half counts media
attention only, aggregate chatter is excluded from the digest entirely, and
official alerts are broken out inside the event section so a warning is never
narrated as unrest. ACLED rows are withheld from third-party processing and
contribute only permitted aggregate counts. Cached digests carry a
facts-schema version and are dropped when the facts they were written from
are redefined, so stale prose cannot be shown as current. See [SAFETY_AND_PRIVACY.md](SAFETY_AND_PRIVACY.md).

The Media page is a separate, deliberately narrow research flow rather than a
SignalSource. It does not create GeoTemporalEvents, feed the map, or write
DuckDB, Parquet, API, or cache data. An explicit user query may return a
public video link, short display label, time, and outlet/channel attribution
for one place and bounded time window. News results and unverified public
social posts are displayed separately. The provider legs (GDELT, and
Telegram when a session is configured) run concurrently rather than in
sequence, each under its own deadline, and results
render as they arrive; a second search supersedes the one in flight instead of
queueing behind it, so the page still handles one lookup at a time. On Windows, supported links can use a
provider's published embed inside the app; unsupported links and non-Windows
builds keep the browser fallback. The feature does not extract media streams
or add post-level data to the aggregate chatter ingest path.

## Worker/API boundary

DuckDB is single-writer-per-file across processes. The desktop, worker, and API
never share a DuckDB file.

~~~mermaid
flowchart LR
    FIX["Fixtures: worker startup and smoke tests"]
    LIVE["GDELT + worker-enabled live sources"]
    WORKER["services/workers
owns worker.duckdb"]
    SNAP[("versioned Parquet snapshots
LATEST pointer + manifest")]
    API["services/api
read-only Axum API"]

    FIX --> WORKER
    LIVE --> WORKER
    WORKER --> SNAP --> API
~~~

The worker loads fixtures at startup unless LES_SEED_FIXTURES is off, then
ingests GDELT and any live-source features compiled for the worker. It
publishes an immutable snapshot whenever a successful cycle adds data. Each snapshot has date-partitioned events and
region buckets, baselines, a manifest, and an atomically updated LATEST
pointer.

The API resolves LATEST per request, opens an in-memory DuckDB connection, and
reads Parquet only. It exposes health, metadata, buckets, paginated events,
Prometheus metrics, and OpenAPI. Middleware provides tracing, timeout,
concurrency limits, per-IP rate limiting, compression, CORS, conditional GET
using the snapshot ETag, and graceful shutdown. See [API.md](API.md) for the
contract and the ACLED public-serving guard.

## Crate map

| Crate or package | Role |
|---|---|
| crates/core-types | Domain types, source traits, event identifiers, precision, RegionBucket, and safe video/embed classification. No I/O. |
| crates/geo-utils | Equirectangular viewport math, H3 assignment, antimeridian handling, country lookup, and bundled city/country indexes. |
| crates/source-fixtures | Deterministic test fixtures and generator. It is never linked into the production desktop path. |
| crates/source-gdelt | GDELT Events and GKG dump clients, the GKG civic-theme gate, the opt-in DOC attention client, normalization, cadence, rate limiting, and backoff. |
| crates/source-acled | Authorized ACLED OAuth adapter; never stores ACLED notes. |
| crates/source-ucdp | Token-gated UCDP GED adapter; openly licensed for research reuse with attribution. |
| crates/source-wikipedia | Keyless Portal:Current events adapter: parses each day's wikitext into items, resolves each to one country with a deterministic scored resolver (topics, locative phrases, nationality words, bundled cities as country evidence; a tie or a place with no bundled geometry is left unplaced), emits country-precision recorded events labelled with their story. |
| crates/source-crime | Keyless Socrata adapter for city police-recorded crime: server-side daily counts per city, grouped, no incident rows. |
| crates/source-noaa | NOAA/NWS active alerts adapter; usable polygon alerts only. |
| crates/source-ioda | Keyless IODA outage adapter with country-precision severity. |
| crates/chatter | Pure aggregate-before-storage place/topic matching and completed-window accumulation. |
| crates/source-bluesky | Bluesky Jetstream stream that drains aggregate chatter windows. |
| crates/source-telegram | Curated public-channel MTProto adapter for chatter rollups and the narrowly scoped, on-demand media leg. |
| crates/media-search | Place-scoped, on-demand GDELT video lookup (the Telegram leg lives in source-telegram). It is not a SignalSource and has no storage. |
| crates/analytics | Pure bucket aggregation, scores, baselines, spikes, and divergence helpers. |
| crates/storage | DuckDB actor, migrations, queries, Parquet snapshot publishing, and local settings. |
| crates/daily-digest | Daily fact types, bounded prompt construction, response parsing, and optional Google Gemini transport. |
| crates/renderer | Cached egui basemap, heatmap, alert, marker, halo, graticule, and glyph layers. |
| apps/global-signal-desktop | Eframe application that connects ingest, storage, renderer, Daily Events, and Media UI. |
| services/workers | Separate ingest process that owns a service DuckDB database and publishes snapshots. |
| services/api | Read-only Axum service over worker snapshots. |

## Rendering strategy

The renderer uses cached epaint meshes in longitude/latitude space, with cheap
affine transforms for an equirectangular viewport. Pan and zoom do not trigger
per-frame geometry tessellation. Layer-specific overlays such as alert
outlines, graticules, labels, marker glyphs, and halos have bounded work.

V1-V3 add a timeline histogram, anomaly halos, severity sizing, recency fade,
attention-vs-unrest divergence, top movers, regional sparklines, a paged event
ledger, source-shaped markers, NOAA alert overlay, legend, orientation aids,
and a reading guide. The precision contract and attention/event separation
apply to every layer.

eframe 0.36 and wgpu 30 move together. Do not upgrade wgpu independently.

## Runtime invariants

- The desktop map and its DuckDB database contain live-source records only.
- Fixtures remain a deterministic regression harness and an explicit
  worker/service smoke input.
- No source is allowed to silently fabricate a precise location. Country and
  admin records shade regions rather than rendering at guessed points.
- The API never opens the worker database; Parquet snapshots are the only
  cross-process handoff.
- Generated prose is a separate, labelled interpretation aid. It is never
  treated as an event source or rendered as a map caption.
- Media lookup is user-directed and transient. Its post-level public links
  never enter aggregate ingestion, DuckDB, Parquet, logs, or the services API.
- Credentials live in the process environment and nowhere else. The settings
  database and the Settings screen carry environment variable *names* and a
  configured yes/no — never a value, a masked prefix, or a length.
- Switching a source off stops the collection, not just the storing. For
  Bluesky that means the firehose socket itself: it is opened when live
  updates are on *and* the source is enabled, and closed otherwise. Stopping
  discards the partly-counted window, so nothing counted before the switch
  can be published after it comes back on.
