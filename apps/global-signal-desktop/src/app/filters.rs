//! Filter persistence: the debounced save of `Filters` to settings and the
//! exit flush that catches a change still inside its debounce window.

use super::state::FilterSave;

use super::{App, Filters};

/// How long changed filters wait before they are written to settings. A
/// slider drag or a burst of typing changes `Filters` every frame; writing
/// each one would put a SQLite write on the UI thread per frame. Changes are
/// held while a pointer button is down and then saved at most this often, and
/// `Drop for App` flushes whatever is still unsaved at exit.
const FILTER_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

fn filter_save_step(
    dirty_since: std::time::Instant,
    now: std::time::Instant,
    pointer_down: bool,
) -> FilterSave {
    if pointer_down {
        return FilterSave::Hold;
    }
    let waited = now.saturating_duration_since(dirty_since);
    if waited >= FILTER_SAVE_DEBOUNCE {
        FilterSave::Now
    } else {
        FilterSave::After(FILTER_SAVE_DEBOUNCE - waited)
    }
}

/// eframe drops the app when the window closes, so this is the exit flush
/// for a filter change still inside its debounce window. It runs before the
/// fields drop, while the settings connection is still open.
impl Drop for App {
    fn drop(&mut self) {
        if self.filters != self.last_saved_filters {
            self.save_filters();
        }
    }
}

impl App {
    /// The map filter panel changed `filters` (from `before`).
    pub(crate) fn on_filters_edited(&mut self, _before: &Filters) {
        self.mark_dirty();
    }

    /// Debounced filter persistence (see `FILTER_SAVE_DEBOUNCE`): a slider
    /// drag costs one write on release, not one per frame.
    pub(super) fn persist_settings(&mut self, ctx: &egui::Context) {
        if self.filters == self.last_saved_filters {
            self.filters_dirty_since = None;
            return;
        }
        let now = std::time::Instant::now();
        let since = *self.filters_dirty_since.get_or_insert(now);
        match filter_save_step(since, now, ctx.input(|i| i.pointer.any_down())) {
            FilterSave::Hold => {}
            FilterSave::Now => self.save_filters(),
            FilterSave::After(wait) => ctx.request_repaint_after(wait),
        }
    }

    /// Write the current filters. A failed write is logged and not retried
    /// until the next change, so a broken settings file cannot cost a write
    /// attempt every frame.
    fn save_filters(&mut self) {
        if let Err(e) = self.settings.set("filters_live_v1", &self.filters) {
            tracing::warn!("saving filters: {e}");
        }
        self.last_saved_filters = self.filters.clone();
        self.filters_dirty_since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_save_holds_during_drag_and_waits_out_the_debounce() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        // Mid-drag: never write, however long the button is held.
        assert_eq!(filter_save_step(t0, t0 + ms(5_000), true), FilterSave::Hold);
        // Fresh change: wait out the remainder of the window.
        assert_eq!(
            filter_save_step(t0, t0 + ms(100), false),
            FilterSave::After(FILTER_SAVE_DEBOUNCE - ms(100))
        );
        // Released after the window: one write now.
        assert_eq!(
            filter_save_step(t0, t0 + FILTER_SAVE_DEBOUNCE, false),
            FilterSave::Now
        );
        assert_eq!(filter_save_step(t0, t0 + ms(5_000), false), FilterSave::Now);
    }
}
