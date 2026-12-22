# Development

## Prerequisites

- Rust is pinned by rust-toolchain.toml; rustup installs the selected toolchain.
- On Windows, install MSVC Build Tools. Bundled DuckDB compiles from source,
  so the first build is CPU- and memory-intensive.
- On Linux, install a C/C++ toolchain such as build-essential.
- The desktop is live-data-only. It needs network access to ingest records;
  committed fixtures are a headless regression harness and a service smoke
  fixture, not a desktop fallback.

## Run the desktop

Copy .env.example to .env if you need credentialed sources or Daily Events,
then run:

~~~sh
cargo run -p global-signal-desktop
~~~

The desktop enables GDELT Events and GKG, UCDP, city crime, Wikipedia, NOAA,
IODA, Telegram, the Daily Events Gemini path, on-demand media search, and the
Windows player path by default. GDELT DOC attention (`gdelt-doc-live`) and
Bluesky chatter (`bluesky-live`) are opt-in; add them with
`--features gdelt-doc-live,bluesky-live`. Credentials still control whether
UCDP, Telegram, and Gemini generation are available. GDELT, NOAA, IODA,
Bluesky, and the keyless GDELT media search leg need no credentials.

Live updates begin automatically. Set LES_ONLINE=0 or LES_ONLINE=false to
start with scheduled ingest polling paused; cached real data remains visible.
An explicit Media-page search is still user-directed and can run. The desktop
never loads synthetic fixtures.

### Windows launcher and icon

`scripts/install-shortcut.ps1` builds `--release` and creates "Live Earth
Signals" shortcuts on the Desktop and in the Start Menu (`-NoBuild` reuses the
existing exe, `-Uninstall` removes them). The shortcut's working directory is
the repository root, which is where the desktop reads `.env`, `.env.local`,
and `telegram.session`. The exe path comes from `cargo metadata`, so a custom
`CARGO_TARGET_DIR` is respected.

Release builds use the Windows GUI subsystem and have no console. When stdout
is absent, logging goes to `<data dir>/logs/desktop.log` and panics and
startup failures are logged there too. The file is appended to, so a second
launch never wipes the log of a copy that is still running; a launch that
finds it over 8 MB first renames it to `desktop.prev.log`. A `cargo run`
or redirected stdout keeps logging to stdout.

The icon is generated, not hand-drawn: `scripts/generate-icon.ps1` writes
`assets/icon/live-earth-signals.ico` (16–256 px) and the 256 px PNG that
`main.rs` embeds as the window icon. `apps/global-signal-desktop/build.rs`
converts the `.ico` into a `.res` file and passes it to the MSVC linker, so
no resource compiler or extra build dependency is needed; other targets skip
that step. Rebuild after regenerating the icon.

## Common commands

~~~sh
# Format, lint, and test the workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Live source/transport paths against local mock servers
cargo test -p source-acled --features live
cargo test -p source-ucdp --features live
cargo test -p source-crime --features live
cargo test -p source-wikipedia --features live
cargo test -p source-noaa --features live
cargo test -p source-ioda --features live
cargo test -p source-bluesky --features live
cargo test -p daily-digest --features live
cargo test -p media-search --features live

# Deterministic fixture maintenance
cargo run -p source-fixtures --bin generate-fixtures

# Dependency advisories and licenses
cargo deny check
~~~

These are the canonical quality gates; every change must keep them green.
Other documents link here rather than restating the list.

Feature-wiring changes also need no-default-features coverage:

~~~sh
cargo test -p global-signal-desktop -p workers --no-default-features --features "workers/acled-live,ucdp-live,crime-live,global-signal-desktop/wikipedia-live,noaa-live,ioda-live,bluesky-live,telegram-live,gkg-live,global-signal-desktop/gdelt-doc-live,global-signal-desktop/gemini-live,global-signal-desktop/media-live,global-signal-desktop/video-embed,global-signal-desktop/tiles-live"
~~~

CI tests each source feature by itself, the complete union, and the
desktop-only gemini-live, media-live, video-embed, and tiles-live features.
The exact per-feature matrix and mock suites live in .github/workflows/ci.yml.

