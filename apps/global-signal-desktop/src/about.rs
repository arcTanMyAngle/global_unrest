//! "About" — what the app is, what stays on this computer, and whose data
//! it shows (attributions, licence, version).
//!
//! Every line here comes from `core_types::attribution`, which is the single
//! table of who owns what data. Nothing is restated locally, because a second
//! copy of an attribution string is a second copy that can drift out of date
//! while still looking authoritative. The one exception is the bundled
//! basemap, and it is called out as such below.
//!
//! Where an upstream's terms mandate a fixed citation, that string is rendered
//! verbatim — not paraphrased, not reflowed into a sentence of ours. That is
//! the whole reason `SourceAttribution::attribution_text` is `Option`: `Some`
//! means "print exactly this".

use crate::app::App;
use core_types::{ACCESS_DATE_SLOT, AttributionSubject, SourceAttribution, attribution_for};
use egui::{RichText, Ui};

use crate::style::{TEXT_DIM, TEXT_STRONG as TEXT_LEAD};

/// Public-domain data bundled into the binary rather than fetched, so it has
/// no row in the source table (that table is about *feeds*). Credited here
/// because it is on screen in every frame the map draws.
const BUNDLED: &[(&str, &str, &str)] = &[(
    "Natural Earth",
    "1:110m admin-0 countries and populated places, compiled into the binary \
     as the offline basemap and the country/city gazetteer.",
    "https://www.naturalearthdata.com/",
)];

/// Subjects worth showing a person. Fixtures exist in the table only to keep
/// it exhaustive over `SourceId` (CLAUDE.md: "the desktop does not load
/// them"), and ACLED is now a worker-only source the desktop never fetches,
/// so listing either here would credit a source that never contributed a
/// record on screen.
///
/// Iterating a `const` array of `Copy` subjects allocates nothing per frame;
/// keep it that way.
fn listed() -> impl Iterator<Item = (AttributionSubject, SourceAttribution)> {
    AttributionSubject::ALL
        .into_iter()
        .filter(|s| {
            !matches!(
                s,
                AttributionSubject::Source(
                    core_types::SourceId::Fixtures | core_types::SourceId::Acled
                )
            )
        })
        .map(|s| (s, attribution_for(s)))
}

/// Label for the leg a row describes — the same upstream can appear twice
/// (GDELT as a scheduled source and as the Media page's video lookup) and the
/// two are governed separately, so the distinction is on screen.
fn leg(subject: AttributionSubject) -> &'static str {
    match subject {
        AttributionSubject::Source(_) => "scheduled source",
        AttributionSubject::GoogleGemini => "Daily Events (on request)",
        AttributionSubject::MediaGdelt | AttributionSubject::MediaTelegram => {
            "Media page (on request)"
        }
    }
}

/// UTC date of the fetch that put this subject's rows on screen, for the one
/// citation template that carries a date slot.
///
/// Read from the status lines the worker already sends — no query, no clock
/// call. Only a scheduled source has a fetch to date: the on-request legs run
/// per user action and persist nothing, so there is no "accessed on" for them
/// to claim.
fn accessed_on(app: &App, subject: AttributionSubject) -> Option<chrono::NaiveDate> {
    let AttributionSubject::Source(id) = subject else {
        return None;
    };
    let epoch = app
        .source_statuses
        .iter()
        .find(|s| s.source == id)?
        .last_success_epoch_s?;
    chrono::DateTime::from_timestamp(epoch, 0).map(|dt| dt.date_naive())
}

/// What stays on this computer and what leaves it, in plain words. Every
/// line is a fact from docs/SAFETY_AND_PRIVACY.md (hard rules 2, 5 and 6,
/// "Third-party processing", "On-demand media lookup"); simplify the wording
/// here, never the facts.
const PRIVACY: [(&str, &str); 5] = [
    (
        "Your map lives on this computer. ",
        "Everything it shows is kept in a local database in the app's data folder.",
    ),
    (
        "Headlines and counts, not articles. ",
        "It keeps titles, links, outlets and counts, never full article text.",
    ),
    (
        "Social feeds are counted, not collected. ",
        "No post, message, author or handle is stored, only how many mentioned a place.",
    ),
    (
        "Only Daily Events sends stored data out, and only when you ask. ",
        "It sends Google Gemini a bounded set of counts and headlines for one day. \
         Social chatter is never part of it.",
    ),
    (
        "Media searches are not saved. ",
        "A search sends only the place, topic and time window you chose; results \
         last until your next search or until you close the app.",
    ),
];

