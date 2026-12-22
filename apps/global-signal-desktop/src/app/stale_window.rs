//! Where an auto-following window lands when the store holds nothing recent.
//!
//! Following "now" over a stale cache (the app was closed for days) opens
//! an empty window. Instead the window ends at the newest stored data,
//! and the map says so plainly. Live data that arrives later is newer than
//! that anchor, so the next re-sync moves the window back to now.

use core_types::{BUCKET_SECS, SignalFamily, bucket_start_epoch};
use storage::{EpochWindow, TimelineHistogramPoint};

/// The end of the bucket to anchor on when nothing is stored inside the
/// now-anchored window of `len` buckets, or `None` when the window has data
/// (or there is no data at all).
///
/// "Has data" counts every family. Only rows at or before now count, so a
/// future-dated NOAA onset at the extent's tail cannot pass for fresh data.
/// The raw extent's tail is used too, when it is not in the future: it is
/// refreshed before the histogram, so it covers a batch that just landed.
/// Once stale, the anchor prefers the newest recorded-event or
/// media-attention bucket, the families behind the map's markers, over a
/// region-only alert or chatter row, so a stale map opens on points.
pub(super) fn stale_anchor_end(
    histogram: &[TimelineHistogramPoint],
    raw_extent: Option<EpochWindow>,
    now: i64,
    len: i64,
) -> Option<i64> {
    let now_end = bucket_start_epoch(now) + BUCKET_SECS;
    let newest = |want: fn(SignalFamily) -> bool| {
        histogram
            .iter()
            .filter(|p| p.count > 0 && p.bucket_start <= now && want(p.family))
            .map(|p| p.bucket_start + BUCKET_SECS)
            .max()
    };
    let raw_end = raw_extent.map(|(_, end)| end).filter(|&end| end <= now_end);
    let newest_any = newest(|_| true).max(raw_end)?;
    if newest_any > now_end - len * BUCKET_SECS {
        return None;
    }
    let point_families = |f: SignalFamily| {
        matches!(
            f,
            SignalFamily::RecordedEvent | SignalFamily::MediaAttention
        )
    };
    Some(newest(point_families).unwrap_or(newest_any))
}

/// Start bucket for an auto-following window: at now (the established
/// rule), or ending at `anchor_end` when [`stale_anchor_end`] found one.
pub(super) fn follow_start_bucket(
    extent: EpochWindow,
    len: i64,
    now: i64,
    anchor_end: Option<i64>,
) -> i64 {
    let Some(end) = anchor_end else {
        return super::now_anchored_start_bucket(extent, len, now);
    };
    let (start, extent_end) = extent;
    let total = ((extent_end - start) / BUCKET_SECS).max(1);
    ((end - start).div_euclid(BUCKET_SECS) - len).clamp(0, (total - len).max(0))
}

/// The map's plain statement about a stale window.
pub(super) fn notice(window: Option<EpochWindow>, anchor_end: i64) -> String {
    let fmt = |t: i64| {
        chrono::DateTime::from_timestamp(t, 0)
            .map(|d| d.format("%b %-d %H:%M").to_string())
            .unwrap_or_default()
    };
    match window {
        // The anchor fell inside the window: the usual case.
        Some((ws, we)) if ws < anchor_end && anchor_end <= we => format!(
            "Showing data from {} – {} UTC: nothing newer is stored yet",
            fmt(ws),
            fmt(we)
        ),
        // Older than the timeline's 7-day reach, so the window could not
        // reach it.
        _ => format!(
            "Nothing stored in the last 7 days; the newest data is from {} UTC (set the timeline to Full to see it)",
            fmt(anchor_end - BUCKET_SECS)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::EventKind;

    const B: i64 = BUCKET_SECS;

    fn at(bucket: i64, family: SignalFamily) -> TimelineHistogramPoint {
        TimelineHistogramPoint {
            bucket_start: bucket * B,
            family,
            kind: EventKind::Other,
            count: 3,
        }
    }

    #[test]
    fn fresh_data_keeps_following_now() {
        let now = 40 * B + 100;
        let h = [at(39, SignalFamily::OfficialAlert)];
        assert_eq!(stale_anchor_end(&h, Some((0, 40 * B)), now, 4), None);
        assert_eq!(stale_anchor_end(&[], None, now, 4), None, "no data at all");
    }

    /// The real-database case: the newest rows are region-only NOAA alerts
    /// from a day after the last GDELT point data, and both are older than
    /// a 1-day window anchored at now.
    #[test]
    fn stale_cache_anchors_on_the_newest_point_bearing_data() {
        let now = 40 * B + 100;
        let h = [
            at(20, SignalFamily::RecordedEvent),
            at(24, SignalFamily::OfficialAlert),
            at(22, SignalFamily::Chatter),
        ];
        let anchor = stale_anchor_end(&h, Some((0, 25 * B)), now, 4);
        assert_eq!(anchor, Some(21 * B));
        assert_eq!(follow_start_bucket((0, 25 * B), 4, now, anchor), 17);
    }

    /// A future-dated alert stretches the raw extent past now; the stale
    /// check must still see that nothing recent is stored.
    #[test]
    fn a_future_tail_does_not_mask_a_stale_cache() {
        let now = 40 * B + 100;
        let h = [
            at(20, SignalFamily::MediaAttention),
            at(45, SignalFamily::OfficialAlert),
        ];
        assert_eq!(
            stale_anchor_end(&h, Some((0, 46 * B)), now, 4),
            Some(21 * B)
        );
    }

    /// The extent refreshes before the histogram: a batch that just landed
    /// is in the raw tail but not yet in the histogram, and must count.
    #[test]
    fn a_fresh_raw_tail_beats_an_old_histogram() {
        let now = 40 * B + 100;
        let h = [at(20, SignalFamily::RecordedEvent)];
        assert_eq!(stale_anchor_end(&h, Some((0, 41 * B)), now, 4), None);
    }

    #[test]
    fn only_alerts_still_anchor_somewhere() {
        let now = 40 * B + 100;
        let h = [at(24, SignalFamily::OfficialAlert)];
        assert_eq!(
            stale_anchor_end(&h, Some((0, 25 * B)), now, 4),
            Some(25 * B)
        );
    }

    #[test]
    fn no_anchor_matches_the_now_rule() {
        let extent = (0, 10 * B);
        let now = 5 * B + 1_000;
        assert_eq!(
            follow_start_bucket(extent, 4, now, None),
            super::super::now_anchored_start_bucket(extent, 4, now)
        );
    }

    #[test]
    fn notice_names_the_window_or_points_past_the_reach() {
        let anchor = 1_766_000_000 - 1_766_000_000 % B + B;
        let inside = notice(Some((anchor - 4 * B, anchor)), anchor);
        assert!(inside.starts_with("Showing data from "), "{inside}");
        let outside = notice(Some((anchor + 10 * B, anchor + 14 * B)), anchor);
        assert!(outside.contains("last 7 days"), "{outside}");
    }
}
