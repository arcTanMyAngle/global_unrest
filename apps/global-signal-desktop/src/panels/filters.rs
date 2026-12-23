//! Map page filter bar: metric, window, marker kinds, theme, retention and
//! the live-source status line.

use egui::{Color32, RichText};

use crate::app::{App, HeatMetric};
use crate::style::{RAIL_BG, TEXT_DIM, section_header};

/// A marker-kind filter that is also its legend entry: checkbox, the kind's
/// colour swatch, and a label you can click. Returns whether it changed.
fn kind_toggle(ui: &mut egui::Ui, on: &mut bool, color: Color32, label: &str, hover: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        changed |= ui.checkbox(on, "").on_hover_text(hover).changed();
        let swatch_color = if *on {
            color
        } else {
            color.gamma_multiply(0.3)
        };
        crate::style::glyph_swatch(ui, renderer::MarkerGlyph::Diamond, swatch_color);
        let text_color = if *on { crate::style::TEXT } else { TEXT_DIM };
        let response = ui
            .add(
                egui::Label::new(RichText::new(label).color(text_color))
                    .sense(egui::Sense::click()),
            )
            .on_hover_text(hover)
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.clicked() {
            *on = !*on;
            changed = true;
        }
    });
    changed
}

impl App {
    /// Map-only filters and data actions, as a left rail beside the map.
    /// Navigation and the application-wide live controls live in the sidebar;
    /// these are the per-layer, per-marker, and data controls that only make
    /// sense while a map is on screen.
    pub fn map_filters_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("map_filters")
            .resizable(true)
            .default_size(250.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(RAIL_BG)
                    .inner_margin(egui::Margin::symmetric(10, 12)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut changed = false;
                    let before = self.filters.clone();

                    let style = self.map.style.clone();

                    section_header(ui, "Show on map");
                    changed |= ui
                        .checkbox(&mut self.filters.show_heatmap, "Activity heatmap")
                        .on_hover_text(
                            "Shades map cells by the measure picked under Heat below. \
                             Brighter means more, compared with the rest of the map now.",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut self.filters.show_markers, "Markers")
                        .on_hover_text(
                            "Points for records with a city-level or exact location. \
                             Country-level records shade the country instead of \
                             getting a point, so a point never implies false precision.",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut self.filters.show_spike_halos, "Unusual-spike rings")
                        .on_hover_text(
                            "Rings around places where activity jumped well above that \
                             place's own recent normal. A ring means unusual here, not \
                             large.",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut self.filters.show_alerts, "US weather alerts")
                        .on_hover_text(
                            "Active NOAA/NWS weather alerts as severity-tinted cells with a \
                             dashed outline. Weather, not unrest — a separate layer so the \
                             two never blend together. US coverage only.",
                        )
                        .changed();
                    if self.tiles_handle.available() {
                        changed |= ui
                            .checkbox(&mut self.filters.show_tiles, "Terrain imagery")
                            .on_hover_text(
                                "NASA GIBS shaded-relief imagery under the data layers \
                                 (docs/BASEMAP.md). Turning this on downloads map imagery \
                                 from NASA as you pan and zoom — the app sends the map \
                                 area you are looking at and nothing else, and keeps it \
                                 only in memory for the session. Imagery is orientation \
                                 only — it is not evidence about any record's location.",
                            )
                            .changed();
                    } else {
                        ui.add_enabled(
                            false,
                            egui::Checkbox::new(&mut self.filters.show_tiles, "Terrain imagery"),
                        )
                        .on_hover_text(crate::tiles::unavailable_reason());
                    }

                    section_header(ui, "Heat shows");
                    for (metric, label, hover) in [
                        (
                            HeatMetric::Attention,
                            "Media attention",
                            "How much news coverage mentions each place (GDELT). Coverage, not events.",
                        ),
                        (
                            HeatMetric::Events,
                            "Events",
                            "Recorded events: protests, conflict, and disruptions. City crime totals are not counted here.",
                        ),
                        (
                            HeatMetric::Diversity,
                            "Source diversity",
                            "How many independent feeds report something here. More feeds agreeing is stronger evidence.",
                        ),
                        (
                            HeatMetric::Divergence,
                            "Attention vs. events",
                            "Where media attention outruns event data, and where events outrun attention. \
                             Ranks within this window, not raw scores. See the legend for how to read it.",
                        ),
                    ] {
                        let selected = self.filters.heat_metric == metric;
                        if ui
                            .add_sized(
                                [ui.available_width(), 22.0],
                                egui::Button::selectable(selected, label),
                            )
                            .on_hover_text(hover)
                            .clicked()
                            && !selected
                        {
                            self.filters.heat_metric = metric;
                            changed = true;
                        }
                    }
                    ui.add_space(2.0);
                    if self.filters.heat_metric == HeatMetric::Divergence {
                        Self::legend_ramp(ui, "events lead", "attention leads", |t| {
                            renderer::divergence_color(t * 2.0 - 1.0)
                        });
                    } else {
                        Self::legend_ramp(ui, "less", "more", renderer::heat_color);
                    }

                    section_header(ui, "Event markers");
                    changed |= kind_toggle(ui, &mut self.filters.protest, style.marker_protest, "Protests",
                        "Demonstrations, riots, and strikes recorded by event datasets.");
                    changed |= kind_toggle(ui, &mut self.filters.conflict, style.marker_conflict, "Conflict",
                        "Armed clashes, attacks, and violence against civilians.");
                    changed |= kind_toggle(ui, &mut self.filters.disruption, style.marker_disruption, "Disruptions",
                        "Internet outages and other infrastructure disruptions (IODA).");
                    changed |= kind_toggle(ui, &mut self.filters.crime, style.marker_crime, "City crime",
                        "Daily police-recorded crime totals for a few US cities (open city portals). \
                         City-wide counts, not individual incidents; not part of unrest scores. Cities \
                         finish counting a day about 3 days later, so choose a 7-day window to see them.");
                    changed |= kind_toggle(ui, &mut self.filters.other, style.marker_other, "Other events",
                        "Recorded events that fit none of the kinds above.");

                    section_header(ui, "Not events");
                    changed |= kind_toggle(ui, &mut self.filters.attention_markers, style.marker_attention, "News attention",
                        "Places in the news right now (GDELT). Coverage, not a report that something happened.");
                    changed |= kind_toggle(ui, &mut self.filters.science_markers, style.marker_science, "Science & tech news",
                        "Science, space, AI and computing stories naming a place (GDELT titles and \
                         organisations, Wikipedia Science and technology). Shown only as these markers \
                         and a Science & tech headline group: never in the heatmap, spikes, counts or \
                         Daily Events.");
                    changed |= kind_toggle(ui, &mut self.filters.chatter_markers, style.marker_chatter, "Social chatter",
                        "Aggregate social rollups: how many posts mentioned a place, with no author, \
                         text, or post behind them. Volume only - never coverage, never a report that \
                         something happened.");
                    ui.add_space(2.0);
                    changed |= ui
                        .checkbox(&mut self.filters.video_only, "Only records with video")
                        .on_hover_text("Only show markers whose record carries a classified video URL.")
                        .changed();

                    ui.add_space(6.0);
                    egui::CollapsingHeader::new(RichText::new("More options").color(TEXT_DIM))
                        .default_open(false)
                        .show(ui, |ui| {
                            changed |= ui
                                .checkbox(&mut self.filters.show_graticule, "Latitude/longitude grid")
                                .on_hover_text("Lines of latitude and longitude; spacing adapts to zoom.")
                                .changed();
                            changed |= ui
                                .checkbox(&mut self.filters.show_labels, "Country labels")
                                .on_hover_text(
                                    "Country names at their centroids. Labels that would \
                                     collide are dropped largest-country-first, so a label \
                                     missing here means it did not fit, not that there is \
                                     no data.",
                                )
                                .changed();
                            changed |= ui
                                .checkbox(&mut self.filters.focus_selection, "Dim outside selection")
                                .on_hover_text(
                                    "Wash the map outside the selected cell. Off by default \
                                     — dimming hides real data.",
                                )
                                .changed();
                            ui.add_space(4.0);
                            changed |= self.theme_menu(ui);
                            ui.add_space(4.0);
                            ui.label(RichText::new("Minimum location confidence").color(TEXT_DIM));
                            changed |= ui
                                .add(
                                    egui::Slider::new(&mut self.filters.min_confidence, 0.0..=1.0)
                                        .fixed_decimals(2),
                                )
                                .changed();
                            ui.add_space(4.0);
                            self.retention_menu(ui);
                            if ui
                                .button("Export data…")
                                .on_hover_text(
                                    "Save the stored data as Parquet files, which data tools \
                                     (Excel Power Query, Python, R, DuckDB) can open.",
                                )
                                .clicked()
                            {
                                self.start_export();
                            }
                        });

                    ui.add_space(10.0);
                    // The `?` shortcut alone is not discoverable, and this
                    // window is where the map's caveats live.
                    if ui
                        .add_sized([ui.available_width(), 26.0], egui::Button::new("How to read this map  (?)"))
                        .on_hover_text("What the map shows, what it cannot show, and why")
                        .clicked()
                    {
                        self.show_how_to_read = true;
                    }

                    if changed && self.filters != before {
                        self.on_filters_edited(&before);
                    }
                });
            });
    }

    /// Theme filter as a menu; returns whether the selection changed.
    fn theme_menu(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let theme_label = if self.filters.themes.is_empty() {
            "Themes: all".to_string()
        } else {
            format!("Themes: {} selected", self.filters.themes.len())
        };
        ui.menu_button(theme_label, |ui| {
            let Some(vocab) = &self.theme_vocab else {
                ui.label(RichText::new("loading themes…").color(TEXT_DIM));
                return;
            };
            if !self.filters.themes.is_empty() && ui.button("clear theme filter").clicked() {
                self.filters.themes.clear();
                changed = true;
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (theme, count) in vocab {
                        let mut on = self.filters.themes.contains(theme);
                        if ui.checkbox(&mut on, format!("{theme} ({count})")).changed() {
                            if on {
                                self.filters.themes.push(theme.clone());
                            } else {
                                self.filters.themes.retain(|t| t != theme);
                            }
                            changed = true;
                        }
                    }
                });
        });
        changed
    }

    fn retention_menu(&mut self, ui: &mut egui::Ui) {
        let retention_label = match self.retention_days {
            Some(d) => format!("Keep data: {d} days"),
            None => "Keep data: everything".to_string(),
        };
        ui.menu_button(retention_label, |ui| {
            ui.label(
                RichText::new("Cap the events table (online volumes ~100k/day).")
                    .color(TEXT_DIM)
                    .small(),
            );
            let mut choice = self.retention_days;
            let changed = ui
                .selectable_value(&mut choice, None, "keep everything")
                .clicked()
                | ui.selectable_value(&mut choice, Some(30), "30 days")
                    .clicked()
                | ui.selectable_value(&mut choice, Some(60), "60 days")
                    .clicked()
                | ui.selectable_value(&mut choice, Some(90), "90 days")
                    .clicked();
            ui.label(
                RichText::new("≥ 30 days keeps the 28-day baselines fully warm.")
                    .color(TEXT_DIM)
                    .small(),
            );
            if changed {
                self.set_retention(choice);
                ui.close();
            }
        });
    }

    /// Compact live-source status shown next to the online toggle: one dot
    /// per online source (hover for the cycle detail).
    pub(super) fn source_status_label(&self, ui: &mut egui::Ui) {
        let mut any_online = false;
        for s in self.source_statuses.iter().filter(|s| s.online) {
            any_online = true;
            let color = if s.degraded || s.partial {
                Color32::from_rgb(255, 170, 90)
            } else {
                Color32::from_rgb(120, 210, 140)
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                crate::style::dot_swatch(ui, color).on_hover_text(&s.detail);
                ui.label(RichText::new(s.name).color(TEXT_DIM).small())
                    .on_hover_text(&s.detail);
            });
        }
        if !any_online {
            let label = if self.online {
                "connecting live sources…"
            } else {
                "live updates paused"
            };
            ui.label(RichText::new(label).color(TEXT_DIM).small());
        }
    }
}
