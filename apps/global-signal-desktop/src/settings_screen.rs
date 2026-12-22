//! "Settings" — a checklist of the feeds, each with one plain status and the
//! one switch that changes it.
//!
//! Three things can stop a source producing data, and conflating them is what
//! makes a dark feed unexplainable:
//!
//! - **compiled in** — the desktop was built with that source's `*-live`
//!   Cargo feature. A build without it has no network path at all, and no
//!   amount of configuration will change that.
//! - **configured** — the credentials it needs are present in the process
//!   environment. Keyless sources are always configured.
//! - **switched on** — the user has not turned it off here.
//!
//! Plus the global live-updates pause, which is deliberately *not* a per-
//! source setting: it is one switch in the top bar, and a source turned off
//! here stays off across a pause/resume cycle.
//!
//! Each row leads with a short status pill ("Live", "Needs a key", "Off")
//! and a sentence in plain words; the timings and the worker's own report sit
//! one click away under "details", for when something looks wrong.
//!
//! Credential values never appear on this screen, in any form — not a value,
//! not a masked prefix, not a length, not a "looks valid" hint. Only the env
//! var *name* and a yes/no. That is CLAUDE.md product rule 5, and it is why
//! this module never touches `std::env::var`'s return value beyond the
//! emptiness check `SourceAttribution::is_configured` already does.
//!
//! Everything rendered here is already-owned UI state: `App::source_statuses`
//! is fed by the ingest worker's existing status channel, so drawing this
//! page issues no query and blocks no frame.

use core_types::{AttributionSubject, SourceAttribution, SourceId, attribution_for};
use egui::{Color32, RichText, Ui};

use crate::app::App;
use crate::ingest::{self, SourceStatus};

use crate::style::{GOOD as OK, TEXT_DIM, TEXT_FAINT as OFF, TEXT_STRONG as TEXT_LEAD, WARN};

/// Live sources the desktop schedules, in the order they appear on screen:
/// keyless first, so a new install sees a column of "Live" before the one or
/// two that want a key. Fixtures are excluded on purpose: the desktop never
/// runs them, so a row for them would offer a switch that controls nothing.
const SCHEDULED: [SourceId; 8] = [
    SourceId::Gdelt,
    SourceId::Wikipedia,
    SourceId::Noaa,
    SourceId::Ioda,
    SourceId::CityCrime,
    SourceId::Bluesky,
    SourceId::Ucdp,
    SourceId::Telegram,
];

/// The on-demand third-party legs. Not sources: they have no cadence, no
/// status line, and nothing to switch — they run only when a person asks
/// (CLAUDE.md: "Media search is never scheduled"). They are listed so a
/// person can see whether the credentials for them are in place.
const ON_DEMAND: [AttributionSubject; 3] = [
    AttributionSubject::GoogleGemini,
    AttributionSubject::MediaGdelt,
    AttributionSubject::MediaTelegram,
];

/// A short name and one sentence on what a feed adds, in plain words. The
/// attribution table's display names are the formal credits (they belong on
/// About); this is what a person deciding "do I want this on?" needs.
fn plain(subject: AttributionSubject) -> (&'static str, &'static str) {
    match subject {
        AttributionSubject::Source(id) => match id {
            SourceId::Gdelt => (
                "World news coverage",
                "How much the world's news is covering each place (GDELT).",
            ),
            SourceId::Wikipedia => (
                "Wikipedia current events",
                "The volunteer-written daily news rundown, shading each country it names.",
            ),
            SourceId::Noaa => (
                "US weather alerts",
                "Official National Weather Service warnings. United States only.",
            ),
            SourceId::Ioda => (
                "Internet outages",
                "Country-level internet disruptions measured by IODA (Georgia Tech).",
            ),
            SourceId::CityCrime => (
                "City crime totals",
                "Daily police-recorded crime totals for a few US cities. No individual incidents.",
            ),
            SourceId::Bluesky => (
                "Bluesky chatter",
                "How many public posts mention a place and topic. Posts are never kept.",
            ),
            SourceId::Ucdp => (
                "Conflict events (UCDP)",
                "Researcher-checked conflict events with casualty estimates. Free token.",
            ),
            SourceId::Telegram => (
                "Telegram chatter",
                "Message counts from a fixed list of public channels. Messages are never kept.",
            ),
            SourceId::Acled => ("ACLED", "Worker-only; the desktop does not fetch it."),
            SourceId::Fixtures => ("Fixtures", "Test data; never loaded by the desktop."),
        },
        AttributionSubject::GoogleGemini => (
            "Daily Events summaries",
            "Google Gemini writes a two-part summary of a day you pick, only when you ask.",
        ),
        AttributionSubject::MediaGdelt => (
            "Media search: news video",
            "Finds public news video for one place you search for (GDELT).",
        ),
        AttributionSubject::MediaTelegram => (
            "Media search: Telegram video",
            "Adds public Telegram video to a Media search, labelled unverified.",
        ),
    }
}

