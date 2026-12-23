//! The place briefing: what each signal family reports at the selected place,
//! who reported it, and how that compares with the family's own usual level.
//!
//! Four families, four units, never one number (CLAUDE.md product rule 1).
//! Nothing here adds one family's count to another's, and the timeline gives
//! each family its own lane scaled to its own peak for the same reason.

use core_types::{BUCKET_SECS, SignalFamily, SourceId};
use egui::{Color32, RichText, Vec2};
use renderer::MapStyle;
use storage::{BRIEFING_FAMILIES, FamilyBrief, FamilySpike, PlaceScope};

use crate::app::App;
use crate::style::{TEXT_DIM, TEXT_STRONG, WARN};

use super::fmt_relative;

/// The map colour a family is drawn in elsewhere, reused so a family looks
/// the same in the briefing as on the map.
pub(super) fn family_color(style: &MapStyle, family: SignalFamily) -> Color32 {
    match family {
        SignalFamily::MediaAttention => style.marker_attention,
        SignalFamily::RecordedEvent => style.marker_conflict,
        SignalFamily::OfficialAlert => style.marker_alert,
        SignalFamily::Chatter => style.marker_chatter,
        SignalFamily::Measurement => style.marker_other,
    }
}

/// Short lane label for the timeline.
fn family_short(family: SignalFamily) -> &'static str {
    match family {
        SignalFamily::MediaAttention => "Attention",
        SignalFamily::RecordedEvent => "Events",
        SignalFamily::OfficialAlert => "Alerts",
        SignalFamily::Chatter => "Chatter",
        SignalFamily::Measurement => "Measurements",
    }
}

/// The name a person knows a source by.
pub(super) fn source_name(source: SourceId) -> &'static str {
    match source {
        SourceId::Fixtures => "test fixtures",
        SourceId::Gdelt => "GDELT",
        SourceId::Acled => "ACLED",
        SourceId::Noaa => "NOAA / NWS",
        SourceId::Ioda => "IODA",
        SourceId::Bluesky => "Bluesky",
        SourceId::Telegram => "Telegram",
        SourceId::Ucdp => "UCDP GED",
        SourceId::CityCrime => "city police data",
        SourceId::Wikipedia => "Wikipedia Current events",
    }
}

/// A family's count in its own unit: "12 articles in 3 records".
pub(super) fn count_text(brief: &FamilyBrief) -> String {
    let unit = brief.family.volume_unit();
    let rows = record_noun(brief.family, brief.records);
    match brief.family {
        SignalFamily::MediaAttention if brief.records > 0 => format!(
            "{} {} · {} {rows}",
            brief.volume,
            unit.label(brief.volume),
            brief.records
        ),
        SignalFamily::Chatter if brief.records > 0 => format!(
            "{} {} in {} {rows}",
            brief.volume,
            unit.label(brief.volume),
            brief.records
        ),
        _ => format!("{} {}", brief.records, unit.label(brief.records)),
    }
}

/// What one stored row is in a family. A media-attention row is one place an
/// article names (an article naming three cities is three rows), so those
/// rows, and the baseline built from them, are place mentions, not articles.
pub(super) fn record_noun(family: SignalFamily, n: u64) -> &'static str {
    match (family, n == 1) {
        (SignalFamily::MediaAttention, true) => "place mention",
        (SignalFamily::MediaAttention, false) => "place mentions",
        (SignalFamily::Chatter, true) => "window",
        (SignalFamily::Chatter, false) => "windows",
        (_, true) => "record",
        (_, false) => "records",
    }
}

/// GDELT stores admin-1 as a FIPS code ("NI05", "FR00"): a key, not a name a
/// person can read. Those are left out of the "regions named" list until the
/// source maps them to names.
pub(super) fn readable_admin1(name: &str) -> bool {
    let b = name.as_bytes();
    !(b.len() == 4
        && b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..]
            .iter()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()))
}

