//! Panels: top filter bar, bottom timeline, right inspector, central map,
//! and the ingest-log window.

use chrono::DateTime;
use egui::{Color32, Rect, RichText};

use crate::app::{App, Page};
use crate::style::{ACCENT, RAIL_BG, TEXT_DIM, section_header};

mod briefing;
mod filters;
mod headlines;
mod help;
mod inspector;
mod legend;
mod map;
mod search;
mod timeline;

/// Fill behind the selected nav row.
const NAV_SELECTED_BG: Color32 = Color32::from_rgb(44, 50, 68);

/// Above this share of coarse-precision (country/admin1) records, a cell's
/// detail gets a low-confidence badge.
const COARSE_SHARE_BADGE: f32 = 0.5;

const BADGE_BG: Color32 = Color32::from_rgb(72, 52, 20);
const BADGE_FG: Color32 = Color32::from_rgb(255, 196, 110);

/// "Sat 19 Dec 12:00" — the window label, readable at a glance.
fn fmt_short(epoch_s: i64) -> String {
    DateTime::from_timestamp(epoch_s, 0)
        .map(|dt| dt.format("%a %d %b %H:%M").to_string())
        .unwrap_or_else(|| format!("t={epoch_s}"))
}

fn fmt_ts(epoch_s: i64) -> String {
    DateTime::from_timestamp(epoch_s, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("t={epoch_s}"))
}

fn web_url(raw: &str) -> Option<url::Url> {
    let parsed = url::Url::parse(raw).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
        Some(parsed)
    } else {
        None
    }
}

fn link_host(raw: &str) -> String {
    web_url(raw)
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| "source".into())
}

fn youtube_search_url(query: &str) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
    format!("https://www.youtube.com/results?search_query={encoded}")
}

/// Compact relative time vs. `now` (both epoch seconds): "12s ago", "in 14m".
fn fmt_relative(epoch_s: i64, now: i64) -> String {
    let d = epoch_s - now;
    let mag = d.unsigned_abs();
    let unit = if mag < 60 {
        format!("{mag}s")
    } else if mag < 3600 {
        format!("{}m", mag / 60)
    } else if mag < 86_400 {
        format!("{}h", mag / 3600)
    } else {
        format!("{}d", mag / 86_400)
    };
    if d < 0 {
        format!("{unit} ago")
    } else {
        format!("in {unit}")
    }
}

/// Small amber low-confidence badge.
fn badge(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(format!(" {text} "))
            .small()
            .color(BADGE_FG)
            .background_color(BADGE_BG),
    );
}

/// One labeled score bar. All score components are in [0, 1].
fn score_bar(ui: &mut egui::Ui, label: &str, value: f32, text: String) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [86.0, 14.0],
            egui::Label::new(RichText::new(label).small().color(TEXT_DIM)),
        );
        ui.add(
            egui::ProgressBar::new(value.clamp(0.0, 1.0))
                .desired_height(13.0)
                .text(RichText::new(text).small()),
        );
    });
}

