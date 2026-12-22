//! The Media page: ask for one place, get the video published about it, play
//! it here.
//!
//! Nothing on this page runs on a timer. A search happens when a person types
//! a place and presses the button (or clicks one place chip, which names the
//! place and searches it in one go), the results live in `App` until the next
//! search replaces them, and none of it is written to the database — see
//! `media_search`'s module docs and docs/SAFETY_AND_PRIVACY.md's "On-demand
//! media lookup" section for why that shape was chosen over storing links.
//!
//! **Layout is constrained by the player.** The embedded webview is a native
//! child window that paints over everything egui draws in its rectangle
//! (`crate::video`, "Airspace"), so every control lives in the left panel or
//! above the player rect — never on top of it — and the player is hidden
//! outright whenever an egui window is open, since egui would draw that window
//! *underneath* it.
//!
//! **Interaction model.** One obvious path: place → (topic) → window →
//! Search. Every row in the result list is a whole-row hit target with a hover
//! fill and a pointing cursor; the player has previous/next and the arrow
//! keys step through the list. While a search runs, each provider gets its
//! own progress row with a running clock, because the slowest leg can take
//! 30 s and a lone spinner reads as a hang.

use chrono::{DateTime, Duration, Utc};
use egui::{Align2, Color32, CursorIcon, FontId, Rect, RichText, Sense, Stroke, Vec2};
use media_search::{MediaHit, MediaQuery, Provider};

use crate::app::App;
use crate::media::LegState;
use crate::style::{
    ACCENT, ACCENT_WEAK, BAD, CARD_BG, GOOD, HAIRLINE, TEXT, TEXT_DIM, TEXT_FAINT, TEXT_STRONG,
    WARN,
};
use crate::video::PlaybackRequest;

/// Published articles and public posts get the same two colours the digest
/// page uses for attention vs. events — same distinction, same visual cue.
/// A data encoding, so it stays local rather than joining the chrome palette.
const NEWS_FG: Color32 = Color32::from_rgb(150, 190, 255);
const SOCIAL_FG: Color32 = Color32::from_rgb(255, 176, 120);
/// Text on the accent-filled primary button.
// TODO(style): a shared `ON_ACCENT` token if other pages grow primary buttons.
const ON_ACCENT: Color32 = Color32::from_rgb(14, 16, 22);

/// The windows the picker offers, as (label, hours).
///
/// Deliberately coarse and bounded: every option is a window a public search
/// API will answer in one call, and the longest is short enough that a query
/// stays a look at one place rather than a harvest of its history.
pub const WINDOWS: [(&str, i64); 4] = [
    ("last 24 hours", 24),
    ("last 3 days", 72),
    ("last 7 days", 168),
    ("last 30 days", 720),
];

/// Short labels for the window segmented control, same order as [`WINDOWS`].
const WINDOW_CHIPS: [(i64, &str, &str); 4] = [
    (24, "24 h", "search the last 24 hours"),
    (72, "3 days", "search the last 3 days"),
    (168, "7 days", "search the last 7 days"),
    (720, "30 days", "search the last 30 days"),
];

/// Per-provider result cap for one search.
pub const RESULT_LIMIT: usize = 25;

/// One-click topic chips for the Media page: the categories people most often
/// want on-the-ground footage for. The text is a plain search term, so it is
/// sanitised exactly like anything a person types (no provider operators).
///
/// Each chip is a distinct event type — no parent terms that would duplicate
/// a child ("natural disaster" would overlap "flood"/"earthquake"/"wildfire").
pub const TOPIC_PRESETS: [&str; 7] = [
    "war",
    "crime",
    "protest",
    "flood",
    "earthquake",
    "wildfire",
    "storm",
];

/// How many "busiest place" shortcuts to offer.
const BUSIEST_PLACES: usize = 6;

/// Below this the embed is not worth showing, so the player rect never
/// collapses to a sliver on a short window.
const PLAYER_MIN_HEIGHT: f32 = 200.0;

