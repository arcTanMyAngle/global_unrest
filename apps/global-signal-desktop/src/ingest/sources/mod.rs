//! Feature-gated live-source handles, one module per source. Each has a
//! real variant (feature on) and a stub (feature off) with the same API,
//! so the ingest loop itself stays cfg-free.

pub(super) mod bluesky;
pub(super) mod crime;
pub(super) mod ioda;
pub(super) mod noaa;
pub(super) mod telegram;
pub(super) mod ucdp;
pub(super) mod wikipedia;