pub fn show(app: &App, ui: &mut Ui) {
    ui.set_max_width(820.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Live Earth Signals")
                .size(22.0)
                .strong()
                .color(TEXT_LEAD),
        );
        crate::settings_screen::pill(
            ui,
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            crate::style::ACCENT,
        );
    });
    ui.label(
        RichText::new(
            "See the signal. Question the story. A live map of news attention, \
             reported events, official alerts and counted chatter, kept apart.",
        )
        .color(TEXT_DIM),
    );
    ui.label(
        RichText::new(format!(
            "Free software, licensed {}.",
            env!("CARGO_PKG_LICENSE")
        ))
        .small()
        .color(TEXT_DIM),
    );
    ui.add_space(10.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            section(ui, "What stays on your computer");
            crate::settings_screen::card(ui, |ui| {
                for (lead, text) in PRIVACY {
                    ui.horizontal(|ui| {
                        crate::style::dot_swatch(ui, crate::style::GOOD);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(RichText::new(lead).strong().color(TEXT_LEAD));
                            ui.label(RichText::new(text).color(TEXT_DIM));
                        });
                    });
                    ui.add_space(2.0);
                }
                ui.label(
                    RichText::new("The full policy is docs/SAFETY_AND_PRIVACY.md.")
                        .small()
                        .color(TEXT_DIM),
                );
            });

            section(ui, "Where the data comes from");
            ui.label(
                RichText::new(
                    "This app shows data owned by other people. Where their terms \
                     require a citation it is printed exactly as required: please \
                     copy it as-is when quoting.",
                )
                .color(TEXT_DIM),
            );
            ui.add_space(4.0);
            for (subject, attr) in listed() {
                source_card(app, ui, subject, &attr);
                ui.add_space(4.0);
            }

            section(ui, "Built in");
            for (name, what, url) in BUNDLED {
                crate::settings_screen::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(*name).strong().color(TEXT_LEAD));
                        ui.hyperlink_to(RichText::new("site ↗").small(), *url);
                    });
                    ui.label(RichText::new(*what).color(TEXT_DIM).small());
                    ui.label(
                        RichText::new("Public domain; no attribution required, given anyway.")
                            .color(TEXT_DIM)
                            .small(),
                    );
                });
            }

            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "New here? Press ? for a short guide to reading the map. Feeds \
                     and keys are on the Settings page.",
                )
                .color(TEXT_DIM),
            );
        });
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).size(16.0).strong().color(TEXT_LEAD));
    ui.add_space(4.0);
}

/// One upstream: name, which leg it is, licence, terms, and its mandated
/// citation (verbatim) when there is one.
fn source_card(app: &App, ui: &mut Ui, subject: AttributionSubject, attr: &SourceAttribution) {
    crate::settings_screen::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(attr.display_name).strong().color(TEXT_LEAD));
            ui.label(RichText::new(leg(subject)).color(TEXT_DIM).small());
            if let Some(url) = attr.homepage_url {
                ui.hyperlink_to(RichText::new("terms ↗").small(), url);
            }
        });
        ui.label(RichText::new(attr.licence_label).color(TEXT_DIM).small());
        // Borrows for every row but one whose template has a date slot to
        // fill; one small string while this page is open is the whole cost.
        if let Some(text) = attr.citation(accessed_on(app, subject)) {
            ui.add_space(3.0);
            ui.label(RichText::new("Required citation").small().color(TEXT_DIM));
            // Monospace so it reads as a quoted citation rather than as our
            // own prose, and is obviously the thing to copy.
            ui.label(
                RichText::new(text.as_ref())
                    .monospace()
                    .size(12.0)
                    .color(TEXT_LEAD),
            );
            if text.contains(ACCESS_DATE_SLOT) {
                // Nothing has been fetched from this source in this install,
                // so there is no access date to assert. Say who has to fill it
                // rather than inventing one.
                ui.label(
                    RichText::new(
                        "No successful fetch here yet: put in the date you accessed \
                         the data before quoting this.",
                    )
                    .color(TEXT_DIM)
                    .small(),
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The point of this screen. If a mandated citation stops being rendered,
    /// the application is out of compliance with an upstream's terms while
    /// still showing an "About" box that looks complete.
    #[test]
    fn every_mandated_citation_is_listed() {
        let mandated: Vec<_> = AttributionSubject::ALL
            .into_iter()
            .filter(|s| attribution_for(*s).attribution_text.is_some())
            // ACLED is a worker/API source only; the desktop never fetches
            // it, so it has nothing to cite here.
            .filter(|s| *s != AttributionSubject::Source(core_types::SourceId::Acled))
            .collect();
        assert!(
            !mandated.is_empty(),
            "the attribution table has no mandated citations at all"
        );
        for subject in mandated {
            assert!(
                listed().any(|(s, _)| s == subject),
                "{subject:?} mandates a citation but About filters it out"
            );
        }
    }

    /// Fixtures are the only subject this screen may drop, and only because
    /// the desktop never loads them.
    #[test]
    fn only_fixtures_and_acled_are_omitted() {
        assert_eq!(listed().count() + 2, AttributionSubject::ALL.len());
        assert!(
            !listed().any(|(_, a)| a.display_name.contains("Fixtures")),
            "fixtures credited on a live-only desktop"
        );
        assert!(
            !listed().any(|(_, a)| a.display_name.contains("ACLED")),
            "ACLED credited on a desktop that no longer fetches it"
        );
    }

    /// A citation with a date slot can only be completed from a scheduled
    /// source's `last_success`. If a slot ever appears on an on-request leg,
    /// `accessed_on` has nothing to fill it with and the screen would show a
    /// bare `[DATE]` forever.
    #[test]
    fn every_dated_citation_belongs_to_a_scheduled_source() {
        for (subject, attr) in listed() {
            if attr.citation_needs_access_date() {
                assert!(
                    matches!(subject, AttributionSubject::Source(_)),
                    "{subject:?} needs an access date but has no scheduled fetch to date it from"
                );
            }
        }
    }

    /// The privacy summary must keep naming the one path that sends stored
    /// data out, and the aggregate-only chatter boundary.
    #[test]
    fn privacy_summary_keeps_its_facts() {
        let all: String = PRIVACY.iter().flat_map(|(a, b)| [*a, *b]).collect();
        for fact in [
            "Daily Events",
            "Google Gemini",
            "only when you ask",
            "never full article",
            "No post",
        ] {
            assert!(all.contains(fact), "privacy summary lost: {fact}");
        }
    }

    /// `RichText` renders markup literally, so stray emphasis characters would
    /// appear on screen as punctuation.
    #[test]
    fn attribution_text_is_plain() {
        for (_, attr) in listed() {
            if let Some(text) = attr.attribution_text {
                assert!(!text.contains("**"), "{text}");
            }
        }
    }
}
