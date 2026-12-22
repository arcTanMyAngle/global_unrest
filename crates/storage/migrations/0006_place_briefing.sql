-- v6: place briefing (country-scoped reads) and clean family tables.
--
-- A country briefing filters `events` on `country_iso`; until now only the
-- timestamp and cell had an index. Non-unique, so DELETE keeps working (the
-- ART trouble DuckDB has is with unique/primary-key indexes). The source
-- purge rebuilds `events` by table swap and recreates this index with the
-- other two (ingest.rs `do_purge_source`).
CREATE INDEX IF NOT EXISTS idx_events_country ON events (country_iso);

-- `family_buckets`/`family_baselines` now leave out publisher-origin rows
-- (docs/SIGNAL_MODEL.md "Location roles"): a GDELT DOC article sits at its
-- publisher's country, which says nothing about that place. Existing rows
-- were built with them, so force one rebuild at open.
INSERT INTO storage_meta (key, value) VALUES ('derived_rebuild_required', '1')
    ON CONFLICT (key) DO UPDATE SET value = '1';
