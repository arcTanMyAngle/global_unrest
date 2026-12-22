//! Region detail for the top movers, fetched before anyone clicks them.
//!
//! The top-movers list is the map's own "look here" prompt, so the next
//! click is likely to land on one of its first rows. Once the map's window
//! queries are idle (never mid-scrub or during playback), the detail for the
//! first [`PREFETCH_MOVERS`] rows is read into a small LRU keyed by cell and
//! window; a click on one of them fills the inspector from it without
//! waiting on storage. The LRU is dropped on every ingest refresh, so it
//! never shows data older than the map.

use std::collections::VecDeque;

use storage::{EpochWindow, RegionDetail, Reply};

use super::App;

/// Movers whose detail is fetched ahead of a click.
const PREFETCH_MOVERS: usize = 3;
/// Region details kept, most recently used last.
const DETAIL_LRU: usize = 8;

type Key = (u64, EpochWindow);

#[derive(Default)]
pub struct DetailPrefetch {
    ready: VecDeque<(Key, RegionDetail)>,
    inflight: Vec<(Key, Reply<RegionDetail>)>,
}

impl DetailPrefetch {
    /// Stored data changed: forget everything (in-flight reads are
    /// abandoned, so an unstarted one costs nothing).
    pub fn clear(&mut self) {
        self.ready.clear();
        self.inflight.clear();
    }

    pub fn idle(&self) -> bool {
        self.inflight.is_empty()
    }

    fn has(&self, key: &Key) -> bool {
        self.ready.iter().any(|(k, _)| k == key) || self.inflight.iter().any(|(k, _)| k == key)
    }

    /// A cached detail, marked most recently used.
    fn get(&mut self, key: &Key) -> Option<RegionDetail> {
        let i = self.ready.iter().position(|(k, _)| k == key)?;
        let entry = self.ready.remove(i)?;
        let detail = entry.1.clone();
        self.ready.push_back(entry);
        Some(detail)
    }

    fn insert(&mut self, key: Key, detail: RegionDetail) {
        self.ready.retain(|(k, _)| *k != key);
        self.ready.push_back((key, detail));
        while self.ready.len() > DETAIL_LRU {
            self.ready.pop_front();
        }
    }
}

impl App {
    /// Read ahead the detail of the top movers for the current window.
    /// Called when the map's own queries are idle; one batch at a time.
    pub(super) fn prefetch_movers(&mut self) {
        if self.timeline.playing || !self.detail_prefetch.idle() {
            return;
        }
        let Some(window) = self.current_window() else {
            return;
        };
        let cells: Vec<u64> = self
            .top_movers
            .iter()
            .take(PREFETCH_MOVERS)
            .map(|(m, _)| m.h3_cell)
            .collect();
        for cell in cells {
            let key = (cell, window);
            if self.detail_prefetch.has(&key) {
                continue;
            }
            self.stats.note("detail_prefetch");
            let reply = self.store.region_detail(cell, window);
            self.detail_prefetch.inflight.push((key, reply));
        }
    }

    /// File landed read-aheads, and fill the inspector from the cache when
    /// the selected cell's detail is still pending.
    pub(super) fn poll_prefetch(&mut self) {
        let mut i = 0;
        while i < self.detail_prefetch.inflight.len() {
            match self.detail_prefetch.inflight[i].1.try_take() {
                None => i += 1,
                Some(result) => {
                    let (key, _) = self.detail_prefetch.inflight.swap_remove(i);
                    match result {
                        Ok(detail) => self.detail_prefetch.insert(key, detail),
                        Err(e) => tracing::warn!("detail prefetch: {e}"),
                    }
                }
            }
        }
        if self.detail.is_none()
            && let Some(cell) = self.selected_cell
            && let Some(window) = self.current_window()
            && let Some(detail) = self.detail_prefetch.get(&(cell, window))
        {
            self.detail = Some(detail);
            // Abandons the click's own read; skipped if not yet started.
            self.pending_detail = None;
            self.stats.mark("detail_prefetched");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail() -> RegionDetail {
        RegionDetail::default()
    }

    #[test]
    fn lru_keeps_the_most_recently_used() {
        let mut p = DetailPrefetch::default();
        for cell in 0..DETAIL_LRU as u64 {
            p.insert((cell, (0, 1)), detail());
        }
        // Touch the oldest, then overflow: the second-oldest is evicted.
        assert!(p.get(&(0, (0, 1))).is_some());
        p.insert((99, (0, 1)), detail());
        assert_eq!(p.ready.len(), DETAIL_LRU);
        assert!(p.has(&(0, (0, 1))));
        assert!(!p.has(&(1, (0, 1))));
        // The key includes the window.
        assert!(p.get(&(0, (0, 2))).is_none());
    }
}
