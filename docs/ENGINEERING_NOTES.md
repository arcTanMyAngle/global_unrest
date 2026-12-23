# Engineering notes

Durable, hard-won knowledge about building this workspace: traps that cost
real debugging time, source-specific behavior that looks like a bug but is
not, and verification discipline that has repeatedly caught wrong answers.

This is **not** a status document. For current behavior read
[README.md](../README.md) and the implementation docs; for what is planned
read [ROADMAP.md](ROADMAP.md); for what changed read
[CHANGELOG.md](../CHANGELOG.md) and `git log`.

## Build and linking

- **`cargo check` and `cargo clippy` do not link, so they cannot catch
  duplicate native symbols.** Two crates that each vendor the same C library
  pass every clippy leg and fail only when a binary pulling in both is
  actually built. This bit the workspace once for real: `libsqlite3-sys`
  (via `rusqlite`) and `libsql-ffi` (via the default `grammers` session
  store) produced 24 `LNK2005` errors in the desktop binary. The fix was to
  disable grammers' default session storage and write a local JSON session
  (`crates/source-telegram/src/file_session.rs`). Before adding any
  dependency with a native or `-sys` component, run `cargo tree -i
  libsqlite3-sys` (or the equivalent) and then **build the real binary**.
- **An example binary is not a representative link target.** `login_setup`
  linked fine while the desktop did not, because the example never pulled in
  `rusqlite`. Do not generalize a successful example build to the app.
- **Do not truncate a build log before reading it.** `Select-Object -Last N`
  on a build pipeline hid every `LNK2005` line and left only
  `linking with link.exe failed: exit code 1169`. Redirect the whole build to
  a file and grep it.
- Cold builds compile bundled DuckDB C++ and take minutes. Start them with
  `run_in_background: true`; never poll them. After a session or harness
  boundary, a background task may report `stopped` with a mid-compile log
  rather than a real result — check for a live `cargo`/`rustc` process before
  trusting it, and prefer rerunning clean.
- eframe 0.36 rides **wgpu 30**. Do not bump wgpu independently. The
  `duckdb` crate `1.10506.1` is DuckDB 1.5.6; `Connection` is `!Sync`, which
  is why exactly one thread owns it. The caret requirement admits
  `1.20001.x` (DuckDB 2.0, arrow 60), so a bare `cargo update -p duckdb`
  jumps a major engine version — bump it with `--precise` on purpose.
- egui 0.36 unified the old `SidePanel`/`TopBottomPanel` into one `Panel`
  type with `.left/.right/.top/.bottom` constructors, and removed the public
  `SelectableLabel` *widget* — only `Ui::selectable_label` remains. For a
  full-width sidebar nav row there is no `add_sized`-able selectable widget;
  build the row from `egui::Button::new(..).fill(..).stroke(Stroke::NONE)`
  inside `Ui::add_sized`. `Button::new` centers its label, so a label scan at
  the left edge misses it — center your hit-testing.
- **A successful link does not prove the app draws.** The 0.35 → 0.36 egui
  upgrade needed no source changes at all — `cargo check`, clippy at
  `-D warnings`, 45 test binaries, and a real desktop link were green on the
  first try — yet that leg of the verification says nothing about pixels. The
  specific hazard is `MapView::ensure_labels`, which lays country labels out
  **once** and blits the same `Arc<Galley>` forever; a galley carries UV
  coordinates into the font atlas, so a text-stack change that reshapes or
  re-atlases glyphs would render garbage or nothing while compiling
  perfectly. 0.36 replaced egui's shaping backend outright (harfrust, skrifa,
  glifo, plus vello_cpu), so this was a real risk and was cleared only by
  screenshotting a live run. Bump egui, then look at the map.
- The Vulkan `ERROR wgpu_hal::vulkan::instance: loader_get_json: Failed to
  open JSON file …EOSOverlayVkLayer-Win64.json` at startup on this machine is
  a stale Epic Online Services overlay layer, not a graphics fault. wgpu logs
  it during adapter enumeration and then picks an adapter normally.
- **The exe icon needs no `rc.exe` and no `winres`/`embed-resource` crate.**
  MSVC `link.exe` accepts a compiled `.res` file as a plain input, and the
  `.res` format is simple enough to write from `build.rs` (an empty 32-byte
  header, one `RT_ICON` per image, then one `RT_GROUP_ICON` whose entries swap
  the file offset for a resource id). `cargo:rustc-link-arg-bins` keeps it off
  test and bench links. The GNU target would need `windres`, so it is skipped.
- **Store small ICO images as DIBs, not PNGs.** An `.ico` whose 16–128 px
  entries were PNG-compressed rendered as noise through GDI+
  (`System.Drawing.Icon`) and some shell paths, while the 256 px entry was
  fine. `scripts/generate-icon.ps1` writes 32-bit BGRA DIBs below 256 and PNG
  only at 256. Check a regenerated icon at 16 px before trusting it.
- **Never share `CARGO_TARGET_DIR` between worktrees of this repo.** Cargo
  names a workspace member's artifacts the same way whatever folder it is
  built from, so a worktree build overwrites the main checkout's `core-types`
  (and every other member) and its fingerprint then looks fresh. The main
  checkout silently links the worktree's older code: the gates passed on stale
  crates and only the no-default-features matrix exposed it, as "no
  `UNLOCATED_H3_CELL` in the root". Recovery: `cargo clean -p` for every
  workspace member (third-party deps can stay). Give each worktree its own
  target dir; sccache still shares compiled dependencies between them. The
  one exception is the build queue (`scripts/build-queue.ps1`): it shares one
  target dir on purpose and runs exactly that `cargo clean -p` whenever the
  next job comes from a different worktree.
