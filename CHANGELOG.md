# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning is
milestone-tied (`0.<milestone>.0`) per [docs/ROADMAP.md](docs/ROADMAP.md),
not strict [SemVer](https://semver.org/) — this is a portfolio/research
project with no published crate API to stabilize against.

## [Unreleased]

### Added

- **Place search and briefing.** A search box on the map finds countries and
  cities by name, alternate spelling or ISO code; picking one flies there and
  opens its briefing. The briefing gives each signal family its own card
  (count in its own unit, versus that family's usual level at that place,
  latest report, per-source breakdown), a 28-day four-lane timeline, the
  regions named, and headlines grouped by family, newest first, each a link
  to its source labelled with outlet and source.
- **Outlet counts for GDELT events.** The event ledger now says "reported by
  N outlets" for a GDELT event two or more outlets carried, counting outlets
  that mention it in later 15-minute windows (GDELT Mentions files), and a
  place briefing's GDELT event line adds how many were reported by 2+
  outlets. This is reporting breadth, not confirmation; only outlet names are
  kept (no links, tone or text), and it changes no score.

### Changed

- **Half the memory.** The desktop asks the GPU driver to allocate for size,
  not speed, and caps DuckDB at 768 MB and 4 threads (`LES_DB_MEMORY_LIMIT_MB`
  overrides the cap): a live session sits at about 214 MB private instead of
  400 MB.
- **Smoother pan and hover with many markers.** Each frame rebuilds only the
  on-screen markers, and hover searches only the markers near the pointer.
- **Quieter when idle.** The spike-halo pulse redraws less often, and only
  while a halo is on screen and the pointer moved in the last 30 s.
- **A stale cache opens on data, not an empty map.** When nothing stored is
  recent enough for the window, it opens on the newest stored events and the
  map says "Showing data from … UTC: nothing newer is stored yet"; live data
  moves it back to now.
- **GDELT GKG is on by default.** News attention now shades the places that
  conflict, protest, disaster, health-emergency, political-crisis, outage,
  crime and terror stories name, rather than every place any article names.
  A theme allowlist, a recurrence check and a tone check keep about one
  article in six. Each article counts once per map cell, and GKG records now
  carry their headline. GKG downloads about 470 MB a day.
- **Fewer, firmer GDELT event markers.** GDELT Events keeps only protests
  and violence (CAMEO 14, 18–20) that are an article's lead event. Force
  posture, recalled ambassadors and arrests (CAMEO 15–17) no longer appear,
  and GDELT no longer adds to the "disruption" kind. About 40% of the
  previous markers remain.
- **GDELT DOC and Bluesky are out of the default build.** GKG replaces
  DOC, which only knew each article's publisher country. Bluesky's
  word-matched firehose counts were the weakest chatter signal. Both remain
  available as `gdelt-doc-live` and `bluesky-live` build features.
- **GDELT data arrives sooner after launch.** The Events and GKG downloads
  run side by side and share one read of GDELT's update pointer, instead of
  waiting on each other and on DOC.
- **A selection is a real place.** Clicking the map selects that hex and says
  so ("Area around Paris") instead of labelling it with the country's name;
  "All of France →" selects the whole country, which also gathers the
  country-wide records that sit at no single city. Publisher-origin articles
  are left out of place counts and family baselines, and the briefing says how
  many it left out. An article that names several places counts once: the
  briefing reads "2 articles · 55 place mentions", and compares media
  attention with its usual level in place mentions.

- **Map you can click.** Markers and regions respond to hover (ring, hand
  cursor, place name). A click opens a popover labelled by signal family; a
  region lists each family on its own line, never a combined total. Esc
  closes, then deselects.
- **Timeline.** One control bar; the strip trims empty history, labels days,
  shows per-lane counts on hover, and supports click, drag, double-click
  (back to now), ← / → and Space.
- **Inspector.** The selected place comes first, top movers are compact
  clickable rows, feeds are one expandable row each, and the legend folds
  away; the filter rail's kind switches double as the legend.
- **Friendlier first run.** "How to read this map" is a short three-page
  guide you can skip, using the map's own colours as its key.
- **Settings as a checklist.** Each feed shows a plain description and one
  status (Live, Needs a key, Off, Paused, Having trouble…), with Add key
  where needed. Set up keys has a card per key and a copyable Telegram
  sign-in command. About opens with "What stays on your computer".
- **Media page.** Numbered Place / Topic / Time steps, one-click busy-place
  chips, per-source progress, clickable result cards with an UNVERIFIED tag
  on public posts, and Prev/Next in the player.
- **Daily Events page.** Opens on the newest day, steps with Older/Newer or
  arrow keys, keeps the two counts separate, stamps editions AI-GENERATED,
  and shows an honest 3-minute generation clock.

- **Snappier map.** Display-only filter changes no longer touch storage. The
  confidence slider is debounced and shows results while you drag. Scrubbing,
  playback and arrow keys slice a cached 7-day bucket set instead of
  re-querying. A startup burst of live batches costs one refresh, not one
  per batch. Clicking one of the top three movers fills the inspector from a
  read-ahead.

### Fixed

- **News from 95 more countries.** GDELT records from countries outside a
  52-code lookup (Syria, Sudan, South Sudan, Venezuela, Cuba, Somalia,
  Afghanistan, Myanmar, Haiti, Yemen and more) were stored without a
  country, so they never reached a country's briefing or search. The
  lookup now covers 238 codes; in sampled windows the countries with news
  rise from 52 to 147. Records stored before the fix keep no country until
  they age out.
- Point markers no longer go missing in a window crowded with records of
  hidden kinds: the kind filter now runs before the 100,000-row cap.
- Arrows and other symbols no longer render as □.
- Media searches for places with short words in their names (for example
  "United States of America", "Port-au-Prince") no longer fail at GDELT.
- GDELT GKG headlines show their dashes, quotes and apostrophes instead of
  HTML codes such as `&#x2013;`. Headlines stored before this fix keep the
  codes until they age out.
- A map hex centred offshore whose edge reaches land is named for that
  coast ("United Kingdom (coast)", "Area off United Kingdom") in top
  movers and the inspector, instead of a raw cell key.

## [1.0.0] — 2026-12-19 — Finished: live-data desktop, services, and sources

### Added

- **Wikipedia current events source.** The day-by-day items Wikipedia editors keep on Portal:Current events (armed conflicts and attacks, disasters, and other events) are read keylessly every hour for the last three UTC days. Each item shades its country (never a point) and is labelled with its ongoing story, for example "Myanmar civil war: …", so long-running wars that wire coverage and event datasets miss or publish late stay on the map. Only the one-line summary, story names, and cited links are kept (CC BY-SA 4.0, linked to the day's page).
- **Daily Events reads as a rundown of the day.** The prompt now leads with what defined the day, takes the biggest stories first, keeps each named ongoing story together in one passage, and closes on what was quiet. The two separate sections (media attention, event data) are unchanged.
- **City crime source.** Daily police-recorded crime totals for San Francisco, Seattle, Austin, and Dallas, fetched keylessly from each city's open-data portal every 12 hours as server-side counts (no incident rows, addresses, or category text are downloaded or stored). Drawn as lime hexagons at city hall with a "city crime" filter; kept out of unrest scores, spikes, and the events heat measure. An optional `SOCRATA_APP_TOKEN` raises the rate limit.
- **Set up keys.** Settings now has a Set up keys section for the UCDP token, Gemini key, and Socrata app token. Keys are saved to `credentials.env` in the app's data folder, only their set/not-set state is shown, and the environment or `.env` still take precedence.
- **Plain-language labels.** Map controls now say what they do, each with a hover explanation: "activity heatmap", "event markers", "unusual-spike rings", "US weather alerts", "latitude/longitude grid", "news attention", "social chatter", "export data", and plural event filters. Source status lines now point to Set up keys instead of environment variables.
- **Desktop icon and Windows launcher.** The desktop exe and window now carry
  an app icon (embedded by `build.rs` without a resource compiler; source art
  regenerable with `scripts/generate-icon.ps1`). `scripts/install-shortcut.ps1`
  builds the release exe and adds Desktop and Start Menu shortcuts, so the app
  starts with a double-click instead of from a terminal.
- **Log file for console-less launches.** With no stdout (a shortcut launch
  of the release build), logs, panics, and startup errors go to
  `<data dir>/logs/desktop.log` instead of being lost.

- **Phone dashboard** at `GET /` on the services API: a self-contained,
  iPhone-friendly list page (no map, no CDN) that you open on the home LAN at
  `http://<pc-ip>:8080/`. It shows events, media attention, official alerts,
  and chatter as separate tabs, each with its own volume unit. You can pick a
  6h/24h/7d window, and the page shows country chips, a stale-snapshot
  banner, and auto-refreshes every 5 minutes. `/events` rows now also carry
  `source` and `country_iso`. ACLED stays excluded unless
  `LES_API_ALLOW_ACLED=1`.
- **Dashboard event detail**: tap a row to expand its place, time, themes,
  outlets, and source article links (video links marked ▶), plus News,
  Videos, Web, and Map search links for that event. `/events` rows now carry
  `admin1`, `themes`, `links` (`{url, video}`), and `outlet_domains`.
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
- **Maintainer scripts** in `scripts/`: `gates.ps1` runs the CLAUDE.md quality
  gates and prints a compact PASS/FAIL table (`-Quick` for fmt/clippy/test,
  `-Only` for named steps, `-Matrix` adds the no-default-features union; logs
  in `target/gates`); `status.ps1` gives a one-screen repo status;
  `cleanup.ps1` prunes merged worktrees and branches (`-DryRun`, `-Remote`);
  `setup-signing.ps1` configures SSH commit signing; `install-build-tools.ps1`
  installs checksum-verified sccache and cargo-nextest (full gates ~35 → ~8
  minutes); and `release.ps1` bumps
  the version, closes the Unreleased section, runs the quick gates, and
  creates a signed commit and tag without pushing.
- **`scripts/smoke.ps1`, a bounded live smoke run.** It builds the debug
  desktop, runs it for 1-3 minutes against a throwaway data dir under
  `target/smoke/` (never the real database), closes the window gracefully and
  force-stops only as a last resort, prints one `shutdown:` line, and ends with
  the `live-report.ps1` per-source table. The run skill's headless recipe now
  points to it, uses a throwaway data dir, and stops the app gracefully.

### Changed

- **A slow source no longer holds up the others.** The desktop ingest worker
  used to await each source's fetch inline, so a 45 s GDELT request or a
  stalled Telegram connection delayed every other due source and every
  pause, Settings switch, Fetch now, or shutdown behind it. Each source now
  runs its cycle on its own, with at most one fetch per source in flight.
  Pausing or switching a source off starts nothing new and lets a fetch
  already running finish — its data is kept, but it is not rescheduled —
  and closing the app no longer waits for a fetch at all.
- Ingest deduplication now looks up only the incoming batch's ids instead of
  reading every stored event id on each ingest, so ingest cost no longer grows
  with the size of the local store.
- Documentation cleanup: the GKG/GEO spike write-up `docs/GDELT_GEO_GKG.md` is
  replaced by the shorter decision record
  [docs/adr/0002-gdelt-gkg-over-geo.md](docs/adr/0002-gdelt-gkg-over-geo.md)
  (the raw spike captures stay in `crates/source-gdelt/tests/data/spike-a2/`),
  and the closed M9 and Telegram-coverage sections of `docs/ROADMAP.md` are cut
  down to what is still open.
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
- **Wikipedia current events are placed more accurately.** Each item's
  country is chosen from weighted evidence instead of the first country
  named: where the sentence says it happened ("in Gomel, Belarus", "off
  Djibouti") outranks the parties it names, nationality words such as
  "Indonesian" count, and countries common to the item's topics count most.
  A tie is left unplaced rather than guessed, and places the bundled map
  cannot shade (Gibraltar, Dominica, Hong Kong, Bahrain, Cape Verde, …) are
  recognised and left unplaced instead of pinned to a neighbour they mention.
  A 41-day replay (560 items) places 541, up from 538, and fixes cases such as
  a Brazilian reserve shading Bolivia.
- Source cadences and failure backoff are now covered by deterministic
  fake-clock tests in the desktop ingest worker (crime firing at start and
  every 12 h, retries inside a cadence, success resetting backoff, a failing
  source not starving the others), replacing the planned 12-hour soak run.
- Dependencies: the eframe/egui family moved 0.36.1 → 0.36.2 (ecolor, eframe,
  egui, egui-wgpu, egui-winit, egui_glow, emath, epaint,
  epaint_default_fonts); wgpu stays on 30.0.0. This redoes Dependabot #14 as
  a lockfile-only change without its unrelated dependency-edge churn.

### Removed

- **ACLED is no longer part of the desktop.** The desktop no longer builds, polls, or asks for ACLED credentials; UCDP GED and Wikipedia current events cover conflict data instead. ACLED stays available to the service worker (`workers/acled-live`).
- The unused `fixtures/regions_sample.geojson` (no code read it).
- **The Media page no longer searches Bluesky.** Bluesky closed keyless post search on 2026-09-07, so that leg could only report a login error. The page now searches GDELT and, when a Telegram session is configured, Telegram; Settings drops the "Bluesky (Media page video lookup)" row. Bluesky aggregate chatter on the map is unchanged.

### Fixed

- **`scripts/live-report.ps1` no longer hides sources that never ran.** It
  used to list only sources with a cycle line, ignore init failures, and
  always exit 0. Every desktop source now gets a row with a State
  (`ok`, `partial`, `failed`, `off`, `init-failed`, `no-cycle`), the desktop
  logs "live source off" when UCDP or Telegram is built but not configured,
  the Span comes from timestamped lines only, and the exit code is the number
  of init-failed or failed sources (at least 1 when the log has no ingest
  cycle at all).
- **Starting a second copy no longer fails silently or wipes the log.** The
  database allows one running copy, and a second launch used to exit with
  nothing on screen after truncating the running copy's `desktop.log`. Its
  window now says "Live Earth Signals is already running" with a Close
  button, and the log is appended to (rotated to `desktop.prev.log` past
  8 MB).

- **Source status no longer hides partial or total failure.** Telegram used to
  read "online" even when every channel failed; a sweep that reads no channel
  now marks the source degraded and is retried no sooner than its 15-minute
  cadence (then 30 minutes, then hourly, in the desktop and the worker), so a
  flood wait or stalled connection is not hammered. City crime, Wikipedia, and
  Telegram mark a cycle where only some cities, days, or channels answered as
  partial, for example "online · 9 records this cycle · partial: 1/4 cities
  failed", in the same form GDELT already used; the Settings badge for any
  partial source reads "partial — some requests failed", and
  `scripts/live-report.ps1` counts these partial cycles. Bluesky and Telegram status
  lines count "rollups" rather than "records", since they publish aggregate
  counts, not posts.
- **Missing basemap tiles fill in after a rate limit or a failed fetch.**
  After a GIBS 429 cooldown or a per-tile retry delay, the tile worker used to
  sit idle until the next pan, so gaps in the imagery stayed until the map
  moved. It now wakes when the backoff ends and fetches them, and it forgets
  retry delays for tiles that have left the view.
- **Fetch now and resuming live updates honor a server's Retry-After.**
  Both used to schedule every source immediately, so a source that had just
  been rate-limited (HTTP 429 with `Retry-After`) was asked again at once.
  Pausing resets the exponential backoff, and Fetch now and switching a
  source back on in Settings only bring its next run forward; none of them
  cancels a standing server `Retry-After`. Until it passes, the source waits,
  shows as degraded, and reads "rate-limited by the server — waiting out its
  Retry-After" beside the usual next-fetch countdown. A successful or
  otherwise-failed cycle clears it.
- **Batches that add nothing no longer refresh the whole map.** A source
  re-fetch whose events were all already stored used to re-run the extent,
  failure-log, theme, and timeline-histogram queries and then requery the
  map. Now only a batch that inserts or prunes events does that; a
  failures-only batch refreshes just the ingest log, and an auto-following
  window still moves with the clock.
- **Superseded map queries no longer queue up behind each other.** Dragging
  the time window, changing filters, or clicking through cells used to leave
  every superseded query queued on the single storage thread, where each one
  still ran to completion before the latest answer, an incoming batch, or
  window close could be handled. A read whose answer the app has already
  replaced is now skipped unrun, and closing the window skips any reads still
  queued. Writes (ingest batches, coverage records, the Daily Events cache)
  always run.
- **Dragging the minimum-confidence slider no longer writes settings every
  frame.** Each frame of a drag saved the filters to `settings.sqlite` on the
  UI thread, with a disk sync each time. Filter changes are now saved once
  the mouse button is released and at most every half second while typing,
  and any change still unsaved is written when the window closes. The
  settings file also uses SQLite's write-ahead log, so each save is a cheap
  append.
- **Pausing live updates or switching Bluesky off no longer freezes ingest
  while the firehose is reconnecting.** Stopping the stream waited for an
  in-progress Jetstream connect, which on a poor network took about 21 s for
  an unanswered connect and had no limit if the TLS or WebSocket handshake
  stalled; every other source waited behind it. The connect now stops as soon
  as it is asked to, and a connect that takes longer than 15 s counts as a
  failed attempt and is retried with backoff.
- **Scrubbing or playing the timeline with a theme selected no longer
  stalls the map.** Each window change re-read and re-scored every stored
  event on the storage thread, so the heatmap lagged and other storage
  replies (inspector, ingest, ledger) queued behind it. The theme's scoring
  is now kept until the theme set changes or new rows arrive, a window
  change only trims it, and a recompute reads only rows that carry a
  selected theme.

- **A slow or rate-limited Telegram sweep no longer holds the other feeds
  for tens of minutes.** The sweep ran on the shared ingest thread with no
  deadline, and the MTProto client slept through any server flood wait up to
  60 s, so one bad cycle over 20 channels could hold every source and the
  pause/shutdown controls for tens of minutes. Each channel's read is now cut
  off after 20 s (messages already read stay counted once and advance the
  channel's mark), and the first read that times out ends that sweep: the
  channels not yet read wait for the next cycle, which starts just past the
  one that stalled. Once connected, a stalled Telegram connection therefore
  costs about 20 s per 15-minute cycle; the initial connect and
  authorization check are not yet bounded. Flood waits longer than 5 s fail
  that channel instead of sleeping, and channel usernames are resolved once
  per session instead of on every sweep — about 1,900 fewer
  `ResolveUsername` calls a day, which were what triggered the flood waits.
  The Media page's Telegram search also resolves each channel only once per
  session, in its own cache.
- **`release.ps1` no longer aborts after bumping the version.** It ran
  `cargo update ... 2>$null` under `$ErrorActionPreference = 'Stop'`, and
  Windows PowerShell 5.1 turns cargo's normal stderr progress into a
  terminating error once stderr is redirected, so a release stopped with
  Cargo.toml bumped and Cargo.lock and CHANGELOG.md untouched. The update now
  redirects inside `cmd /c`, checks the exit code, and falls back to an online
  update. Both edits are computed before either file is written; `-DryRun`
  prints the planned version line, CHANGELOG heading and footer links; and
  any failure after the first write prints the restore command
  (`git checkout HEAD -- Cargo.toml Cargo.lock CHANGELOG.md`).
- **`status.ps1` reports the real gate count and flags stale results.**
  On Windows PowerShell 5.1, `gates.ps1` re-read `target/gates/summary.json`
  as one nested object and wrapped the old results one level deeper on every
  run, so `status.ps1` counted a phantom seventh step and hid an old `fmt`
  failure inside it. The summary is now a flat list (an old file repairs
  itself on the next run), and each step records when and on which tree it
  ran; `status.ps1` counts each step once, shows the oldest result's age, and
  names steps run on a different tree, e.g. "matrix stale
  (957d4ff+dirty:1a2b3c4, 3d ago)"; a dirty tree's label carries its
  fingerprint, so two different dirty trees on one commit read differently.
- **`status.ps1` lists open PRs, issues, and the last CI run again.** On
  Windows PowerShell 5.1 each list printed as "#System.Object[]
  System.Object[]" because the whole JSON array was formatted as one item.
  Each item now gets its own line, an empty list prints "none", and a failed
  `gh` call (offline, signed out) prints "gh unavailable".
- **`cleanup.ps1 -Remote` no longer deletes every Dependabot branch when `gh`
  fails.** A missing, signed-out, or offline `gh` gave an empty open-PR list,
  so each `origin/dependabot/*` branch looked PR-less and was deleted. A
  failed `gh pr list` or fetch now skips remote cleanup. `-DryRun` no longer
  prunes worktrees or fetches; branches checked out in a kept worktree are
  not deleted; a worktree with no commits beyond main is kept unless
  `-IncludeEmpty` is given; and the exit code counts failed commands.
- **The app goes idle in the background when spike halos are on screen.**
  The halo pulse now animates only while the window is focused and not
  minimized, at 10 frames a second; otherwise the rings sit still and the
  app stops repainting. A window covered by another app goes still because
  it lost focus (Windows does not report a covered window separately).
  Before, any halo kept the whole UI redrawing 20 times a second while the
  app sat untouched.
- **Map frames no longer copy cached layer geometry.** The basemap, heatmap,
  alert, marker, and tile layers keep their cached meshes shared and hand the
  painter a reference each frame. Before, every redraw (hover, halo pulse,
  panel updates) deep-copied all of those vertices even when the map had not
  moved.
- **Pausing live updates or switching a source off takes effect after the
  current fetch.** The ingest worker now always handles a pause, a source
  switch, or shutdown before it starts another source's fetch. Before, right
  after startup, a resume, or Fetch now, the request could wait behind
  several due sources' full fetches, which took minutes on a slow network.
- **GDELT DOC articles from an unrecognised publisher country are kept.**
  About one DOC article in ten (9.6% of a real sample) named a
  `sourcecountry` the country table did not know and was discarded as a
  normalization failure. It is now stored as media attention with no
  location (`LocationPrecision::Unlocated`): it counts in the Daily Events
  attention totals and outlets, but is never drawn as a point, never shades
  a region, and is never listed as a place. The unknown names are logged once
  per fetch so the country table can be extended. A database written by this
  version cannot be rescored by an older build, which rejects the new
  `unlocated` precision value.

- **GDELT Events and GKG no longer fail most cycles with "404 Not Found".**
  Dump files are now downloaded from Cloud Storage
  (`storage.googleapis.com/data.gdeltproject.org`) instead of
  `data.gdeltproject.org`, whose edge cache can keep answering 404 for up to
  an hour for a file that is already published. If the file named in
  `lastupdate.txt` is still missing, the newest published window from up to
  four earlier slots is used and recorded as that window.
- **GDELT article search (DOC) no longer times out requests that would have
  succeeded.** Its TLS handshake takes about 9-10 s, and the 10 s connect
  timeout covered TCP and TLS together. The GDELT and Media clients now allow
  20 s to connect. The GDELT status line also keeps the error's cause (for
  example `client error (Connect): operation timed out`) instead of stopping
  at "error sending request", and says "records fetched" rather than "new
  records", because a re-read dump is deduplicated by storage.
  `scripts/live-report.ps1` now counts partial GDELT cycles (DOC failed,
  Events succeeded) instead of reporting them as clean.
- A server `Retry-After: 0` can no longer keep a source permanently due.
  Every scheduled ingest wait now has a 5 s minimum; before, such a source
  tied up the single-threaded ingest loop in its rate limiter and delayed
  every other source.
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
  the grammers stack were not part of this sweep (the egui patch bump is
  under Changed).
- `serde_json` 1.0.150 → 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  and RUSTSEC-2026-0659. `owned_ttf_parser` 0.25.3 and `pin-project-lite`
  0.2.19 replace versions yanked upstream (cargo-deny).

## [0.9.0] — 2026-09-02 — M9: Truth — the signal contract

M9 turns product rule 1 into a machine-checked contract
([docs/SIGNAL_MODEL.md](docs/SIGNAL_MODEL.md)): aggregate chatter becomes its
own signal family, NOAA alerts leave the unrest score, attention rows carry a
`LocationRole`, and the A2 spike settles GKG 2.1 as GDELT's spatial
replacement ([docs/adr/0002-gdelt-gkg-over-geo.md](docs/adr/0002-gdelt-gkg-over-geo.md)). Item-by-item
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
  [docs/adr/0002-gdelt-gkg-over-geo.md](docs/adr/0002-gdelt-gkg-over-geo.md) and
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

[Unreleased]: https://github.com/arcTanMyAngle/global_unrest/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/arcTanMyAngle/global_unrest/releases/tag/v1.0.0
