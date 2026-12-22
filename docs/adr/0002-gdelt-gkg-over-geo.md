# ADR-0002: GDELT geography comes from GKG 2.1, not GEO 2.0

**Status:** Accepted and implemented (M9.1, `gkg-live`, a desktop default
feature since 2026-12-22). This record replaces
the former `docs/GDELT_GEO_GKG.md` spike write-up; the raw captures it was
measured from stay in `crates/source-gdelt/tests/data/spike-a2/` with per-file
provenance in that directory's `README.md`. Captures: 2026-08-19.

## Context

DOC 2.0 gives articles but only a publisher-country guess for geography. The
question was whether GDELT geography should enter the product as **(a)** GEO
2.0, an explicitly aggregate signal, or **(b)** GKG 2.1, a real per-article
link between outlet domain, places named, and headline. A window-level
pseudo-join between DOC articles and GEO aggregates was ruled out up front.

## Decision

**GKG 2.1.** Option (a) is not implementable: GEO 2.0 returns `404` for every
mode, format, scheme, and path variant, from two networks, while sibling
endpoints on the same host serve normally. GKG 2.1 is complete, cheap to
parse, and served from Google Cloud Storage as immutable 15-minute files.

Three constraints are part of the decision:

1. **GKG is `MediaAttention`, never `RecordedEvent`.** Its locations are places
   an article *mentions* (`LocationRole::MentionedPlace`), not evidence that
   anything happened there.
2. **Precision is per mention, not per article.** Of 6,827 mentions in the
   reference window, 30.7% were city-or-finer (types 3 USCITY, 4 WORLDCITY),
   17.2% admin (2 USSTATE, 5 WORLDSTATE) and 52.1% country (1). Only the first
   group may render as points (product rule 3). Every type carries lat/lon,
   including COUNTRY, where it is a centroid: the type field, not the
   coordinate, is the authority on precision. 21.3% of rows have no location.
3. **No theme-to-location attribution.** GKG has no edge between a theme and a
   location, only character offsets; joining them by proximity would be the
   forbidden pseudo-join at paragraph scale. Themes stay document-level.

## Measured facts the implementation relies on

- **Idempotency.** `GKGRECORDID` is unique within a window, adjacent windows
  and same-slot-next-day windows share no URLs, re-downloads are
  byte-identical, and the `ETag` is the object's MD5. So `GKGRECORDID` is the
  primary key and the 15-minute file name plus ETag is the coverage-ledger
  unit.
- **Volume.** Compressed transfer: English ~470 MB/day (2.5–7.8 MB per file),
  translation ~814 MB/day. Parsing is negligible next to download. `gkg-live`
  was opt-in for that reason until 2026-12-22, when it became the desktop's
  default attention feed (the workers keep it opt-in). The
  translation stream is separate (`-T` record ids) and therefore optional.
- **Column order.** idx7 `V1THEMES`, idx8 `V2ENHANCEDTHEMES`, idx9
  `V1LOCATIONS`, idx10 `V2ENHANCEDLOCATIONS`: themes precede locations and the
  V1/V2 pairs interleave. idx15 is `V1.5TONE`, and `V2EXTRASXML` (the page
  title) is the last of 27 columns, idx26.

### Historical addressability

`20150218224500` serves and `20140101000000` is `404`: GKG 2.1 files reach
back to **2015-02-18**, addressed directly by timestamp. Backfill is a file
fetch, not a search, and needs no query API.

## DOC 2.0 findings from the same spike

- **Explicit historical windows work** (60 days and 2 years back). The 7-day
  limit applies only to the relative `TIMESPAN` parameter.
- **DOC silently truncates a wide window to one 15-minute slot**, and that slot
  may fall outside the requested window. There is no truncation flag; inspect
  `seendate` before treating a window as covered. This is why DOC has
  coverage-ledger rows at all.
- **DOC 429s are server load shedding, not rate limiting.** Requests spaced
  four times wider than the documented limit still 429'd most of the time,
  and a cold request after hours idle did too. Back off and record which
  windows landed; never cost a backfill as "N requests x 5 s".
- **Publisher-country resolution dropped 9.6% of DOC records** in a real
  sample, discarding whole articles rather than degrading their precision.

## Consequences

- GKG ingest is a separate leg (`gkg-live`, on by default in the desktop) beside
  the Events leg, with a restartable backfill driven by the coverage ledger.
- GKG tags every article it reads, so an article enters only through the
  civic-attention gate in `source-gdelt::gkg_themes` (theme allowlist,
  recurrence, tone); about one in six passes.
- GKG mention rows are attention, rendered by per-mention precision; they never
  feed event counts.
- Anyone debugging a GEO 2.0 request should stop: the endpoint is gone.
