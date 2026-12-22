//! Feature-gated city crime handle. Keyless (an optional Socrata app token
//! only raises the rate limit), so `make()` with the feature on is `Some`.

#[cfg(feature = "crime-live")]
mod imp {
    pub use source_crime::CityCrimeSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<CityCrimeSource>, core_types::SourceError> {
        CityCrimeSource::from_env().map(Some)
    }
    pub fn shortfall(src: &CityCrimeSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(failed, total)| format!("{failed}/{total} cities failed"))
    }
}
#[cfg(not(feature = "crime-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct CityCrimeSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<CityCrimeSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &CityCrimeSource) -> Option<String> {
        None
    }
    impl SignalSource for CityCrimeSource {
        fn id(&self) -> SourceId {
            SourceId::CityCrime
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the crime-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the crime-live feature")
        }
    }
}
pub use imp::*;
