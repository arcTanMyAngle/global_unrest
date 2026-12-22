//! Feature-gated NOAA handle — same stub pattern as [`ucdp`](super::ucdp). Keyless, so
//! `make()` with the feature on is effectively always `Some`.

#[cfg(feature = "noaa-live")]
mod imp {
    pub use source_noaa::NoaaSource;
    pub fn make() -> Result<Option<NoaaSource>, core_types::SourceError> {
        NoaaSource::from_env().map(Some)
    }
}
#[cfg(not(feature = "noaa-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct NoaaSource;
    pub fn make() -> Result<Option<NoaaSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for NoaaSource {
        fn id(&self) -> SourceId {
            SourceId::Noaa
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the noaa-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the noaa-live feature")
        }
    }
}
pub use imp::*;
