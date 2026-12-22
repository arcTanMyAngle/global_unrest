//! Feature-gated Telegram handle — same credential-gated stub pattern as
//! [`ucdp`](super::ucdp) (a missing session means missing setup, not a hard error).

#[cfg(feature = "telegram-live")]
mod imp {
    pub use source_telegram::TelegramSource;
    pub const BUILT: bool = true;
    pub fn make() -> Result<Option<TelegramSource>, core_types::SourceError> {
        TelegramSource::from_env()
    }
    pub fn shortfall(src: &TelegramSource) -> Option<String> {
        src.last_fetch_shortfall()
            .map(|(unread, total)| format!("{unread}/{total} channels unread"))
    }
}
#[cfg(not(feature = "telegram-live"))]
mod imp {
    use core_types::{
        GeoTemporalEvent, NormalizeError, RawRecord, SignalSource, SourceError, SourceFilters,
        SourceId, TimeWindow,
    };

    pub struct TelegramSource;
    pub const BUILT: bool = false;
    pub fn make() -> Result<Option<TelegramSource>, SourceError> {
        Ok(None)
    }
    pub fn shortfall(_: &TelegramSource) -> Option<String> {
        None
    }
    impl SignalSource for TelegramSource {
        fn id(&self) -> SourceId {
            SourceId::Telegram
        }
        async fn fetch(
            &self,
            _: TimeWindow,
            _: &SourceFilters,
        ) -> Result<Vec<RawRecord>, SourceError> {
            unreachable!("built without the telegram-live feature")
        }
        fn normalize(&self, _: &RawRecord) -> Result<Vec<GeoTemporalEvent>, NormalizeError> {
            unreachable!("built without the telegram-live feature")
        }
    }
}
pub use imp::*;
