//! Feature-gated IODA handle — same stub pattern as [`noaa`](super::noaa); keyless, so
//! with the feature on `make()` is effectively always `Some`.

#[cfg(feature = "ioda-live")]
mod imp {
    pub use source_ioda::IodaSource;
    pub fn make() -> Result<Option<IodaSource>, core_types::SourceError> {
        IodaSource::from_env().map(Some)
    }
}
#[cfg(not(feature = "ioda-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct IodaSource;
    pub fn make() -> Result<Option<IodaSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for IodaSource {
        fn id(&self) -> SourceId {
            SourceId::Ioda
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the ioda-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the ioda-live feature")
        }
    }
}
pub use imp::*;
