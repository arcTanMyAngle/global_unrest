//! The "Daily Events" page: one cached model-written digest per UTC calendar
//! day, replaceable by an explicit regeneration — laid out to read like a
//! newspaper, because the model is asked to write like one.
//!
//! This is the project's only *interpretive* surface — everywhere else the UI
//! paints stored records, here a language model writes prose about them. Two
//! consequences shape this file:
//!
//! 1. **The two sections are drawn separately and always with their counts.**
//!    Media attention and event data get their own headed blocks, each
//!    labelled with the number of records it was written from. The schema, the
//!    cache table, and the storage queries already enforce the split (see
//!    `daily_digest::output_schema` and `migrations/0003_daily_digest.sql`);
//!    this is the last of the four layers, and the only one the reader sees.
//! 2. **Generated text is framed as generated.** The byline (model,
//!    generation time) sits above the prose, not buried under it, and the
//!    caveat about media attention being a biased proxy is part of the page
//!    rather than something the model may or may not have said.
//!
//! The print-paper look is carried entirely by frames, rules, and type
//! scale — no images, no textures — so a frame's work is the few painter
//! calls egui was going to make anyway.

use std::time::Instant;

use daily_digest::{DayDigest, DayKey};
use egui::{
    Align2, Color32, CursorIcon, FontId, Frame, Margin, Rect, RichText, Sense, Stroke, TextStyle,
    Vec2,
};
use storage::DigestDay;

use crate::app::{App, Page};
use crate::style::{
    ACCENT, ACCENT_WEAK, BAD, CARD_BG, GOOD, HAIRLINE, PANEL_BG, TEXT, TEXT_DIM, TEXT_FAINT,
    TEXT_STRONG, WARN,
};

/// Page chrome, taken from the shared palette so this page reads as the same
/// app as the map: the "paper" is the content-panel ground, the section
/// plates are cards on it.
const PAPER: Color32 = PANEL_BG;
const SECTION_BG: Color32 = CARD_BG;
const RULE: Color32 = HAIRLINE;
/// The ink the prose is printed in: a shade warmer and brighter than body
/// text, so the column — not the chrome — is what the eye rests on.
const INK: Color32 = Color32::from_rgb(226, 222, 210);
/// The two sections' colours are a data encoding (attention vs. events, the
/// same pair the Media page uses for news vs. posts), so they stay local.
const HEADING_ATTENTION: Color32 = Color32::from_rgb(150, 190, 255);
const HEADING_EVENTS: Color32 = Color32::from_rgb(255, 176, 120);
/// The drop cap borrows the ink of the paper itself.
const DROP_CAP: Color32 = INK;
/// Text on the accent-filled primary button.
// TODO(style): a shared `ON_ACCENT` token (the Media page defines the same).
const ON_ACCENT: Color32 = Color32::from_rgb(14, 16, 22);

/// Days offered in the picker. A digest is a daily overview, so a couple of
/// months of history is more than any reader works through — and every extra
/// row is a day the user could spend an API call on by accident.
pub const DAY_LIMIT: usize = 60;

/// One frame's horizontal edge insets for the reading column. egui re-runs
/// this every frame, so the column tracks the window with no resize handling
/// and no stored layout state.
const COLUMN_MIN_MARGIN: f32 = 28.0;
const COLUMN_MAX_WIDTH: f32 = 780.0;

/// Height of one day row in the picker — two lines, a comfortable target.
const DAY_ROW_HEIGHT: f32 = 44.0;

/// The client gives a generation this long before failing it
/// (`daily_digest::live`), so the page can say so honestly.
const GENERATION_GIVE_UP_SECS: u64 = 180;

/// Which days the picker lists. Kept in egui's per-session memory rather
/// than on `App`: it is view state, and it resets with the app.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DayFilter {
    #[default]
    All,
    Written,
}