- **Parallel builds on this laptop slow each other instead of finishing
  sooner.** Four agent sessions compiling in their own worktrees at once
  pushed commit memory to 34/48 GB, pinned the CPU at 100 % and made the
  screen blink. The firmware holds the CPU near 1.2 GHz under full load, so
  extra concurrent rustc processes add memory and heat, not throughput.
  Hence one serial, BelowNormal builder (`scripts/build-submit.ps1`).

- **`owned_ttf_parser` 0.25.3 breaks `ab_glyph` 0.2.32.** It made
  `PreParsedSubtables::face` private, so `ab_glyph` (under egui's fonts)
  fails with E0616 on a clean build. The local Windows gates and the CI
  Windows check still passed from cached artifacts, while every Linux job
  failed (CI run 50570411242, 2026-12-19). Keep `ab_glyph` at 0.2.33 or later
  whenever `owned_ttf_parser` moves, and trust a clean Linux CI build over a
  warm local one for lockfile-only bumps. The same run showed that
  `Swatinem/rust-cache` keys cannot contain commas, so the feature matrix keys
  on `strategy.job-index`.

## Shell and tooling traps

- **`cmd | tee logfile; echo $?` captures `tee`'s exit code, not `cmd`'s.**
  A gate run once logged `EXIT=0` after a genuine compile failure for this
  reason. Redirect straight to a file, or use `${PIPESTATUS[0]}`.
- **`Select-String 'FAILED'` on a cargo test log is case-insensitive** and
  matches `0 failed` on every `test result:` line, reporting dozens of
  "failures" in a fully green run. Use `-CaseSensitive`, or filter result
  lines that do not contain ` 0 failed`.
- **Commit messages via `git commit -F <file>`**, not an inline here-string;
  PowerShell splatting mangles the latter.
- **A mock HTTP server must read the request before answering.** Closing a
  TCP socket that still has unread inbound data sends an RST rather than a
  FIN, and the peer loses the response it was already handed. On Windows the
  client sees `os error 10054`, "an existing connection was forcibly closed
  by the remote host" — which arrives as a provider *failure* and hides
  whatever the test was actually about. Seven media-worker tests failed this
  way. Drain to the end of the headers first, then reply.
- **The workspace tokio pin has no `io-util`**, so `AsyncReadExt`/
  `AsyncWriteExt` do not exist in test code either. Use `TcpStream`'s
  inherent `readable()`/`try_read()` and `writable()`/`try_write()` and loop
  on `WouldBlock` rather than adding a feature for a mock.
- **Map before you read.** These files are long. Get a line-number map of
  symbols first, then read only that range, rather than opening a 3,000-line
  file to find one type. Keep `grep -C` narrow on core files.
- **Two Dependabot groups that touch the same file deadlock each other.**
  `actions/checkout` sits in both workflows, so separate `release-actions`
  and `ci-actions` groups both edited `release.yml`; whichever merged second
  always conflicted, and both sat with CI results from an old `main`. Group
  every action into one PR. A stale Dependabot PR is cheaper to apply by
  hand on `main` (it closes itself once `main` holds the bump) than to
  rebase and re-run the hour-long CI twice.
- **`download-artifact` with no `pattern` also pulls `*.dockerbuild`
  records** that `docker/build-push-action` uploads, and then fails with
  "Artifact download failed after 5 retries". `release.yml` filters on
  `live-earth-signals-desktop-*`; keep that filter through any bump.

## Debugging the desktop

- **A persisted UI filter looks exactly like a rendering bug.** The map once
  showed zero markers worldwide because `video_only = true` was saved in
  `filters_live_v1` from an earlier session. Check the top bar's filter state
  before suspecting the renderer; `rebuild_markers` logs `markers=… rows=…`
  at `info` so this is one grep rather than an investigation.
- **The default time window can open ahead of "now".** It opens at the
  newest extent bucket, and NOAA alert expiry times push that past the
  present, leaving fresh chatter outside the visible window. Widen the window
  before concluding a source produced nothing.
- **ACLED may live in a fixed historical window** (`LES_ACLED_WINDOW`), so
  ACLED markers are invisible in any window not covering it. Combined with
  the trap above, a fresh launch can show none of the stored ACLED rows.
- **`egui::RichText` does not parse markdown** — `**bold**` renders its
  asterisks. Style per span instead; `how_to_read.rs` keeps its copy as
  structured data with a test guarding the regression.
- egui's context method is `egui_wants_keyboard_input()`, not
  `wants_keyboard_input()` — still true through 0.36.
- **DPI-unaware screenshots look like missing content, not scaled content.**
  `SetProcessDPIAware()` must be called in the same process that captures,
  every time. The GUI recipe for this machine is in
  `.claude/skills/run/SKILL.md`.
- Desktop data lives in `%LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data`;
  the worker uses the `…-worker` sibling.
- **A shortcut or Explorer launch of the release build has no console**, so
  its logs are in `<data dir>\logs\desktop.log`, not on any terminal. That
  file is appended to, so a relaunch (or a second copy) never wipes it; a
  launch that finds it over 8 MB first renames it to `desktop.prev.log`.

## Source-specific behavior that is not a bug

- **GDELT Events `NumSources` is about 1 at first sighting, so it cannot be
  a noise floor.** GDELT writes each event once, in the 15-minute export
  where it is first seen, and never re-emits it with grown counts: on four
  live windows (2026-12-22) NumSources was 1 on ~99% of rows, and a floor of
  3 kept 0–1 events per window. Corroboration has to come from the Mentions
  feed, counted per `GLOBALEVENTID` across later windows.
- **GDELT DOC has no per-article coordinates** — source-country precision
  only, which is why DOC attention shades regions and never renders a point.
  Watch the FIPS/ISO collisions (AU/AS, CH/SZ, CI).
- **A short FIPS table silently drops countries.** Until 2026-12-23 the
  FIPS → ISO table had 52 codes, so GDELT records in 95 other countries
  (Syria, Sudan, Venezuela, Cuba…) stored an empty `country_iso`: they
  shaded hexes but vanished from every country view. GDELT also uses codes
  Natural Earth lacks (`OD` South Sudan, `RB` Serbia, `WE`/`GZ`). When
  countries look missing, count empty `country_iso` rows first.
- **GDELT dump 404s are cached for an hour.** `data.gdeltproject.org` is a
  Cloud Storage website bucket behind Google's edge cache, which caches a 404
  as `Cache-Control: public, max-age=3600`. `lastupdate.txt` is never cached
  (`private, max-age=0`) and names a window's files within minutes, so any
  request for a dump before its upload — from anyone — leaves that edge
  answering 404 for up to an hour while the file sits on the bucket. Signs: a
  `Date` earlier than the upload, a large `Age`,
  `x-goog-stored-content-length: 0`, a 2014 `Last-Modified`. A query-string
  cache-buster and a `Cache-Control: no-cache` request header both still get
  the cached 404. Read dumps from
  `https://storage.googleapis.com/data.gdeltproject.org/<path>` instead (same
  files, same ETag/MD5; a miss there is `private, max-age=0`). `source-gdelt`
  does this (`GCS_ORIGIN`), falls back to the published URL on 401/403, and
  steps back at most four windows on 404. Cost: 22 of 29 Events cycles failed
  in one live desktop run.
- **Wikipedia Current events: the first country named is often not where it
  happened** — "between Bolivia and Brazil", "severs relations with Cuba"
  (the actor, Colombia, is only in the topics), "a Dominica-flagged tanker
  sinks off Djibouti". Resolution is scored in
  `crates/source-wikipedia/src/resolve.rs`. Do not sum repeated mentions or
  wiki links: editors cross-link context ("[[Mass media in France]]"), so
  summing rewards whichever country has the most articles. The 1:110m
  admin-0 file has no geometry for microstates and many territories
  (Gibraltar, Dominica, Singapore, Hong Kong, Bahrain, Malta, Cape Verde,
  Vatican City, …); they are on resolve.rs's unplaceable list so an item about
  them stays unplaced — never add a hand-typed coordinate. "Dominican",
  "Korean", "Congo"/"Congolese", and "Guinean" are ambiguous and ignored; bare
  "Georgia", "Jordan", and "Chad" are ignored in prose but resolved from exact
  wiki link titles. To tune offline, save raw day pages as
  `<dir>/YYYY_Month_D.wikitext` (`…/w/index.php?title=Portal:Current_events/<day>&action=raw`)
  and run `cargo run -p source-wikipedia --example resolve_probe -- <dir>`,
  which prints each item's result and per-country scores.
- **ACLED auth** is an OAuth password grant (`client_id=acled`,
  `scope=authenticated`) with a refresh grant on expiry. ACLED corrections
  reuse event ids, and dedup-by-id means revisions are **not** re-applied.
  That is documented behavior, not a defect.
- **UCDP GED** is deliberately simpler than ACLED and the differences were
  settled, not overlooked: the personal token is static (no OAuth cache), it
  travels as the `x-ucdp-access-token` *header* (never a query parameter —
  tokens do not belong in server logs or the coverage ledger), and there is
  no page loop because UCDP's volume (tens of thousands of events a *year*)
  means one 1,000-row page always covers the 31-day lookback — a full page
  logs a loud warning rather than silently truncating. `where_prec` is a
  *location* precision code (1–3 city, 4 admin capital, 5–6 centroids, 7
  international waters), and `date_start`'s `HH:MM:SS` is a serialization
  artifact — GED dates are day-granular at best, so events land at 12:00
  UTC like ACLED's. Two build-time lessons from bringing the crate up: a
  `json!` literal wider than ~40 keys blows the macro's recursion limit
  (build the test fixture as a `serde_json::Map` instead), and Gleditsch–
  Ward codes for dissolved states (265 East Germany, 679 South Yemen, 817
  South Vietnam) still appear in GED rows — map them to their ISO successor
  rather than dropping the event.
- **Every `SourceId` variant has more exhaustive matches than the compiler
  alone guards.** Adding `SourceId::Ucdp` required, beyond the enum:
  `attribution.rs`'s `ALL` array *and* its two test-side hardcoded lists
  (`7 + 4`, the variant loop), `settings_screen.rs`'s `compiled_in` match
  *and* its `every_feature_flag_is_known` string list, the renderer glyph
  map plus the perf-smoke vertex count in `markers.rs` (35,000 for 4
  glyphs), and `daily-digest::row_level_permitted`. The tests caught every
  one — but only because they hardcode counts. When adding the next source,
  grep `SourceId::Telegram =>` and fix every hit.
- **NOAA zone-scoped alerts** (`geometry: null`) normalize to `Ok(vec![])`,
  not an error. US and territories only.
- **IODA severity is unbounded**, log-squashed between named floor/ceiling
  constants. Country precision only, so it can never become a marker.
- **Aggregate-before-storage sources must publish a window once, complete.**
  Bluesky and Telegram derive `source_event_id` from the window, so a partial
  publish claims that id and dedup-by-id silently discards the remainder.
- **Natural Earth's `LABEL_X`/`LABEL_Y` are the country label anchors.** The
  geometric centroid (`geo::Centroid` over the `MultiPolygon`) is area-weighted
  across *every* polygon, so a country with overseas territories or an island
  chain — USA (Alaska/Hawaii), Norway (Svalbard), Indonesia, New Zealand,
  Philippines, Fiji — gets a centroid in the ocean. `LABEL_X`/`LABEL_Y` are
  hand-placed on the main landmass and present for all 177 admin-0 features.
  Use them for labels; keep the centroid for precision placement (the
  country-precision record contract), which must not borrow a hand-placed
  label point.
- **rustls 0.23 needs an explicit crypto provider.** Cross-crate feature
  unification hides this: the desktop binary links `reqwest` (which enables
  `ring`), so the bug is invisible there and appears only in a standalone
  example or test. Install the provider in the crate that needs it.
- **`reqwest` has no `json` feature here** (lean rustls pin) — use `.text()`
  plus `serde_json::from_str`.
- **Bot tokens cannot read a third-party public Telegram channel** without
  that channel's own admin adding the bot. MTProto with a dedicated account
  is the only mechanism that reads channels this project does not own.
- **Feature stubs**: every optional live source gets a tiny cfg module
  (`make() -> Option<Source>`) in both `ingest/sources/` and
  `services/workers/src/main.rs`, so the select loops stay cfg-free.
- **docker-compose env overrides**: a hardcoded `KEY: "value"` cannot be
  shell-overridden; write `KEY: "${KEY:-default}"`.
- **cargo-deny**: internal workspace path deps need `publish = false` and
  `[bans] allow-wildcard-paths = true` together. Run the tool for real rather
  than guessing SPDX ids — `BSL-1.0`, `OFL-1.1`, `Ubuntu-font-1.0` and
  `CDLA-Permissive-2.0` have all been missed by guessing. `[graph] targets`
  must list all three shipped OSes or Linux-only advisories stay hidden.
- **Bluesky's keyless `searchPosts` is closed (2026-09-07).** Both public
  hosts (`api.bsky.app` and `public.api.bsky.app`) answer
  `app.bsky.feed.searchPosts` with an HTML `403 — Request forbidden by
  administrative rules` from `openresty`, while `getProfile` on the same
  hosts still returns `200` — a method-level policy rule, not an IP ban and
  not a User-Agent issue (a browser UA is also `403`). The media-search
  Bluesky leg was therefore removed rather than gated behind a login; a
  future keyless Bluesky media leg must first re-probe `searchPosts`.

### GDELT: what the A2 spike cost, so it is not re-paid

Measured 2026-08-19, evidence in `crates/source-gdelt/tests/data/spike-a2/`,
decision record in `docs/adr/0002-gdelt-gkg-over-geo.md`. Four traps, each of
which burned real time:

- **GEO 2.0 is a 404, and the documentation still describes it.** Every mode
  (`PointData`, `ADM1`, `Country`), both formats, both schemes, and the paths
  `api/v2/geo`, `api/v2/geo/geo`, `api/v2/geo/geo.php` and `api/v1/geo/geo`
  return Apache's stock 404 from `Server: GDELT Server`. It is not a UA, a
  `Referer`, a CDN, or our network — `tv/tv`, `doc/doc`, `summary/summary` and
  `context/context` all serve from the same host and prefix, and the 404
  reproduces from a second network. If you find yourself debugging a GEO
  request, stop: the endpoint is gone.
- **A DOC 429 tells you nothing about your request rate.** Eight requests
  spaced 20 s apart — four times more conservative than the documented
  one-per-five-seconds — returned six 429s and two 200s, interleaved. A cold
  request after eleven hours idle also 429'd. The 429 body is *plain text*
  (not JSON) and always recites the 5 s limit regardless of what you actually
  did. Treat DOC throughput as server-controlled: back off, record which
  windows landed, and never cost a backfill as "N requests x 5 s".
  `curl --retry --retry-all-errors` does **not** retry a 429. The 429 carries
  no `Retry-After`, and the limit is per IP: parallel agents, the Media
  page's DOC lookups (serialized, one search at a time, but with no rate
  limiter of its own), and other tools on the same address all spend it, so
  the client-side 5 s limiter is necessary but not sufficient. Inside the
  desktop there is no contention to fix: the ingest worker makes one DOC call
  per 15-minute cycle, and the first request of a fresh process is refused
  as often as any other. A shared in-app limiter would not raise yield.
