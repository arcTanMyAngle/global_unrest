//! "How to read this map" — the first-run walkthrough and `?`-key guide
//! (docs/VISUALIZATION.md V3 item 10).
//!
//! The caveats in `docs/SAFETY_AND_PRIVACY.md` are the honest part of this
//! project, and a caveat nobody reads is not a caveat. This puts them where
//! people actually look: in front of the map, once, before they have drawn a
//! conclusion from it.
//!
//! It is three short, skippable pages instead of one long scroll, because a
//! wall of text on first launch is the thing people close unread. The map
//! behind it is already live: nothing here gates it. The pages are: welcome
//! (what the map is and how to move around), the visual key (painted with the
//! same swatches the Legend uses, so it cannot drift from the map), and the
//! limits. The limits page has the same weight as the others — it is a page
//! of its own, not an appendix. Esc, Skip, or the close button dismiss it.
//!
//! The current page lives in egui's temporary memory, not on `App`: it is
//! view state that means nothing after the window closes.

use core_types::{AttributionSubject, SourceId, attribution_for};
use egui::{Color32, Id, RichText, Ui, Vec2};
use renderer::{MapStyle, MarkerGlyph};

/// Settings key recording that the overlay has been dismissed once. Versioned
/// so a future rewrite worth re-showing can bump it rather than silently
/// reusing a dismissal of different text.
pub const SEEN_KEY: &str = "how_to_read_seen_v1";

use crate::style::{ACCENT, GOOD as OK, TEXT_DIM, TEXT_STRONG as TEXT_LEAD, WARN};

const PAGE_ID: &str = "how_to_read_page";
const OPEN_SETTINGS_ID: &str = "how_to_read_open_settings";

/// One paragraph: a bold lead-in, then the sentence.
///
/// The split is structural rather than markup because `egui::RichText` does
/// **not** parse markdown — a `**bold**` written inline renders its asterisks
/// literally. Styling has to be applied per span, so the spans are data.
struct Para {
    lead: &'static str,
    text: &'static str,
}

const PAGES: [&str; 3] = ["Welcome", "Reading the map", "What it can't tell you"];

/// The five kinds of evidence, each with its own swatch. Kept apart on the
/// map and in every score; this is the first thing a person should learn.
const KINDS: [Para; 5] = [
    Para {
        lead: "News attention. ",
        text: "How much coverage a place is getting right now.",
    },
    Para {
        lead: "Reported events. ",
        text: "Discrete incidents: clashes, protests, disruptions, crime totals.",
    },
    Para {
        lead: "Alerts and outages. ",
        text: "Official US weather warnings and measured internet outages.",
    },
    Para {
        lead: "Social chatter, counted. ",
        text: "How many public posts mention a place, never the posts themselves.",
    },
    Para {
        lead: "Science & tech news. ",
        text: "Science, space, AI and computing stories that name a place. Pink \
               markers and their own headlines only, never in the heat or any count.",
    },
];

/// What the map cannot tell you. The reason this guide exists; a test below
/// keeps it from being trimmed to a footnote.
const LIMITS: [Para; 4] = [
    Para {
        lead: "Coverage is not reality. ",
        text: "News volume varies hugely by language, region and news cycle. A quiet \
               place may just be one our sources do not index. The attention-vs-unrest \
               layer shows that gap in our own coverage, not the world.",
    },
    Para {
        lead: "Absence is not evidence. ",
        text: "NOAA alerts cover the United States only. UCDP publishes a month or \
               more behind events. Wikipedia's Current events lists only what its \
               volunteer editors chose to write up. Blank usually means nobody in our \
               sources reported anything.",
    },
    Para {
        lead: "Nothing here is about people. ",
        text: "Social sources are counted, never stored: no post, author or text \
               reaches the database, only how many matching posts mentioned a place \
               and a topic in a time window. Places come from a gazetteer, never \
               inferred about a person.",
    },
    Para {
        lead: "Time windows change everything. ",
        text: "Rankings are within the visible window only. Move the window and \
               every place can move with it.",
    },
];

/// Controls, as key-chip + what it does.
const CONTROLS: [(&str, &str); 5] = [
    ("Drag", "pan the map"),
    ("Scroll", "zoom in and out"),
    (
        "Click",
        "inspect a place: its news, its events, and the score parts",
    ),
    (
        "Timeline",
        "the strip along the bottom picks the time window and plays it forward",
    ),
    ("?", "bring this guide back at any time"),
];

/// Ask the app to switch to the Settings page. Read (and cleared) by
/// [`take_open_settings_request`] in the app's frame loop.
fn request_open_settings(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(Id::new(OPEN_SETTINGS_ID), true));
}

