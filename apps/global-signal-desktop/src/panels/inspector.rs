//! Right-hand inspector: live-source status, top movers, the selected
//! region's detail and its event ledger, or the empty state.

use chrono::DateTime;
use core_types::SignalFamily;
use core_types::{AttributionSubject, attribution_for};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Vec2};

use crate::app::{App, LEDGER_PAGE_SIZE, Phase};
use crate::style::TEXT_DIM;

use super::{
    COARSE_SHARE_BADGE, badge, fmt_relative, fmt_ts, link_host, score_bar, web_url,
    youtube_search_url,
};

impl App {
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
}
