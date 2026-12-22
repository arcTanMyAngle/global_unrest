//! The "How to read this map" window.

use egui::Vec2;

use crate::app::App;

impl App {
    /// "How to read this map" (docs/VISUALIZATION.md V3 item 10).
    ///
    /// Dismissing it — by either button or the window's close control — is
    /// what records it as seen, so a user who closes it without reading is not
    /// nagged again, and `?` always brings it back.
    pub fn how_to_read_window(&mut self, ctx: &egui::Context) {
        if !self.show_how_to_read {
            return;
        }
        let mut open = true;
        let mut dismissed = false;
        egui::Window::new("How to read this map")
            .open(&mut open)
            .default_width(600.0)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                dismissed = crate::how_to_read::show(ui);
            });
        if dismissed || !open {
            self.show_how_to_read = false;
            self.mark_how_to_read_seen();
        }
    }
}