impl App {
    /// The whole page: day picker on the left, the selected day's digest in
    /// the centre. Called instead of the map panels, so the map's timeline
    /// and inspector are not on screen at all here.
    pub fn daily_events_page(&mut self, ui: &mut egui::Ui) {
        // Open on something rather than a blank page: the newest day that
        // already has an edition, else the newest day. This only reads the
        // local cache — nothing is sent anywhere until "Write" is clicked.
        if self.digest_day.is_none() {
            let pick = self
                .digest_days
                .iter()
                .find(|d| d.cached)
                .or(self.digest_days.first())
                .map(|d| d.day);
            if let Some(day) = pick {
                self.select_digest_day(day);
            }
        }

        // ←/→ step through days, unless a text field has the keyboard.
        if ui.memory(|m| m.focused().is_none()) {
            let (older, newer) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowDown),
                    i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowUp),
                )
            });
            if older {
                self.step_digest_day(1);
            }
            if newer {
                self.step_digest_day(-1);
            }
        }

        // Panel order: side first, central last (egui 0.35).
        egui::Panel::left("digest_days")
            .resizable(true)
            .default_size(270.0)
            .show(ui, |ui| {
                self.day_picker(ui);
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(PAPER))
            .show(ui, |ui| {
                // The reading column: full width while narrow, capped and
                // centred once wide — measured from the live width each
                // frame, so resizing costs nothing but the frames that were
                // being painted anyway.
                let avail = ui.available_width();
                let column = avail.min(COLUMN_MAX_WIDTH);
                let side = ((avail - column) / 2.0).max(COLUMN_MIN_MARGIN);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // `Margin` is i8-per-side, far too small for a wide
                        // window's gutters — and a horizontal strip or a
                        // nested Frame would both break the column's
                        // top-down flow. `allocate_new_ui` gives the column
                        // its own bounded, offset child Ui instead, which
                        // keeps vertical layout intact at any width.
                        ui.add_space(6.0);
                        let width = ui.available_width();
                        let (id, rect) =
                            ui.allocate_space(Vec2::new(width, ui.available_height().max(1.0)));
                        let column_rect = egui::Rect::from_min_size(
                            rect.min + Vec2::new(side, 0.0),
                            Vec2::new(column, rect.height()),
                        );
                        let mut column_ui =
                            ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(column_rect));
                        self.digest_body(&mut column_ui);
                    });
            });

        // The generation clock must tick on its own; the worker only wakes
        // the UI when it answers.
        if self.digest_busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    /// Move the selection `delta` rows down the newest-first day list
    /// (`+1` = an older day, `-1` = a newer one).
    fn step_digest_day(&mut self, delta: isize) {
        let Some(current) = self.digest_day else {
            return;
        };
        let Some(i) = self.digest_days.iter().position(|d| d.day == current) else {
            return;
        };
        if let Some(next) = i
            .checked_add_signed(delta)
            .and_then(|n| self.digest_days.get(n))
        {
            self.select_digest_day(next.day);
        }
    }

    /// The left rail: which days exist, which are already written, and a
    /// filter down to the written ones (the useful view without a key).
    fn day_picker(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Days").size(18.0).strong().color(TEXT_STRONG));
        ui.label(
            RichText::new("UTC calendar days with stored records, newest first.")
                .small()
                .color(TEXT_DIM),
        );
        let filter_id = ui.make_persistent_id("digest-day-filter");
        let mut filter: DayFilter = ui.data_mut(|d| *d.get_temp_mut_or_default(filter_id));
        let written = self.digest_days.iter().filter(|d| d.cached).count();
        ui.add_space(4.0);
        let written_label = format!("Written ({written})");
        if crate::style::segmented(
            ui,
            &mut filter,
            &[
                (DayFilter::All, "All days", "every day with stored records"),
                (
                    DayFilter::Written,
                    written_label.as_str(),
                    "only days that already have an edition — free to reopen",
                ),
            ],
        ) {
            ui.data_mut(|d| d.insert_temp(filter_id, filter));
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.0, GOOD);
            ui.label(
                RichText::new("edition written — reopening is free")
                    .small()
                    .color(TEXT_DIM),
            );
        });
        ui.add_space(4.0);

        if self.digest_days.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("No stored records yet.").color(TEXT));
            ui.label(
                RichText::new(
                    "Turn on Live updates and let the sources run for a while; \
                     each UTC day with records shows up here.",
                )
                .small()
                .color(TEXT_DIM),
            );
            return;
        }
        let days: Vec<DigestDay> = self
            .digest_days
            .iter()
            .filter(|d| filter == DayFilter::All || d.cached)
            .copied()
            .collect();
        if days.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("No editions written yet.").color(TEXT_DIM));
            return;
        }
        let today = chrono::Utc::now().date_naive();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for day in &days {
                    let selected = self.digest_day == Some(day.day);
                    if day_row(ui, day, selected, today).clicked() {
                        self.select_digest_day(day.day);
                    }
                }
            });
    }

    /// The reading pane for the selected day: masthead, then the day's
    /// column.
    fn digest_body(&mut self, ui: &mut egui::Ui) {
        self.masthead(ui);

        let Some(day) = self.digest_day else {
            ui.add_space(18.0);
            ui.label(
                RichText::new(if self.digest_days.is_empty() {
                    "Nothing to write about yet — the day list fills as live sources store records."
                } else {
                    "Pick a day on the left to open its edition."
                })
                .italics()
                .color(TEXT_DIM),
            );
            return;
        };

        let counts = self.digest_days.iter().find(|d| d.day == day).copied();
        self.front_page_head(ui, day, counts);
        let have = self.digest.as_ref().is_some_and(|d| d.day_utc == day);
        self.digest_actions(ui, day, counts, have);

        if let Some(err) = self.digest_error.clone() {
            ui.add_space(8.0);
            self.error_card(ui, day, &err);
        }

        ui.add_space(10.0);
        match self.digest.clone() {
            Some(digest) if digest.day_utc == day => self.digest_sections(ui, &digest),
            _ if self.digest_generating == Some(day)
                || (self.digest_busy() && self.digest_generating.is_none()) =>
            {
                self.generating_card(ui, day);
            }
            _ if self.digest_loading() => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("opening the saved edition…").color(TEXT_DIM));
                });
            }
            _ => {}
        }
        // Forget the generation clock once nothing is in flight for this
        // day, so the next attempt starts from zero.
        if self.digest_generating != Some(day) && !self.digest_busy() {
            ui.data_mut(|d| d.remove::<Instant>(egui::Id::new(("digest-started", day.0))));
        }
    }

    /// The paper's nameplate and standing line — always on screen, with or
    /// without a day selected, so the page reads as a paper even before it
    /// has an edition in it.
    fn masthead(&self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(4.0);
            ui.label(
                RichText::new("DAILY EVENTS")
                    .font(FontId::proportional(30.0))
                    .strong()
                    .color(INK),
            );
            ui.label(
                RichText::new(
                    "one AI-written edition per UTC day, from this app's own stored records",
                )
                .small()
                .italics()
                .color(TEXT_DIM),
            );
        });
        // The classic nameplate rule: one heavy line, one hairline beneath.
        ui.add_space(6.0);
        rule(ui, 2.5);
        ui.add_space(2.0);
        rule(ui, 0.75);
        ui.add_space(6.0);
    }

    /// Dateline with older/newer steppers, then the day's two figures — set
    /// side by side but never added together.
    fn front_page_head(&mut self, ui: &mut egui::Ui, day: DayKey, counts: Option<DigestDay>) {
        let index = self.digest_days.iter().position(|d| d.day == day);
        let has_older = index.is_some_and(|i| i + 1 < self.digest_days.len());
        let has_newer = index.is_some_and(|i| i > 0);
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 46.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let step_w = 86.0;
                let older = ui
                    .add_enabled(
                        has_older,
                        egui::Button::new("← Older").min_size(Vec2::new(step_w, 28.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("previous day (← key)");
                let mid = (ui.available_width() - step_w - ui.spacing().item_spacing.x).max(10.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(mid, 44.0),
                    egui::Layout::top_down(egui::Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(day.0.format("%A, %B %-d, %Y").to_string())
                                .font(FontId::proportional(22.0))
                                .strong()
                                .color(INK),
                        );
                        ui.label(
                            RichText::new(format!("{} · UTC edition", day.key()))
                                .small()
                                .color(TEXT_DIM),
                        );
                    },
                );
                let newer = ui
                    .add_enabled(
                        has_newer,
                        egui::Button::new("Newer →").min_size(Vec2::new(step_w, 28.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("next day (→ key)");
                if older.clicked() {
                    self.step_digest_day(1);
                }
                if newer.clicked() {
                    self.step_digest_day(-1);
                }
            },
        );

        if let Some(c) = counts {
            ui.add_space(8.0);
            // The day's figures, set as a stat band — a centred row with a
            // rule above and below, so it reads as furniture, not prose.
            // There is deliberately no total: the two are never one figure.
            rule(ui, 0.75);
            ui.add_space(6.0);
            let att = format_count(c.attention_records);
            let evt = format_count(c.event_records);
            ui.columns(2, |cols| {
                cols[0].vertical_centered(|ui| {
                    stat(ui, "media-attention records", &att, HEADING_ATTENTION);
                });
                cols[1].vertical_centered(|ui| {
                    stat(ui, "event records", &evt, HEADING_EVENTS);
                });
            });
            ui.add_space(6.0);
            rule(ui, 0.75);
        }
        ui.add_space(4.0);
    }

    /// The one action on the page, stated with its cost: write (or
    /// regenerate) this day's edition — or, without a key, what to do about
    /// that. Regenerating is deliberately the quieter button: it spends
    /// another API call and overwrites the cached row.
    fn digest_actions(
        &mut self,
        ui: &mut egui::Ui,
        day: DayKey,
        counts: Option<DigestDay>,
        have: bool,
    ) {
        let empty_day = counts.is_some_and(|c| c.attention_records + c.event_records == 0);
        let busy = self.digest_busy();
        ui.add_space(6.0);

        if !self.digest_handle.available() {
            if have {
                ui.label(
                    RichText::new(
                        "Saved edition. Writing new ones needs a Google Gemini key \
                         (Settings → Set up keys).",
                    )
                    .small()
                    .color(TEXT_DIM),
                );
                return;
            }
            if self.digest_loading() {
                return;
            }
            let written = self.digest_days.iter().filter(|d| d.cached).count();
            let mut open_settings = false;
            notice_card(ui, |ui| {
                ui.label(
                    RichText::new("No edition for this day yet")
                        .strong()
                        .color(TEXT_STRONG),
                );
                ui.label(RichText::new(crate::digest::unavailable_reason()).color(TEXT));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    open_settings = ui
                        .add(card_button("Open Settings"))
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked();
                    if written > 0 {
                        ui.label(
                            RichText::new(format!(
                                "{written} written day{} can be read now — pick \"Written\" on the left.",
                                if written == 1 { "" } else { "s" }
                            ))
                            .small()
                            .color(TEXT_DIM),
                        );
                    }
                });
            });
            if open_settings {
                self.set_page(Page::Settings);
            }
            return;
        }

        if empty_day {
            ui.label(
                RichText::new("Nothing stored for this day — nothing to write from.")
                    .color(TEXT_DIM),
            );
            return;
        }

        let hover = "Sends this day's aggregate counts and record fields (never \
                     row-level chatter or ACLED) to Google's Gemini API and saves \
                     the result on this computer. One call per click.";
        if have {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Saved edition — reopening it is free.")
                        .small()
                        .color(TEXT_DIM),
                );
                let regen = ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(RichText::new("Regenerate").small()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(format!(
                        "{hover}\nRegenerating spends another call and replaces this edition."
                    ));
                if regen.clicked() {
                    self.start_digest(day);
                }
            });
            return;
        }

        if let Some(other) = self.digest_generating
            && other != day
        {
            ui.label(
                RichText::new(format!(
                    "The {} edition is being written — one at a time. This day can be \
                     written once it lands.",
                    other.key()
                ))
                .color(TEXT_DIM),
            );
            return;
        }
        if busy || self.digest_loading() {
            // The generating card below carries the state; no second button.
            return;
        }
        let mut write = false;
        notice_card(ui, |ui| {
            ui.label(
                RichText::new("No edition for this day yet")
                    .strong()
                    .color(TEXT_STRONG),
            );
            ui.label(
                RichText::new(
                    "Google Gemini can write one from this day's stored records — one \
                     API call, usually under a minute. It's saved here afterwards, so \
                     reopening it is free.",
                )
                .color(TEXT),
            );
            ui.add_space(6.0);
            write = ui
                .add(
                    egui::Button::new(
                        RichText::new("Write this day's edition")
                            .strong()
                            .color(ON_ACCENT),
                    )
                    .fill(ACCENT)
                    .min_size(Vec2::new(220.0, 34.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(hover)
                .clicked();
        });
        if write {
            self.start_digest(day);
        }
    }

    /// The wait, made visible: who is writing, a running clock, an honest
    /// limit, and the edition's two-section shape before the text lands.
    fn generating_card(&self, ui: &mut egui::Ui, day: DayKey) {
        let id = egui::Id::new(("digest-started", day.0));
        let started = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(id, Instant::now));
        let secs = started.elapsed().as_secs();
        notice_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(if self.digest_generating == Some(day) {
                        format!("Google Gemini is writing this day's edition…  {secs} s")
                    } else {
                        "Gathering this day's records…".to_owned()
                    })
                    .strong()
                    .color(TEXT_STRONG),
                );
            });
            ui.label(
                RichText::new(format!(
                    "Usually under a minute; it gives up after {} minutes. You can read \
                     other days meanwhile — this one is saved when it lands.",
                    GENERATION_GIVE_UP_SECS / 60
                ))
                .small()
                .color(TEXT_DIM),
            );
        });
        ui.add_space(12.0);
        skeleton_section(ui, "Media attention", HEADING_ATTENTION);
        ui.add_space(12.0);
        skeleton_section(ui, "Event data", HEADING_EVENTS);
    }

    /// A failed generation in plain words, a retry, and the raw error folded
    /// away beneath.
    fn error_card(&mut self, ui: &mut egui::Ui, day: DayKey, err: &str) {
        let (headline, detail) = match err.split_once(crate::digest::DETAIL_SEPARATOR) {
            Some((h, d)) => (h, Some(d)),
            None => (err, None),
        };
        // The clock for the failed attempt is over; a retry starts from zero.
        ui.data_mut(|d| d.remove::<Instant>(egui::Id::new(("digest-started", day.0))));
        let can_retry = self.digest_handle.available() && !self.digest_busy();
        let mut retry = false;
        Frame::new()
            .fill(SECTION_BG)
            .stroke(Stroke::new(1.0, BAD.gamma_multiply(0.6)))
            .corner_radius(8.0)
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("The edition couldn't be written")
                        .strong()
                        .color(BAD),
                );
                ui.label(RichText::new(headline).color(TEXT));
                ui.add_space(4.0);
                if can_retry {
                    retry = ui
                        .add(card_button("Try again"))
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("One more API call")
                        .clicked();
                }
                if let Some(detail) = detail {
                    egui::CollapsingHeader::new(RichText::new("details").small().color(TEXT_FAINT))
                        .id_salt("digest-error-details")
                        .show(ui, |ui| {
                            ui.label(RichText::new(detail).small().color(TEXT_DIM));
                        });
                }
            });
        if retry {
            self.start_digest(day);
        }
    }

    /// The edition itself: byline, then the two sections, each headed, each
    /// carrying the record count it was written from, each set in its own
    /// laid-in card with a drop cap.
    fn digest_sections(&self, ui: &mut egui::Ui, digest: &DayDigest) {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            // Generated text is framed as generated, above the prose.
            generated_tag(ui);
            ui.label(
                RichText::new(format!(
                    "Written by Google Gemini ({}) · filed {}",
                    digest.model,
                    chrono::DateTime::from_timestamp(digest.generated_at_epoch_s, 0)
                        .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                        .unwrap_or_else(|| "at an unknown time".into()),
                ))
                .small()
                .italics()
                .color(TEXT_DIM),
            );
        });
        ui.label(
            RichText::new(
                "It reads the same database the map does and adds no facts of its own. \
                 It is not a news report.",
            )
            .small()
            .color(TEXT_FAINT),
        );
        ui.add_space(12.0);

        section(
            ui,
            "Media attention",
            HEADING_ATTENTION,
            digest.attention_records,
            "how much coverage a place drew — a biased proxy for what happened, \
             not a record of it. Counted where the outlet is published, not \
             where the story happened.",
            &digest.media_attention,
        );
        ui.add_space(16.0);
        section(
            ui,
            "Event data",
            HEADING_EVENTS,
            digest.event_records,
            "reported occurrences from the event sources, independent of how \
             much coverage they drew. Includes official alerts, which are \
             warnings issued by an agency rather than observed incidents.",
            &digest.event_data,
        );

        ui.add_space(18.0);
        rule(ui, 0.75);
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "These two are counted and written separately and are never combined into \
                 one figure. A place can be loud in one and quiet in the other; that gap is \
                 the point, not an error.",
            )
            .small()
            .italics()
            .color(TEXT_DIM),
        );
    }
}

