-- v7: GDELT Mentions corroboration (reporting breadth of stored events).
--
-- One row per (GDELT event, outlet) seen in a Mentions dump, kept only for
-- events already in `events` (storage `record_mentions`). GDELT writes an
-- Events row once, at first sight, so its `NumSources` is almost always 1;
-- the outlets that mention the event in later 15-minute windows are what
-- this table adds. Outlet names and the first mention time only: no URLs,
-- no tone, no text.
--
-- Plain table like `coverage_ledger` (0005) but deliberately without a
-- primary key: rows are deleted when their event is pruned or purged, and
-- DuckDB's unique/primary-key ART index can fail large predicate DELETEs
-- (ingest.rs `do_purge_source`). Uniqueness of (event_id, outlet) is kept by
-- the anti-join that inserts. The index is non-unique, which DELETE handles.
CREATE TABLE IF NOT EXISTS event_mentions (
    event_id BIGINT NOT NULL,           -- events.id of a source = 'gdelt' row
    outlet VARCHAR NOT NULL,            -- MentionSourceName, lowercased, no www.
    first_seen_epoch_s BIGINT NOT NULL  -- earliest MentionTimeDate recorded
);
CREATE INDEX IF NOT EXISTS idx_event_mentions_event ON event_mentions (event_id);