/// Height of the primary Search button — a hit target well above 24 px.
const PRIMARY_HEIGHT: f32 = 34.0;

pub fn window_label(hours: i64) -> &'static str {
    WINDOWS
        .iter()
        .find(|(_, h)| *h == hours)
        .map(|(label, _)| *label)
        .unwrap_or("custom window")
}

/// The next wider window, for the zero-results "try a longer window" button.
fn wider_window(hours: i64) -> Option<i64> {
    WINDOWS.iter().map(|(_, h)| *h).find(|h| *h > hours)
}

/// External YouTube search for the current place (+ topic). The on-demand
/// legs are bounded and can come back thin for a region, so this is the
/// one-click browser path to the widest footage corpus — labelled for what it
/// is rather than folded into the in-app results.
fn youtube_search_url(place: &str, topic: &str) -> String {
    let terms = [place.trim(), topic.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let encoded: String = url::form_urlencoded::byte_serialize(terms.as_bytes()).collect();
    format!("https://www.youtube.com/results?search_query={encoded}")
}

/// "5 min ago", "3 h ago", "2 days ago" — how a person scans a feed.
fn ago(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let mins = (now - ts).num_minutes().max(0);
    match mins {
        0 => "just now".to_owned(),
        1..=59 => format!("{mins} min ago"),
        60..=2879 => format!("{} h ago", mins / 60),
        _ => format!("{} days ago", mins / 1440),
    }
}

/// What each provider is, in the words a person reads in the progress rows.
fn provider_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Gdelt => "News video (GDELT)",
        Provider::Telegram => "Public Telegram channels",
    }
}

/// A provider failure as a plain sentence; the provider's own message goes
/// in the "details" fold beneath it, never as the headline. A rate limit is
/// the common case (GDELT allows one request per few seconds per address) and
/// has an obvious remedy, so it gets its own sentence.
fn failure_sentence(provider: Provider, problem: &str) -> &'static str {
    let rate_limited = problem.to_ascii_lowercase().contains("rate limit");
    match (provider, rate_limited) {
        (Provider::Gdelt, true) => {
            "GDELT is limiting requests from this address — wait half a minute and try again."
        }
        (Provider::Telegram, true) => "Telegram is limiting requests — try again in a while.",
        (Provider::Gdelt, false) => "News video could not be searched this time.",
        (Provider::Telegram, false) => "Telegram could not be searched this time.",
    }
}

