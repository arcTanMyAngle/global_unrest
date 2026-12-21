//! Panels: top filter bar, bottom timeline, right inspector, central map,
//! and the ingest-log window.

use chrono::DateTime;
use core_types::{AttributionSubject, attribution_for};
use core_types::{BUCKET_SECS, EventKind, SignalFamily};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Vec2};

use crate::app::{App, HeatMetric, LEDGER_PAGE_SIZE, Page, Phase, TimelineRange, WindowLen};
use crate::style::{ACCENT, RAIL_BG, TEXT_DIM, section_header};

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

                    if changed {
                        self.mark_dirty();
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
    fn source_status_label(&self, ui: &mut egui::Ui) {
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

    pub fn inspector_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(350.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(crate::style::PANEL_BG)
                    .inner_margin(egui::Margin::symmetric(12, 10)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        match self.selected_cell {
                            Some(cell) => self.inspector_selection(ui, cell),
                            None => Self::inspector_empty_state(ui),
                        }
                        ui.add_space(6.0);
                        ui.separator();
                        self.top_movers_panel(ui);
                        ui.add_space(6.0);
                        ui.separator();
                        self.inspector_status(ui);
                        ui.add_space(6.0);
                        ui.separator();
                        self.inspector_legend(ui);
                    });
            });
    }

    /// What to do next, when nothing is selected.
    fn inspector_empty_state(ui: &mut egui::Ui) {
        egui::Frame::default()
            .fill(crate::style::CARD_BG)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Pick a place")
                        .size(16.0)
                        .strong()
                        .color(crate::style::TEXT_STRONG),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Click anywhere on the map to see what is being reported \
                         there. Hover a marker for a quick look, or pick one of the \
                         top movers below.",
                    )
                    .color(TEXT_DIM),
                );
            });
    }

    /// Feeds: one clickable row per live source with its state at a glance;
    /// clicking a row unfolds its fetch times and attribution.
    fn inspector_status(&mut self, ui: &mut egui::Ui) {
        match &self.phase {
            Phase::Loading(msg) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(msg);
                });
                return;
            }
            Phase::Error(msg) => {
                ui.colored_label(crate::style::BAD, msg);
                return;
            }
            Phase::Ready => {}
        }
        let online = self
            .source_statuses
            .iter()
            .filter(|s| s.online && !s.degraded && !s.partial)
            .count();
        let trouble = self
            .source_statuses
            .iter()
            .filter(|s| s.online && (s.degraded || s.partial))
            .count();
        let off = self.source_statuses.iter().filter(|s| !s.online).count();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Feeds")
                    .size(15.0)
                    .strong()
                    .color(crate::style::TEXT_STRONG),
            );
            let mut parts = vec![format!("{online} live")];
            if trouble > 0 {
                parts.push(format!("{trouble} with problems"));
            }
            if off > 0 {
                parts.push(format!("{off} off"));
            }
            ui.label(RichText::new(parts.join(" · ")).color(TEXT_DIM));
        });
        ui.add_space(2.0);
        self.live_source_panel(ui);

        ui.add_space(4.0);
        let mut facts = vec![format!(
            "{} region-buckets in this window",
            self.bucket_count
        )];
        if let Some(r) = self.ingest_report {
            facts.push(format!("last batch +{} new", r.inserted));
        }
        if let Some(days) = self.retention_days {
            facts.push(format!("keeping {days} days"));
        }
        ui.label(RichText::new(facts.join(" · ")).color(TEXT_DIM));
        if let Some((total, _)) = &self.ingest_log
            && *total > 0
            && ui
                .link(format!("{total} records rejected at intake"))
                .on_hover_text("Open the ingest log")
                .clicked()
        {
            self.show_log_window = !self.show_log_window;
        }
        if let Some(status) = &self.export_status {
            ui.label(RichText::new(status).color(TEXT_DIM));
        }
    }

    /// Live-source rows. When a fetch fails the app keeps showing cached data
    /// and the row says so (M3 acceptance); the shape of the swatch carries
    /// the state too — filled for healthy, ring for trouble, faint ring for
    /// off — so it survives a grayscale screenshot.
    fn live_source_panel(&self, ui: &mut egui::Ui) {
        let now = chrono::Utc::now().timestamp();
        for s in &self.source_statuses {
            let (color, state) = if !s.online {
                (crate::style::TEXT_FAINT, "off".to_string())
            } else if s.degraded {
                (crate::style::WARN, "degraded".to_string())
            } else if s.partial {
                (crate::style::WARN, "partial".to_string())
            } else {
                let when = s
                    .last_success_epoch_s
                    .map(|t| format!(" · {}", fmt_relative(t, now)))
                    .unwrap_or_default();
                (crate::style::GOOD, format!("live{when}"))
            };

            let id = ui.make_persistent_id(("feed-row", s.name));
            let mut open = ui.data_mut(|d| *d.get_temp_mut_or(id, false));
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), egui::Sense::click());
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.clicked() {
                open = !open;
                ui.data_mut(|d| d.insert_temp(id, open));
            }
            let painter = ui.painter();
            if response.hovered() || open {
                painter.rect_filled(rect, 6.0, crate::style::CARD_BG);
            }
            let c = rect.left_center() + Vec2::new(12.0, 0.0);
            if s.online && !s.degraded && !s.partial {
                painter.circle_filled(c, 4.0, color);
            } else {
                painter.circle_stroke(c, 4.0, egui::Stroke::new(1.5, color));
            }
            painter.text(
                rect.left_center() + Vec2::new(24.0, 0.0),
                Align2::LEFT_CENTER,
                s.name,
                FontId::proportional(13.5),
                crate::style::TEXT,
            );
            painter.text(
                rect.right_center() - Vec2::new(24.0, 0.0),
                Align2::RIGHT_CENTER,
                &state,
                FontId::proportional(12.5),
                color,
            );
            painter.text(
                rect.right_center() - Vec2::new(8.0, 0.0),
                Align2::RIGHT_CENTER,
                if open { "▾" } else { "▸" },
                FontId::proportional(12.0),
                TEXT_DIM,
            );

            if !open {
                continue;
            }
            egui::Frame::default()
                .inner_margin(egui::Margin {
                    left: 24,
                    right: 8,
                    top: 2,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    ui.label(RichText::new(&s.detail).color(TEXT_DIM));
                    let mut times = Vec::new();
                    if let Some(t) = s.last_attempt_epoch_s {
                        times.push(format!("last fetch {}", fmt_relative(t, now)));
                    }
                    if let Some(t) = s.last_success_epoch_s {
                        times.push(format!("last success {}", fmt_relative(t, now)));
                    }
                    if let Some(t) = s.next_attempt_epoch_s {
                        times.push(format!("next {}", fmt_relative(t, now)));
                    }
                    if !times.is_empty() {
                        ui.label(RichText::new(times.join(" · ")).color(TEXT_DIM));
                    }
                    // From `core_types::attribution`, not restated here: a
                    // second copy is how a mandated citation goes stale in
                    // one place while looking correct in another. A citation
                    // may name the access date, so fill it from this fetch.
                    let attr = attribution_for(AttributionSubject::Source(s.source));
                    let accessed = s
                        .last_success_epoch_s
                        .and_then(|e| DateTime::from_timestamp(e, 0))
                        .map(|dt| dt.date_naive());
                    ui.label(
                        RichText::new(match attr.citation(accessed) {
                            Some(mandated) => format!("Data: {mandated}"),
                            None => {
                                format!("Data: {} — {}", attr.display_name, attr.licence_label)
                            }
                        })
                        .small()
                        .color(crate::style::TEXT_FAINT),
                    );
                });
        }
    }

    /// Human-readable name for a cell, from the bundled country polygons.
    /// Falls back to the cell id: over open ocean there is no country to name,
    /// and inventing one would be worse than showing the raw key.
    fn cell_label(&self, cell: u64) -> String {
        geo_utils::cell_center_lonlat(cell)
            .ok()
            .and_then(|(lon, lat)| self.countries.country_at(lon, lat))
            .map(|c| format!("{} ({})", c.name, c.iso_a3))
            .unwrap_or_else(|| format!("cell {cell:#x}"))
    }

    /// Ranked spike regions in the current window (docs/VISUALIZATION.md V2
    /// item 6). Sorted from the already-loaded buckets — this panel issues no
    /// query of its own. Clicking a row selects the cell and flies to it.
    fn top_movers_panel(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Top movers")
                .size(15.0)
                .strong()
                .color(crate::style::TEXT_STRONG),
        )
        .on_hover_text(
            "Strongest spike vs. each region's own 28-day baseline, within the \
             visible time window. 0.50 = normal for that region.",
        );
        if self.top_movers.is_empty() {
            ui.label(
                RichText::new(
                    "Nothing stands out against its own recent normal yet. Places \
                     need 7 days of history before they can be ranked.",
                )
                .color(TEXT_DIM),
            );
            return;
        }
        let id = ui.make_persistent_id("top-movers-all");
        let show_all = ui.data_mut(|d| *d.get_temp_mut_or(id, false));
        let limit = if show_all { usize::MAX } else { 5 };

        let mut clicked = None;
        for (m, series) in self.top_movers.iter().take(limit) {
            let selected = self.selected_cell == Some(m.h3_cell);
            let d = m.delta();
            let delta_txt = if d >= 0.0 {
                format!("+{d:.0}")
            } else {
                format!("{d:.0}")
            };
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), egui::Sense::click());
            let response = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!(
                    "spike {:.2} · {delta_txt} records vs {:.1} per 6 h baseline · {}\n\
                     Click to fly there.",
                    m.spike,
                    m.baseline,
                    fmt_ts(m.bucket_start)
                ));
            if response.hovered() || selected {
                ui.painter().rect_filled(
                    rect,
                    6.0,
                    if selected {
                        crate::style::ACCENT_WEAK
                    } else {
                        crate::style::CARD_BG
                    },
                );
            }
            ui.painter().text(
                rect.left_center() + Vec2::new(8.0, 0.0),
                Align2::LEFT_CENTER,
                self.cell_label(m.h3_cell),
                FontId::proportional(13.5),
                crate::style::TEXT,
            );
            ui.painter().text(
                rect.right_center() - Vec2::new(78.0, 0.0),
                Align2::RIGHT_CENTER,
                &delta_txt,
                FontId::proportional(12.5),
                crate::style::WARN,
            );
            // Shape only: each row's bars are scaled to that row's own peak,
            // so heights are never comparable between rows.
            let spark = Rect::from_min_size(
                Pos2::new(rect.right() - 70.0, rect.center().y - 7.0),
                Vec2::new(62.0, 14.0),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(spark), |ui| {
                crate::sparkline::mini(ui, 62.0, series);
            });
            if response.clicked() {
                clicked = Some(m.h3_cell);
            }
        }
        if self.top_movers.len() > 5 {
            let label = if show_all {
                "Show fewer".to_string()
            } else {
                format!("Show all {}", self.top_movers.len())
            };
            if ui.link(label).clicked() {
                ui.data_mut(|d| d.insert_temp(id, !show_all));
            }
        }
        if let Some(cell) = clicked {
            self.select_and_fly(cell);
        }
    }

    fn inspector_selection(&mut self, ui: &mut egui::Ui, cell: u64) {
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(
                    self.selected_label
                        .as_deref()
                        .unwrap_or("Open water / no country"),
                )
                .size(18.0)
                .strong()
                .color(crate::style::TEXT_STRONG),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clear = ui.button("Clear").on_hover_text("Deselect (Esc)").clicked();
            });
        });
        ui.label(
            RichText::new(format!(
                "H3 cell {cell:#x} · res 3 · in the selected time window"
            ))
            .color(TEXT_DIM)
            .small(),
        );
        if clear {
            self.clear_selection();
            return;
        }

        let Some(detail) = &self.detail else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("querying…");
            });
            return;
        };

        if detail.counts_by_kind.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Nothing recorded here in this time window.").color(TEXT_DIM));
            ui.label(
                RichText::new(
                    "Try a longer window in the timeline below, or pick a brighter spot \
                     on the map.",
                )
                .color(TEXT_DIM),
            );
            return;
        }

        // One section per family, never a combined total (CLAUDE.md product
        // rule 1, docs/SIGNAL_MODEL.md). The counts below are in four
        // different units and are deliberately never added together.
        let family_total = |family: SignalFamily| -> u32 {
            detail
                .counts_by_kind
                .iter()
                .filter(|(k, _)| k.family() == family)
                .map(|(_, c)| *c)
                .sum()
        };

        ui.add_space(6.0);
        ui.label(RichText::new("Media attention").strong());
        ui.label(format!(
            "{} attention records · {} articles · {} distinct outlets",
            family_total(SignalFamily::MediaAttention),
            detail.total_articles,
            detail.distinct_outlets
        ));

        ui.add_space(6.0);
        ui.label(RichText::new("Event data").strong());
        let mut any_events = false;
        for (kind, count) in &detail.counts_by_kind {
            if kind.family() == SignalFamily::RecordedEvent {
                any_events = true;
                ui.horizontal(|ui| {
                    crate::style::dot_swatch(ui, self.map.style.marker_color(*kind));
                    ui.label(format!("{} × {}", count, kind.label()));
                });
            }
        }
        if !any_events {
            ui.label(RichText::new("none in window").color(TEXT_DIM));
        }

        // Official alerts are events, but they are not unrest — they are a
        // jurisdiction issuing a warning. Separate heading so a busy weather
        // day cannot read as a busy unrest day.
        let alerts = family_total(SignalFamily::OfficialAlert);
        if alerts > 0 {
            ui.add_space(6.0);
            ui.label(RichText::new("Official alerts").strong());
            ui.horizontal(|ui| {
                crate::style::dot_swatch(ui, self.map.style.marker_alert);
                ui.label(format!("{alerts} issued by an official source"));
            });
        }

        // Aggregate chatter: counts of posts, with no author, text, or post
        // id behind them, and no claim that anything happened here.
        let chatter_rollups = family_total(SignalFamily::Chatter);
        if chatter_rollups > 0 {
            ui.add_space(6.0);
            ui.label(RichText::new("Aggregate chatter").strong());
            ui.horizontal(|ui| {
                crate::style::dot_swatch(ui, self.map.style.marker_chatter);
                ui.label(format!(
                    "{} posts across {chatter_rollups} aggregate windows",
                    detail.chatter_posts
                ));
            });
            ui.label(
                RichText::new("volume only · not coverage, not a report of an event")
                    .color(TEXT_DIM)
                    .size(11.0),
            );
        }

        // Video is opt-in: show only URLs carried by real source metadata as
        // candidates, and never fetch or autoplay third-party content. A
        // manual external search is available even when no direct link was
        // attached, but is labeled unverified rather than silently joined to
        // this region's events.
        ui.add_space(6.0);
        ui.label(RichText::new("Related video and source media").strong());
        let mut video_links = Vec::new();
        let mut source_links = Vec::new();
        for row in &detail.source_links {
            for source_url in &row.urls {
                if web_url(source_url).is_none() {
                    continue;
                } else if core_types::is_video_url(source_url) {
                    video_links.push((row, source_url));
                } else {
                    source_links.push((row, source_url));
                }
            }
        }

        if video_links.is_empty() {
            ui.label(
                RichText::new("No direct video URL is attached to these records.").color(TEXT_DIM),
            );
        } else {
            ui.label(format!(
                "{} video candidate{} from source metadata",
                video_links.len(),
                if video_links.len() == 1 { "" } else { "s" }
            ));
            for (row, source_url) in video_links.into_iter().take(10) {
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to("▶ open video ↗", source_url);
                    ui.label(
                        RichText::new(format!(
                            "{} · {} · {}",
                            link_host(source_url),
                            row.source,
                            fmt_ts(row.ts_epoch_s)
                        ))
                        .color(TEXT_DIM)
                        .small(),
                    );
                });
                if let Some(headline) = &row.headline {
                    ui.label(RichText::new(headline).small());
                }
            }
            ui.label(
                RichText::new(
                    "Candidate means the upstream record supplied the URL; review the footage and provenance before relying on it.",
                )
                .color(TEXT_DIM)
                .small(),
            );
        }

        let area = self.selected_label.as_deref().unwrap_or("selected area");
        let context = detail
            .source_links
            .iter()
            .find_map(|row| row.headline.as_deref())
            .or_else(|| detail.headlines.first().map(|row| row.headline.as_str()))
            .unwrap_or("incident event");
        let search_terms: String = format!("{area} {context} video")
            .chars()
            .take(220)
            .collect();
        ui.hyperlink_to(
            "search YouTube for related video ↗",
            youtube_search_url(&search_terms),
        );
        ui.label(
            RichText::new(
                "External search opens only when clicked. Its results are unverified and may show a different place, time, or event.",
            )
            .color(TEXT_DIM)
            .small(),
        );

        if !source_links.is_empty() {
            ui.collapsing(
                format!(
                    "source pages that may contain media ({})",
                    source_links.len()
                ),
                |ui| {
                    for (row, source_url) in source_links.into_iter().take(10) {
                        ui.horizontal_wrapped(|ui| {
                            ui.hyperlink_to(
                                format!("open {} ↗", link_host(source_url)),
                                source_url,
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · {}",
                                    row.source,
                                    row.kind.label(),
                                    fmt_ts(row.ts_epoch_s)
                                ))
                                .color(TEXT_DIM)
                                .small(),
                            );
                        });
                    }
                },
            );
        }

        // Score components — always all four, never only the combined number
        // (hard project rule; docs/SCORING.md).
        ui.add_space(6.0);
        ui.label(RichText::new("Signal components").strong());
        match &detail.scores {
            Some(s) => {
                if s.spike_cold_start {
                    badge(ui, "low confidence: baseline cold start (<7 days history)");
                }
                if detail.coarse_share > COARSE_SHARE_BADGE {
                    badge(
                        ui,
                        &format!(
                            "low confidence: {:.0}% coarse geocoding",
                            detail.coarse_share * 100.0
                        ),
                    );
                }
                score_bar(ui, "attention", s.attention, format!("{:.2}", s.attention));
                score_bar(ui, "unrest", s.unrest, format!("{:.2}", s.unrest));
                let spike_text = match detail.baseline_hint {
                    Some(b) => format!("{:.2} · baseline {b:.1}/6h · 0.50 = normal", s.spike),
                    None => format!("{:.2} · 0.50 = normal", s.spike),
                };
                score_bar(ui, "spike", s.spike, spike_text);
                score_bar(
                    ui,
                    "combined",
                    s.combined,
                    format!("{:.2} = 0.40·att + 0.45·unr + 0.15·spk", s.combined),
                );
                ui.label(
                    RichText::new(
                        "Composed from stored 6 h bucket scores, weighted by \
                         recency within the window (24 h half-life).",
                    )
                    .color(TEXT_DIM)
                    .small(),
                );
            }
            None => {
                ui.label(RichText::new("no bucket data in window").color(TEXT_DIM));
            }
        }

        self.region_sparkline(ui);

        ui.add_space(6.0);
        ui.label(RichText::new("Location confidence (mean)").strong());
        if detail.counts_by_kind.is_empty() {
            ui.label(RichText::new("N/A — no records in window").color(TEXT_DIM));
        } else {
            ui.add(
                egui::ProgressBar::new(detail.mean_confidence)
                    .text(format!("{:.0}%", f64::from(detail.mean_confidence) * 100.0)),
            );
        }

        if !detail.top_themes.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("Top themes").strong());
            ui.horizontal_wrapped(|ui| {
                for (theme, count) in &detail.top_themes {
                    ui.label(
                        RichText::new(format!("{theme} ({count})"))
                            .background_color(Color32::from_rgb(36, 42, 54))
                            .color(Color32::from_rgb(200, 206, 218)),
                    );
                }
            });
        }

        if !detail.headlines.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("Headlines (metadata only)").strong());
            for row in &detail.headlines {
                let color = self.map.style.marker_color(row.kind);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, "▪");
                    ui.label(
                        RichText::new(fmt_ts(row.ts_epoch_s))
                            .color(TEXT_DIM)
                            .small(),
                    );
                });
                ui.label(&row.headline);
                if !row.outlet_domains.is_empty() {
                    ui.label(
                        RichText::new(row.outlet_domains.join(", "))
                            .color(TEXT_DIM)
                            .small(),
                    );
                }
                ui.add_space(4.0);
            }
        }

        // Last: the ledger is the only unbounded-length section, so putting it
        // anywhere earlier would bury everything under it. The `detail` borrow
        // above is dead by here, which is what lets the page jump apply.
        if let Some(offset) = self.event_ledger(ui) {
            self.set_ledger_offset(offset);
        }
    }

    /// 28-day record history for the selected region with its own trailing
    /// median underneath (docs/VISUALIZATION.md V2 item 7a) — the spike
    /// component, made visible.
    fn region_sparkline(&self, ui: &mut egui::Ui) {
        let Some(span) = self.history_span else {
            return;
        };
        ui.add_space(6.0);
        ui.label(RichText::new("Region history (28 days)").strong());
        crate::sparkline::show(
            ui,
            ui.available_width(),
            &self.region_history,
            span,
            &self.map.style,
        );
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(self.map.style.marker_attention, "▪");
            ui.label(RichText::new("attention").color(TEXT_DIM).small());
            ui.colored_label(crate::sparkline::EVENTS_FILL, "▪");
            ui.label(RichText::new("events").color(TEXT_DIM).small());
            ui.colored_label(crate::sparkline::BAND_LINE, "▬");
            ui.label(RichText::new("trailing median").color(TEXT_DIM).small());
        });
        ui.label(
            RichText::new(
                "Bar height is records per 6 h — the same quantity the baseline is \
                 a median of and the spike score is computed from — split so the \
                 attention and event shares stay distinct. Buckets with too little \
                 history behind them show a tick instead of a band: no baseline, \
                 no anomaly claim.",
            )
            .color(TEXT_DIM)
            .small(),
        );
    }

    /// Paginated ledger of the region's **discrete events** in the window
    /// (docs/VISUALIZATION.md V2 item 7b). Returns a requested page offset.
    ///
    /// Attention rows cannot appear here — `storage::region_events` excludes
    /// them in SQL, keeping the attention/event separation off the UI's
    /// good behaviour.
    fn event_ledger(&self, ui: &mut egui::Ui) -> Option<usize> {
        ui.add_space(8.0);
        ui.separator();
        ui.label(RichText::new("Event ledger").strong());
        let Some(page) = &self.ledger else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("querying…").color(TEXT_DIM).small());
            });
            return None;
        };
        if page.total == 0 {
            ui.label(
                RichText::new(
                    "No discrete event records for this region in the current window. \
                     Media attention is listed separately above — it is never an event.",
                )
                .color(TEXT_DIM)
                .small(),
            );
            return None;
        }

        let first = page.offset + 1;
        let last = page.offset + page.rows.len();
        ui.label(
            RichText::new(format!("{first}–{last} of {} · newest first", page.total))
                .color(TEXT_DIM)
                .small(),
        );

        for row in &page.rows {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                // The map's own encoding, reused: kind color, source shape.
                crate::style::glyph_swatch(
                    ui,
                    renderer::MarkerGlyph::for_source(row.source),
                    self.map.style.marker_color(row.kind),
                );
                ui.label(RichText::new(row.kind.label()).small().strong());
                ui.label(
                    RichText::new(format!(
                        "{} · {} · {}",
                        fmt_ts(row.ts_epoch_s),
                        row.source.as_str(),
                        row.precision.label()
                    ))
                    .color(TEXT_DIM)
                    .small(),
                );
            });
            // The source's own label lands here; no article or report body is
            // ever fetched or stored, so there is nothing else this could show.
            if let Some(headline) = &row.headline {
                ui.label(RichText::new(headline).small());
            }
            let mut facts = Vec::new();
            if let Some(sev) = row.severity {
                facts.push(format!("severity {sev:.2}"));
            }
            facts.push(format!("confidence {:.0}%", row.confidence * 100.0));
            if !row.outlet_domains.is_empty() {
                facts.push(row.outlet_domains.join(", "));
            }
            ui.label(RichText::new(facts.join(" · ")).color(TEXT_DIM).small());
            ui.horizontal_wrapped(|ui| {
                for url in row.urls.iter().filter(|u| web_url(u).is_some()).take(3) {
                    ui.hyperlink_to(RichText::new(format!("{} ↗", link_host(url))).small(), url);
                }
            });
        }

        // Paging, never an unbounded scroll: the query itself is limited to
        // one page, so an enormous region cannot drag the frame down.
        let mut jump = None;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let has_prev = page.offset > 0;
            let has_next = (last as u64) < page.total;
            if ui
                .add_enabled(has_prev, egui::Button::new("← newer"))
                .clicked()
            {
                jump = Some(page.offset.saturating_sub(LEDGER_PAGE_SIZE));
            }
            if ui
                .add_enabled(has_next, egui::Button::new("older →"))
                .clicked()
            {
                jump = Some(page.offset + LEDGER_PAGE_SIZE);
            }
        });
        jump
    }

    /// Horizontal color strip sampled from `color`, with a caption at each end.
    fn legend_ramp(
        ui: &mut egui::Ui,
        left: &str,
        right: &str,
        color: impl Fn(f32) -> egui::Color32,
    ) {
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width().min(220.0), 12.0),
            egui::Sense::hover(),
        );
        let painter = ui.painter();
        let steps = 32;
        for i in 0..steps {
            let t0 = i as f32 / steps as f32;
            let t1 = (i + 1) as f32 / steps as f32;
            let seg = Rect::from_min_max(
                Pos2::new(rect.min.x + rect.width() * t0, rect.min.y),
                Pos2::new(rect.min.x + rect.width() * t1, rect.max.y),
            );
            painter.rect_filled(seg, 0.0, color((t0 + t1) / 2.0));
        }
        painter.text(
            rect.left_bottom() + Vec2::new(0.0, 2.0),
            Align2::LEFT_TOP,
            left,
            FontId::proportional(10.0),
            TEXT_DIM,
        );
        painter.text(
            rect.right_bottom() + Vec2::new(0.0, 2.0),
            Align2::RIGHT_TOP,
            right,
            FontId::proportional(10.0),
            TEXT_DIM,
        );
        ui.add_space(12.0);
    }

    fn sequential_heat_legend(&self, ui: &mut egui::Ui) {
        let metric = match self.filters.heat_metric {
            HeatMetric::Attention => "media attention",
            HeatMetric::Events => "event count",
            HeatMetric::Diversity => "source diversity (peak distinct outlets / 6 h)",
            HeatMetric::Divergence => unreachable!("has its own legend"),
        };
        ui.label(RichText::new(format!("Heatmap · {metric} (log scale)")).small());
        Self::legend_ramp(ui, "low", "high", renderer::heat_color);
    }

    /// docs/VISUALIZATION.md V2 item 5. The reading *and* its caveat — this
    /// layer is a picture of coverage bias, so it must not be presented as a
    /// picture of the world (docs/SAFETY_AND_PRIVACY.md § "Known biases").
    fn divergence_legend(&self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Heatmap · attention ↔ unrest divergence").small());
        Self::legend_ramp(ui, "events lead", "attention leads", |t| {
            renderer::divergence_color(t * 2.0 - 1.0)
        });
        ui.label(
            RichText::new(
                "Each cell's media-attention and unrest components are ranked \
                 separately against every other cell in this window; the color is \
                 the gap between the two ranks. Violet = attention outruns the \
                 event record (covered, but little happening on the ground). \
                 Teal = events outrun attention (happening, but little covered).",
            )
            .color(TEXT_DIM)
            .small(),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            crate::style::region_swatch(
                ui,
                renderer::divergence_color(0.0)
                    .gamma_multiply(renderer::DIVERGENCE_NO_DATA_DIM + 0.4),
            );
            ui.label(
                RichText::new("dimmed — one channel has no records here, so nothing is claimed")
                    .color(TEXT_DIM)
                    .small(),
            );
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Read this as a map of our own coverage, not of the world. Media \
                 density varies enormously by language and region, and this \
                 project's attention feed is geocoded to the publisher's country \
                 — so a teal cell may be genuinely under-reported, or simply \
                 outside what our sources index. Ranks are relative to the \
                 visible window: change the window and every cell can move. \
                 See docs/SAFETY_AND_PRIVACY.md § \"Known biases\".",
            )
            .color(TEXT_DIM)
            .small(),
        );
    }

    /// Small caption above a legend group.
    fn legend_group(ui: &mut egui::Ui, title: &str) {
        ui.add_space(8.0);
        ui.label(RichText::new(title).strong().small());
    }

    /// One swatch + label row, with the swatch painted by `draw`.
    fn legend_row(
        ui: &mut egui::Ui,
        draw: impl FnOnce(&mut egui::Ui),
        text: &str,
        note: Option<&str>,
    ) {
        ui.horizontal(|ui| {
            draw(ui);
            ui.label(RichText::new(text).small());
            if let Some(note) = note {
                ui.label(RichText::new(note).color(TEXT_DIM).small());
            }
        });
    }

    /// The full encoding reference (docs/VISUALIZATION.md V3 item 8).
    ///
    /// Collapsible and open by default: it is long on purpose — every channel
    /// on the map is documented here, including the ones that mean "we are not
    /// claiming anything" — but it sits under the region inspector, so a user
    /// who has read it once should be able to fold it away.
    fn inspector_legend(&self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(
            RichText::new("Legend")
                .size(15.0)
                .strong()
                .color(crate::style::TEXT_STRONG),
        )
        .default_open(false)
        .show_unindented(ui, |ui| self.legend_body(ui));
    }

    fn legend_body(&self, ui: &mut egui::Ui) {
        let style = &self.map.style;

        Self::legend_group(ui, "Marker color — what kind of thing");
        // Each kind carries its family, because the family is what says how to
        // read the number attached to the marker: a chatter marker counts
        // posts and an attention marker counts articles, and those are never
        // the same quantity (docs/SIGNAL_MODEL.md). `Measurement` is declared
        // in the contract but has no source and no lane, so listing it would
        // promise a channel the map never draws.
        for kind in EventKind::ALL
            .into_iter()
            .filter(|k| *k != EventKind::Measurement)
        {
            let note = format!(
                "{} \u{b7} counted in {}",
                kind.family().label(),
                kind.family().volume_unit().label(2)
            );
            Self::legend_row(
                ui,
                |ui| {
                    crate::style::glyph_swatch(
                        ui,
                        renderer::MarkerGlyph::Diamond,
                        style.marker_color(kind),
                    );
                },
                kind.label(),
                Some(&note),
            );
        }

        Self::legend_group(ui, "Marker shape — which feed reported it");
        for glyph in renderer::MarkerGlyph::ALL {
            Self::legend_row(
                ui,
                |ui| {
                    crate::style::glyph_swatch(ui, glyph, Color32::from_rgb(210, 214, 224));
                },
                glyph.source_label(),
                None,
            );
        }
        ui.label(
            RichText::new(
                "Color and shape are independent: Bluesky and Telegram both \
                 report aggregate chatter, so they share that fill and are told \
                 apart only by their shape.",
            )
            .color(TEXT_DIM)
            .small(),
        );

        Self::legend_group(ui, "Marker size — severity");
        ui.horizontal(|ui| {
            for sev in [0.0f32, 0.5, 1.0] {
                crate::style::severity_swatch(ui, sev, style.marker_conflict);
            }
            ui.label(
                RichText::new("source-reported severity (e.g. UCDP fatalities)")
                    .color(TEXT_DIM)
                    .small(),
            );
        });
        ui.label(
            RichText::new(
                "Records with no severity fall back to sizing by article count. \
                 Size is never a claim about importance.",
            )
            .color(TEXT_DIM)
            .small(),
        );

        Self::legend_group(ui, "Overlays");
        Self::legend_row(
            ui,
            |ui| {
                crate::style::ring_swatch(ui, style.halo_color);
            },
            "Spike halo",
            Some("cell clearly above its own trailing baseline"),
        );
        Self::legend_row(
            ui,
            |ui| {
                crate::style::alert_swatch(
                    ui,
                    renderer::alert_color(0.9)
                        .gamma_multiply(f32::from(style.alert_alpha) / 255.0 + 0.35),
                    style.alert_outline,
                );
            },
            "NOAA/NWS weather alert",
            Some("US only"),
        );
        ui.horizontal(|ui| {
            for s in [0.0f32, 0.5, 1.0] {
                crate::style::region_swatch(ui, renderer::alert_color(s));
            }
            ui.label(
                RichText::new("alert severity: none claimed → extreme")
                    .color(TEXT_DIM)
                    .small(),
            );
        });
        ui.label(
            RichText::new(
                "Weather alerts get a cool palette and a dashed outline no other \
                 layer uses, so a storm warning is never read as unrest. Their \
                 darkest tint means the alert carried no severity rating — not \
                 that it is mild.",
            )
            .color(TEXT_DIM)
            .small(),
        );

        Self::legend_group(ui, "Heatmap");
        if self.filters.heat_metric == HeatMetric::Divergence {
            self.divergence_legend(ui);
        } else {
            self.sequential_heat_legend(ui);
        }

        Self::legend_group(ui, "Precision — what may be drawn where");
        Self::legend_row(
            ui,
            |ui| {
                crate::style::glyph_swatch(ui, renderer::MarkerGlyph::Diamond, style.marker_other);
            },
            "City / exact",
            Some("drawn as a point"),
        );
        Self::legend_row(
            ui,
            |ui| {
                crate::style::region_swatch(ui, renderer::heat_color(0.6));
            },
            "Country / admin",
            Some("shades a region, never a point"),
        );
        ui.label(
            RichText::new(
                "A country-precision record is placed at a centroid we did not \
                 observe, so drawing it as a dot would invent a location. NOAA \
                 and IODA are region-only for exactly this reason, which is why \
                 neither has a marker shape.",
            )
            .color(TEXT_DIM)
            .small(),
        );

        ui.add_space(12.0);
        let update_state = if self.online {
            "Live updates are enabled."
        } else {
            "Live updates are paused; cached real data remains visible."
        };
        let data_note = format!(
            "Media attention is an imperfect, biased proxy — not ground truth. \
             Attention and event data are computed and shown separately. \
             The desktop stores and displays live-source data only. {update_state}"
        );
        ui.label(RichText::new(data_note).color(TEXT_DIM).small());
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Basemap: Natural Earth (public domain). Data sources: GDELT, \
                 UCDP, Wikipedia Current events, city open-data crime portals, \
                 NOAA/NWS, IODA, Bluesky, and Telegram.",
            )
            .color(TEXT_DIM)
            .small(),
        );
    }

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