/// Was this leg's Cargo feature compiled into *this* binary?
///
/// The attribution table stores the feature's name; only the desktop crate
/// can answer whether it was enabled, because `cfg!` is evaluated where it is
/// written. An unrecognised name reports "not compiled" rather than
/// optimistically claiming otherwise — and `every_feature_flag_is_known`
/// below fails the build's test run if one ever appears.
pub(crate) fn compiled_in(flag: Option<&str>) -> bool {
    match flag {
        // No feature gates this leg: it is always built.
        None => true,
        Some("noaa-live") => cfg!(feature = "noaa-live"),
        Some("ioda-live") => cfg!(feature = "ioda-live"),
        Some("bluesky-live") => cfg!(feature = "bluesky-live"),
        Some("telegram-live") => cfg!(feature = "telegram-live"),
        Some("ucdp-live") => cfg!(feature = "ucdp-live"),
        Some("crime-live") => cfg!(feature = "crime-live"),
        Some("wikipedia-live") => cfg!(feature = "wikipedia-live"),
        Some("gemini-live") => cfg!(feature = "gemini-live"),
        Some("media-live") => cfg!(feature = "media-live"),
        Some(_) => false,
    }
}

/// Telegram's credentials are not a pasteable key: they come with a one-time
/// terminal sign-in, so its "missing" state reads differently.
fn needs_sign_in(attr: &SourceAttribution) -> bool {
    attr.env_vars.iter().any(|v| v.starts_with("TELEGRAM"))
}

/// Nominal cadence as words. Rendered from `ingest::cadence_secs` rather than
/// re-stated here, so the screen cannot claim an interval the worker does not
/// use.
fn fmt_cadence(secs: u64) -> String {
    if secs.is_multiple_of(3600) {
        format!("every {}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("every {}m", secs / 60)
    } else {
        format!("every {secs}s")
    }
}

fn fmt_ts(epoch_s: i64) -> String {
    chrono::DateTime::from_timestamp(epoch_s, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("t={epoch_s}"))
}

/// Compact relative time vs. `now`, both epoch seconds.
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

/// One `label: value` line, dim label, so the rows line up.
fn field(ui: &mut Ui, label: &str, value: RichText) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [96.0, 14.0],
            egui::Label::new(RichText::new(label).small().color(TEXT_DIM)),
        );
        ui.label(value.small());
    });
}

// TODO(style): `pill` and `card` below are candidates for style.rs; the
// keys card and About use them too.

/// A small rounded status pill: a dot and a word, so state never rests on
/// colour alone.
pub(crate) fn pill(ui: &mut Ui, text: &str, colour: Color32) {
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.16))
        .stroke(egui::Stroke::new(1.0, colour.gamma_multiply(0.55)))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(colour));
        });
}

/// A rounded card around one row.
pub(crate) fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(crate::style::CARD_BG)
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Where a feed stands, first blocking reason first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedState {
    NotBuilt,
    NeedsKey,
    NeedsSignIn,
    Off,
    Paused,
    Trouble,
    Starting,
    Live,
}

impl FeedState {
    fn of(
        attr: &SourceAttribution,
        built: bool,
        enabled: bool,
        online: bool,
        status: Option<&SourceStatus>,
    ) -> Self {
        if !built {
            Self::NotBuilt
        } else if !attr.is_configured() {
            if needs_sign_in(attr) {
                Self::NeedsSignIn
            } else {
                Self::NeedsKey
            }
        } else if !enabled {
            Self::Off
        } else if !online {
            Self::Paused
        } else {
            match status {
                Some(s) if s.degraded => Self::Trouble,
                Some(s) if s.last_success_epoch_s.is_some() => Self::Live,
                _ => Self::Starting,
            }
        }
    }