- **reqwest's `connect_timeout` includes the TLS handshake, and DOC's TLS is
  slow.** The handshake to `api.gdeltproject.org` measured 8.5-9.8 s
  (2026-12-19, also with revocation checks off; GCS took 0.27 s). With a
  10 s connect budget, requests that curl completed failed in the app as
  `client error (Connect): operation timed out`. Shedding also shows up as
  dropped SYNs (a TCP connect timeout), not only as 429s. The GDELT and Media
  clients now allow 20 s to connect. The status line used to cut the error
  at the URL and lose this cause chain; `compact_error` now keeps it.
- **DOC silently truncates a window and leaks past its end.** `DEFAULT_QUERY`
  over a one-hour window at `maxrecords=250` returned 250 articles that all
  shared one 15-minute `seendate` — and that slot was *outside* the requested
  window. There is no truncation flag in the response. Always inspect
  `seendate` before believing a window is covered.
- **DOC explicit historical windows do work**, 60 days and 2 years back. The
  7-day ceiling is on the relative `TIMESPAN` parameter, not on explicit
  `startdatetime`/`enddatetime`. Earlier notes claiming otherwise were wrong.

GKG 2.1 by contrast is a static-file dataset on Google Cloud Storage: immutable
15-minute files, ETag = object MD5, byte-identical re-downloads, addressable
back to 2015-02-18. When a choice exists, prefer the file server over
`api.gdeltproject.org`.