/// One day in the picker as a whole-row target: the date (with Today /
/// Yesterday where it applies), the two record counts kept as two figures,
/// and a dot when an edition is already written.
fn day_row(
    ui: &mut egui::Ui,
    day: &DigestDay,
    selected: bool,
    today: chrono::NaiveDate,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), DAY_ROW_HEIGHT),
        Sense::click(),
    );
    let response = response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(format!(
            "{} media-attention records, {} event records{}",
            format_count(day.attention_records),
            format_count(day.event_records),
            if day.cached {
                " · edition written"
            } else {
                ""
            }
        ));
    let p = ui.painter();
    let card = rect.shrink2(Vec2::new(0.0, 2.0));
    if selected {
        p.rect_filled(card, 6.0, ACCENT_WEAK);
        p.rect_filled(
            Rect::from_min_size(card.min, Vec2::new(3.0, card.height())),
            1.5,
            ACCENT,
        );
    } else if response.hovered() {
        p.rect_filled(card, 6.0, CARD_BG);
    }
    let date = day.day.0;
    let relative = match (today - date).num_days() {
        0 => Some("Today"),
        1 => Some("Yesterday"),
        _ => None,
    };
    let x = rect.left() + 12.0;
    let top = rect.top() + 14.0;
    let title_galley = p.layout_no_wrap(
        date.format("%a %-d %b %Y").to_string(),
        FontId::proportional(14.0),
        if selected { TEXT_STRONG } else { TEXT },
    );
    let title_w = title_galley.size().x;
    p.galley(
        egui::pos2(x, top - title_galley.size().y / 2.0),
        title_galley,
        TEXT,
    );
    if let Some(rel) = relative {
        p.text(
            egui::pos2(x + title_w + 8.0, top),
            Align2::LEFT_CENTER,
            rel,
            FontId::proportional(11.5),
            ACCENT,
        );
    }
    // Second line: the two figures, each in its section colour and each
    // named — never one number.
    let y2 = rect.top() + 31.0;
    let att = p.layout_no_wrap(
        format!("{} attention", format_count(day.attention_records)),
        FontId::proportional(11.5),
        if day.attention_records == 0 {
            TEXT_FAINT
        } else {
            HEADING_ATTENTION
        },
    );
    let att_w = att.size().x;
    p.galley(egui::pos2(x, y2 - att.size().y / 2.0), att, TEXT_DIM);
    p.text(
        egui::pos2(x + att_w + 10.0, y2),
        Align2::LEFT_CENTER,
        format!("{} events", format_count(day.event_records)),
        FontId::proportional(11.5),
        if day.event_records == 0 {
            TEXT_FAINT
        } else {
            HEADING_EVENTS
        },
    );
    if day.cached {
        p.circle_filled(egui::pos2(rect.right() - 14.0, rect.center().y), 4.5, GOOD);
    }
    response
}