/// True once after the guide's "Open Settings" button was pressed.
pub fn take_open_settings_request(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(Id::new(OPEN_SETTINGS_ID)))
        .unwrap_or(false)
}

/// Draw the guide's contents. Returns true if the user asked to close it.
pub fn show(ui: &mut Ui) -> bool {
    let id = Id::new(PAGE_ID);
    let mut page = ui
        .ctx()
        .data(|d| d.get_temp::<usize>(id))
        .unwrap_or(0)
        .min(PAGES.len() - 1);
    let mut close = false;
    // A constant width, so the window does not jump as pages change.
    ui.set_width(600.0);

    // Page tabs: a returning reader (pressing `?`) jumps straight to the
    // page they want instead of paging through the welcome again.
    ui.horizontal(|ui| {
        for (i, title) in PAGES.iter().enumerate() {
            if ui.selectable_label(page == i, *title).clicked() {
                page = i;
            }
        }
    });
    ui.separator();
    ui.add_space(6.0);

    // A fixed body height keeps the buttons from jumping between pages; it
    // shrinks on a small window, where the body scrolls instead.
    let body = (ui.ctx().content_rect().height() - 220.0).clamp(200.0, 500.0);
    ui.allocate_ui(Vec2::new(ui.available_width(), body), |ui| {
        ui.set_min_height(body);
        egui::ScrollArea::vertical()
            .max_height(body)
            .auto_shrink([false, true])
            .show(ui, |ui| match page {
                0 => welcome(ui),
                1 => reading(ui),
                _ => {
                    if limits(ui) {
                        close = true;
                    }
                }
            });
    });

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new(RichText::new("Skip").color(TEXT_DIM)).frame(false))
            .on_hover_text("Close the guide. Press ? to reopen it.")
            .clicked()
        {
            close = true;
        }
        progress_dots(ui, page);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let last = page + 1 == PAGES.len();
            let next_label = if last { "Start exploring" } else { "Next" };
            if ui
                .add(
                    egui::Button::new(RichText::new(next_label).strong())
                        .fill(crate::style::ACCENT_WEAK)
                        .min_size(Vec2::new(120.0, 26.0)),
                )
                .clicked()
            {
                if last {
                    close = true;
                } else {
                    page += 1;
                }
            }
            if page > 0
                && ui
                    .add(egui::Button::new("Back").min_size(Vec2::new(70.0, 26.0)))
                    .clicked()
            {
                page -= 1;
            }
        });
    });

    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, page));
    close
}

fn progress_dots(ui: &mut Ui, page: usize) {
    let n = PAGES.len();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(n as f32 * 14.0, 12.0), egui::Sense::hover());
    for i in 0..n {
        let c = egui::pos2(rect.left() + 7.0 + i as f32 * 14.0, rect.center().y);
        if i == page {
            ui.painter().circle_filled(c, 4.0, ACCENT);
        } else {
            ui.painter()
                .circle_filled(c, 3.0, TEXT_DIM.gamma_multiply(0.5));
        }
    }
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(20.0).strong().color(TEXT_LEAD));
    ui.add_space(4.0);
}

/// A lead-in and its sentence flowing as one paragraph.
fn para(ui: &mut Ui, p: &Para) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if !p.lead.is_empty() {
            ui.label(RichText::new(p.lead).strong().color(TEXT_LEAD));
        }
        ui.label(RichText::new(p.text).color(TEXT_DIM));
    });
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    crate::settings_screen::card(ui, add)
}

/// One swatch-and-words row.
fn key_row(ui: &mut Ui, swatch: impl FnOnce(&mut Ui), text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        swatch(ui);
        ui.add_space(6.0);
        ui.label(RichText::new(text).color(TEXT_DIM));
    });
}