One field-layout trap for whoever writes the parser: the GKG column order is
idx7 `V1THEMES`, idx8 `V2ENHANCEDTHEMES`, idx9 `V1LOCATIONS`,
idx10 `V2ENHANCEDLOCATIONS` — themes come *before* locations, and the V1/V2
pairs interleave rather than grouping. Location type codes are
1 COUNTRY, 2 USSTATE, 3 USCITY, 4 WORLDCITY, 5 WORLDSTATE; 4 and 5 are not in
the order you would guess. Every type carries lat/lon, including COUNTRY,
where the coordinate is a centroid and must not become a point.

**A GKG row has 27 columns, and `V2EXTRASXML` is the last (idx26).** The
parser shipped reading the page title from idx23 (`V2.1ALLNAMES`) and
demanding only 24 columns, so every live GKG record had no headline. Its unit
tests passed throughout because they built 24-column rows from the same wrong
constants. `gkg::tests::column_map_matches_the_live_capture` now checks the
map against the committed live capture; check any new column index the same
way, never against a fixture made from the constant under test. `V1.5TONE` is
idx15.

**GKG theme tagging is document-level keyword matching, so one theme proves
little.** On a live window, `KILL` alone admitted obituaries and car crashes,
`ARMEDCONFLICT` + `REBELLION` a story about the Red Cross headquarters
building, `HEALTH_PANDEMIC` + `WB_2165_HEALTH_EMERGENCIES` budget stories that
mention COVID in passing, and `NATURAL_DISASTER_CHILL` a supermarket credit
card. `TAX_TERROR_GROUP_*` tags political parties (BJP, PRI). What helps is
recurrence (an allowlisted theme listed at two or more offsets in
`V2ENHANCEDTHEMES`) and tone ≤ −1: together they cut the allowlisted 449 of
1,184 articles to 188. To retune `gkg_themes`, pull one live window
(`lastupdate.txt` names it; fetch from `storage.googleapis.com`) and read the
titles that pass on a single theme. GDELT's full theme list with counts is
`https://data.gdeltproject.org/api/v2/guides/LOOKUP-GKGTHEMES.TXT`; check a
theme name there before adding it.