impl App {
    pub fn media_page(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        // Panel order: side first, central last (egui 0.35).
        egui::Panel::left("media_search")
            .resizable(true)
            .default_size(380.0)
            .show(ui, |ui| {
                self.media_search_panel(ui);
            });
        egui::CentralPanel::default_margins().show(ui, |ui| {
            self.media_player_panel(ui, frame);
        });
        // A running search's clock and progress rows must tick on their own;
        // the worker only wakes the UI when a provider answers.
        if self.media.searching {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    fn media_search_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Find footage")
                .size(20.0)
                .strong()
                .color(TEXT_STRONG),
        );
        ui.label(
            RichText::new(
                "Public video about one place, in a time window you choose. \
                 Nothing is fetched until you press Search, and nothing is saved.",
            )
            .color(TEXT_DIM),
        );

        if !self.media_handle.available() {
            ui.add_space(4.0);
            ui.colored_label(BAD, crate::media::unavailable_reason());
        }

        let mut submit = false;

        // --- place -------------------------------------------------------
        crate::style::section_header(ui, "1  Place");
        // A full-width field, never inside a `horizontal`: an infinite-width
        // widget in a horizontal layout makes the panel demand the whole
        // screen, pushing the player off and re-laying out every frame.
        let place = ui.add(
            egui::TextEdit::singleline(&mut self.media_place)
                .hint_text("A country or city, e.g. Colombia")
                .desired_width(f32::INFINITY)
                .min_size(Vec2::new(0.0, 26.0)),
        );
        submit |= place.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

        // Where the most action happened, straight from the map's own top
        // movers — the same numbers the Map page ranks. One click names the
        // place *and* searches it: still one explicit, place-scoped request.
        let busiest = self.busiest_places();
        if !busiest.is_empty() {
            ui.add_space(2.0);
            ui.label(
                RichText::new("Busy on the map right now — click to search:")
                    .small()
                    .color(TEXT_DIM),
            );
            ui.horizontal_wrapped(|ui| {
                for name in busiest {
                    let active = self.media_place.trim() == name;
                    let chip = ui
                        .add_enabled(
                            !self.media.searching,
                            egui::Button::new(RichText::new(&name).color(TEXT))
                                .selected(active)
                                .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(format!(
                            "Search {name} · {}",
                            window_label(self.media_window_hours)
                        ));
                    if chip.clicked() {
                        self.media_place = name;
                        submit = true;
                    }
                }
            });
        }

        // --- topic -------------------------------------------------------
        crate::style::section_header(ui, "2  Topic (optional)");
        // Single-select chips: clicking the active chip clears it, so a
        // search can return to "everything about this place".
        ui.horizontal_wrapped(|ui| {
            for preset in TOPIC_PRESETS {
                let active = self.media_topic == preset;
                let chip = ui
                    .add(
                        egui::Button::new(RichText::new(preset).color(if active {
                            TEXT_STRONG
                        } else {
                            TEXT
                        }))
                        .selected(active)
                        .min_size(Vec2::new(0.0, 24.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(if active {
                        "click again to clear the topic"
                    } else {
                        "narrow the search to this topic"
                    });
                if chip.clicked() {
                    if active {
                        self.media_topic.clear();
                    } else {
                        self.media_topic = preset.to_string();
                    }
                }
            }
        });
        let topic = ui.add(
            egui::TextEdit::singleline(&mut self.media_topic)
                .hint_text("…or type your own")
                .desired_width(f32::INFINITY),
        );
        submit |= topic.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

        // --- window ------------------------------------------------------
        crate::style::section_header(ui, "3  Time window");
        crate::style::segmented(ui, &mut self.media_window_hours, &WINDOW_CHIPS);

        // --- search ------------------------------------------------------
        ui.add_space(10.0);
        submit |= self.search_row(ui);
        if submit && self.media_handle.available() && !self.media.searching {
            self.start_media_search();
        }

        ui.add_space(8.0);
        self.search_status(ui);

        ui.add_space(4.0);
        let rule = ui.available_rect_before_wrap();
        ui.painter()
            .hline(rule.x_range(), rule.top(), Stroke::new(1.0, HAIRLINE));
        ui.add_space(4.0);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.media_results_list(ui);
            });
    }

    /// The primary Search button and the Clear button beside it. Always the
    /// same two buttons in the same place — the row never appears or moves
    /// when a place is typed, so the button is where the eye left it.
    fn search_row(&mut self, ui: &mut egui::Ui) -> bool {
        let mut submit = false;
        let place = self.media_place.trim().to_owned();
        let has_place = !place.is_empty();
        let ready = self.media_handle.available() && !self.media.searching && has_place;
        ui.horizontal(|ui| {
            let clear_w = 64.0;
            let search_w = (ui.available_width() - clear_w - ui.spacing().item_spacing.x).max(80.0);
            let label = if self.media.searching {
                let secs = self.media.elapsed_secs().unwrap_or(0);
                format!("Searching…  {secs} s")
            } else if has_place {
                format!("Search {place}")
            } else {
                "Type a place to search".to_owned()
            };
            let (fill, ink) = if ready {
                (ACCENT, ON_ACCENT)
            } else {
                (CARD_BG, TEXT_DIM)
            };
            let search = ui
                .add_enabled(
                    ready,
                    egui::Button::new(RichText::new(label).strong().color(ink))
                        .fill(fill)
                        .truncate()
                        .min_size(Vec2::new(search_w, PRIMARY_HEIGHT)),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(
                    "One search of public news video (and Telegram, if set up) for this place only",
                );
            if search.clicked() {
                submit = true;
            }
            let can_clear = !self.media_place.is_empty()
                || !self.media.hits.is_empty()
                || self.media.status.is_some();
            let clear = ui
                .add_enabled(
                    can_clear,
                    egui::Button::new("Clear").min_size(Vec2::new(clear_w, PRIMARY_HEIGHT)),
                )
                .on_hover_text("Clear the place and its results");
            // One explicit clear undoes the place and its results, instead
            // of only the chips being able to change it.
            if clear.clicked() {
                self.media_place.clear();
                self.media.clear();
                self.media_player.hide();
            }
        });
        submit
    }

    /// One summary line, then one row per provider with its own state. The
    /// block's height depends only on how many providers were asked — never
    /// on whether one failed — so the result list below it does not jump
    /// while a person is reaching for a card. A failure's plain sentence and
    /// raw message are in that row's hover text.
    fn search_status(&mut self, ui: &mut egui::Ui) {
        if self.media.legs.is_empty() {
            // Rejected before it reached a provider ("type a place"), or
            // nothing has been asked yet.
            if let Some(status) = &self.media.status {
                ui.label(RichText::new(status).color(WARN));
            }
            return;
        }
        let window = window_label(self.media_window_hours);
        let place = self.media_place.trim();
        let summary = if self.media.searching {
            let secs = self.media.elapsed_secs().unwrap_or(0);
            if secs >= 10 {
                format!("Still searching… {secs} s — slow sources give up after 45 s")
            } else {
                format!("Searching {place} · {window}…")
            }
        } else if self.media.hits.is_empty() {
            format!("No results for {place} · {window}")
        } else {
            self.media.status.clone().unwrap_or_default()
        };
        ui.add(egui::Label::new(RichText::new(summary).color(TEXT)).truncate());
        let legs = self.media.legs.clone();
        for (provider, state) in legs {
            let details_id = ui.make_persistent_id(("media-leg-details", provider.label()));
            let details_open = ui.data(|d| d.get_temp::<bool>(details_id).unwrap_or(false));
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                match &state {
                    LegState::Waiting => {
                        egui::Spinner::new().size(13.0).paint_at(ui, rect);
                    }
                    LegState::Done(_) => {
                        ui.painter().circle_filled(rect.center(), 4.0, GOOD);
                    }
                    LegState::Failed(_) => {
                        ui.painter()
                            .circle_stroke(rect.center(), 4.0, Stroke::new(1.5, WARN));
                    }
                }
                ui.label(RichText::new(provider_name(provider)).color(TEXT));
                let (text, color) = match &state {
                    LegState::Waiting => ("searching…".to_owned(), TEXT_DIM),
                    LegState::Done(0) => ("nothing found".to_owned(), TEXT_DIM),
                    LegState::Done(n) => (
                        format!("{n} found"),
                        if provider.is_social() {
                            SOCIAL_FG
                        } else {
                            NEWS_FG
                        },
                    ),
                    LegState::Failed(problem)
                        if problem.to_ascii_lowercase().contains("rate limit") =>
                    {
                        ("busy — try again shortly".to_owned(), WARN)
                    }
                    LegState::Failed(_) => ("unavailable".to_owned(), WARN),
                };
                ui.label(RichText::new(text).color(color));
                if let LegState::Failed(problem) = &state {
                    let open = details_open;
                    let toggle = ui
                        .add(
                            egui::Label::new(
                                RichText::new(if open { "hide details" } else { "details" })
                                    .small()
                                    .underline()
                                    .color(TEXT_DIM),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(failure_sentence(provider, problem));
                    if toggle.clicked() {
                        ui.data_mut(|d| d.insert_temp(details_id, !open));
                    }
                }
            });
            // Opened only by a click, so the list moves only when the person
            // asked it to.
            if let LegState::Failed(problem) = &state
                && details_open
            {
                ui.indent(("media-leg-failure", provider.label()), |ui| {
                    ui.label(RichText::new(failure_sentence(provider, problem)).color(TEXT_DIM));
                    ui.label(RichText::new(problem).small().color(TEXT_FAINT));
                });
            }
        }
    }

    fn media_results_list(&mut self, ui: &mut egui::Ui) {
        let place = self.media_place.trim().to_owned();
        if self.media.hits.is_empty() {
            if self.media.searching {
                // Skeleton rows: the list's shape, before anything lands.
                for _ in 0..4 {
                    let (rect, _) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect.shrink2(Vec2::new(0.0, 3.0)), 6.0, CARD_BG);
                    let bar = |y: f32, w: f32| {
                        Rect::from_min_size(rect.min + Vec2::new(12.0, y), Vec2::new(w, 8.0))
                    };
                    p.rect_filled(bar(14.0, rect.width() * 0.7), 3.0, HAIRLINE);
                    p.rect_filled(bar(30.0, rect.width() * 0.35), 3.0, HAIRLINE);
                }
            } else if self.media.legs.is_empty() {
                self.first_run_hint(ui);
            } else {
                self.no_results(ui, &place);
            }
            return;
        }

        // Articles and public posts are listed separately and never
        // interleaved: a wire story and an anonymous post are not the same
        // claim, the same reason the map keeps attention and event data apart.
        self.media_section(ui, "News video", NEWS_FG, false);
        self.media_section(ui, "Public posts", SOCIAL_FG, true);

        if !place.is_empty() {
            ui.add_space(10.0);
            ui.label(
                RichText::new("Not what you were after?")
                    .small()
                    .color(TEXT_DIM),
            );
            ui.hyperlink_to(
                format!("Search YouTube for {place} ↗"),
                youtube_search_url(&place, &self.media_topic),
            );
        }
    }

    /// Nothing asked yet: say what the page does and how to start.
    fn first_run_hint(&self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Results show up here, newest first.").color(TEXT_DIM));
        ui.label(
            RichText::new(
                "News video and public posts are listed apart; posts are \
                 unverified leads, not sources.",
            )
            .small()
            .color(TEXT_FAINT),
        );
    }

    /// A finished search with nothing in it is a state with next steps, not
    /// a blank list: widen the window in one click, or go to YouTube.
    fn no_results(&mut self, ui: &mut egui::Ui, place: &str) {
        let all_failed = self
            .media
            .legs
            .iter()
            .all(|(_, s)| matches!(s, LegState::Failed(_)));
        egui::Frame::new()
            .fill(CARD_BG)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let window = window_label(self.media_window_hours);
                ui.label(
                    RichText::new(if all_failed {
                        "The search couldn't reach its sources.".to_owned()
                    } else {
                        format!("No public video found for {place} in the {window}.")
                    })
                    .strong()
                    .color(TEXT_STRONG),
                );
                ui.add_space(4.0);
                if all_failed {
                    if ui
                        .add_enabled(
                            self.media_handle.available() && !self.media.searching,
                            card_button("Try again"),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.start_media_search();
                    }
                } else if let Some(wider) = wider_window(self.media_window_hours) {
                    let label = format!("Try the {}", window_label(wider));
                    if ui
                        .add_enabled(
                            self.media_handle.available() && !self.media.searching,
                            card_button(&label),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Search the same place again over a longer window")
                        .clicked()
                    {
                        self.media_window_hours = wider;
                        self.start_media_search();
                    }
                }
                if !place.is_empty() {
                    ui.add_space(2.0);
                    ui.hyperlink_to(
                        format!("Search YouTube for {place} ↗"),
                        youtube_search_url(place, &self.media_topic),
                    );
                }
            });
    }

    fn media_section(&mut self, ui: &mut egui::Ui, heading: &str, color: Color32, social: bool) {
        let indices: Vec<usize> = self
            .media
            .hits
            .iter()
            .enumerate()
            .filter(|(_, hit)| hit.provider.is_social() == social)
            .map(|(i, _)| i)
            .collect();
        if indices.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(heading).strong().color(color));
            ui.label(RichText::new(indices.len().to_string()).color(TEXT_DIM));
        });
        if social {
            ui.label(
                RichText::new("Unverified public posts — a lead, not a source.")
                    .small()
                    .color(TEXT_DIM),
            );
        }
        let now = Utc::now();
        for i in indices {
            // Cloned rather than borrowed: selecting mutates the session,
            // and late results renumber the list under it anyway - which is
            // why the selection is held by URL rather than by this index.
            let hit = self.media.hits[i].clone();
            let selected = self.media.is_selected(&hit);
            if hit_card(ui, &hit, selected, now).clicked() {
                self.media.select(&hit);
            }
        }
    }

    fn media_player_panel(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        // An egui window would be painted *under* the child webview, so the
        // player stands down entirely while one is open rather than covering it.
        if self.show_log_window || self.show_how_to_read {
            self.media_player.hide();
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("The player is paused while another window is open.")
                        .color(TEXT_DIM),
                );
            });
            return;
        }

        // Arrow keys step through the list — but never while a text field
        // has the keyboard, where they move the caret.
        if self.media.selected_hit().is_some() && ui.memory(|m| m.focused().is_none()) {
            let (left, right) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowUp),
                    i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowDown),
                )
            });
            if left {
                self.media.step(-1);
            }
            if right {
                self.media.step(1);
            }
        }

        let Some(hit) = self.media.selected_hit().cloned() else {
            self.media_player.hide();
            self.player_empty_state(ui);
            return;
        };

        self.player_header(ui, &hit);
        ui.add_space(6.0);

        let request = PlaybackRequest::new(&hit.url);
        let height = ui.available_height().max(PLAYER_MIN_HEIGHT);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        // Painted before the webview is positioned: on the first frame of a new
        // clip the child window has not composited yet, and black is a better
        // hole than whatever was underneath.
        ui.painter().rect_filled(rect, 4.0, Color32::BLACK);

        let failure = if request.is_embeddable() {
            self.media_player
                .show(frame, rect, ui.ctx().pixels_per_point(), &request)
                .err()
        } else {
            Some("No player can be embedded for this link — use “Open in browser”.".to_string())
        };
        if let Some(failure) = failure {
            // Nothing is showing, so the child window must not sit over the
            // message explaining why.
            self.media_player.hide();
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                failure,
                FontId::proportional(14.0),
                TEXT,
            );
        }
    }

    /// Title, attribution, and the prev / "3 of 12" / next / open controls —
    /// all above the player rect, never on it (airspace).
    fn player_header(&mut self, ui: &mut egui::Ui, hit: &MediaHit) {
        ui.horizontal(|ui| {
            let (pos, total) = self.media.position().unwrap_or((1, 1));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.hyperlink_to("Open in browser ↗", &hit.url)
                    .on_hover_text(&hit.url);
                ui.add_space(8.0);
                if ui
                    .add_enabled(
                        pos < total,
                        egui::Button::new("Next →").min_size(Vec2::new(72.0, 28.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Next clip (→ key)")
                    .clicked()
                {
                    self.media.step(1);
                }
                ui.label(RichText::new(format!("{pos} of {total}")).color(TEXT_DIM));
                if ui
                    .add_enabled(
                        pos > 1,
                        egui::Button::new("← Prev").min_size(Vec2::new(72.0, 28.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Previous clip (← key)")
                    .clicked()
                {
                    self.media.step(-1);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&hit.title)
                                .size(16.0)
                                .strong()
                                .color(TEXT_STRONG),
                        )
                        .truncate(),
                    );
                });
            });
        });
        ui.horizontal_wrapped(|ui| {
            if hit.provider.is_social() {
                tag(ui, "PUBLIC POST · UNVERIFIED", SOCIAL_FG);
            } else {
                tag(ui, "NEWS VIDEO", NEWS_FG);
            }
            ui.label(
                RichText::new(format!(
                    "{} · {} · {} UTC",
                    hit.origin,
                    ago(hit.ts_utc, Utc::now()),
                    hit.ts_utc.format("%Y-%m-%d %H:%M")
                ))
                .color(TEXT_DIM),
            );
        });
    }

    /// The player's resting state: how the page works, in three steps, with
    /// the step you are on lit.
    fn player_empty_state(&self, ui: &mut egui::Ui) {
        let have_place = !self.media_place.trim().is_empty();
        let have_hits = !self.media.hits.is_empty();
        let current = if have_hits {
            3
        } else if have_place || self.media.searching {
            2
        } else {
            1
        };
        ui.add_space(ui.available_height() * 0.22);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(if have_hits {
                    format!(
                        "{} clips found — pick one on the left to play it here.",
                        self.media.hits.len()
                    )
                } else {
                    "Watch what's being filmed in one place.".to_owned()
                })
                .size(20.0)
                .strong()
                .color(TEXT_STRONG),
            );
            ui.add_space(14.0);
            let steps = [
                "Name a place, or click a busy one",
                "Pick a time window and press Search",
                "Click a result to play it here",
            ];
            let width = 360.0_f32.min(ui.available_width());
            for (n, text) in steps.iter().enumerate() {
                let n = n + 1;
                let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::hover());
                let lit = n == current;
                let done = n < current;
                let p = ui.painter();
                let c = rect.left_center() + Vec2::new(14.0, 0.0);
                if lit {
                    p.circle_filled(c, 11.0, ACCENT);
                } else {
                    p.circle_stroke(
                        c,
                        11.0,
                        Stroke::new(1.5, if done { GOOD } else { HAIRLINE }),
                    );
                }
                p.text(
                    c,
                    Align2::CENTER_CENTER,
                    n.to_string(),
                    FontId::proportional(13.0),
                    if lit {
                        ON_ACCENT
                    } else if done {
                        GOOD
                    } else {
                        TEXT_DIM
                    },
                );
                p.text(
                    rect.left_center() + Vec2::new(36.0, 0.0),
                    Align2::LEFT_CENTER,
                    *text,
                    FontId::proportional(15.0),
                    if lit { TEXT_STRONG } else { TEXT_DIM },
                );
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "Searches run only when you ask, and results are gone when you close the app.",
                )
                .small()
                .color(TEXT_FAINT),
            );
        });
    }

    /// Country names behind the map's current top movers, newest ranking first
    /// and de-duplicated (several H3 cells routinely land in one country).
    fn busiest_places(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (mover, _) in &self.top_movers {
            let Some(name) = geo_utils::cell_center_lonlat(mover.h3_cell)
                .ok()
                .and_then(|(lon, lat)| self.countries.country_at(lon, lat))
                .map(|country| country.name.to_string())
            else {
                continue;
            };
            if !out.contains(&name) {
                out.push(name);
            }
            if out.len() == BUSIEST_PLACES {
                break;
            }
        }
        out
    }

    /// Hand one query to the media worker. The only thing on this page that
    /// touches the network, and it only ever runs from a click or Enter.
    pub fn start_media_search(&mut self) {
        let end = Utc::now();
        let query = MediaQuery {
            place: self.media_place.clone(),
            topic: self.media_topic.clone(),
            start: end - Duration::hours(self.media_window_hours),
            end,
            limit: RESULT_LIMIT,
        };
        if !query.is_valid() {
            self.media.reject("Type a place to search for.");
            return;
        }
        self.media_player.hide();
        // The generation comes back from the dispatch itself, so the page
        // knows which search it is showing before the first provider answers;
        // anything stamped with an older one is discarded on arrival.
        let generation = self.media_handle.search(query);
        self.media.begin(generation, &self.media_place);
        self.media.status = Some(format!(
            "searching {} · {}…",
            self.media_place.trim(),
            window_label(self.media_window_hours)
        ));
    }
}