/// How this window compares with the family's own usual level here, and a
/// colour when it is worth drawing the eye.
pub(super) fn spike_text(
    spike: Option<&FamilySpike>,
    family: SignalFamily,
) -> (String, Option<Color32>) {
    // The baseline counts rows, so the comparison is in rows too: for media
    // attention that is place mentions, said out loud rather than "articles".
    let level = if family == SignalFamily::MediaAttention {
        "level of place mentions"
    } else {
        "level"
    };
    let Some(spike) = spike else {
        return ("nothing on record here to compare with".into(), None);
    };
    if spike.is_cold_start() {
        return (
            format!(
                "usual level still being learned ({} of {} days)",
                spike.sample_days,
                analytics::weights::MIN_BASELINE_DAYS
            ),
            None,
        );
    }
    // Most places' median is zero: quiet most days. A ratio against that
    // would turn one record into a "3×" spike, so below one expected record
    // the honest answer is words, not a multiplier.
    if spike.expected < 1.0 {
        return if spike.observed >= 3 {
            (
                format!(
                    "busier than usual ({} {} here; usually under 1 in a window this long)",
                    spike.observed,
                    record_noun(family, spike.observed)
                ),
                Some(WARN),
            )
        } else {
            (
                format!(
                    "usually quiet here; too few {} to call unusual",
                    record_noun(family, 2)
                ),
                None,
            )
        };
    }
    let r = spike.ratio();
    if r >= 1.5 {
        (
            format!("{r:.1}× its usual {level} (usual ≈ {:.1})", spike.expected),
            Some(WARN),
        )
    } else if r <= 0.67 {
        (
            format!(
                "below its usual {level} ({r:.1}×, usual ≈ {:.1})",
                spike.expected
            ),
            None,
        )
    } else {
        (
            format!("about its usual level (usual ≈ {:.1})", spike.expected),
            None,
        )
    }
}

