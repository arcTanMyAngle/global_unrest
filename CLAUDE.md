# Live Earth Signals engineering guide

Working guide for contributors and coding agents. Read README.md for
onboarding, docs/ARCHITECTURE.md for topology, and docs/SAFETY_AND_PRIVACY.md
before changing a data boundary.

## Current state

v1.0.0 is released; milestone status, open items, and post-1.0 work are in
docs/ROADMAP.md. The desktop is live-data-only (fixtures are tests and worker
smoke input); ACLED is worker/API-only. Daily Events and Media are pages.

## Non-negotiable product rules

1. Keep media attention, discrete events, official alerts, aggregate chatter,
   generated prose, and transient media research separate. Never present a
   combined result as truth.
2. Do not add person-level tracking, search, profiling, or covert location
   features. Preserve the aggregate-before-storage chatter boundary.
3. Do not fabricate precision. Only city/exact records render as points;
   country/admin records shade regions.
4. Store metadata rather than article bodies. Never store ACLED notes.
5. Keep credentials in the environment or local gitignored files. Never log
   keys, sessions, or raw secret-bearing requests.
6. Daily Events must remain opt-in, bounded, labelled, and two-sectioned.
   ACLED and Bluesky/Telegram row-level data must stay out of its third-party
   request path.
7. The Media exception is narrow: an explicit place-scoped, time-bounded
   video query may temporarily show a public URL, bounded label, and
   outlet/handle/channel attribution. It must not poll, bulk collect, follow
   accounts, expose Telegram senders, persist results, feed chatter rollups,
   or extract media streams from watch pages.
8. Do not make the API public over ACLED-bearing worker aggregates. The API
   excludes ACLED event rows by default, but aggregates require worker-side
   policy too.

## Quality gates

Run `scripts/gates.ps1` after implementation changes; `-Matrix` adds the
no-default-features union that feature-wiring changes need. Read
`target/gates/<step>.log` only for a failed step. The full command list, CI
matrix, and when a live run or real link is needed: docs/DEVELOPMENT.md.
Parallel agent sessions never run cargo directly; they use
`scripts/build-submit.ps1` (docs/DEVELOPMENT.md "Build queue").
One concern per commit; no file over 1,200 non-test lines (the `size` gate):
split, never allow-list, to fit. Run `scripts/cleanup.ps1` after merging a
parallel branch.

## Runtime model

- The UI thread owns egui state and polls asynchronous storage replies.
- The storage actor owns the sole DuckDB connection. Do not share that
  connection across threads or processes.
- The ingest worker has its own current-thread Tokio runtime and sends
  normalized batches to the UI. The UI hands batches to storage. Each source
  runs as its own lane with at most one fetch in flight, so a slow source
  never blocks another or a control message; pause lets an in-flight fetch
  finish (cancelling Telegram mid-sweep double-counts), shutdown drops it.
  Cadences are in docs/ARCHITECTURE.md.
- The Digest worker calls Google Gemini only after an explicit request and
  never opens storage itself.
- The Media worker has no cadence. It handles one user-directed lookup at a
  time, returns session-only hits to the UI, and never opens storage.
  LES_ONLINE pauses scheduled ingest, not a person clicking Search.
- The desktop deletes legacy fixture rows on startup and treats an empty live
  database as valid.
- Services: the worker owns its own DuckDB database and publishes immutable
  versioned Parquet snapshots; the API reads only those and never opens a
  worker DuckDB file. Media hits and Daily Events cache rows are desktop-only
  and never reach a snapshot or API response.

## Workspace map

| Package | Responsibility |
|---|---|
| core-types | Pure domain types, source contracts, and safe video/embed classification. |
| geo-utils | H3, projection, antimeridian, country/city indexes. |
| source-fixtures | Deterministic fixtures and generator. |
| source-gdelt, source-acled, source-ucdp, source-crime, source-wikipedia, source-noaa, source-ioda | Normalization and live adapters for their respective sources. |
| chatter, source-bluesky, source-telegram | Aggregate-only social-chatter ingest pipeline; Telegram also has the bounded, on-demand media leg. |
| media-search | Pure query/result types plus feature-gated GDELT public-video lookup. Not a SignalSource and has no storage. |
| analytics | Bucket scoring, baselines, spikes, divergence. |
| storage | DuckDB actor, migrations, queries, exports, snapshots. |
| daily-digest | Bounded day facts, schema, parsing, optional Google Gemini transport. |
| renderer | Cached egui layers, glyphs, alerts, graticule, labels. |
| global-signal-desktop | Desktop application/UI, including Daily Events and Media. |
| workers, api | Snapshot publisher and read-only HTTP API. |

## Dependency and implementation guardrails

- Pin shared versions in the workspace Cargo.toml; no divergent member versions.
- Keep eframe/egui and wgpu in lockstep. eframe 0.36 uses wgpu 30.
- Preserve the pure-Rust/rustls dependency posture where it is intentional.
- The Telegram stack deliberately disables the default grammers session
  storage to avoid linking a second static SQLite implementation. Do not
  re-enable it without testing a real desktop link.
- The Windows player uses wry/WebView2 only for a provider's published embed
  or direct public media file; non-Windows and unsupported URLs keep an honest
  browser fallback. Two facts paid for in live debugging must not be undone:
  the player page is served through a wry custom protocol so it has a real
  `http://lesplay.localhost` origin (pointing the webview straight at an embed
  gives an opaque origin and YouTube refuses with "Error 153"), and Bluesky
  post pages get no embed, because `embed.bsky.app` is a post card whose play
  button links back to bsky.app rather than playing.
- Keep renderer work cached. Do not add per-frame geometry tessellation,
  unbounded overlay loops, or UI queries that block a frame.

## Model routing

Read `.claude/MODEL_ROUTING.md` at the start of a session; if your task
belongs to a different model than the one you are running, say so first.

## Documentation discipline

Update docs in the same change as code:

| Doc | When |
|---|---|
| README.md | User-visible behavior and setup. |
| docs/DATA_MODEL.md | Types, migrations, storage, transient-media boundaries. |
| docs/ARCHITECTURE.md | Runtime/process ownership. |
| docs/API.md | Routes or middleware. |
| docs/SAFETY_AND_PRIVACY.md | Source terms, privacy, third-party processing, the Media exception. |
| docs/DEVELOPMENT.md, CONTRIBUTING.md | Commands, features, CI, environment variables. |
| docs/ROADMAP.md | Milestone status, open operational items, planned direction. |
| docs/ENGINEERING_NOTES.md | A build/tooling trap or source quirk that cost real debugging time. |
| CHANGELOG.md | User-visible work under Unreleased. |

Read docs/ENGINEERING_NOTES.md before a dependency, linking, or live-source
change. No dated session journal: CHANGELOG.md and `git log` carry history,
ROADMAP.md open items, ENGINEERING_NOTES.md durable lessons.

## Agent skills

- Issue tracker: GitHub issues in `arcTanMyAngle/global_unrest` via the `gh`
  CLI; see `docs/agents/issue-tracker.md`.
- Triage labels: the default strings `needs-triage`, `needs-info`,
  `ready-for-agent`, `ready-for-human`, `wontfix`; see
  `docs/agents/triage-labels.md`.
- Domain docs: single-context, one root `CONTEXT.md` plus `docs/adr/`, both
  created lazily; see `docs/agents/domain.md`.
