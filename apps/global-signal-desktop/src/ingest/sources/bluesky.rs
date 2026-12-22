//! Feature-gated Bluesky handle. Unlike the other sources the socket is a
//! lifecycle of its own, so `make()` only builds the source:
//! [`sync_stream`](super::super::sync_stream) starts and stops it from the
//! same switches that gate every other source.

#[cfg(feature = "bluesky-live")]
mod imp {
    pub use source_bluesky::BlueskySource;
    pub fn make() -> Result<Option<BlueskySource>, core_types::SourceError> {
        Ok(Some(BlueskySource::from_env()?))
    }
}
#[cfg(not(feature = "bluesky-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct BlueskySource;
    pub fn make() -> Result<Option<BlueskySource>, SourceError> {
        Ok(None)
    }
    impl BlueskySource {
        pub fn start_stream(&self) -> bool {
            unreachable!("built without the bluesky-live feature")
        }
        pub async fn stop_stream(&self) -> bool {
            unreachable!("built without the bluesky-live feature")
        }
    }
    impl SignalSource for BlueskySource {
        fn id(&self) -> SourceId {
            SourceId::Bluesky
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the bluesky-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the bluesky-live feature")
        }
    }
}
pub use imp::*;
