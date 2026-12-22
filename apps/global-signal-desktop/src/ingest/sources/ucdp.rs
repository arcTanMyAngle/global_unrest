//! Feature-gated UCDP handle. The stub keeps the ingest loop cfg-free: with
//! the feature off `make()` is always `None`, so the UCDP select arm is dead
//! code that still typechecks, and `source-ucdp` is not compiled at all. A
//! missing token means missing setup, not a hard error.

#[cfg(feature = "ucdp-live")]
mod imp {
    pub use source_ucdp::UcdpSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<UcdpSource>, core_types::SourceError> {
        UcdpSource::from_env()
    }
}
#[cfg(not(feature = "ucdp-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct UcdpSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<UcdpSource>, SourceError> {
        Ok(None)
    }
    impl SignalSource for UcdpSource {
        fn id(&self) -> SourceId {
            SourceId::Ucdp
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the ucdp-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the ucdp-live feature")
        }
    }
}
pub use imp::*;