/// A rounded card for the page's one call to action or its state.
fn notice_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(SECTION_BG)
        .stroke(Stroke::new(1.0, RULE))
        .corner_radius(8.0)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// The "AI-GENERATED" stamp on a byline: a text tag, not just a tint.
fn generated_tag(ui: &mut egui::Ui) {
    Frame::new()
        .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.6)))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new("AI-GENERATED")
                    .size(10.5)
                    .strong()
                    .color(WARN),
            );
        });
}

/// A section card with its heading but placeholder bars where the prose will
/// go — the two-section shape is visible before the text arrives.
fn skeleton_section(ui: &mut egui::Ui, heading: &str, color: Color32) {
    Frame::new()
        .fill(SECTION_BG)
        .stroke(Stroke::new(1.0, RULE))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            accent_rule(ui, color);
            ui.add_space(4.0);
            ui.label(
                RichText::new(heading)
                    .font(FontId::proportional(17.0))
                    .strong()
                    .color(color.gamma_multiply(0.7)),
            );
            ui.add_space(6.0);
            for frac in [0.95, 0.9, 0.97, 0.6] {
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width() * frac, 9.0),
                    Sense::hover(),
                );
                ui.painter().rect_filled(rect, 3.0, RULE);
                ui.add_space(4.0);
            }
        });
}