/// A small all-caps text tag: the label carries the meaning, the colour only
/// reinforces it (never colour alone).
fn tag(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).strong().color(color));
        });
}

/// One result as a whole-row card: up to two lines of title, then outlet and
/// age; public posts carry an UNVERIFIED tag on the card itself. Hover fills
/// it and shows a pointing hand; the playing clip gets the accent fill and a
/// left bar. Right-click offers copy/open for the link.
fn hit_card(
    ui: &mut egui::Ui,
    hit: &MediaHit,
    selected: bool,
    now: DateTime<Utc>,
) -> egui::Response {
    let width = ui.available_width();
    let pad = Vec2::new(12.0, 8.0);
    let wrap = (width - pad.x * 2.0).max(40.0);
    let mut job = egui::text::LayoutJob::simple(
        hit.title.clone(),
        FontId::proportional(13.5),
        if selected { TEXT_STRONG } else { TEXT },
        wrap,
    );
    job.wrap.max_rows = 2;
    let title = ui.painter().layout_job(job);
    let meta_h = 16.0;
    let height = pad.y * 2.0 + title.size().y + 4.0 + meta_h;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let response = response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(if selected {
            "Playing — right-click to copy the link".to_owned()
        } else {
            "Click to play · right-click to copy the link".to_owned()
        });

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
    let title_pos = rect.min + pad;
    p.galley(title_pos, title.clone(), TEXT);
    let meta_y = title_pos.y + title.size().y + 4.0 + meta_h / 2.0;
    let meta = format!("{} · {}", hit.origin, ago(hit.ts_utc, now));
    let meta_galley = p.layout_no_wrap(meta, FontId::proportional(12.0), TEXT_DIM);
    p.galley(
        egui::pos2(title_pos.x, meta_y - meta_galley.size().y / 2.0),
        meta_galley,
        TEXT_DIM,
    );
    let right = egui::pos2(rect.right() - pad.x, meta_y);
    if selected {
        p.text(
            right,
            Align2::RIGHT_CENTER,
            "PLAYING",
            FontId::proportional(10.5),
            ACCENT,
        );
    } else if hit.provider.is_social() {
        p.text(
            right,
            Align2::RIGHT_CENTER,
            "UNVERIFIED",
            FontId::proportional(10.5),
            SOCIAL_FG,
        );
    }

    response.context_menu(|ui| {
        if ui.button("Copy link").clicked() {
            ui.ctx().copy_text(hit.url.clone());
            ui.close();
        }
        ui.hyperlink_to("Open in browser ↗", &hit.url);
    });
    response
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
    fn youtube_search_url_encodes_place_and_topic() {
        let url = youtube_search_url("Port-au-Prince", "earthquake");
        assert!(
            url.starts_with("https://www.youtube.com/results?search_query="),
            "{url}"
        );
        let query = url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect::<Vec<_>>();
        assert_eq!(query[0].0, "search_query");
        assert_eq!(query[0].1, "Port-au-Prince earthquake");
    }

    #[test]
    fn youtube_search_url_omits_an_empty_topic() {
        let query = url::Url::parse(&youtube_search_url("Colombia", "   "))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect::<Vec<_>>();
        assert_eq!(query[0].1, "Colombia");
    }

    #[test]
    fn window_chips_and_windows_agree() {
        assert_eq!(WINDOW_CHIPS.len(), WINDOWS.len());
        for ((h, _, _), (_, hours)) in WINDOW_CHIPS.iter().zip(WINDOWS) {
            assert_eq!(*h, hours);
        }
    }

    #[test]
    fn widening_steps_through_the_bounded_windows_and_stops() {
        assert_eq!(wider_window(24), Some(72));
        assert_eq!(wider_window(168), Some(720));
        assert_eq!(wider_window(720), None, "never past the longest window");
    }

    #[test]
    fn ages_read_like_a_feed() {
        let now = Utc::now();
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now - Duration::minutes(5), now), "5 min ago");
        assert_eq!(ago(now - Duration::hours(3), now), "3 h ago");
        assert_eq!(ago(now - Duration::days(4), now), "4 days ago");
        assert_eq!(ago(now + Duration::minutes(5), now), "just now");
    }
}