### Live-run timing facts

Established by real runs, not predicted: Telegram's first sweep fires
immediately at startup and drains rollups on the first cycle. Bluesky needs
its full first window before its first drain. Launch from the workspace root
— `LES_TELEGRAM_SESSION_FILE` is a relative path.

### grammers sleeps inline and never caches a username

Two defaults in `grammers-client` 0.10, read from its sources: `Client::new`
installs `AutoSleep { threshold: 60 s }`, which sleeps through any
`FLOOD_WAIT` up to a minute inside the awaiting call — on the desktop, the
ingest thread every feed shares — and `resolve_username` sends
`contacts.ResolveUsername` every time, with no cache. Resolving the whole
allowlist each sweep is what draws the flood waits in the first place. So
`live.rs` builds the client with a 5 s threshold, `PeerCache` keeps resolved
addresses for the session, and `PER_CHANNEL_DEADLINE` bounds each channel's
read; the first timeout ends the sweep, since with flood waits failing fast it
almost always means the connection is stalled and every later channel would
time out too. Do not drop back to the default retry policy, and do not put the timeout around
the whole `fetch` instead: cancelling mid-channel loses `ChannelSweep::finish`
and the next cycle counts the same messages again.

Since grammers 0.12 the retry policy lives on the sender pool, not the client:
`SenderPool::with_configuration(.., ConnectionParams { retry_policy, .. })`.
`SenderPool::new` still installs the 60 s `AutoSleep`, so that call, not
`Client::new`, is the one never to use in `live.rs`. 0.12's `AutoSleep` also
gained `tries`; `1` matches 0.10, which retried only on the first failure.
Message dates are `jiff::Timestamp` in 0.12 and are converted to `chrono` at
the seam. Two quieter 0.12 changes:
- `PeerInfo::extend_info` now lets the incoming value win (0.10 kept the
  cached one), so `FileSession` follows the newest access hash.
