//! Bottom timeline strip and the full Timeline page.

use core_types::BUCKET_SECS;
use egui::RichText;

use crate::app::{App, TimelineRange, WindowLen};
use crate::style::TEXT_DIM;

use super::fmt_short;

impl App {
    pub fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("timeline")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(crate::style::PANEL_BG)
                    .stroke(egui::Stroke::new(1.0, crate::style::HAIRLINE))
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                let strip = if self.timeline_collapsed { 0.0 } else { 78.0 };
                self.timeline_content(ui, strip);
            });
    }

    /// The same timeline as the map's bottom strip, full-page: a taller
    /// histogram and the window controls, for reading the whole time axis at
    /// once. The map keeps its compact copy because the time window is how
    /// the map is used — this page is the roomier version, not a replacement.
    pub fn timeline_page(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.heading("Timeline");
            ui.label(
                RichText::new(
                    "Six-hour buckets across everything stored. The stacked bars are \
                     recorded events and official alerts; the two lines are media \
                     attention and aggregate chatter, each on its own scale. Hover a \
                     bar for its counts; click it to move the window there.",
                )
                .color(TEXT_DIM),
            );
            ui.add_space(8.0);
            self.timeline_content(ui, 220.0);
        });
    }

    /// One control bar (play · window length · now · the window itself ·
    /// history, custom range, fold) over the histogram strip. `strip_height`
    /// 0 folds the strip away.
    fn timeline_content(&mut self, ui: &mut egui::Ui, strip_height: f32) {
        let Some((extent_start, _extent_end)) = self.timeline_extent() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Timeline — waiting for the first live records").color(TEXT_DIM),
                );
            });
            return;
        };
        let total = self.timeline_total_buckets();
        let len = self.timeline.len.buckets(total);
        let max_start = (total - len).max(0);
        self.timeline.start_bucket = self.timeline.start_bucket.clamp(0, max_start);

        ui.horizontal(|ui| {
            let (icon, tip) = if self.timeline.playing {
                ("⏸", "Pause playback (Space)")
            } else {
                ("▶", "Play the window forward through history (Space)")
            };
            if ui
                .add_sized(
                    [30.0, 24.0],
                    egui::Button::new(RichText::new(icon).size(14.0)),
                )
                .on_hover_text(tip)
                .clicked()
            {
                self.timeline.playing = !self.timeline.playing;
                self.timeline.accum = 0.0;
                if self.timeline.playing {
                    // Starting playback is explicit manual navigation —
                    // an ingest tick mid-playback must not yank the
                    // scrub position back to "now".
                    self.timeline.auto_follow = false;
                }
            }

            let mut len_choice = self.timeline.len;
            let options: Vec<(WindowLen, &str, &str)> = WindowLen::CHOICES
                .iter()
                .map(|c| (*c, c.label(), "How much time the map shows at once"))
                .collect();
            if crate::style::segmented(ui, &mut len_choice, &options) {
                self.timeline.len = len_choice;
                if self.timeline.auto_follow {
                    self.sync_window_to_now();
                } else {
                    let len = self.timeline.len.buckets(total);
                    self.timeline.start_bucket =
                        self.timeline.start_bucket.min((total - len).max(0));
                }
                self.mark_dirty();
            }

            ui.add_space(6.0);
            if self.timeline.auto_follow {
                crate::style::dot_swatch(ui, crate::style::GOOD)
                    .on_hover_text("The window follows the current moment");
                ui.label(RichText::new("Live").color(crate::style::GOOD).strong())
                    .on_hover_text("The window follows the current moment");
            } else if ui
                .button("Back to now")
                .on_hover_text("Resume following the current moment (or double-click the strip)")
                .clicked()
            {
                self.timeline.auto_follow = true;
                self.sync_window_to_now();
                self.mark_dirty();
            }

            if let Some((ws, we)) = self.current_window() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{} – {} UTC", fmt_short(ws), fmt_short(we)))
                        .color(crate::style::TEXT_STRONG)
                        .size(13.5),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fold = if self.timeline_collapsed {
                    "▴"
                } else {
                    "▾"
                };
                if ui
                    .add_sized([26.0, 24.0], egui::Button::new(fold))
                    .on_hover_text(if self.timeline_collapsed {
                        "Show the activity strip"
                    } else {
                        "Hide the activity strip"
                    })
                    .clicked()
                {
                    self.timeline_collapsed = !self.timeline_collapsed;
                }
                if ui
                    .selectable_label(self.custom_range_open, "Custom range")
                    .on_hover_text("Type an exact start and end time")
                    .clicked()
                {
                    self.custom_range_open = !self.custom_range_open;
                }
                // How far back the strip may reach. Separate from the
                // window length: this bounds the whole reach (7 days by
                // default so UCDP's long record can't drag the strip back
                // years), while the window is the width selected within it.
                let mut range_choice = self.timeline.range;
                egui::ComboBox::from_id_salt("timeline-range")
                    .selected_text(range_choice.label())
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        for choice in TimelineRange::CHOICES {
                            ui.selectable_value(&mut range_choice, choice, choice.label());
                        }
                    });
                if range_choice != self.timeline.range {
                    self.set_timeline_range(range_choice);
                }
                ui.label(RichText::new("History").color(TEXT_DIM))
                    .on_hover_text("How far back the strip below reaches");
            });
        });

        if self.custom_range_open {
            ui.horizontal(|ui| {
                ui.label(RichText::new("From").color(TEXT_DIM));
                let start_edit = ui.add(
                    egui::TextEdit::singleline(&mut self.timeline.custom_start_input)
                        .hint_text("YYYY-MM-DD HH:MM")
                        .desired_width(130.0),
                );
                ui.label(RichText::new("to").color(TEXT_DIM));
                let end_edit = ui.add(
                    egui::TextEdit::singleline(&mut self.timeline.custom_end_input)
                        .hint_text("YYYY-MM-DD HH:MM")
                        .desired_width(130.0),
                );
                ui.label(RichText::new("UTC").color(TEXT_DIM));
                let applied_on_enter = (start_edit.lost_focus() || end_edit.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if start_edit.changed() || end_edit.changed() {
                    self.timeline.custom_range_error = None;
                }
                if ui.button("Apply").clicked() || applied_on_enter {
                    self.apply_custom_range();
                }
                if let Some(err) = &self.timeline.custom_range_error {
                    ui.label(RichText::new(err).color(crate::style::BAD));
                }
            });
        }

        if strip_height <= 0.0 {
            return;
        }
        ui.add_space(4.0);
        let highlight_ts = self.pinned_marker.as_ref().map(|m| m.point.ts_epoch_s);
        let input = crate::timeline_strip::StripInput {
            histogram: &self.timeline_histogram,
            style: &self.map.style,
            window_len_buckets: len,
            max_start,
            extent_start,
            bucket_secs: BUCKET_SECS,
            highlight_ts,
        };
        let strip_width = ui.available_width();
        match crate::timeline_strip::show(ui, strip_width, strip_height, &input, &mut self.timeline)
        {
            crate::timeline_strip::StripAction::None => {}
            crate::timeline_strip::StripAction::Moved => {
                // A drag/click scrub is explicit manual navigation, same as
                // starting playback or applying a typed custom range.
                self.timeline.auto_follow = false;
                self.timeline.playing = false;
                self.mark_dirty();
            }
            crate::timeline_strip::StripAction::FollowNow => {
                self.timeline.auto_follow = true;
                self.sync_window_to_now();
                self.mark_dirty();
            }
        }
    }
}
