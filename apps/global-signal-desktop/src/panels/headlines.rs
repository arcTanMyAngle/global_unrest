//! The drill-down's headlines: grouped by family, newest first, each one a
//! link to the page its source recorded, labelled with who carried it.
//!
//! Metadata only. A headline is the title the source supplied; nothing here
//! fetches or stores the page behind it, and the link opens only when clicked.

use egui::RichText;
use storage::{BRIEFING_FAMILIES, HeadlineRow};

use crate::app::App;
use crate::style::{TEXT_DIM, TEXT_STRONG};

use super::briefing::{family_color, readable_admin1, source_name};
use super::{fmt_relative, fmt_ts, link_host, web_url};

/// "Le Monde via GDELT", "reliefweb.int via Wikipedia Current events": the
/// outlet when the record names one, the link's host when it does not, and
/// always the adapter it came through.
pub(super) fn attribution(row: &HeadlineRow) -> String {
    let outlet = row
        .outlet_domains
        .first()
        .cloned()
        .or_else(|| first_link(row).map(link_host));
    match outlet {
        Some(outlet) => format!("{outlet} via {}", source_name(row.source)),
        None => source_name(row.source).to_string(),
    }
}

/// The first link on the row that is safe to hand to a browser.
pub(super) fn first_link(row: &HeadlineRow) -> Option<&str> {
    row.urls
        .iter()
        .map(String::as_str)
        .find(|u| web_url(u).is_some())
}

impl App {
    pub(super) fn headline_groups(&self, ui: &mut egui::Ui) {
        let Some(detail) = &self.detail else {
            return;
        };
        if detail.headlines.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Headlines").strong());
        let now = chrono::Utc::now().timestamp();
        for family in BRIEFING_FAMILIES {
            let rows: Vec<&HeadlineRow> = detail
                .headlines
                .iter()
                .filter(|h| h.family == family)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let color = family_color(&self.map.style, family);
            egui::CollapsingHeader::new(
                RichText::new(format!("{} ({})", family.label(), rows.len())).color(color),
            )
            .id_salt(("headlines", family.as_str()))
            .default_open(true)
            .show(ui, |ui| {
                for row in rows {
                    headline_row(ui, row, now);
                }
            });
        }
        if detail.truncated {
            ui.label(
                RichText::new(format!(
                    "Built from the newest {} records in this window; the counts above \
                     cover all of them.",
                    detail.rows_scanned
                ))
                .small()
                .color(TEXT_DIM),
            );
        }
    }
}

fn headline_row(ui: &mut egui::Ui, row: &HeadlineRow, now: i64) {
    let title = RichText::new(&row.headline).color(TEXT_STRONG);
    match first_link(row) {
        Some(url) => {
            ui.add(egui::Hyperlink::from_label_and_url(title, url))
                .on_hover_text(format!("Open in your browser: {url}"));
        }
        None => {
            ui.label(title);
        }
    }
    let mut facts = vec![
        attribution(row),
        fmt_relative(row.ts_epoch_s, now),
        row.precision.label().to_string(),
    ];
    if let Some(admin1) = row.admin1.as_deref().filter(|a| readable_admin1(a)) {
        facts.push(admin1.to_string());
    }
    ui.label(RichText::new(facts.join(" · ")).small().color(TEXT_DIM))
        .on_hover_text(format!(
            "{} · {} · location: {}",
            fmt_ts(row.ts_epoch_s),
            row.kind.label(),
            row.location_role.label()
        ));
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use core_types::{EventKind, LocationPrecision, LocationRole, SignalFamily, SourceId};

    use super::*;

    fn row(outlets: &[&str], urls: &[&str]) -> HeadlineRow {
        HeadlineRow {
            ts_epoch_s: 0,
            family: SignalFamily::MediaAttention,
            kind: EventKind::NewsAttention,
            source: SourceId::Gdelt,
            headline: "h".into(),
            outlet_domains: outlets.iter().map(|s| s.to_string()).collect(),
            urls: urls.iter().map(|s| s.to_string()).collect(),
            confidence: 1.0,
            precision: LocationPrecision::City,
            location_role: LocationRole::MentionedPlace,
            admin1: None,
            volume_count: 1,
        }
    }

    #[test]
    fn a_headline_names_its_outlet_and_the_source_it_came_through() {
        assert_eq!(
            attribution(&row(&["lemonde.fr"], &["https://www.lemonde.fr/a"])),
            "lemonde.fr via GDELT"
        );
        assert_eq!(
            attribution(&row(&[], &["https://reliefweb.int/r"])),
            "reliefweb.int via GDELT"
        );
        assert_eq!(attribution(&row(&[], &[])), "GDELT");
    }

    #[test]
    fn only_web_links_are_offered() {
        let r = row(&[], &["javascript:alert(1)", "https://ok.example/x"]);
        assert_eq!(first_link(&r), Some("https://ok.example/x"));
        assert_eq!(first_link(&row(&[], &["file:///etc/passwd"])), None);
    }
}