- 0.12 speaks API layer 233. A post there can carry its text only as a
  `rich_message`, and then `text()` is empty. `sweep_history` logs a
  per-channel `rich_only` count. If live runs show it is non-zero, flatten
  the page blocks before folding.

### Bluesky's off switch is the socket, not the drain

The other five sources are gated by simply not making a request. Bluesky is a
socket, so for a long time "off" meant something weaker: the Jetstream
connection had no teardown path, the accumulator kept filling whether or not
the source was enabled, and the cadence arm had to keep running purely to
drain and discard — otherwise the accumulator grew without bound. The only
thing standing between a switched-off source and stored data was a caller
remembering to throw each drain away.

`start_stream`/`stop_stream` make the socket the switch. Three details are
load-bearing and easy to lose:

- **`stop_stream` awaits the task's join handle**, so "stopped" means the
  socket has been dropped rather than "a stop was requested". The test asserts
  the mock *server* observes the connection close; the server noticing still
  needs its own task to be scheduled, so the test waits for that rather than
  asserting instantly.
- **The reconnect sleep is cancellable.** At the top of the backoff it is a
  five-minute sleep, and a source switched off in Settings must not stay
  connected until it expires. Both the read loop and the sleep watch the same
  `tokio::sync::watch` channel.
- **No WebSocket Close frame is sent** — writing one needs `futures-util`'s
  sink half, which this crate does not otherwise compile. Dropping the socket
  is a case the server already handles; it is what a lost network looks like.

`start_stream` is idempotent because re-asserting "on" must not open a second
socket counting the same firehose into the same accumulator, which would
double every number the source publishes.

### Correction to the chatter backlog: Burmese topic tokens will not work

An older backlog item proposed adding Burmese equivalents to `chatter`'s
topic tokens so a Burmese-language channel registers signal. **That cannot
work as written.** `chatter` matches whitespace-split word windows, and
written Burmese is not whitespace-word-segmented — spaces fall at phrase
boundaries. Measured on a real public channel preview (aggregate statistics
only, never message text): a mean of **12.1 Myanmar codepoints per
whitespace token**, max 33, where a Burmese word is typically 2–6. Those
tokens are whole phrases.

The real task is a segmentation strategy — syllable-level matching, or
substring matching restricted to Burmese script runs — not a keyword-list
addition. The same applies to Thai, Khmer, Lao, Japanese, and Chinese.

**Resolved.** `chatter::script` now takes the second option: maximal runs of
one script class, substring matching inside a run, plus a cluster-boundary
check so a keyword cannot match as a fragment of a longer cluster (ရေ inside
ရေး, a subjoined ဒ inside ဆန္ဒ). Syllable segmentation was rejected on the
way — for a keyword rule set it matches the same sequences at more cost. It
needs no dependency, no dictionary, and no model file; the cluster rules are
per-script codepoint ranges in `script.rs`. Native-script *place* tokens had
to ship in the same change: the bundled gazetteer is Latin-only, and a post
needs a place as well as a topic, so Burmese topic tokens alone would still
have counted nothing. See [DATA_MODEL.md](DATA_MODEL.md) for the false-hit
bound and the coverage this deliberately leaves out.

### Scoping an MTProto mock for `source-telegram`

**This mock was not built**, and nothing here is pending work — the
orchestration is covered instead through the `ChannelReader` seam
(see [ROADMAP.md](ROADMAP.md)). What follows is kept so that decision can be
revisited without re-deriving it.

Established by reading the vendored `grammers-*` 0.10 sources, so the next
person does not re-derive it. Four facts decide the shape of any mock:

1. **The DH handshake can be skipped entirely.**
   `SenderPool::connect_sender` (`grammers-mtsender-0.10.0/src/sender_pool.rs`,
   the `if let Some(auth_key) = dc_option.auth_key` branch) calls
   `connect_with_auth` when the session already carries a key, and only falls
   back to `connect` + `generate_auth_key` when it does not. A test can write
   a `FileSession` whose home `DcOption` has any 256-byte `auth_key` and a
   `127.0.0.1:<port>` `ipv4`, and the client will connect straight into the
   encrypted layer. No RSA, no factorization, no `authentication.rs`. This is
   the single fact that makes a mock feasible at all.
2. **The transport is free.** `connect_sender` hardcodes `transport::Full` —
   not negotiated, not obfuscated. `Full` is public, `Transport::pack`/
   `unpack` are public trait methods, and one instance tracks each direction's
   sequence number separately, so a server can reuse it as-is for framing.
3. **`grammers-crypto` cannot be reused for the server side.**
   `encrypt_data_v2` hardcodes `Side::Client` and `decrypt_data_v2` hardcodes
   `Side::Server`; `Side` itself is private. A server needs exactly the
   inverse pair (decrypt with `x = 0`, encrypt with `x = 8`), so both public
   functions are the wrong direction. `aes::ige_encrypt`/`ige_decrypt` *are*
   public, so what has to be written is only the `msg_key`/KDF half — SHA-256
   over `auth_key[88 + x .. 120 + x]` — around 40 lines. Budget debugging time
   for it anyway: a wrong `x` produces garbage plaintext and a client-side
   error that names neither.