fn welcome(ui: &mut Ui) {
    let style = MapStyle::default();
    title(ui, "Welcome to Live Earth Signals");
    ui.label(
        RichText::new(
            "A live map of what the world's news is covering, and what is actually \
             being reported, side by side so you can tell the two apart.",
        )
        .color(TEXT_DIM),
    );
    ui.add_space(10.0);
    ui.label(RichText::new("Five kinds of signal, always kept separate").strong());
    ui.add_space(4.0);
    for (i, kind) in KINDS.iter().enumerate() {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                kind_swatch(ui, i, &style);
                ui.add_space(6.0);
                para(ui, kind);
            });
        });
        ui.add_space(4.0);
    }
    ui.add_space(6.0);
    para(
        ui,
        &Para {
            lead: "Never blended into one score. ",
            text: "A place can be loudly covered and quiet, or busy and ignored. \
                   Wherever a combined figure appears, its parts are shown beside it.",
        },
    );
    ui.add_space(10.0);
    ui.label(RichText::new("Getting around").strong());
    ui.add_space(2.0);
    egui::Grid::new("how_to_read_controls")
        .num_columns(2)
        .spacing([12.0, 5.0])
        .show(ui, |ui| {
            for (key, what) in CONTROLS {
                key_chip(ui, key);
                ui.label(RichText::new(what).color(TEXT_DIM));
                ui.end_row();
            }
        });
    ui.add_space(6.0);
    ui.label(
        RichText::new(
            "The map fills in as each feed reports, so the first few minutes can \
             look quiet.",
        )
        .color(TEXT_DIM)
        .small(),
    );
}

/// The swatch for `KINDS[i]`, drawn with the map's own colours.
fn kind_swatch(ui: &mut Ui, i: usize, style: &MapStyle) {
    match i {
        0 => crate::style::region_swatch(ui, renderer::heat_color(0.7)),
        1 => crate::style::glyph_swatch(ui, MarkerGlyph::Pentagon, style.marker_conflict),
        2 => crate::style::alert_swatch(ui, renderer::alert_color(0.9), style.alert_outline),
        3 => crate::style::glyph_swatch(ui, MarkerGlyph::TriangleUp, style.marker_chatter),
        _ => crate::style::glyph_swatch(ui, MarkerGlyph::Diamond, style.marker_science),
    };
}

fn reading(ui: &mut Ui) {
    let style = MapStyle::default();
    let shape_color = Color32::from_rgb(210, 214, 224);
    title(ui, "Reading the map");
    ui.label(
        RichText::new("Color says what kind of thing it is. Shape says which feed reported it.")
            .color(TEXT_DIM),
    );
    ui.add_space(8.0);

    card(ui, |ui| {
        ui.label(RichText::new("Shapes").strong());
        // ACLED's diamond is worker-only; the desktop never draws it.
        for g in MarkerGlyph::ALL
            .into_iter()
            .filter(|g| *g != MarkerGlyph::Diamond)
        {
            key_row(
                ui,
                |ui| {
                    crate::style::glyph_swatch(ui, g, shape_color);
                },
                g.source_label(),
            );
        }
    });
    ui.add_space(6.0);

    card(ui, |ui| {
        ui.label(RichText::new("Points or shaded regions").strong());
        key_row(
            ui,
            |ui| {
                crate::style::glyph_swatch(ui, MarkerGlyph::Square, style.marker_other);
            },
            "A point: the source gave a city or an exact location.",
        );
        key_row(
            ui,
            |ui| {
                crate::style::region_swatch(ui, renderer::heat_color(0.6));
            },
            "A shaded country or state: the source named only that, so no dot is invented.",
        );
        ui.label(
            RichText::new(
                "Wikipedia items, NOAA alerts and IODA outages are always regions. \
                 City crime totals sit at city hall, because they cover the whole city.",
            )
            .color(TEXT_DIM)
            .small(),
        );
    });
    ui.add_space(6.0);

    card(ui, |ui| {
        ui.label(RichText::new("Size, rings and outlines").strong());
        key_row(
            ui,
            |ui| {
                for sev in [0.0f32, 0.5, 1.0] {
                    crate::style::severity_swatch(ui, sev, style.marker_conflict);
                }
            },
            "Bigger means more severe where the source says so, otherwise more articles.",
        );
        key_row(
            ui,
            |ui| {
                crate::style::ring_swatch(ui, style.halo_color);
            },
            "A pulsing ring: unusually busy compared with that place's own normal. \
             New places with no history never get one.",
        );
        key_row(
            ui,
            |ui| {
                crate::style::alert_swatch(ui, renderer::alert_color(0.9), style.alert_outline);
            },
            "A dashed outline: a US weather alert, never unrest.",
        );
    });
    ui.add_space(6.0);
    ui.label(
        RichText::new("The full key is in the Legend at the bottom of the right-hand panel.")
            .color(TEXT_DIM)
            .small(),
    );
}