/// One heading figure in the stat band: the number large in its section
/// colour, the measure small and dim beneath it.
fn stat(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    ui.label(
        RichText::new(value)
            .font(FontId::proportional(20.0))
            .strong()
            .color(color),
    );
    ui.label(RichText::new(label).small().color(TEXT_DIM));
}

/// One headed section, set as a card on the paper. Free function rather than
/// a method: it holds no app state, and keeping it that way makes it
/// structurally impossible for one section to render anything belonging to
/// the other.
fn section(
    ui: &mut egui::Ui,
    heading: &str,
    color: Color32,
    records: u64,
    caveat: &str,
    body: &str,
) {
    Frame::new()
        .fill(SECTION_BG)
        .stroke(Stroke::new(1.0, RULE))
        .corner_radius(4.0)
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            // A section opens like a department head: short colour rule,
            // then the name, then the standfirst saying what the count means.
            accent_rule(ui, color);
            ui.add_space(4.0);
            ui.label(
                RichText::new(heading)
                    .font(FontId::proportional(17.0))
                    .strong()
                    .color(color),
            );
            ui.label(
                RichText::new(format!("from {} records — {caveat}", format_count(records)))
                    .small()
                    .italics()
                    .color(TEXT_DIM),
            );
            ui.add_space(6.0);
            if body.trim().is_empty() {
                ui.label(
                    RichText::new("(the desk returned nothing for this section)")
                        .italics()
                        .color(TEXT_DIM),
                );
            } else {
                column_body(ui, body);
            }
        });
}