4. **The message layer has to be hand-rolled, but the TL bodies do not.**
   `mtp::Encrypted` is client-only, so salt/session-id/`msg_id`/`seq_no`
   framing and `rpc_result` are the mock's job, and it must *parse*
   `msg_container` and `gzip_packed` because the client batches and compresses.
   It can be permissive in its own direction (never ack, never compress, never
   send `bad_msg_notification`). Above that, `grammers-tl-types` is already in
   the tree and its `Serializable`/`Deserializable` work both ways, so no
   request or response body needs hand-encoding.

The call surface both Telegram paths actually need is small and closed:
`InvokeWithLayer{InitConnection{help.GetConfig}}` on connect, `updates.GetState`
(what `Client::is_authorized` invokes), `contacts.ResolveUsername`,
`channels.GetChannels`/`users.GetUsers` for peer refs, `messages.GetHistory`
for the ingest sweep, and `messages.Search` for the media leg.

## Migrating a DuckDB table that needs a NOT NULL column

Two things about DuckDB cost time during the signal-family migration and will
cost it again:

- **DuckDB cannot add a NOT NULL column to a table that already has rows.**
  `ALTER TABLE ... ADD COLUMN ... NOT NULL` fails regardless of a DEFAULT.
  The working pattern is a **shadow table**: create `events_v4`, backfill it
  with a `SELECT` that computes the new columns, drop the original, rename.
  `migrations/0004_signal_families.sql` is the reference. Assert in a test
  that the shadow table is gone afterwards — a leftover `events_v4` beside
  `events` is silent and survives every later migration.
- **A migration must not do a full rescore inline.** Rebuilding derived rows
  costs seconds on a real store and happens while the UI is waiting to open.
  Set a durable flag (`storage_meta.derived_rebuild_required`) and let `open`
  do the rebuild before serving the first query, then clear it. Test the
  clearing explicitly: a marker left set makes *every* subsequent launch
  rescore the world, and nothing about that failure looks like a bug — the
  app is merely always slow to start.

Also, a test-placement trap specific to this repo: `duckdb` is a **normal**
dependency of `crates/storage`, not a dev-dependency, so integration tests in
`crates/storage/tests/` cannot name `duckdb::Connection`. Any migration test
that needs to hand-build an old-schema database must be a unit test
inside a `crates/storage/src` module (shared helpers are in
`crates/storage/src/test_support.rs`). Those tests rely on a second property
worth knowing: `Drop for StorageHandle` sends `Cmd::Shutdown` and joins the
actor thread, so after the handle is dropped the file can be reopened as a
raw `Connection` to inspect what the migration actually left on disk.

## GIBS slippy-tile basemap facts

The tile worker (docs/BASEMAP.md Phase 2) was wired against the live NASA
GIBS endpoint, and several things that looked right in prose were wrong in
practice — each cost a 400 and a re-probe:

- **Layer/matrix-set support is per-layer and surprising.** The BlueMarble
  basemaps serve only `500m`; `250m` returns `400` with `TILEMATRIXSET is
  invalid for LAYER` (read the XML body of a GIBS 400 — it names the
  offending parameter). The finest **static, undated** shaded relief is
  `ASTER_GDEM_Color_Shaded_Relief` at `31.25m` (max level 11, `image/jpeg`
  only) — the GDEM layers reject every other matrix set and reject `png`.
  `250m` is reserved for dated true-colour layers, which the honesty rule
  rules out, so `31.25m` is the best detail an undated basemap can have.
- **The matrix-set name in the URL is `31.25m`, not `EPSG4326_31_25m` or any
  other spelling.** The REST form is
  `…/wmts/epsg4326/best/{Layer}/default/default/31.25m/{z}/{row}/{col}.jpg`
  — note **row before column**, the one ordering mistake that draws the world
  mirrored. A unit test pins the URL string.
- **The EPSG:4326 matrix geometry is 512 px tiles, level 0 = 2×1 (180°
  tiles), halving per level.** Level 0 is 0.3515625°/px — not the 0.5625°/px
  that a draft of BASEMAP.md recorded — and `31.25m` tops out at level 11,
  verified by probing tile rows/cols until GIBS returned 400 for the level
  past the end. The renderer's `TileMatrixSet` is parameterized by these
  numbers and unit-tested against them. Getting the answer straight means
  fetching the GetCapabilities XML (it is gzip; decompress it) and reading
  each layer's `<TileMatrixSet>` and `<Format>` — guessing layer identifiers
  from memory is how the earlier `BlueMarble_ShadedRelief_Bathymetry` on
  `500m` was reached, and that guess was half-wrong.

## Profiling the store, and what the retention ceiling actually was

The M8 profiling pass measured four candidate ceilings at 10x the current
data volume (1,000,000 events, ~58,000 buckets, 1,500 res-3 cells). Only one
of them was real:

| axis | at 1M events | verdict |
|---|---|---|
| storage size | 118 MiB | not the ceiling |
| memory | 1.68 GiB peak RSS, harness copy included | not the ceiling |
| frame time | heatmap 12.5 ms at 12k cells; markers 3.2 ms at the 100k point cap | not the ceiling |
| **query time** | **quiet cadence tick 3.2 s** | **the ceiling** |

