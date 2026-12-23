//! Map legend: the heat and divergence ramps and the marker-kind rows.

use core_types::EventKind;
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Vec2};

use crate::app::{App, HeatMetric};
use crate::style::TEXT_DIM;

impl App {
    /// Horizontal color strip sampled from `color`, with a caption at each end.
    pub(super) fn legend_ramp(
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
    pub(super) fn inspector_legend(&self, ui: &mut egui::Ui) {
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

        Self::legend_row(
            ui,
            |ui| {
                crate::style::glyph_swatch(ui, renderer::MarkerGlyph::Diamond, style.marker_science);
            },
            "Science & tech news",
            Some(
                "science, space, AI and computing stories; markers and headlines only, \
                 never in heat, spikes or counts",
            ),
        );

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
}