    fn pill(self) -> (&'static str, Color32) {
        match self {
            Self::NotBuilt => ("Not in this build", OFF),
            Self::NeedsKey => ("Needs a key", WARN),
            Self::NeedsSignIn => ("Needs sign-in", WARN),
            Self::Off => ("Off", OFF),
            Self::Paused => ("Paused", OFF),
            Self::Trouble => ("Having trouble", WARN),
            Self::Starting => ("Starting", OK),
            Self::Live => ("Live", OK),
        }
    }
}

/// The single sentence that explains why a source is or is not fetching.
///
/// Order matters: it reports the *first* thing that would have to change,
/// so a person fixes one problem at a time instead of setting a key for a
/// source their build cannot use.
fn readiness(
    attr: &SourceAttribution,
    built: bool,
    enabled: bool,
    online: bool,
) -> (String, Color32) {
    if !built {
        let flag = attr.feature_flag.unwrap_or("(none)");
        return (
            format!("not compiled in — this build lacks the `{flag}` feature"),
            OFF,
        );
    }
    if !attr.is_configured() {
        let names = attr.env_vars.join(", ");
        if needs_sign_in(attr) {
            return (
                format!(
                    "needs a one-time sign-in — see Telegram under Set up keys above ({names})"
                ),
                WARN,
            );
        }
        return (
            format!("needs a key — paste it under Set up keys above ({names})"),
            WARN,
        );
    }
    if !enabled {
        return (
            "switched off — tick the box to turn it back on".to_string(),
            OFF,
        );
    }
    if !online {
        return (
            "ready — live updates are paused in the top bar".to_string(),
            OFF,
        );
    }
    ("fetching on cadence".to_string(), OK)
}

/// Credential state as a phrase — env var names only, never a value.
fn credential_line(attr: &SourceAttribution) -> (String, Color32) {
    if !attr.credentials_required {
        return ("no credentials needed".to_string(), TEXT_DIM);
    }
    let names = attr.env_vars.join(", ");
    if attr.is_configured() {
        (format!("configured · reads {names}"), OK)
    } else {
        (format!("not configured · reads {names}"), WARN)
    }
}

/// Draw the whole screen. Returns the toggle the user just flipped, if any —
/// applying it needs `&mut App`, and the rows borrow `App` immutably to read
/// their status, so the decision is returned rather than made in place.
#[must_use]
pub fn show(app: &App, ui: &mut Ui) -> Option<(SourceId, bool)> {
    let mut toggled = None;
    let now = chrono::Utc::now().timestamp();

    let states: Vec<FeedState> = SCHEDULED
        .iter()
        .map(|&source| {
            let attr = attribution_for(AttributionSubject::Source(source));
            let status = app.source_statuses.iter().find(|s| s.source == source);
            FeedState::of(
                &attr,
                compiled_in(attr.feature_flag),
                !app.disabled_sources.contains(&source),
                app.online,
                status,
            )
        })
        .collect();

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Feeds").size(17.0).strong().color(TEXT_LEAD));
        ui.add_space(8.0);
        let count = |f: &dyn Fn(FeedState) -> bool| states.iter().filter(|s| f(**s)).count();
        let on = count(&|s| {
            matches!(
                s,
                FeedState::Live | FeedState::Starting | FeedState::Trouble
            )
        });
        let keys = count(&|s| matches!(s, FeedState::NeedsKey | FeedState::NeedsSignIn));
        let off = count(&|s| matches!(s, FeedState::Off));
        let paused = count(&|s| matches!(s, FeedState::Paused));
        pill(ui, &format!("{on} on"), OK);
        if paused > 0 {
            pill(ui, &format!("{paused} paused"), OFF);
        }
        if keys > 0 {
            pill(
                ui,
                &format!("{keys} {} setup", if keys == 1 { "needs" } else { "need" }),
                WARN,
            );
        }
        if off > 0 {
            pill(ui, &format!("{off} off"), OFF);
        }
    });
    ui.label(
        RichText::new(
            "Untick a feed to stop it. Your choice is remembered, and nothing \
             already on the map is deleted.",
        )
        .color(TEXT_DIM),
    );
    ui.add_space(6.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for (source, state) in SCHEDULED.into_iter().zip(states) {
                let attr = attribution_for(AttributionSubject::Source(source));
                let status = app.source_statuses.iter().find(|s| s.source == source);
                source_row(ui, app, source, &attr, state, status, now, &mut toggled);
                ui.add_space(4.0);
            }

            ui.add_space(10.0);
            ui.label(
                RichText::new("Only when you ask")
                    .size(15.0)
                    .strong()
                    .color(TEXT_LEAD),
            );
            ui.label(
                RichText::new(
                    "These never run on their own. They work only when you ask for a \
                     Daily Events summary or run a Media search.",
                )
                .color(TEXT_DIM),
            );
            ui.add_space(4.0);
            for subject in ON_DEMAND {
                on_demand_row(ui, subject);
                ui.add_space(4.0);
            }
        });

    toggled
}