The cost was one line: the ingest path rescored the **entire** retained
events table on every tick, so a tick's cost was a function of retention
rather than of what arrived. Phase attribution at 1M rows: dedup scan 0.10 s,
event read-back 1.03 s (0.70 s fetch, 0.42 s JSON), `score_buckets` 0.37 s,
`region_buckets` rewrite 0.14-1.55 s. Note that JSON was only ~38% of the
read-back — dropping serde would have been a non-fix, and measuring the
phases is what showed that before any code was written.

Things that cost time here and will again:

- **`BaselineIndex` holds two store-wide facts that any bounded read must
  reproduce**: `first_day` clips every trailing median, and `cells()` decides
  which cells get a persisted baseline row. A "just read the recent slice"
  rescore is silently wrong on both — old cells lose their baseline rows, and
  every trailing window re-clips against the wrong first day. The fix is a
  tail leg in the read (oldest surviving event per cell) rather than a change
  in `analytics`. `storage::tests::bounded_rescore_matches_a_full_rebuild`
  exists to keep that honest.
- **Retention and ingest cost are coupled through pruning.** Pruning moves
  the first data day, which forces a full rescore. With a raw cutoff the
  store prunes on *every* tick and therefore rescores fully on every tick;
  day-flooring the cutoff makes it once a day. If retention semantics are
  ever tightened back to an exact instant, that cost comes straight back.
- **Close the DuckDB connection before sizing the database file.** With the
  connection open, the `.duckdb` file can read as 12 KiB while a `.duckdb.wal`
  beside it holds ten megabytes. Sizing the wrong file makes storage look
  free.
- **The fixture generator produces ~315 events/day**; the online planning
  figure is ~100k/day, over 300x more. A perf claim sized only on fixtures is
  not a claim about the live desktop. That is why the profiling harness has a
  second, synthesized axis, and why the fixture axis exists at all — it is
  the real ingest path, and the synthesized one is the real volume.
- Profile in `--release`. Debug timings for DuckDB and H3 work are noise.
- Peak memory on Windows: `Start-Process -PassThru` does not hand back a
  usable peak working set. Poll `WorkingSet64` on a
  `System.Diagnostics.Process` until `HasExited` instead.
- egui 0.36 has `Context::run_ui`, not `Context::run`, for driving frames
  from a test harness.

## Verification discipline

These rules exist because each one caught a wrong answer that a cheaper
method had produced confidently.

- **Verify live APIs directly, not through a summarizing tool.** One
  `curl`/`Invoke-RestMethod`/`ClientWebSocket` call returns the exact shape
  in a few lines; a fetch-and-summarize tool costs more and paraphrases.
  IODA, Bluesky, and Telegram's channel research were all pinned down this
  way. A plain `curl` cannot check a WebSocket, but .NET's `ClientWebSocket`
  from PowerShell can in about fifteen lines — that captured Jetstream's real
  message schema before any Rust was written.
- **Read the exact pinned version's source, not a repo's HEAD.**
  `grammers-client`'s `master` had already migrated an API that the resolved
  crates.io release had not; reading `master` gave an answer the compiler
  immediately rejected. The installed source under
  `~/.cargo/registry/src/index.crates.io-*/<crate>-<exact-version>/` is
  authoritative.
- **A GitHub mirror can be archived while the real repo lives elsewhere.**
  `github.com/Lonami/grammers` is archived; the live repo is on Codeberg. Do
  not conclude "unmaintained" from one mirror's flag.
- **A provider's own docs page can be a JS shell** that a fetch tool reads as
  empty. Find the server-side implementation repo and read the real
  controller source instead — that is how IODA's endpoint was pinned down.
- **Verify against a running service, not by reading code.** The API
  integration suite spawns the real compiled binary over real TCP for exactly
  this reason.
- **Do not stop at "it compiles" for UI work.** egui code can compile and
  render nothing. The `verify` and `run` skills exist for this.



## Offloading to a second model

Both `gemini` and `codex` CLIs are installed and authenticated on the
development machine, and are the deterministic substitute for a browser this
harness does not have.

- **`gemini`** needs `--skip-trust` (or `GEMINI_CLI_TRUST_WORKSPACE=true`)
  for any headless `-p` call in this repo. Its `429 RESOURCE_EXHAUSTED` wall
  lives in the **web-search tool path**, not the model: invoke it as
  `gemini --skip-trust -m gemini-2.5-flash -p "<prompt>"` with an explicit
  "do not use any tools or web search" instruction and it answers cleanly.
  Keep `WebSearch`/`WebFetch` as the fallback; they have caught things a
  secondhand description missed.
- **`codex`** works well on a bounded, fully specified coding task — it wrote
  `source-telegram`'s seven-test suite following the repo's conventions.
  Launch it from Bash, not PowerShell (PowerShell word-splits a multi-line
  prompt and codex dies with `unexpected argument`); write the prompt to a
  file and pass `"$(cat file)"`. Its stdout stays empty while it thinks —
  check `git diff --stat` for progress, and note an idle `node` process at
  ~0.1s CPU is waiting on the model API, not wedged. Tell it explicitly that
  another cargo process may hold the target-dir lock, or it may misread
  `Blocking waiting for file lock` as a hang.
- Neither is worth using for edits that turn on this codebase's core
  conventions — privacy rules, the precision contract, named-constant
  discipline, comment style. Conveying that context costs more than the edit
  saves. Use them for bounded, well-specified side work.