`cargo check` and `cargo clippy` do not link. After a dependency or linking
change, build the real desktop binary — see
[ENGINEERING_NOTES.md](ENGINEERING_NOTES.md#build-and-linking).

CI also runs the `analytics` criterion benches as a compile-and-smoke gate,
not a performance gate — there is no stable perf baseline or GPU on the
runner, so it fails only if the bench harness stops compiling or a bench
panics, never on timing:

~~~sh
cargo bench -p analytics -- --quick
~~~

`crates/analytics/Cargo.toml` sets `[lib] bench = false` so this
package-level form works; running `--bench scoring` directly hits the lib's
own empty libtest bench target first, which rejects criterion's `--quick`
flag.

### Helper scripts

Windows PowerShell helpers in `scripts/`; run each with
`powershell -ExecutionPolicy Bypass -File scripts/<name>.ps1`.

- `file-size.ps1` (gate step `size`, also a CI step) fails when a `.rs`
  file's non-test code, the lines above its first top-level `#[cfg(test)]`,
  exceeds 1,200 lines. `-Report` lists every file. `file-size-allow.txt` can
  hold a `<path> <max>` ceiling for a file that cannot be split yet. It is
  empty, and an entry may only go down.
- `gates.ps1` runs the gates above with a compact PASS/FAIL table; `-Quick`
  is size/fmt/clippy/test, `-Only a,b` picks steps, `-Matrix` adds the
  no-default-features union, `-Strict` runs each source suite on its own as
  CI does, and `-List` prints the commands. Tests run through cargo-nextest
  when it is installed, and cargo-deny overlaps the builds. Full logs go to
  `target/gates/<step>.log`; the exit code is the number of failed steps.
  Each step's latest result is merged into `target/gates/summary.json` with
  the UTC time it ran (`At`) and the tree it ran on (`Head`: short HEAD,
  `+dirty` with uncommitted changes, plus a `Tree` fingerprint of them).
- `install-build-tools.ps1` installs prebuilt `sccache` and `cargo-nextest`
  from their GitHub releases after checking each published SHA-256;
  `-Configure` also writes a user-level `~/.cargo/config.toml` (sccache as the
  rustc wrapper, no debug info for dependencies). With both, a full
  `gates.ps1 -Matrix` run dropped from about 35 minutes to about 8.
- `status.ps1` prints a one-screen status: working tree, last gate run,
  signing, open PRs/issues, and the last CI run. The gate line counts each
  step once, gives the oldest result's age, and names steps whose result
  came from a different tree than the current one, e.g.
  `gates 6/6 passed, oldest 3d ago; matrix stale (957d4ff+dirty:1a2b3c4, 3d ago)`
  (a dirty tree is labelled with its short fingerprint). Each gh list prints
  `none` when empty and `gh unavailable` when gh fails.
- `smoke.ps1` is a bounded live run: it builds the debug desktop (skip with
  `-NoBuild`), runs it for `-Minutes` (1-3, default 2) against a throwaway
  `LES_DATA_DIR` in `-OutDir` (default `target/smoke/<UTC timestamp>`, which
  also holds build, stdout and stderr logs), closes the window gracefully at
  the deadline and force-stops only if it has not exited 15 s later, prints
  `shutdown: clean|forced|crashed(<code>)`, and then runs `live-report.ps1`
  into `report.md`. Keys come from the environment and the repo's `.env`
  files, not from keys saved in the real data dir. The exit code is
  live-report's failed-source count plus 100 for an early exit or forced stop,
  or 200 when the build or setup fails.
- `watch-runs.ps1 [-RunId <id,id>] [-Detach]` waits for GitHub Actions
  runs (default: every one still queued or running) with `gh run watch`,
  then shows a Windows toast and writes `target/watch/last.txt`. `-Detach`
  runs it hidden in the background, so nothing (and no agent) has to wait.
- `live-report.ps1 -Log <stdout log> [-Out report.md]` summarizes a
  `RUST_LOG=info` desktop log per source; its exit code is the number of
  init-failed or failed sources.
- `cleanup.ps1` removes clean, merged `.claude/worktrees` worktrees and merged
  local branches that no remaining worktree has checked out. A worktree still
  at main's tip (no commits yet, usually fresh and in use) is kept unless
  `-IncludeEmpty` is given. `-Remote` also deletes `origin/dependabot/*`
  branches with no open PR, and skips that step entirely if the fetch or
  `gh pr list` fails. `-DryRun` runs nothing that changes state (no prune,
  fetch, remove, or delete). The exit code is the number of failed commands.
- `setup-signing.ps1` configures SSH commit signing for this repository;
  `-Register` adds the key to GitHub through `gh`.
- `release.ps1 -Version x.y.z -Title "..."` bumps the version, closes the
  CHANGELOG Unreleased section, runs the quick gates, and makes a signed
  commit and tag. It never pushes. `-DryRun` prints the planned version line,
  CHANGELOG heading and footer links and changes nothing; a failure after the
  first file write prints the restore command.
- `generate-icon.ps1` and `install-shortcut.ps1` are described under
  [Windows launcher and icon](#windows-launcher-and-icon).

### Build queue

When several agent sessions (or worktrees) work at once, none of them runs
cargo directly. Each submits a job, and one serial builder runs the jobs one
at a time at BelowNormal priority on a shared target dir, so dependencies
compile once and builds never compete for the CPU.

~~~powershell
powershell -ExecutionPolicy Bypass -File scripts/build-submit.ps1 -Kind check -Wait
powershell -ExecutionPolicy Bypass -File scripts/build-queue.ps1 -Status
~~~

- Kinds: `check` (`cargo check --workspace --all-targets`), `build`
  (release desktop build; the exe is copied to `<worktree>\target\les-out\`),
  `quick` (`gates.ps1 -Quick`) and `matrix` (`gates.ps1 -Matrix`), each run in
  the submitting worktree. `-Package`/`-Features` narrow `check`/`build`.
- `build-submit.ps1` starts the builder (`build-queue.ps1 -Serve -Detach`)
  if it is not running. `-Wait` prints the result and log tail and exits with
  the job's exit code (124 on `-TimeoutMinutes`, default 60).
- The queue lives in the main checkout's `target\queue\` (`pending`,
  `running`, `done`, `logs\<id>.log`, `server.log`), found from any worktree
  through `git rev-parse --git-common-dir`. The shared target is
  `target\shared\`; `CARGO_BUILD_JOBS` is 8 (`-Jobs`).
- A newer pending job of the same kind for the same worktree supersedes an
  older one. When the job's worktree differs from the previous job's, the
  builder first runs `cargo clean -p` for every workspace member (see
  ENGINEERING_NOTES on sharing a target dir); third-party deps stay built.
- Guards before each job: it waits (polling every 30 s, logged) while free
  RAM < 4 GB, commit charge > 85 % or the target's disk has < 60 GB free, and
  when `target\shared` passes 40 GB it deletes the `incremental` dirs, then
  `cargo clean`s the shared dir if still over. It exits after 20 idle minutes.
- `build-queue.ps1 -Serve -DryRun` logs each job's command lines without
  running them.
- A failed job's done record gets a one-line `headline` from
  `scripts/experimental/npu-summarize.py`, run after cargo exits and capped
  at 60 s. It tries exact regexes first (rustc errors, panics, failed tests) and otherwise
  asks a small local model on the NPU (`[npu] ...`, about 9 s); `-Wait`
  prints it before the tail. It is skipped when `target\npu\venv` is missing.
- Recreate that venv with `uv venv --python 3.12 target\npu\venv`, then
  `uv pip install --python target\npu\venv\Scripts\python.exe openvino-genai huggingface_hub`,
  then `target\npu\venv\Scripts\python.exe scripts\experimental\npu-setup.py`.

## Retention profiling harness

`apps/global-signal-desktop/tests/retention_profile.rs` is the two-axis
timing harness behind the M8 retention work. Like `chatter::observe_cost` it
is `#[ignore]`d — it is a measurement, not a gate, and CI never times it:

~~~sh
cargo test -p global-signal-desktop --release --test retention_profile -- --ignored --nocapture
~~~

Release mode is required; debug numbers are noise. It reports two axes:

- **fixture-generator day axis** — every `events_*.json` under `fixtures/`
  and `fixtures/generated/`, run through the real ingest path. Generate the
  multiples first, since only the 35-day file is committed:
  `cargo run --release -p source-fixtures --bin generate_fixtures -- --out <dir>/events_350d.json --days 350`.
- **online-rate axis** — synthesized events at a realistic online volume
  spread over ~1,500 res-3 cells, which the fixture generator's 23 fixed
  spots cannot exercise.

| Variable | Purpose |
|---|---|
| LES_PROFILE_FIXTURES | Directory of `events_*.json` for the fixture axis. Defaults to `fixtures/`. |
| LES_PROFILE_DAYS | Comma-separated day counts for the online axis. Default `1,2,4,10`. |
| LES_PROFILE_PER_DAY | Events per day for the online axis. Default `100000`. |

The `empty` column is the one to watch when changing ingest: it is a tick
that brings nothing new, so whatever it costs is paid on every cadence tick
regardless of batch size.

## Desktop environment variables

The desktop loads .env during startup, then .env.local as a supplemental
override layer (it only fills variables .env left unset). Process environment
variables take precedence over both; credentials and session files must never
be committed.

Keys saved from Settings → Set up keys go to `credentials.env` in the app's
data directory and load last, so they only fill variables that the process
environment, .env, and .env.local left unset. That file is outside the
repository, is written by the app, and is shown only as set/not set.

| Variable | Purpose |
|---|---|
| RUST_LOG | Tracing filter, for example global_signal_desktop=debug. |
| WGPU_BACKEND | Override the wgpu backend (dx12, vulkan, or gl) when a driver misbehaves. |
| LES_DATA_DIR | Override the desktop data directory. |
| LES_UI_SNAPSHOT_DIR | UI verification without the shared desktop (src/ui_snapshot.rs): the app polls this folder for a `request` script (`click X Y`, `move`, `scroll`, `key`, `wait N`, `snap NAME`) and writes `NAME.bmp` of its own frame. Works while the window is behind others (not minimized). Unset = inert. |
| LES_QUERY_BENCH | `1` runs a scripted interaction benchmark: filter toggles, slider drag, scrub, playback and top-mover clicks, driven through the panels' own entry points. It logs storage queries issued and run, settle time per interaction, and direct query timings under `les::bench`, then closes the window. `soak:N` logs query totals after N seconds of ordinary running. Point `LES_DATA_DIR` at a copy of a database. Unset = inert. |
| LES_ONLINE | Live updates default on; 0, false, or no starts with polling paused. |
| LES_RETENTION_DAYS | Events retention cap in days, enforced to the UTC day (a lower bound, see DATA_MODEL.md). 0 or unset keeps all retained records. |
| LES_DB_MEMORY_LIMIT_MB | DuckDB memory cap in whole megabytes; default 768, minimum 64 (anything else keeps the default). Past it DuckDB spills to `<db>.tmp` or fails that one query. DuckDB also runs on 4 threads, not one per core. The worker's store gets the same cap. |
| LES_GDELT_DOC_ENDPOINT / LES_GDELT_EVENTS_URL | Point scheduled GDELT ingest at a local/mock endpoint. They do not configure Media search. |
| LES_MEDIA_GDELT_ENDPOINT | Point the Media page's GDELT DOC lookup at a local/mock endpoint (development only; unset = the public DOC API). Separate from the ingest overrides on purpose. |
| ACLED_EMAIL / ACLED_PASSWORD | Worker only (`workers/acled-live`): authorized myACLED OAuth credentials. The desktop ignores them. |
| LES_ACLED_TOKEN_URL / LES_ACLED_ENDPOINT | Local/mock ACLED OAuth or data endpoint. |
| LES_ACLED_WINDOW | Inclusive fixed window, YYYY-MM-DD\|YYYY-MM-DD, for date-restricted ACLED accounts. |
| UCDP_ACCESS_TOKEN | Free UCDP GED personal access token (by email request; 5,000 requests/day), sent as the `x-ucdp-access-token` header. |
| LES_UCDP_ENDPOINT | Local/mock UCDP GED endpoint base (everything before the version segment). |
| LES_WIKIPEDIA_ENDPOINT | Local/mock wiki base replacing en.wikipedia.org for the Portal:Current events raw-page request. Wikipedia is keyless. |
| SOCRATA_APP_TOKEN | Optional city-crime Socrata app token; raises the rate limit and is sent only as the `X-App-Token` header. |
| LES_CRIME_ENDPOINT_BASE | Test-only base URL replacing every city portal (mock-server suite). |
| LES_NOAA_ENDPOINT | Local/mock NOAA alerts endpoint. |
| LES_IODA_ENDPOINT | Local/mock IODA endpoint. IODA is keyless. |
| LES_BLUESKY_ENDPOINT | Pin scheduled Bluesky Jetstream ingest to a local/mock or chosen endpoint. It does not configure Media search. |
| LES_BLUESKY_WINDOW_SECS | Aggregate chatter window in seconds; default 300. Only completed windows are stored. |
| TELEGRAM_API_ID / TELEGRAM_API_HASH | MTProto app credentials for a dedicated account. The hash is used only by the interactive session setup tool. |
| LES_TELEGRAM_SESSION_FILE | Local JSON session generated by the Telegram login setup example. Treat it as a credential. |
| LES_TELEGRAM_CHANNEL_CATALOG | Optional path to a TOML classified channel catalog (`[[channel]]` rows with mandatory `id`, `handle`, `class`, `region`, `cadence_secs`). When set it replaces the compiled-in neutral allowlist for both ingest and Media search. A file that fails validation — a missing class/region, a malformed handle, a duplicate id/handle — is a startup error, never a partial load. See docs/adr/0001-ondemand-media-sources.md. |
| GEMINI_API_KEY | Enables explicit Daily Events generation. No request is made until the user clicks Generate digest. |
| LES_GEMINI_ENDPOINT | Local/mock Google Generative Language API endpoint override. |

Create a Telegram session once before enabling the source:

~~~sh
cargo run -p source-telegram --features live --example login_setup
~~~

## Media research and playback

The Media page is enabled by the media-live feature and makes no background
requests. A person selects a place, optional topic, and one of the bounded
time windows; the app then looks for public video through GDELT and, when a
session is configured, the Telegram allowlist. Results are held only in the current UI
session and are never written to DuckDB, logs, or a cache.

The Windows-only video-embed feature uses WebView2 through wry to render a
provider's published embed page in the app. Linux/macOS and builds without the
feature retain the result list and browser fallback but report honestly that
they cannot embed playback. Do not extract stream URLs from a watch page.

## Local data

- Analytics records and the Daily Events cache are stored in the per-user data
  directory, for example
  %LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data on Windows, or
  LES_DATA_DIR when set. Console-less launches write `logs/desktop.log` there.
- The storage actor owns the DuckDB connection. The settings database is a
  separate local SQLite file.
- On startup, the desktop removes legacy fixture rows and rebuilds derived
  aggregates before rendering live data.
- **A database written before the signal-family migration is upgraded in
  place on first open.** Migration `0004_signal_families` reclassifies every
  stored record, so the first launch after it rebuilds all derived rows and
  drops any cached Daily Events prose, which then has to be regenerated. That
  is a one-time cost per database and is expected, not a fault. There is no
  downgrade path: an older build will not read a v4 store.

### Spike evidence fixtures

`crates/source-gdelt/tests/data/spike-a2/` holds raw upstream captures backing
the A2 finding in [ADR-0002](adr/0002-gdelt-gkg-over-geo.md). They are **evidence,
not test inputs**: no test reads them, nothing in the workspace depends on
them, and they are deliberately unmodified — response headers, tab delimiters
and all. Do not reformat them, and do not delete them as unused; their whole
value is being byte-for-byte what the service returned on 2026-08-19. That
directory's `README.md` carries per-file provenance and checksums.

## Services

The service stack is implemented and runs separately from the desktop:

~~~sh
docker compose up
~~~

Compose starts a worker that owns its DuckDB database and publishes Parquet
snapshots, then an API on http://localhost:8080 that reads only those
snapshots. The API also serves a phone-friendly list dashboard at `/`
(`services/api/src/dashboard.html`, compiled into the binary, so you need to
rebuild the API after editing it); README.md explains how to open it on the
LAN. The Compose worker starts with fixture data and GDELT (set
LES_SEED_FIXTURES=0 to skip the fixture base); the optional worker source
features are opt-in at build time. For a no-network smoke run, set
LES_ONLINE=0 in the shell before invoking Compose.

### Worker environment variables

The worker reads the desktop's shared knobs (LES_ONLINE, LES_RETENTION_DAYS,
and each source's endpoint/credential variables) plus these of its own.

| Variable | Purpose |
|---|---|
| LES_WORKER_DATA_DIR | The worker's own DuckDB directory. Never point it at the desktop's data directory or mount it into the api container. |
| LES_PUBLISH_DIR | Snapshot publish root. Workers and api must agree on it; api mounts it read-only. |
| LES_PUBLISH_KEEP_LAST | Versioned snapshots retained under the publish root; default 3. 0 keeps every version. |
| LES_SEED_FIXTURES | Seed the offline fixture base at startup. Default on; 0, false, or no starts a live-only worker whose store and snapshots hold nothing but what it ingested. |
| LES_GKG_BACKFILL_START | RFC3339 timestamp: run one bounded GKG backfill pass from here to now at startup. Off by default. Requires `gkg-live`. |
| LES_GKG_BACKFILL_MAX | Windows fetched per backfill pass; default 96 (one day of 15-minute files). The pass is restartable — coverage is recorded per window as it lands. |

With LES_SEED_FIXTURES off, the startup fixture ingest and the first snapshot
publish are skipped together — publishing there would pin LATEST to an empty
snapshot, whereas no LATEST at all is the NoSnapshot error the API already
answers with. The fixtures directory is then never resolved, so a worker told
not to seed no longer refuses to start when no fixtures/ directory exists.

LES_ONLINE=0 together with LES_SEED_FIXTURES=0 is rejected at startup: that
worker would ingest nothing and publish nothing for as long as it ran. Enable
one of the two.

The worker binary does not load .env itself. For a manual service run, supply
credentials and feature flags through the process/container environment; set
LES_PUBLISH_DIR to the same directory for workers and api, and mount it
read-only in api. The API also honors LES_API_BIND and, for a private
authorized deployment only, LES_API_ALLOW_ACLED=1. Read
[API.md](API.md) before enabling the latter.

## Dependency and build policy

- Shared dependency versions are pinned once in the workspace Cargo.toml.
  Member crates use workspace dependencies.
- eframe/egui and wgpu move in lockstep. eframe 0.36 uses wgpu 30; do not
  bump wgpu independently.
- reqwest uses rustls, and the GDELT ZIP path uses the pure-Rust miniz_oxide
  backend, keeping CI free of OpenSSL and system zlib requirements.
- The development profile optimizes dependencies to keep map rendering and
  geospatial math responsive while workspace crates retain fast incremental
  builds. If cold builds are painful, use sccache through RUSTC_WRAPPER.
- Dependabot is off (no `.github/dependabot.yml`); dependencies are updated
  deliberately, when a change needs it or `cargo deny` flags an advisory.
  An egui/eframe bump must keep wgpu on the major eframe rides (the
  `Cargo.toml` comment and CLAUDE.md name it; bump them together, never wgpu
  alone) and needs a real desktop build plus a live run, because clippy
  accepts a renderer that draws nothing (see
  [ENGINEERING_NOTES.md](ENGINEERING_NOTES.md#build-and-linking)).
