//! Feature-gated Wikipedia Current events handle. Keyless, so `make()` with
//! the feature on is `Some` unless the bundled gazetteer fails to load.

#[cfg(feature = "wikipedia-live")]
mod imp {
    pub use source_wikipedia::WikipediaSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<WikipediaSource>, core_types::SourceError> {
        WikipediaSource::from_env().map(Some)
    }
    pub fn shortfall(src: &WikipediaSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(failed, total)| format!("{failed}/{total} days failed"))
    }
}
#[cfg(not(feature = "wikipedia-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct WikipediaSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<WikipediaSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &WikipediaSource) -> Option<String> {
        None
    }
    impl SignalSource for WikipediaSource {
        fn id(&self) -> SourceId {
            SourceId::Wikipedia
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the wikipedia-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the wikipedia-live feature")
        }
    }
}
pub use imp::*;
