//! Central map, its overlay, and the marker and region popovers.

use core_types::SignalFamily;
use egui::{Align2, Color32, FontId, Rect, RichText, Vec2};

use crate::app::{App, Phase, WindowLen};
use crate::style::TEXT_DIM;

use super::{fmt_relative, fmt_ts};

impl App {
    /// Per-frame map inputs, gathered in one place so the two `map.show` call
    /// sites (loading and ready) can never drift apart.
    ///
    /// Takes the fields it reads rather than `&self`: `map.show` needs
    /// `&mut self.map`, and only field-level borrows are disjoint enough for
    /// the two to coexist.
    fn map_inputs<'a>(
        filters: &crate::app::Filters,
        selected_cell: Option<u64>,
        countries: &'a geo_utils::CountryIndex,
        pinned: Option<&'a crate::map_view::PinnedMarker>,
    ) -> crate::map_view::MapInputs<'a> {
        crate::map_view::MapInputs {
            selected_cell,
            show_heatmap: filters.show_heatmap,
            show_markers: filters.show_markers,
            show_spike_halos: filters.show_spike_halos,
            show_alerts: filters.show_alerts,
            show_graticule: filters.show_graticule,
            show_labels: filters.show_labels,
            show_tiles: filters.show_tiles,
            focus_selection: filters.focus_selection,
            countries,
            pinned,
        }
    }

    pub fn central_map(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default_margins()
            .frame(egui::Frame::NONE.fill(self.map.style.background))
            .show(ui, |ui| {
                match &self.phase {
                    Phase::Error(msg) => {
                        let msg = msg.clone();
                        ui.centered_and_justified(|ui| {
                            ui.colored_label(Color32::from_rgb(255, 120, 120), msg);
                        });
                        return;
                    }
                    Phase::Loading(msg) => {
                        // Keep painting the basemap under a loading notice.
                        let msg = msg.clone();
                        let inputs = Self::map_inputs(
                            &self.filters,
                            self.selected_cell,
                            &self.countries,
                            self.pinned_marker.as_ref(),
                        );
                        let actions = self.map.show(ui, &inputs);
                        let _ = actions; // no selection while loading
                        let rect = ui.max_rect();
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            msg,
                            FontId::proportional(16.0),
                            Color32::from_rgb(210, 214, 224),
                        );
                        return;
                    }
                    Phase::Ready => {}
                }
                let inputs = Self::map_inputs(
                    &self.filters,
                    self.selected_cell,
                    &self.countries,
                    self.pinned_marker.as_ref(),
                );
                let actions = self.map.show(ui, &inputs);
                if let Some(idx) = actions.clicked_marker {
                    if let Some(point) = self.map.marker_rows.get(idx).cloned() {
                        self.pinned_marker = Some(crate::map_view::PinnedMarker { point });
                    }
                } else if let Some(cell) = actions.selected_cell {
                    self.pinned_marker = None;
                    self.select_cell(cell, actions.clicked_lonlat);
                }
                let map_rect = self.map.rect();
                self.map_overlay(ui.ctx(), map_rect);
                self.marker_popover(ui.ctx());
                self.region_popover_ui(ui.ctx());
            });
    }

    /// Small controls floating on the map, and the first-run notice.
    fn map_overlay(&mut self, ctx: &egui::Context, map_rect: Rect) {
        egui::Area::new(egui::Id::new("map-overlay-controls"))
            .order(egui::Order::Middle)
            .fixed_pos(map_rect.min + Vec2::new(10.0, 10.0))
            .show(ctx, |ui| {
                if ui
                    .button("World view")
                    .on_hover_text("Zoom back out to the whole world")
                    .clicked()
                {
                    self.map.viewport = None;
                }
            });
        if matches!(self.phase, Phase::Ready) && self.extent.is_none() {
            egui::Area::new(egui::Id::new("map-first-run"))
                .order(egui::Order::Middle)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style())
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_max_width(340.0);
                            ui.horizontal(|ui| {
                                if self.online {
                                    ui.spinner();
                                }
                                ui.label(
                                    RichText::new(if self.online {
                                        "Listening for live data"
                                    } else {
                                        "Live updates are paused"
                                    })
                                    .size(16.0)
                                    .strong(),
                                );
                            });
                            ui.label(
                                RichText::new(if self.online {
                                    "The first records usually arrive within a minute. \
                                     Feeds fill in one by one; the list on the right shows \
                                     each one's progress."
                                } else {
                                    "Nothing is stored yet. Turn on live updates in the \
                                     left rail to start collecting."
                                })
                                .color(TEXT_DIM),
                            );
                        });
                });
        }
    }

    /// The popover for a clicked marker: what kind of signal it is, when,
    /// who reported it and which outlets carried it. Markers are city/exact
    /// records only, so a point here never invents precision.
    fn marker_popover(&mut self, ctx: &egui::Context) {
        let Some(pinned) = &self.pinned_marker else {
            return;
        };
        let row = pinned.point.clone();
        let Some(at) = self.map.project(row.lon, row.lat) else {
            return;
        };
        let color = self.map.style.marker_color(row.kind);
        let mut close = false;
        let mut show_place = false;
        egui::Area::new(egui::Id::new("marker-popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(at + Vec2::new(16.0, -14.0))
            .constrain_to(self.map.rect())
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .stroke(egui::Stroke::new(1.0, color))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_max_width(300.0);
                        ui.horizontal(|ui| {
                            crate::style::glyph_swatch(
                                ui,
                                renderer::MarkerGlyph::for_source(row.source),
                                color,
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    row.family.label(),
                                    row.kind.label()
                                ))
                                .strong()
                                .color(color),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    close =
                                        ui.small_button("×").on_hover_text("Close (Esc)").clicked();
                                },
                            );
                        });
                        let now = chrono::Utc::now().timestamp();
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                fmt_ts(row.ts_epoch_s),
                                fmt_relative(row.ts_epoch_s, now)
                            ))
                            .color(TEXT_DIM),
                        );
                        if let Some(headline) = &row.headline {
                            ui.add_space(2.0);
                            ui.label(RichText::new(headline).color(crate::style::TEXT_STRONG));
                        }
                        ui.add_space(4.0);
                        let mut facts = vec![
                            format!("source: {}", row.source),
                            format!("location: {}", row.precision.label()),
                            format!(
                                "{} {} · confidence {:.0}%",
                                row.volume_count,
                                row.family.volume_unit().label(u64::from(row.volume_count)),
                                f64::from(row.confidence) * 100.0
                            ),
                        ];
                        if let Some(sev) = row.severity {
                            facts.push(format!("severity {sev:.2}"));
                        }
                        if row.has_video {
                            facts.push("carries a video link".to_string());
                        }
                        for fact in facts {
                            ui.label(RichText::new(fact).color(crate::style::TEXT));
                        }
                        if row.outlet_domains.is_empty() {
                            ui.label(RichText::new("no outlet recorded").color(TEXT_DIM));
                        } else {
                            let shown: Vec<&str> = row
                                .outlet_domains
                                .iter()
                                .take(4)
                                .map(String::as_str)
                                .collect();
                            let more = row.outlet_domains.len().saturating_sub(shown.len());
                            let mut line = format!("outlets: {}", shown.join(", "));
                            if more > 0 {
                                line.push_str(&format!(" +{more} more"));
                            }
                            ui.label(RichText::new(line).color(TEXT_DIM));
                        }
                        ui.add_space(6.0);
                        show_place = ui
                            .button("Show everything here")
                            .on_hover_text(
                                "Select this place and open its breakdown in the right panel",
                            )
                            .clicked();
                    });
            });
        if close {
            self.pinned_marker = None;
        }
        if show_place
            && let Ok(cell) =
                geo_utils::cell_for_latlon(row.lat, row.lon, core_types::H3_RESOLUTION)
        {
            self.pinned_marker = None;
            self.select_cell(cell, Some((row.lon, row.lat)));
        }
    }

    /// The popover for a clicked region: one line per signal family, never a
    /// combined total, with the full breakdown in the inspector.
    fn region_popover_ui(&mut self, ctx: &egui::Context) {
        if !self.region_popover || self.pinned_marker.is_some() {
            return;
        }
        let Some(cell) = self.selected_cell else {
            return;
        };
        let Ok((lon, lat)) = geo_utils::cell_center_lonlat(cell) else {
            return;
        };
        let Some(at) = self.map.project(lon, lat) else {
            return;
        };
        let style = self.map.style.clone();
        let mut close = false;
        let mut widen = false;
        egui::Area::new(egui::Id::new("region-popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(at + Vec2::new(18.0, -16.0))
            .constrain_to(self.map.rect())
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_max_width(290.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(
                                    self.selected_label.as_deref().unwrap_or("Open water"),
                                )
                                .size(15.0)
                                .strong()
                                .color(crate::style::TEXT_STRONG),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    close =
                                        ui.small_button("×").on_hover_text("Close (Esc)").clicked();
                                },
                            );
                        });
                        let Some(detail) = &self.detail else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Looking up what is reported here…")
                                        .color(TEXT_DIM),
                                );
                            });
                            return;
                        };
                        let family = |f: SignalFamily| -> u32 {
                            detail
                                .counts_by_kind
                                .iter()
                                .filter(|(k, _)| k.family() == f)
                                .map(|(_, c)| *c)
                                .sum()
                        };
                        let events = family(SignalFamily::RecordedEvent);
                        let attention = family(SignalFamily::MediaAttention);
                        let alerts = family(SignalFamily::OfficialAlert);
                        let chatter = family(SignalFamily::Chatter);
                        let row = |ui: &mut egui::Ui, color: Color32, text: String, dim: bool| {
                            ui.horizontal(|ui| {
                                crate::style::dot_swatch(ui, color);
                                let t = RichText::new(text);
                                ui.label(if dim { t.color(TEXT_DIM) } else { t });
                            });
                        };
                        if events > 0 {
                            let kinds: Vec<String> = detail
                                .counts_by_kind
                                .iter()
                                .filter(|(k, _)| k.family() == SignalFamily::RecordedEvent)
                                .map(|(k, c)| format!("{c} {}", k.label()))
                                .collect();
                            row(
                                ui,
                                style.marker_conflict,
                                format!("Events: {}", kinds.join(", ")),
                                false,
                            );
                        } else {
                            row(ui, style.marker_other, "Events: none recorded".into(), true);
                        }
                        row(
                            ui,
                            style.marker_attention,
                            if attention > 0 {
                                format!(
                                    "Media attention: {} articles, {} outlets",
                                    detail.total_articles, detail.distinct_outlets
                                )
                            } else {
                                "Media attention: none".into()
                            },
                            attention == 0,
                        );
                        if alerts > 0 {
                            row(
                                ui,
                                style.marker_alert,
                                format!("Official alerts: {alerts}"),
                                false,
                            );
                        }
                        if chatter > 0 {
                            row(
                                ui,
                                style.marker_chatter,
                                format!("Chatter: {} posts (volume only)", detail.chatter_posts),
                                false,
                            );
                        }
                        if let Some(h) = detail.headlines.first() {
                            ui.add_space(4.0);
                            let mut text: String = h.headline.chars().take(110).collect();
                            if h.headline.chars().count() > 110 {
                                text.push('…');
                            }
                            ui.label(RichText::new(text).italics().color(crate::style::TEXT));
                        }
                        if events + attention + alerts + chatter == 0 {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Nothing reported here in this time window.")
                                    .color(TEXT_DIM),
                            );
                            if self.timeline.len != WindowLen::D7 {
                                widen = ui.button("Widen to 7 days").clicked();
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Full breakdown in the right panel · Esc closes")
                                .small()
                                .color(TEXT_DIM),
                        );
                    });
            });
        if close {
            self.region_popover = false;
        }
        if widen {
            self.timeline.len = WindowLen::D7;
            if self.timeline.auto_follow {
                self.sync_window_to_now();
            }
            self.mark_dirty();
        }
    }
}