fn on_demand_row(ui: &mut Ui, subject: AttributionSubject) {
    let attr = attribution_for(subject);
    let built = compiled_in(attr.feature_flag);
    let (name, what) = plain(subject);
    let (text, colour) = if !built {
        ("Not in this build", OFF)
    } else if !attr.is_configured() {
        if needs_sign_in(&attr) {
            ("Needs sign-in", WARN)
        } else {
            ("Needs a key", WARN)
        }
    } else {
        ("Ready", OK)
    };
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(name).strong().color(TEXT_LEAD));
                ui.label(RichText::new(what).small().color(TEXT_DIM));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill(ui, text, colour);
            });
        });
        egui::CollapsingHeader::new(RichText::new("details").small().color(TEXT_DIM))
            .id_salt(("on_demand_details", attr.display_name))
            .show(ui, |ui| {
                field(
                    ui,
                    "provider",
                    RichText::new(attr.display_name).color(TEXT_DIM),
                );
                let (cred, c) = credential_line(&attr);
                field(ui, "credentials", RichText::new(cred).color(c));
                if !built {
                    let flag = attr.feature_flag.unwrap_or("(none)");
                    field(
                        ui,
                        "build",
                        RichText::new(format!("lacks the `{flag}` feature")).color(OFF),
                    );
                }
                if let Some(url) = attr.homepage_url {
                    ui.hyperlink_to(RichText::new("terms ↗").small(), url);
                }
            });
    });
}

/// One scheduled source: switch, name, status, and its timing on demand.
#[allow(clippy::too_many_arguments)]
fn source_row(
    ui: &mut Ui,
    app: &App,
    source: SourceId,
    attr: &SourceAttribution,
    state: FeedState,
    status: Option<&SourceStatus>,
    now: i64,
    toggled: &mut Option<(SourceId, bool)>,
) {
    let built = compiled_in(attr.feature_flag);
    // The persisted set is the authority for the switch, not the status line:
    // the status line can lag a frame behind a click, and a checkbox that
    // snaps back looks broken.
    let enabled = !app.disabled_sources.contains(&source);
    let (name, what) = plain(AttributionSubject::Source(source));

    card(ui, |ui| {
        ui.horizontal(|ui| {
            // Disabled when the build cannot use the source at all: offering
            // a switch that changes nothing is worse than showing why it is
            // dark.
            let mut on = enabled;
            let response = ui
                .add_enabled(built, egui::Checkbox::without_text(&mut on))
                .on_hover_text(if enabled {
                    "Untick to stop this feed"
                } else {
                    "Tick to turn this feed on"
                });
            if response.changed() {
                *toggled = Some((source, on));
            }
            ui.vertical(|ui| {
                ui.label(RichText::new(name).strong().color(if enabled {
                    TEXT_LEAD
                } else {
                    TEXT_DIM
                }));
                ui.label(RichText::new(what).small().color(TEXT_DIM));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, colour) = state.pill();
                pill(ui, text, colour);
            });
        });

        // The one next step, when there is one, in words — not hidden in
        // details, because it is the thing a person came here to find.
        match state {
            FeedState::NeedsKey | FeedState::NeedsSignIn | FeedState::NotBuilt => {
                let (line, colour) = readiness(attr, built, enabled, app.online);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(22.0);
                    ui.label(RichText::new(line).small().color(colour));
                    if state != FeedState::NotBuilt {
                        let label = if state == FeedState::NeedsKey {
                            "Add key"
                        } else {
                            "How to sign in"
                        };
                        if ui
                            .add(egui::Button::new(label).fill(crate::style::ACCENT_WEAK))
                            .on_hover_text("Opens Set up keys at the top of this page")
                            .clicked()
                        {
                            crate::credentials::open_keys_section(ui.ctx());
                        }
                    }
                });
            }
            FeedState::Trouble => {
                if let Some(s) = status {
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        ui.label(
                            RichText::new(format!(
                                "Last try failed; it will retry on its own. {}",
                                s.detail
                            ))
                            .small()
                            .color(WARN),
                        );
                    });
                }
            }
            _ => {}
        }

        egui::CollapsingHeader::new(RichText::new("details").small().color(TEXT_DIM))
            .id_salt(("feed_details", source))
            .show(ui, |ui| {
                details(ui, app, source, attr, status, built, enabled, now)
            });
    });
}