/// The section's prose, in the reading face of the page. Body text is set a
/// step larger and a shade brighter than the app default so the column, not
/// the chrome, is what the eye rests on.
fn column_body(ui: &mut egui::Ui, body: &str) {
    let paragraphs = body_paragraphs(body);
    let mut paragraphs = paragraphs.iter().map(String::as_str);
    let body_font = TextStyle::Body.resolve(ui.style());
    let line_h = ui
        .painter()
        .layout_no_wrap("Mg".to_owned(), body_font.clone(), INK)
        .size()
        .y;

    if let Some(first) = paragraphs.next() {
        // The drop cap: the opening glyph set large in a fixed-width gutter
        // at the head of the column, the rest of the paragraph in a bounded
        // child Ui beside it. A fixed gutter + child column wraps correctly
        // for a paragraph of any length — a measured space beside the glyph
        // does not, and clips a long paragraph to one line.
        let mut chars = first.chars();
        match chars.next() {
            Some(cap) if cap.is_alphabetic() => {
                let rest: String = chars.collect();
                let cap_text = cap.to_uppercase().collect::<String>();
                let cap_font = FontId::proportional(line_h * 2.8);
                let gutter = line_h * 2.0;

                let full = ui.available_width();
                let (id, rect) = ui.allocate_space(Vec2::new(full, 1.0));
                // The gutter glyph.
                ui.painter()
                    .text(rect.min, Align2::LEFT_TOP, cap_text, cap_font, DROP_CAP);
                // The rest of the paragraph, its own column.
                let text_rect = egui::Rect::from_min_size(
                    rect.min + Vec2::new(gutter, 0.0),
                    Vec2::new((full - gutter).max(1.0), f32::INFINITY),
                );
                let mut col = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(text_rect));
                col.label(RichText::new(rest).color(INK));
                let used = col.min_rect().height().max(line_h * 2.8);
                ui.allocate_space(Vec2::new(full, used));
            }
            _ => {
                ui.label(RichText::new(first).color(INK));
            }
        }
    }

    for paragraph in paragraphs {
        ui.add_space(6.0);
        ui.label(RichText::new(paragraph).color(INK));
    }
}

