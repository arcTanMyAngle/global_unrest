//! Place search on the map: type a country or city, pick it, and the map
//! flies there with its briefing open.
//!
//! Places only. The gazetteer holds Natural Earth countries and cities with
//! their alternate names and codes; there is no person, handle or account in
//! it, and nothing typed here leaves the machine.

use egui::RichText;

use crate::app::App;
use crate::style::TEXT_DIM;

impl App {
    pub(super) fn place_search_box(&mut self, ui: &mut egui::Ui) {
        let id = egui::Id::new("place-search");
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.place.query)
                .id(id)
                .hint_text("Search a country or city…")
                .desired_width(220.0),
        );
        if response.changed() {
            self.refresh_place_suggestions();
        }
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let escape = response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
        if escape {
            self.place.query.clear();
            self.place.suggestions.clear();
            response.surrender_focus();
            return;
        }

        let mut picked = None;
        if enter {
            picked = self.place.suggestions.first().cloned();
        }
        if !self.place.query.trim().is_empty() {
            egui::Frame::popup(ui.style())
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(220.0);
                    if self.place.suggestions.is_empty() {
                        ui.label(
                            RichText::new("No country or city by that name")
                                .small()
                                .color(TEXT_DIM),
                        );
                        return;
                    }
                    for place in &self.place.suggestions {
                        if ui
                            .add(egui::Button::new(place.suggestion()).frame(false))
                            .clicked()
                        {
                            picked = Some(place.clone());
                        }
                    }
                });
        }
        if let Some(place) = picked {
            self.place.query.clear();
            self.place.suggestions.clear();
            self.pinned_marker = None;
            self.select_place(place, true);
        }
    }
}
