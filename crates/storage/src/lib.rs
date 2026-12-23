//! DuckDB analytics storage behind a dedicated actor thread, plus a small
//! rusqlite settings store.
//!
//! `duckdb::Connection` is `!Sync`, so a single OS thread owns it and
//! serializes all access; callers talk to it through [`StorageHandle`] and
//! get non-blocking [`Reply`] handles back. The UI polls `Reply::try_take`
//! each frame; tests use `Reply::wait`.
//!
//! DuckDB is **single-writer per file across processes**: the desktop app
//! owns its database exclusively through M3 (docs/ARCHITECTURE.md).

mod actor;
mod briefing;
mod digest;
mod ingest;
mod mentions;
mod queries;
mod settings;
mod snapshot;
#[cfg(test)]
mod test_support;
mod types;

pub use actor::{Reply, StorageHandle};
pub use briefing::{
    BRIEFING_FAMILIES, FamilyBrief, FamilyHistory, FamilyHistoryPoint, FamilySpike, PlaceBriefing,
    PlaceScope, SourceBrief,
};
pub use ingest::partition_normalized;
pub use mentions::EventMention;
pub use settings::SettingsDb;
pub use types::{
    AlertCell, BaselineDbRow, CoverageStatus, CoverageWindow, DIGEST_FACTS_SCHEMA_VERSION,
    DigestDay, EpochWindow, EventPoint, ExportReport, HeadlineRow, IngestLogRow, IngestReport,
    LedgerRow, PublishReport, RegionDetail, RegionEventsPage, RegionHistoryPoint, SourceLinkRow,
    StorageError, TimelineHistogramPoint,
};