/// Break the section prose into display paragraphs. The model is asked for
/// blank-line breaks; when it returns one long block anyway, fall back to
/// grouping sentences so a 15-sentence column does not render as a single
/// wall of text.
fn body_paragraphs(body: &str) -> Vec<String> {
    let blocks: Vec<&str> = body
        .split("\n\n")
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .collect();
    let mut out = Vec::new();
    for block in blocks {
        if block.contains('\n') {
            out.push(block.to_owned());
            continue;
        }
        let sentences = split_sentences(block);
        if sentences.len() <= 3 {
            out.push(block.to_owned());
        } else {
            for group in sentences.chunks(3) {
                out.push(group.concat().trim().to_owned());
            }
        }
    }
    out
}

/// Split a block into sentences, each keeping its trailing space, so the
/// groups rejoin into natural paragraphs. Splits on `. `, `! `, `? ` — the
/// model's prose is plain declarative text with no abbreviations worth
/// special-casing.
fn split_sentences(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = block.chars().peekable();
    while let Some(c) = chars.next() {
        current.push(c);
        if matches!(c, '.' | '!' | '?') && chars.peek() == Some(&' ') {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out
}

/// A full-width hairline across the column — one rect, once, per frame.
fn rule(ui: &mut egui::Ui, thickness: f32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, thickness), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, RULE);
}

/// The short coloured bar a section opens with — the print department head.
fn accent_rule(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(44.0, 3.0), Sense::hover());
    ui.painter().rect_filled(rect, 1.5, color);
}

/// Thousands-separated, so the stat band reads like print figures.
fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A secondary button set on a card. The theme's resting button fill is the
/// card colour itself, which made these read as plain text; the weak accent
/// gives them a visible body without competing with the primary button.
fn card_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(TEXT))
        .fill(ACCENT_WEAK)
        .min_size(Vec2::new(0.0, 28.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_block_is_grouped_into_paragraphs_without_leading_spaces() {
        let body = "One. Two. Three. Four. Five.";
        let paras = body_paragraphs(body);
        assert_eq!(paras, vec!["One. Two. Three.", "Four. Five."]);
    }

    #[test]
    fn counts_read_like_print_figures() {
        assert_eq!(format_count(4290), "4,290");
        assert_eq!(format_count(171), "171");
    }
}
