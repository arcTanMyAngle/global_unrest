# Live Earth Signals

### See the signal. Question the story. Stay connected to the world.

[![CI](https://github.com/arcTanMyAngle/global_unrest/actions/workflows/ci.yml/badge.svg)](https://github.com/arcTanMyAngle/global_unrest/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust 1.96](https://img.shields.io/badge/rust-1.96-orange.svg)](rust-toolchain.toml)

Live Earth Signals is a desktop-first Rust map for inspecting public-interest
signals without treating attention as truth. It keeps media attention,
structured event data, official alerts, and aggregate chatter visibly
separate; preserves provenance; and avoids person-level tracking.

The current build includes the completed M1-M9 work, visualization batches
V1-V3, and the shipped part of M10. The desktop ingests live GDELT, UCDP GED, Wikipedia Portal:Current events,
city crime counts, NOAA/NWS, IODA, and optional Telegram aggregate chatter
(Bluesky chatter and GDELT DOC attention are opt-in build features), with a
Settings screen for per-source state and an About screen for attribution. The
optional slippy-tile basemap (M8) has shipped its compositing and live
session-only fetch phases and is off by default; see
[docs/ROADMAP.md](docs/ROADMAP.md). Synthetic fixtures are never loaded by the
desktop; they remain regression data and the fixtures-only service
smoke-test path.

## Read the evidence, not a single score

- **Media attention** says that outlets or public feeds are covering
  something. It does not confirm the underlying claim.
- **Provider event data** is a normalized report from GDELT Events or an
  curated dataset such as UCDP GED. It can be corrected and is not
  infallible ground truth.
- **Official alerts** are notices from the issuing agency, within that
  agency's coverage and update cycle.
- **Aggregate chatter** is a count of public posts or channel messages that
  matched a place and topic. The app stores no post text, author identity,
  message identifier, or message URL. Chatter is its **own** signal, counted
  in posts: it never adds to article counts, outlet diversity, the unrest
  score, the headline combined score, or Daily Events. It is shown on its own
  timeline lane, and its markers are off by default.

Each of these is a **signal family** with its own unit — articles, records,
alerts, posts — and volumes are never comparable across families. The
machine-checked contract is [docs/SIGNAL_MODEL.md](docs/SIGNAL_MODEL.md).
Two consequences worth knowing as a reader: an official weather warning is a
warning, not unrest, so it does not raise a region's unrest score; and a
media-attention record from GDELT's article feed is located at the
**publisher**, not at the story, so those rows shade regions and are kept off
the marker layer rather than drawn as events at a place.

This is a situational-awareness aid, not a substitute for official emergency
instructions or a promise that an area is safe.

## Quickstart

1. Copy [.env.example](.env.example) to .env. Credentials are optional for
   the keyless map sources.
2. Run the desktop:

   ~~~sh
   cargo run -p global-signal-desktop
   ~~~

3. On Windows, optionally install a launcher so the app starts with a
   double-click and no terminal:

   ~~~powershell
   powershell -ExecutionPolicy Bypass -File scripts/install-shortcut.ps1
   ~~~

   This builds the release exe (which carries the app icon) and adds a "Live
   Earth Signals" shortcut to the Desktop and the Start Menu, working from this
   checkout so `.env` and `telegram.session` still resolve. Rebuild with
   `cargo build --release -p global-signal-desktop` to update what the
   shortcut runs; pass `-Uninstall` to remove it. Without a console, logs go
   to `%LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data\logs\desktop.log`.

The first build compiles bundled DuckDB and can take several minutes. Live
updates start by default; set LES_ONLINE=0 to start with network polling
paused. An empty database waits for live records rather than falling back to
synthetic data.

## What is available today

| Capability | Status | What it does |
|---|---|---|
| Map and analysis | Available | Heat modes for attention, events, source diversity, and attention-vs-unrest divergence; a six-hour timeline with replay, now-follow, and typed UTC ranges. |
| Evidence inspection | Available | Per-region score components, source links and video candidates, source-shaped markers, legend, top movers, sparklines, and a paged event ledger that shows how many outlets reported each GDELT event. |
| NOAA alert layer | Available | A US NWS weather-alert overlay separated visually from unrest signals, with graticule, country labels, and an in-app reading guide. |
| Terrain imagery | Optional, off by default | Static NASA GIBS shaded-relief tiles composited under the data layers. Orientation only — never a record layer. Downloads the map area you look at, session-only (no disk). |
| GDELT | Live | CAMEO protest and violence event records, plus GKG story-location attention: the places conflict, protest, disaster, health-emergency, political-crisis, outage, crime and terror coverage names, filtered by theme and tone. GKG downloads ~470 MB/day; build without `gkg-live` to skip it. The DOC article feed, which knows only the publisher's country, is opt-in (`gdelt-doc-live`). Coverage is not confirmation. |
| UCDP GED | Live with free token | Curated georeferenced conflict events (yearly freeze plus monthly candidates). |
| Wikipedia current events | Live, keyless | The day-by-day summary Wikipedia editors keep on Portal:Current events — armed conflicts, attacks, disasters, and other events, each tied to its ongoing story (for example the Myanmar civil war). Each item shades its country; it never draws a point. One-line summaries only; CC BY-SA 4.0. |
| City crime | Live, keyless | Daily police-recorded crime totals for San Francisco, Seattle, Austin, and Dallas from each city's open-data portal, drawn as lime hexagons at city hall. City-wide counts by broad group (violent, property, drugs, other) — never individual incidents, and never part of unrest scores. |
| NOAA/NWS | Live | Active US and territory alerts with usable polygon geometry. |
| IODA | Live | Country-precision internet-outage severity. It shades regions and never creates a point marker. |
| Bluesky | Opt-in (`bluesky-live`), aggregate-only | Keyless Jetstream chatter counts in completed five-minute windows. Out of the default build: it matches words across the whole firehose, which is crude next to Telegram's curated channels. |
| Telegram | Live with setup | Aggregate-only public-channel chatter from a curated allowlist, using a local MTProto session. |
| Daily Events | Opt-in | A model-written rundown of one UTC day of stored data — biggest stories first, each ongoing story kept together — in two separate sections (media attention, event data). |
| Media research and playback | On demand | Public video lookup for one selected place and time window; results are transient and can play in-app on Windows or open in a browser. |
| Settings and About | Available | Per-source state — compiled in, configured, cadence, last fetch, next poll — with a switch per source, plus full attributions, licence, and version. |
| Services API | Available | Dockerized worker/API snapshots with conditional GET, pagination, OpenAPI, metrics, and health staleness reporting. |
| On-scene publishing | Planned | Consent-based field channels with publisher safety controls and explicit evidence states. |

### Using the map

- **Hover** anything on the map: a marker gets a ring and a one-line summary;
  empty map shows the place name and outlines the region a click would pick.
- **Click a marker** to open a popover saying what kind of signal it is (event,
  media attention, alert, or chatter), when, who reported it, and which outlets
  carried it. **Click a region** to select that map hex ("Area around Paris",
  about 110 km across) with a popover giving one line per signal family —
  never a combined total — and the full breakdown in the right panel. **All
  of France →** steps out to the whole country. Esc closes a popover, then
  clears the selection.
- **Search a place** in the box at the top left of the map: country and city
  names, alternate spellings and ISO codes ("France", "Sao Paulo", "NGA").
  Picking one flies the map there and opens its briefing. A country covers
  every record tagged with it; a city covers the hex it sits in. Places only:
  there are no people or accounts to search, and nothing typed leaves the
  machine.
- **The briefing** (right panel) has a card per family with its count in its
  own unit, how that compares with the family's own usual level there, when
  it was last reported, and which sources reported it; then a 28-day
  timeline with one lane per family, the regions named, and the headlines
  grouped by family, newest first. Each headline links to the page its source
  recorded, labelled with the outlet and the source it came through, and
  opens in your browser only when clicked.
- **The left rail** keeps the everyday switches up front: layers, what the
  heatmap measures (with its colour scale), and marker kinds. Each marker kind
  shows its colour, so the switches double as the legend. Grid, labels,
  themes, confidence, retention and export sit under **More options**.
- **The timeline** is one control bar: play (Space), window length, Live / Back
  to now, the window itself, history reach, an optional typed custom range,
  and a fold button. Hover a bar for its counts per lane; click to move the
  window there, drag to slide it, double-click to return to now; ← and → step
  it one six-hour bucket.
- **The right panel** shows the selected place first, then top movers, then
  the feeds — one row per source; click a row for its fetch times and
  attribution — and the full legend, folded.

### Source cadence and limits

| Source | Normal cadence | Important limit |
|---|---:|---|
| GDELT | 15 minutes | Upstream Events, GKG, and (opt-in) DOC feeds can be partial, delayed, or unavailable. |
| NOAA/NWS | 10 minutes | US and territories only; zone-only alerts are not mapped. |
| IODA | 15 minutes | Country precision only; never rendered as a point. |
| UCDP GED | 24 hours | Requires a free personal access token (`UCDP_ACCESS_TOKEN`); 5,000 requests/day upstream. |
| Wikipedia current events | 1 hour | Keyless; re-reads the last 3 UTC days because editors keep adding items; an item whose country cannot be named, or is ambiguous, is dropped rather than guessed. |
| City crime | 12 hours | Keyless (optional `SOCRATA_APP_TOKEN`); only days at least 3 days old, because police data keeps changing for a few days; four US cities. |
| Bluesky (opt-in) | 5 minutes | A continuous stream is published only as completed aggregate windows. |
| Telegram | 15 minutes | Requires app credentials and a pre-created local session; reads only the curated public-channel allowlist (or a classified channel catalog when `LES_TELEGRAM_CHANNEL_CATALOG` is set). |

The app keeps source event time, ingest time, and six-hour analysis buckets
separate. A frequent fetch does not mean every underlying report is current or
independently confirmed.

### Settings and About

The sidebar's **Settings** page is a checklist of the feeds. Each row says in
plain words what the feed adds and carries one status: **Live**, **Starting**,
**Needs a key**, **Needs sign-in**, **Off**, **Paused**, **Having trouble**, or
**Not in this build**. A row that needs a key has an **Add key** button that
unfolds **Set up keys** at the top of the page. The timings (how often it
checks, last success, last attempt, next check) and the worker's own report
of the last cycle sit under each row's **details**. Daily Events and the
Media page's lookups are listed separately as "Only when you ask", because
they never run on their own.

Switching a source off stops it fetching, persists across restarts, and is
independent of the global live-updates pause. It deletes nothing already
stored; use the retention control for that. Credentials are never stored in
the settings database or shown on screen in any form: the screen names the
environment variable and says configured or not configured, nothing more.

The retention control in the map's filter bar caps the events table at 30, 60, or 90
days from the newest event, or keeps everything (the default). It is a
**lower bound enforced to the UTC day**: a 90-day cap keeps at least 90 days
and may hold up to one day more, because trimming on a day boundary is what
keeps a routine update cheap. Raising retention costs disk, not
responsiveness — an update's cost tracks how much data arrived and the
28-day baseline window, not how far back the store goes.

The **About** page opens with a short "What stays on your computer" summary
(the full policy is [docs/SAFETY_AND_PRIVACY.md](docs/SAFETY_AND_PRIVACY.md)),
then one card per upstream with its licence, terms link, and any mandated
citation rendered verbatim.

On first launch a three-page **How to read this map** guide opens over the
live map: what the four kinds of signal are and how to move around, the
visual key, and what the map cannot tell you, ending with a shortcut to
Settings. Skip it, press Esc, or close it; press **?** to bring it back.

## Optional credentials, Daily Events, and media research

The easiest way to add keys is inside the app: open **Settings → Set up keys**,
paste the key into that feed's box, and press its Save button (or Enter). Keys are saved to
`credentials.env` in the app's own data folder (never the project folder),
the screen only ever shows whether each key is set, and changes apply the next
time the app starts. Keys in the environment or a `.env` file still win over
keys saved there. Telegram is the exception: it needs the one-time sign-in
below, and its card in Set up keys has a Copy button for the command.

The desktop does not use ACLED. ACLED remains available to the service
worker only (its `acled-live` feature; see
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)).

UCDP GED uses UCDP_ACCESS_TOKEN — a free personal access token, requested
by email from the UCDP maintainer (5,000 requests/day). The dataset is
openly licensed for research reuse with attribution.

Wikipedia current events needs no key. It reads the raw text of each day's
Portal:Current events page and keeps each item's one-line summary, its
story name, and the links it cites; no cited article is fetched. This is
what keeps long-running wars such as Myanmar's civil war on the map day to
day, where wire coverage and event datasets are thin or late.

City crime needs no key. An optional free Socrata app token
(`SOCRATA_APP_TOKEN`) raises the portals' rate limit; it is sent only as a
request header. Only four cities are wired in today: Chicago and New York are
held until their data licences are confirmed, and Los Angeles retired the
dataset the app would have used.

Telegram requires a dedicated account's TELEGRAM_API_ID and
TELEGRAM_API_HASH, then a one-time local session setup:

~~~sh
cargo run -p source-telegram --features live --example login_setup
~~~

By default the source sweeps the compiled-in, live-verified neutral channel
allowlist. Setting LES_TELEGRAM_CHANNEL_CATALOG to a TOML file replaces that
list for both ingest and the Media page with a **classified channel
catalog**: each entry must declare `id`, `handle`, `class`
(`monitor`/`outlet`/`partisan`/`combatant`/`state`), `region` (the channel's
beat as provenance — never a post's geolocation), and `cadence_secs`. An
entry missing its class or region fails the whole load; it is never
defaulted. Volume from partisan, combatant, and state channels rolls up into
its own claims lane, out of the neutral aggregate, and their Media results
are labelled with the class in the attribution line.

Daily Events is a rundown of the day: it opens with what defined the day,
takes the biggest stories first, keeps each named ongoing story (a war, a
crisis) together in one passage, and closes on what was quiet.

To create a Daily Events digest, set GEMINI_API_KEY in .env or the process
environment, open **Daily Events**, choose a UTC day with stored data, and
click **Write this day's edition**. Nothing is generated automatically. A
digest is cached locally per day and can be regenerated explicitly.

The page opens on the newest day that already has an edition (or the newest
day, if none does) — a local cache read, never a request. Each day row shows
its date, Today/Yesterday, the media-attention and event counts as two
separate figures, and a green dot once an edition is written; a **Written**
filter lists only those, which is the useful view without a key. **← Older**
/ **Newer →** and the arrow keys step between days. While Gemini writes, the
page shows a running clock (it gives up after three minutes) and the
two-section outline of the edition; a failure is said in a plain sentence
with **Try again** and the raw error folded under **details**. Without a key
the page says so and offers **Open Settings**; written days stay readable.
Generated text carries an **AI-GENERATED** stamp and the model name above the
prose.

The page always keeps **media attention** and **event data** in separate
sections with their record counts, model, and generation time. The attention
section counts media attention only — aggregate chatter is not sent and is
not described there — and official alerts appear in the event section
explicitly named as warnings rather than as incidents. A bounded set of
aggregate counts and permitted record metadata is sent to Google Gemini for a
requested digest. Read the exact boundary in
[Safety and privacy](docs/SAFETY_AND_PRIVACY.md#third-party-processing-google-gemini-api).

The **media** page is a separate, user-directed research action. Pick a place,
an optional topic, and a bounded time window (24 h, 3 days, 7 days or 30
days); only then does the app search GDELT and, when a Telegram session is
configured, the Telegram allowlist for video. Clicking one of the **busy on
the map** place chips names that place and searches it in one click — still a
single explicit, place-scoped request.
Nothing is fetched on a timer or written to the database. The providers are
searched in parallel and results appear as each one answers, with a notice for
any that is slow and a per-provider timeout rather than one long wait. News
videos and unverified public posts are labelled separately. (The Media page no
longer searches Bluesky: Bluesky closed keyless post search, so that leg could
only ever fail. Bluesky aggregate chatter on the map is unaffected.) One-click topic
chips (war, crime, protest, flood, earthquake, wildfire, and storm) narrow the
search, and a labelled link opens a YouTube search for the same place and topic
in the browser. Each provider gets its own progress row while a search runs,
with a running clock; results are cards (title, outlet, age; public posts
tagged **UNVERIFIED**) with right-click **Copy link**. A search that finds
nothing offers a one-click wider window. In the player, **← Prev** /
**Next →** and the arrow keys step through the list. On Windows, supported
provider embeds can play inside the app; every result retains a browser
fallback.

## Services API

For the worker/API stack, Docker Compose is the normal entry point:

~~~sh
docker compose up
~~~

Once the worker has published a snapshot, the API is available at
http://localhost:8080. See [docs/API.md](docs/API.md) for /health, /meta,
/buckets, /events, /metrics, and /openapi.json.

### On your phone (home Wi-Fi)

The API also serves a phone-friendly list dashboard at `/`. To open it from
an iPhone on the same Wi-Fi:

1. On the PC, run `docker compose up`. Set LES_SEED_FIXTURES=0 if you want
   live data only.
2. Find the PC's IPv4 address with `ipconfig` (for example 192.168.1.20).
3. Allow inbound TCP 8080 in Windows Defender Firewall. Apply the rule only
   to the **Private** network profile, and make sure your home Wi-Fi is set
   to Private.
4. In Safari on the phone, open `http://192.168.1.20:8080/`. You can then
   use Share → Add to Home Screen.

Tap any row to open its source articles and videos, or to search news and
video sites for that event.

This is for your LAN only. Do not port-forward 8080 or expose the page
publicly. ACLED rows stay excluded from the page unless you set
LES_API_ALLOW_ACLED=1.

The worker owns its DuckDB database and publishes immutable Parquet snapshots.
The API reads only those snapshots; it never opens the worker database. The
worker loads fixtures at startup for its service/test path, then can ingest
GDELT and any enabled live-source features; set LES_SEED_FIXTURES=0 for a
live-only worker. Do not expose ACLED-bearing snapshots publicly.

## Architecture

~~~mermaid
flowchart LR
    subgraph Sources["Live runtime sources"]
        GDELT["GDELT"]
        UCDP["UCDP GED"]
        WIKI["Wikipedia current events"]
        CRIME["city crime counts"]
        NOAA["NOAA/NWS"]
        IODA["IODA"]
        BSKY["Bluesky aggregate chatter"]
        TG["Telegram aggregate chatter"]
    end

    subgraph Desktop["Desktop app"]
        INGEST["live ingest"]
        STORE[("DuckDB storage actor")]
        MAP["map, timeline, inspector"]
        FACTS["daily facts"]
        DIGEST["Daily Events page"]
    end

    Sources --> INGEST --> STORE --> MAP
    STORE --> FACTS
    FACTS -->|"explicit Generate click"| GEMINI["Google Gemini API"]
    GEMINI --> DIGEST
    DIGEST -->|"local cache"| STORE

    QUERY["place + topic + time window"]
    QUERY --> SEARCH["on-demand media search"]
    SEARCH --> MEDIA["media page + player"]

    ACLED["ACLED (authorized, worker/API only)"] --> WORKER
    FIX["Fixtures: tests and service smoke only"]
    FIX -.-> WORKER
    subgraph Services["Worker and read-only API"]
        WORKER["workers: DuckDB + snapshot publisher"]
        SNAP[("immutable Parquet snapshots")]
        API["api: Axum + read_parquet"]
    end
    WORKER --> SNAP --> API
~~~

The full crate map, threading model, data boundaries, and service handoff are
in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Commands and CI

~~~sh
# Formatting, linting, and headless tests
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Fixture maintenance and service stack
cargo run -p source-fixtures --bin generate-fixtures
docker compose up
~~~

The complete gate list — including the per-source mock suites, cargo-deny, and
no-default-features coverage — is in
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#common-commands).

CI runs the workspace gates on Windows and Linux; source-feature checks for
ACLED (worker), UCDP, city crime, Wikipedia current events, NOAA, IODA,
Bluesky, Telegram, GDELT GKG, and the desktop-only gemini-live, media-live,
video-embed, and tiles-live features; the full feature union; the ACLED,
UCDP, crime, Wikipedia, NOAA, IODA, Bluesky, Daily Events, and media-search
mock suites; an analytics bench smoke run; Docker Compose smoke coverage; and
cargo-deny. Tag-driven releases build desktop binaries and publish worker/API
images.

## Documentation

| Doc | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Runtime topology, crate map, threading, and snapshot handoff. |
| [docs/API.md](docs/API.md) | Services API, snapshot contract, middleware, and endpoints. |
| [docs/DATA_MODEL.md](docs/DATA_MODEL.md) | Domain types, DuckDB schema, Daily Events cache, transient media research, and fixtures. |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Setup, environment variables, test commands, and service operations. |
| [docs/SIGNAL_MODEL.md](docs/SIGNAL_MODEL.md) | The signal-family contract: families, units, location roles, and which score, digest, and layer each may enter. |
| [docs/SCORING.md](docs/SCORING.md) | Transparent scoring and baseline design. |
| [docs/VISUALIZATION.md](docs/VISUALIZATION.md) | Shipped V1-V3 visualization decisions and guardrails. |
| [docs/SAFETY_AND_PRIVACY.md](docs/SAFETY_AND_PRIVACY.md) | Hard safety rules, licensing, bias, retention, and Daily Events/media boundaries. |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Milestone record, open operational items, and optional post-1.0 work. |
| [docs/ENGINEERING_NOTES.md](docs/ENGINEERING_NOTES.md) | Build/linking traps, source behavior that looks like a bug, and verification discipline. |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Contribution workflow and verification requirements. |
| [CHANGELOG.md](CHANGELOG.md) | Milestone-tied release history. |

## Status and direction

Completed: M1-M9, visualization V1-V3, and the IODA, Bluesky, Telegram,
Daily Events, and on-demand media-research layers. M8 added source
attribution, the Settings and About screens, CI benches, an ingest-tick
profiling pass, and chatter segmentation for unsegmented scripts, and shipped
the first two slippy-tile basemap phases (compositing, and live session-only
GIBS fetch). M9 ("Truth") closed the signal contract; of its GDELT follow-up
(M9.1) the coverage ledger is done and A3 remains open. M10 has partly
shipped: UCDP GED, Wikipedia current events, city crime counts, and the
Telegram catalog, with ACLED moved to worker/API-only. Voluntary on-scene
publishing, formerly M9, is deferred as M12.

v1.0.0 is released. Open operational items and optional post-1.0 work are
in [docs/ROADMAP.md](docs/ROADMAP.md).

## Safety, data, and attribution

- The project is not a covert-surveillance or targeting system. A contributor
  choosing to publish is supported; locating, profiling, or following a
  person without consent is prohibited.
- Media attention and structured events remain separate components. Aggregate
  chatter is never treated as an on-the-ground observation. The Media page is
  a narrow exception for user-requested, transient public video research; it
  does not alter the aggregate ingest/storage boundary.
- The desktop stores source metadata, not article bodies. ACLED narratives are
  not stored or redistributed; ACLED data must not be publicly served.
- GDELT is used with attribution. UCDP GED is used with attribution under
  its open research-reuse licence. Wikipedia current-events items are
  CC BY-SA 4.0 (Wikipedia contributors) and each links to its day's page.
  City crime counts come from San
  Francisco (DataSF, PDDL 1.0), Seattle and Austin (public domain), and
  Dallas (ODC-BY 1.0), with attribution. Natural Earth country data is public
  domain. NOAA/NWS is US government public-domain data. IODA, Bluesky, and
  Telegram use the constraints documented in
  [Safety and privacy](docs/SAFETY_AND_PRIVACY.md).
- Daily Events is labelled generated text, not a news report. Its output helps
  readers inspect stored signals; it does not assess importance, attribute
  cause, or forecast events.

## License

Dual-licensed under MIT or Apache-2.0, at your option.