/// The limits, then where to go for more feeds. Returns true when the user
/// chose to go to Settings (which also closes the guide).
fn limits(ui: &mut Ui) -> bool {
    title(ui, "What this map cannot tell you");
    ui.label(
        RichText::new("Four things to keep in mind before drawing a conclusion.").color(TEXT_DIM),
    );
    ui.add_space(8.0);
    for p in &LIMITS {
        card(ui, |ui| para(ui, p));
        ui.add_space(5.0);
    }
    ui.add_space(8.0);
    let mut go = false;
    card(ui, |ui| {
        ui.label(RichText::new("Want more on the map? (optional)").strong());
        ui.label(
            RichText::new(
                "Most feeds already work with no setup. A few extras need a free key \
                 you can paste in Settings; keys stay on this computer.",
            )
            .color(TEXT_DIM),
        );
        ui.add_space(4.0);
        for (subject, what) in [
            (
                AttributionSubject::Source(SourceId::Ucdp),
                "UCDP conflict events",
            ),
            (AttributionSubject::GoogleGemini, "Daily Events summaries"),
            (
                AttributionSubject::Source(SourceId::Telegram),
                "Telegram chatter",
            ),
        ] {
            let ready = attribution_for(subject).is_configured();
            ui.horizontal(|ui| {
                crate::style::dot_swatch(ui, if ready { OK } else { WARN });
                ui.label(RichText::new(what).color(TEXT_LEAD));
                ui.label(
                    RichText::new(if ready {
                        "key set"
                    } else {
                        "optional: needs a key"
                    })
                    .small()
                    .color(if ready { OK } else { WARN }),
                );
            });
        }
        ui.add_space(6.0);
        if ui
            .add(
                egui::Button::new(RichText::new("Open Settings").strong())
                    .fill(crate::style::ACCENT_WEAK)
                    .min_size(Vec2::new(120.0, 26.0)),
            )
            .on_hover_text("Switch feeds on or off and add keys")
            .clicked()
        {
            request_open_settings(ui.ctx());
            go = true;
        }
    });
    ui.add_space(8.0);
    ui.label(
        RichText::new(
            "The full policy is in docs/SAFETY_AND_PRIVACY.md; the design rationale \
             for every view is in docs/VISUALIZATION.md.",
        )
        .color(TEXT_DIM)
        .small(),
    );
    go
}

/// A keyboard-key-like chip.
fn key_chip(ui: &mut Ui, key: &str) {
    egui::Frame::new()
        .fill(crate::style::CARD_BG)
        .stroke(egui::Stroke::new(1.0, crate::style::HAIRLINE))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(key).monospace().color(TEXT_LEAD));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The limits page is the reason this guide exists; a refactor that trims
    /// it to a footnote should fail here rather than ship quietly.
    #[test]
    fn the_limits_section_is_not_an_afterthought() {
        assert!(PAGES.iter().any(|p| p.contains("can't")), "no limits page");
        assert!(LIMITS.len() >= 4, "the limits page lost paragraphs");
        let text: String = LIMITS.iter().map(|p| p.lead).collect();
        for topic in ["Coverage", "Absence", "people", "Time windows"] {
            assert!(text.contains(topic), "limits no longer lead with {topic}");
        }
        for p in &LIMITS {
            assert!(p.text.len() > 40, "{} lost its explanation", p.lead);
        }
    }

    /// `RichText` renders markup literally, so any `*` or `_` emphasis that
    /// creeps back into the copy would show up on screen as punctuation.
    #[test]
    fn copy_contains_no_markdown_markup() {
        for p in KINDS.iter().chain(LIMITS.iter()) {
            for span in [p.lead, p.text] {
                assert!(!span.contains('*'), "markdown emphasis in: {span}");
                assert!(!span.contains("__"), "markdown emphasis in: {span}");
            }
        }
    }

    /// A lead-in runs straight into its sentence, so it has to end with the
    /// space that separates them — item spacing is zeroed in that layout.
    #[test]
    fn lead_ins_end_with_a_separating_space() {
        for p in KINDS.iter().chain(LIMITS.iter()) {
            if !p.lead.is_empty() {
                assert!(p.lead.ends_with(' '), "lead runs into text: {}", p.lead);
            }
        }
    }

    /// The privacy promise on the limits page must stay the aggregate-only
    /// one (docs/SAFETY_AND_PRIVACY.md hard rule 6).
    #[test]
    fn people_limit_states_the_aggregate_boundary() {
        let p = LIMITS.iter().find(|p| p.lead.contains("people")).unwrap();
        assert!(p.text.contains("never stored"));
        assert!(p.text.contains("no post, author or text"));
    }

    /// The settings request is one-shot.
    #[test]
    fn open_settings_request_is_taken_once() {
        let ctx = egui::Context::default();
        assert!(!take_open_settings_request(&ctx));
        request_open_settings(&ctx);
        assert!(take_open_settings_request(&ctx));
        assert!(!take_open_settings_request(&ctx));
    }
}