impl App {
    /// Left navigation rail. Every top-level page is one click away, and the
    /// application-wide live controls sit below the nav. Map-specific filters
    /// live in `map_filters_panel` on the Map page, so this rail only ever
    /// carries navigation and the controls that apply to the whole app
    /// (ingest runs regardless of what is on screen).
    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("sidebar")
            .resizable(false)
            .default_size(176.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(RAIL_BG)
                    .inner_margin(egui::Margin::symmetric(10, 12)),
            )
            .show(ui, |ui| {
                ui.label(
                    RichText::new("LIVE EARTH")
                        .size(15.0)
                        .strong()
                        .color(ACCENT),
                );
                ui.label(
                    RichText::new("SIGNALS")
                        .size(10.0)
                        .strong()
                        .color(Color32::from_rgb(118, 126, 142)),
                );
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                section_header(ui, "Pages");
                self.nav_item(
                    ui,
                    Page::Map,
                    "Map",
                    "Stored records: heatmap, markers, alerts.",
                );
                self.nav_item(
                    ui,
                    Page::Timeline,
                    "Timeline",
                    "The time window and per-bucket history at full size.",
                );
                self.nav_item(
                    ui,
                    Page::DailyEvents,
                    "Daily Events",
                    "A model-written summary of one day of stored records, with media \
                     attention and event data kept in separate sections.",
                );
                self.nav_item(
                    ui,
                    Page::Media,
                    "Media",
                    "Look up public video for one place and time window, and play it \
                     in the app. Fetched only when you ask; nothing is stored.",
                );
                self.nav_item(
                    ui,
                    Page::Settings,
                    "Settings",
                    "per-source state: compiled in, configured, cadence",
                );
                self.nav_item(ui, Page::About, "About", "attributions, licence, version");

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(4.0);

                section_header(ui, "Live");
                // Pause/resume network polling. Cached rows are always real;
                // the desktop runtime never loads synthetic fixtures.
                let mut online = self.online;
                if ui
                    .checkbox(&mut online, "Live updates")
                    .on_hover_text(
                        "Keep fetching the live feeds on their own schedules (Settings \
                         lists them). Turning this off pauses all scheduled downloads \
                         but keeps the data already fetched on the map.",
                    )
                    .changed()
                {
                    self.set_online(online);
                }
                if self.online
                    && ui
                        .button("↻ Refresh now")
                        .on_hover_text("Ask every feed for its latest data right now")
                        .clicked()
                {
                    self.fetch_now();
                }
                ui.add_space(6.0);
                self.source_status_label(ui);
            });
    }

    /// One full-width nav row: a frameless button that fills the rail when it
    /// is the selected page, with a left accent tick so the active page is
    /// legible at a glance rather than by colour alone.
    fn nav_item(&mut self, ui: &mut egui::Ui, page: Page, label: &str, hover: &str) {
        let selected = self.page == page;
        let fg = if selected {
            Color32::from_rgb(232, 236, 246)
        } else {
            ui.visuals().text_color()
        };
        let bg = if selected {
            NAV_SELECTED_BG
        } else {
            Color32::TRANSPARENT
        };
        let response = ui
            .add_sized(
                [ui.available_width(), 26.0],
                egui::Button::new(RichText::new(label).color(fg))
                    .fill(bg)
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(6.0),
            )
            .on_hover_text(hover);
        if selected {
            let tick = Rect::from_min_max(
                response.rect.left_center() - egui::vec2(0.0, 8.0),
                response.rect.left_center() + egui::vec2(3.0, 8.0),
            );
            ui.painter().rect_filled(tick, 2.0, ACCENT);
        }
        if response.clicked() {
            self.set_page(page);
        }
    }

    /// Settings as a page (sidebar → Settings) rather than a modal window.
    ///
    /// `settings_screen::show` borrows the app immutably (it reads status
    /// lines the worker already sent) and hands back the toggle the user
    /// flipped, which is applied here where `&mut self` is available.
    pub fn settings_page(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.heading("Settings");
            ui.add_space(4.0);
            crate::credentials::show(&mut self.keys, ui);
            ui.separator();
            let toggled = crate::settings_screen::show(self, ui);
            if let Some((source, on)) = toggled {
                self.set_source_enabled(source, on);
            }
        });
    }

    /// About as a page (sidebar → About): attributions, licence, version.
    pub fn about_page(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.heading("About");
            ui.add_space(4.0);
            crate::about::show(self, ui);
        });
    }

    pub fn log_window(&mut self, ctx: &egui::Context) {
        if !self.show_log_window {
            return;
        }
        let mut open = true;
        egui::Window::new("Ingest log")
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| {
                let Some((total, rows)) = &self.ingest_log else {
                    ui.label("no log loaded");
                    return;
                };
                ui.label(format!(
                    "{total} total records refused at normalization (most recent {}):",
                    rows.len()
                ));
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for row in rows {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    fmt_ts(row.ts_epoch_s),
                                    row.source
                                ))
                                .color(TEXT_DIM)
                                .small(),
                            );
                            ui.colored_label(Color32::from_rgb(255, 170, 120), &row.reason);
                            ui.label(RichText::new(&row.raw_excerpt).small().monospace());
                            ui.separator();
                        }
                    });
            });
        if !open {
            self.show_log_window = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::youtube_search_url;

    #[test]
    fn external_video_search_encodes_user_visible_context() {
        let search = youtube_search_url("Mexico City protest & safety");
        assert!(search.starts_with("https://www.youtube.com/results?search_query="));
        assert!(!search.contains(' '));
        let parsed = url::Url::parse(&search).unwrap();
        let query = parsed
            .query_pairs()
            .find(|(key, _)| key == "search_query")
            .map(|(_, value)| value.into_owned());
        assert_eq!(query.as_deref(), Some("Mexico City protest & safety"));
    }
}