impl App {
    /// One line per family for the map popover.
    pub(super) fn briefing_summary(&self, ui: &mut egui::Ui) {
        let Some(b) = &self.place.briefing else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Looking up what is reported here…").color(TEXT_DIM));
            });
            return;
        };
        for brief in &b.families {
            let color = family_color(&self.map.style, brief.family);
            ui.horizontal_wrapped(|ui| {
                crate::style::dot_swatch(ui, color);
                if brief.records == 0 {
                    ui.label(
                        RichText::new(format!("{}: none", brief.family.label())).color(TEXT_DIM),
                    );
                    return;
                }
                ui.label(format!("{}: {}", brief.family.label(), count_text(brief)));
                let (text, tint) = spike_text(brief.spike.as_ref(), brief.family);
                if brief.spike.is_some_and(|s| !s.is_cold_start()) {
                    let t = RichText::new(text).small();
                    ui.label(match tint {
                        Some(c) => t.color(c),
                        None => t.color(TEXT_DIM),
                    });
                }
            });
        }
    }

    /// The inspector's briefing: a card per family with its sources.
    pub(super) fn briefing_section(&self, ui: &mut egui::Ui) {
        let Some(b) = &self.place.briefing else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("briefing…").color(TEXT_DIM));
            });
            return;
        };
        let now = chrono::Utc::now().timestamp();
        for brief in &b.families {
            let color = family_color(&self.map.style, brief.family);
            egui::Frame::default()
                .fill(crate::style::CARD_BG)
                .corner_radius(6.0)
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        crate::style::dot_swatch(ui, color);
                        ui.label(
                            RichText::new(brief.family.label())
                                .strong()
                                .color(TEXT_STRONG),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let t = RichText::new(count_text(brief));
                            ui.label(if brief.records == 0 {
                                t.color(TEXT_DIM)
                            } else {
                                t
                            });
                        });
                    });
                    if brief.records == 0 {
                        ui.label(
                            RichText::new("none recorded here in this window")
                                .small()
                                .color(TEXT_DIM),
                        );
                        return;
                    }
                    let (text, tint) = spike_text(brief.spike.as_ref(), brief.family);
                    let mut line = text;
                    if let Some(latest) = brief.latest_epoch_s {
                        line.push_str(&format!(" · latest {}", fmt_relative(latest, now)));
                    }
                    let t = RichText::new(line).small();
                    ui.label(match tint {
                        Some(c) => t.color(c),
                        None => t.color(TEXT_DIM),
                    })
                    .on_hover_text(
                        "Compared with this family's own trailing 28-day median for the \
                         same hexes and times of day — never with another family's. \
                         Media attention is compared in place mentions (one per place an \
                         article names), the unit its baseline is kept in.",
                    );
                    for s in &brief.sources {
                        ui.horizontal(|ui| {
                            ui.add_space(18.0);
                            ui.label(RichText::new(source_name(s.source)).small());
                            let mut line = format!(
                                "{} {} · {}",
                                s.records,
                                record_noun(brief.family, s.records),
                                fmt_relative(s.latest_epoch_s, now)
                            );
                            // Reporting breadth only: how many outlets carried
                            // the record, never whether it is true.
                            if s.multi_outlet > 0 {
                                line.push_str(&format!(
                                    " · {} reported by 2+ outlets",
                                    s.multi_outlet
                                ));
                            }
                            ui.label(RichText::new(line).small().color(TEXT_DIM));
                        });
                    }
                });
            ui.add_space(3.0);
        }
        let admin1: Vec<&(String, u64)> = b
            .admin1
            .iter()
            .filter(|(a, _)| readable_admin1(a))
            .collect();
        if !admin1.is_empty() {
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Regions named:").small().color(TEXT_DIM));
                for (name, n) in admin1 {
                    ui.label(
                        RichText::new(format!("{name} ({n})"))
                            .small()
                            .background_color(Color32::from_rgb(36, 42, 54)),
                    );
                }
            });
        }
        if b.publisher_origin_excluded > 0 {
            ui.label(
                RichText::new(format!(
                    "{} articles from outlets based here are not counted: they say where \
                     the outlet is, not where the story is.",
                    b.publisher_origin_excluded
                ))
                .small()
                .color(TEXT_DIM),
            );
        }
    }

    /// 28 days of 6-h buckets, one lane per family.
    pub(super) fn family_timeline(&self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Last 28 days, by family").strong());
        let Some(h) = &self.place.history else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("querying…").small().color(TEXT_DIM));
            });
            return;
        };
        let span = h.span;
        let n = ((span.1 - span.0) / BUCKET_SECS).max(1) as usize;
        let window = self.current_window();
        let lane_h = 16.0;
        for family in BRIEFING_FAMILIES {
            let mut bars = vec![0u32; n];
            for p in h.points.iter().filter(|p| p.family == family) {
                let i = (p.bucket_start - span.0) / BUCKET_SECS;
                if let Some(slot) = usize::try_from(i).ok().and_then(|i| bars.get_mut(i)) {
                    *slot += p.records;
                }
            }
            let peak = bars.iter().copied().max().unwrap_or(0);
            let color = family_color(&self.map.style, family);
            ui.horizontal(|ui| {
                ui.add_sized(
                    [64.0, lane_h],
                    egui::Label::new(RichText::new(family_short(family)).small().color(TEXT_DIM)),
                );
                let width = (ui.available_width() - 44.0).max(40.0);
                let (rect, response) =
                    ui.allocate_exact_size(Vec2::new(width, lane_h), egui::Sense::hover());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 2.0, crate::style::CARD_BG);
                let x_of = |t: i64| {
                    let f = (t - span.0) as f32 / (span.1 - span.0).max(1) as f32;
                    rect.left() + f.clamp(0.0, 1.0) * rect.width()
                };
                if let Some((w0, w1)) = window {
                    let shade = egui::Rect::from_x_y_ranges(x_of(w0)..=x_of(w1), rect.y_range());
                    painter.rect_filled(shade, 0.0, crate::style::ACCENT_WEAK);
                }
                if peak > 0 {
                    let bar_w = rect.width() / n as f32;
                    for (i, &v) in bars.iter().enumerate() {
                        if v == 0 {
                            continue;
                        }
                        let hgt = (v as f32 / peak as f32) * (lane_h - 2.0);
                        let x = rect.left() + i as f32 * bar_w;
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(x, rect.bottom() - hgt.max(1.0)),
                                egui::pos2(x + bar_w.max(1.0), rect.bottom()),
                            ),
                            0.0,
                            color,
                        );
                    }
                }
                response.on_hover_text(format!(
                    "{}: peak {peak} records in one 6 h bucket",
                    family.label()
                ));
                ui.label(
                    RichText::new(if peak > 0 {
                        format!("max {peak}")
                    } else {
                        "none".into()
                    })
                    .small()
                    .color(TEXT_DIM),
                );
            });
        }
        let mut note = String::from(
            "Records per 6 h. Each lane is scaled to its own peak, so heights are not \
             comparable between lanes — the families are never added together. \
             Shaded: the current window.",
        );
        if matches!(
            self.place.selected.as_ref().map(|p| &p.scope),
            Some(PlaceScope::Country(_))
        ) {
            note.push_str(
                " For a country this counts every record in the hexes its records sit \
                 in, so a border hex can include a neighbour's.",
            );
        }
        ui.label(RichText::new(note).small().color(TEXT_DIM));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spike(observed: u64, expected: f64, sample_days: u32) -> FamilySpike {
        FamilySpike {
            observed,
            expected,
            sample_days,
        }
    }

    #[test]
    fn spike_wording_never_claims_an_anomaly_without_history() {
        assert!(
            spike_text(None, SignalFamily::RecordedEvent)
                .0
                .contains("nothing on record")
        );
        let (cold, tint) = spike_text(Some(&spike(40, 1.0, 3)), SignalFamily::RecordedEvent);
        assert!(cold.contains("still being learned (3 of 7 days)"), "{cold}");
        assert!(tint.is_none());
        let (high, tint) = spike_text(Some(&spike(6, 1.0, 10)), SignalFamily::RecordedEvent);
        assert!(high.starts_with("4.3× its usual level"), "{high}");
        assert_eq!(tint, Some(WARN));
        assert!(
            spike_text(Some(&spike(3, 3.0, 10)), SignalFamily::RecordedEvent)
                .0
                .starts_with("about its usual")
        );
        assert!(
            spike_text(Some(&spike(0, 4.0, 10)), SignalFamily::RecordedEvent)
                .0
                .starts_with("below its usual")
        );
        // Against a zero median: no multiplier, ever.
        let (one, tint) = spike_text(Some(&spike(1, 0.0, 10)), SignalFamily::RecordedEvent);
        assert!(one.starts_with("usually quiet here"), "{one}");
        assert!(tint.is_none());
        let (busy, tint) = spike_text(Some(&spike(38, 0.0, 10)), SignalFamily::RecordedEvent);
        assert!(
            busy.starts_with("busier than usual (38 records here"),
            "{busy}"
        );
        assert!(!busy.contains('×'));
        assert_eq!(tint, Some(WARN));
        // Media attention says its unit: rows are place mentions.
        let (attn, _) = spike_text(Some(&spike(6, 1.0, 10)), SignalFamily::MediaAttention);
        assert!(attn.contains("level of place mentions"), "{attn}");
        let (quiet, _) = spike_text(Some(&spike(1, 0.0, 10)), SignalFamily::MediaAttention);
        assert!(quiet.contains("too few place mentions"), "{quiet}");
    }

    #[test]
    fn fips_admin1_codes_are_not_shown_as_names() {
        assert!(!readable_admin1("NI05"));
        assert!(!readable_admin1("FR00"));
        assert!(!readable_admin1("FRA8"));
        assert!(readable_admin1("Île-de-France"));
        assert!(readable_admin1("TX"));
        assert!(readable_admin1("Lagos"));
    }

    #[test]
    fn counts_are_in_each_familys_own_unit() {
        let brief = |family, records, volume| FamilyBrief {
            family,
            records,
            volume,
            latest_epoch_s: None,
            sources: Vec::new(),
            spike: None,
        };
        assert_eq!(
            count_text(&brief(SignalFamily::MediaAttention, 3, 2)),
            "2 articles · 3 place mentions"
        );
        assert_eq!(
            count_text(&brief(SignalFamily::RecordedEvent, 1, 1)),
            "1 record"
        );
        assert_eq!(
            count_text(&brief(SignalFamily::OfficialAlert, 2, 2)),
            "2 alerts"
        );
        assert_eq!(
            count_text(&brief(SignalFamily::Chatter, 5, 300)),
            "300 posts in 5 windows"
        );
        assert_eq!(count_text(&brief(SignalFamily::Chatter, 0, 0)), "0 posts");
    }
}