/// Timings, credentials, and the worker's own words for the last cycle.
#[allow(clippy::too_many_arguments)]
fn details(
    ui: &mut Ui,
    app: &App,
    source: SourceId,
    attr: &SourceAttribution,
    status: Option<&SourceStatus>,
    built: bool,
    enabled: bool,
    now: i64,
) {
    let (state, colour) = readiness(attr, built, enabled, app.online);
    field(ui, "state", RichText::new(state).color(colour));
    field(
        ui,
        "provider",
        RichText::new(attr.display_name).color(TEXT_DIM),
    );

    let (cred, cred_colour) = credential_line(attr);
    field(ui, "credentials", RichText::new(cred).color(cred_colour));

    let cadence = ingest::cadence_secs(source);
    field(
        ui,
        "checks",
        RichText::new(cadence.map_or_else(|| "not scheduled".to_string(), fmt_cadence))
            .color(TEXT_DIM),
    );

    if let Some(url) = attr.homepage_url {
        ui.horizontal(|ui| {
            ui.add_space(100.0);
            ui.hyperlink_to(RichText::new("terms ↗").small(), url);
        });
    }

    let Some(status) = status else {
        // The worker sends a line per source at startup, so this is a
        // first-frames state rather than a missing feed.
        field(
            ui,
            "last fetch",
            RichText::new("no report from the worker yet").color(TEXT_DIM),
        );
        return;
    };

    let when = |ts: Option<i64>| match ts {
        Some(ts) => {
            RichText::new(format!("{} ({})", fmt_ts(ts), fmt_relative(ts, now))).color(TEXT_DIM)
        }
        None => RichText::new("never").color(TEXT_DIM),
    };
    field(ui, "last success", when(status.last_success_epoch_s));
    field(ui, "last attempt", when(status.last_attempt_epoch_s));
    field(
        ui,
        "next check",
        match status.next_attempt_epoch_s {
            Some(ts) => RichText::new(fmt_relative(ts, now)).color(TEXT_DIM),
            None => RichText::new("not scheduled").color(TEXT_DIM),
        },
    );

    // The worker's own words for the last cycle: counts on success, the error
    // on failure. Shown verbatim so a failing source explains itself here
    // instead of only in the log.
    let detail_colour = if status.degraded || status.partial {
        WARN
    } else {
        TEXT_DIM
    };
    field(
        ui,
        "last report",
        RichText::new(status.detail.clone()).color(detail_colour),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `compiled_in` matches on feature names as strings, so a renamed or new
    /// feature would silently render "not compiled" forever. This is the test
    /// that catches it.
    #[test]
    fn every_feature_flag_is_known() {
        for subject in AttributionSubject::ALL {
            let attr = attribution_for(subject);
            let Some(flag) = attr.feature_flag else {
                continue;
            };
            // ACLED's flag belongs to the worker build; the desktop no
            // longer schedules it, so Settings never asks about it.
            if flag == "acled-live" {
                continue;
            }
            assert!(
                matches!(
                    flag,
                    "ucdp-live"
                        | "crime-live"
                        | "wikipedia-live"
                        | "noaa-live"
                        | "ioda-live"
                        | "bluesky-live"
                        | "telegram-live"
                        | "gemini-live"
                        | "media-live"
                ),
                "{flag} is in the attribution table but not in compiled_in()"
            );
        }
    }

    /// Every scheduled source has a cadence to show, and fixtures are not one
    /// of them.
    #[test]
    fn scheduled_sources_have_a_cadence() {
        for source in SCHEDULED {
            assert!(
                ingest::cadence_secs(source).is_some(),
                "{source:?} is listed as scheduled but has no cadence"
            );
        }
        assert!(!SCHEDULED.contains(&SourceId::Fixtures));
    }

    /// Product rule 5. The screen may name an env var; it may never render
    /// anything derived from its value — not the value, not a prefix, not a
    /// length, not a checksum. `credential_line` is the only place a var name
    /// is formatted, so this pins its output to strings built solely from the
    /// names: any future edit that folds in something value-derived fails
    /// here, on whichever branch this machine's environment happens to take.
    #[test]
    fn credential_line_is_built_only_from_env_var_names() {
        for subject in AttributionSubject::ALL {
            let attr = attribution_for(subject);
            let (line, _) = credential_line(&attr);
            if !attr.credentials_required {
                assert_eq!(line, "no credentials needed");
                continue;
            }
            let names = attr.env_vars.join(", ");
            assert!(
                line == format!("configured · reads {names}")
                    || line == format!("not configured · reads {names}"),
                "{subject:?} renders a credential line this test does not \
                 recognise, which is how a value would get on screen: {line}"
            );
        }
    }

    /// The unconfigured path is the one a person actually hits, so its wording
    /// has to name the variable to set rather than just saying "no".
    #[test]
    fn unconfigured_says_what_to_set() {
        let attr = attribution_for(AttributionSubject::Source(SourceId::Ucdp));
        assert!(attr.credentials_required);
        assert!(!attr.env_vars.is_empty());
        let (line, colour) = readiness(&attr, true, true, true);
        if attr.is_configured() {
            // A developer machine with a real UCDP token present.
            assert_eq!(line, "fetching on cadence");
        } else {
            assert!(line.starts_with("needs a key"), "{line}");
            for name in attr.env_vars {
                assert!(line.contains(name), "{line} omits {name}");
            }
            assert_eq!(colour, WARN);
            assert_eq!(
                FeedState::of(&attr, true, true, true, None),
                FeedState::NeedsKey
            );
        }
    }

    /// Telegram cannot be fixed by pasting a key, so it must never be told
    /// to.
    #[test]
    fn telegram_asks_for_a_sign_in_not_a_key() {
        let attr = attribution_for(AttributionSubject::Source(SourceId::Telegram));
        if attr.is_configured() {
            return;
        }
        let (line, _) = readiness(&attr, true, true, true);
        assert!(line.starts_with("needs a one-time sign-in"), "{line}");
        assert_eq!(
            FeedState::of(&attr, true, true, true, None),
            FeedState::NeedsSignIn
        );
    }

    /// "Not compiled" outranks "not configured": setting a key for a source
    /// this build cannot call would be wasted effort.
    #[test]
    fn missing_feature_is_reported_before_missing_credentials() {
        let attr = attribution_for(AttributionSubject::Source(SourceId::Ucdp));
        let (line, _) = readiness(&attr, false, true, true);
        assert!(line.starts_with("not compiled in"), "{line}");
        assert_eq!(
            FeedState::of(&attr, false, true, true, None),
            FeedState::NotBuilt
        );
    }

    /// A keyless feed that is switched off says Off, and paused says Paused,
    /// whatever its last status line.
    #[test]
    fn switch_and_pause_outrank_status() {
        let attr = attribution_for(AttributionSubject::Source(SourceId::Gdelt));
        assert_eq!(
            FeedState::of(&attr, true, false, true, None),
            FeedState::Off
        );
        assert_eq!(
            FeedState::of(&attr, true, true, false, None),
            FeedState::Paused
        );
        assert_eq!(
            FeedState::of(&attr, true, true, true, None),
            FeedState::Starting
        );
    }

    /// Every row has a plain name and a sentence.
    #[test]
    fn every_listed_row_has_plain_words() {
        for s in SCHEDULED {
            let (n, w) = plain(AttributionSubject::Source(s));
            assert!(!n.is_empty() && w.len() > 20, "{s:?}");
        }
        for s in ON_DEMAND {
            let (n, w) = plain(s);
            assert!(!n.is_empty() && w.len() > 20, "{s:?}");
        }
    }

    #[test]
    fn cadence_reads_as_words() {
        assert_eq!(fmt_cadence(43_200), "every 12h");
        assert_eq!(fmt_cadence(900), "every 15m");
        assert_eq!(fmt_cadence(90), "every 90s");
    }
}
