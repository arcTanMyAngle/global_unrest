//! Shared UI style constants and the painted legend swatches.
//!
//! **Why these are painted and not text.** egui's bundled fonts carry no
//! geometric-shape glyphs, so `◆`, `●` and `■` render as missing-glyph boxes.
//! They looked acceptable only because a *colored* box still reads as a color
//! chip — the moment a swatch needed a real shape (source identity, the halo
//! ring, the dashed alert outline) the glyphs stopped carrying any
//! information. Painting them fixes that without bundling a font, and it also
//! removes a whole class of drift: [`glyph_swatch`] draws from
//! [`renderer::MarkerGlyph::unit_corners`], the same corner table the marker
//! mesh is built from, so the legend cannot come to disagree with the map.

use egui::{Color32, CornerRadius, Rect, Response, RichText, Sense, Shape, Stroke, Ui, Vec2};
use renderer::MarkerGlyph;

// --- shared palette -------------------------------------------------------
//
// One place for the app's chrome colours, so every page reads as the same
// app. Data colours (marker kinds, heat ramp, alerts) stay in
// `renderer::MapStyle`: those are an encoding, not a theme.

/// Soft blue accent: selection, the active nav tick, primary buttons.
pub const ACCENT: Color32 = Color32::from_rgb(104, 148, 250);
/// The accent at low strength, for selected-row fills.
pub const ACCENT_WEAK: Color32 = Color32::from_rgb(38, 52, 86);
/// Body text.
pub const TEXT: Color32 = Color32::from_rgb(208, 213, 224);
/// Headings and the one number a block is about.
pub const TEXT_STRONG: Color32 = Color32::from_rgb(236, 239, 246);
/// Secondary text: captions, units, timestamps.
pub const TEXT_DIM: Color32 = Color32::from_rgb(148, 155, 168);
/// Tertiary text: small-caps section headings.
pub const TEXT_FAINT: Color32 = Color32::from_rgb(112, 120, 136);
/// Rails (navigation, filters): a touch darker and bluer than content.
pub const RAIL_BG: Color32 = Color32::from_rgb(21, 23, 31);
/// Content panels (inspector, timeline, pages).
pub const PANEL_BG: Color32 = Color32::from_rgb(26, 29, 38);
/// Cards and grouped blocks inside a panel.
pub const CARD_BG: Color32 = Color32::from_rgb(33, 37, 48);
/// Hairlines between blocks.
pub const HAIRLINE: Color32 = Color32::from_rgb(46, 52, 66);
/// Healthy / online.
pub const GOOD: Color32 = Color32::from_rgb(120, 210, 140);
/// Degraded / partial / needs attention.
pub const WARN: Color32 = Color32::from_rgb(255, 170, 90);
/// Errors.
pub const BAD: Color32 = Color32::from_rgb(255, 120, 120);

/// Install the app theme: dark, with the palette above. Called once at
/// startup; pinned to the dark theme so an OS light/dark switch cannot swap
/// in egui's stock light visuals under a map designed for a dark ground.
pub fn apply_theme(ctx: &egui::Context) {
    // egui's proportional font (Ubuntu-Light) has no arrows (→ ← ↗) or box
    // shapes, so they rendered as missing-glyph boxes in labels; the bundled
    // monospace font (Hack) has them. As a *fallback* it only supplies the
    // glyphs the proportional font lacks.
    let mut fonts = egui::FontDefinitions::default();
    if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        prop.push("Hack".to_owned());
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL_BG;
    v.window_fill = Color32::from_rgb(24, 27, 36);
    v.window_stroke = Stroke::new(1.0, HAIRLINE);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = Color32::from_rgb(14, 16, 22);
    v.faint_bg_color = Color32::from_rgb(30, 34, 44);
    v.hyperlink_color = Color32::from_rgb(132, 170, 255);
    v.selection.bg_fill = ACCENT_WEAK;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.slider_trailing_fill = true;
    v.warn_fg_color = WARN;
    v.error_fg_color = BAD;

    let radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.bg_fill = CARD_BG;
    w.inactive.weak_bg_fill = CARD_BG;
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.bg_fill = Color32::from_rgb(46, 54, 72);
    w.hovered.weak_bg_fill = Color32::from_rgb(46, 54, 72);
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(84, 104, 150));
    w.hovered.fg_stroke = Stroke::new(1.5, TEXT_STRONG);
    w.active.bg_fill = ACCENT_WEAK;
    w.active.weak_bg_fill = ACCENT_WEAK;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.open.weak_bg_fill = Color32::from_rgb(40, 46, 62);
    for state in [
        &mut w.noninteractive,
        &mut w.inactive,
        &mut w.hovered,
        &mut w.active,
        &mut w.open,
    ] {
        state.corner_radius = radius;
    }
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.spacing.item_spacing = Vec2::new(8.0, 5.0);
        s.spacing.button_padding = Vec2::new(8.0, 3.0);
        s.spacing.interact_size.y = 22.0;
    });
}

/// A small-caps section heading inside a rail or panel.
pub fn section_header(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(
        RichText::new(text.to_uppercase())
            .size(10.0)
            .strong()
            .color(TEXT_FAINT),
    );
    ui.add_space(1.0);
}

/// A row of mutually exclusive options drawn as one segmented control.
/// Returns `true` when the selection changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    value: &mut T,
    options: &[(T, &str, &str)],
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (option, label, hover) in options {
            let selected = *value == *option;
            let text = if selected {
                RichText::new(*label).color(TEXT_STRONG)
            } else {
                RichText::new(*label).color(TEXT_DIM)
            };
            let mut button = egui::Button::new(text).selected(selected);
            if !selected {
                button = button.fill(Color32::TRANSPARENT);
            }
            let response = ui.add(button);
            let response = if hover.is_empty() {
                response
            } else {
                response.on_hover_text(*hover)
            };
            if response.clicked() && !selected {
                *value = *option;
                changed = true;
            }
        }
    });
    changed
}

/// Side of a legend swatch, in points. Matches the cap height of egui's
/// default body text so a swatch and its label sit on one line.
pub const SWATCH: f32 = 13.0;

/// Half-extent a glyph is drawn at inside a swatch, leaving a little air so
/// the widest glyph doesn't touch the label.
const GLYPH_HALF: f32 = SWATCH * 0.42;

/// Dashes drawn around a swatch-sized alert cell. Small enough to read as
/// dashed at this size; the map layer sizes its own dashes from the ring.
const SWATCH_DASHES: f32 = 8.0;

/// Allocate a swatch-sized rect and hand its painter to `draw`.
fn swatch(ui: &mut Ui, draw: impl FnOnce(&egui::Painter, Rect)) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(SWATCH), Sense::hover());
    draw(ui.painter(), rect);
    response
}

/// A marker exactly as the map draws it: kind color, source shape.
pub fn glyph_swatch(ui: &mut Ui, glyph: MarkerGlyph, color: Color32) -> Response {
    swatch(ui, |painter, rect| {
        let c = rect.center();
        let points = glyph
            .unit_corners()
            .iter()
            .map(|p| c + Vec2::new(p[0], p[1]) * GLYPH_HALF)
            .collect();
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    })
}

/// A marker at the size the map would draw it for `severity`, so the legend's
/// size ramp is the real ramp rather than a redrawn approximation of it.
pub fn severity_swatch(ui: &mut Ui, severity: f32, color: Color32) -> Response {
    swatch(ui, |painter, rect| {
        let c = rect.center();
        let half = renderer::marker_half_px(severity);
        let points = MarkerGlyph::Diamond
            .unit_corners()
            .iter()
            .map(|p| c + Vec2::new(p[0], p[1]) * half)
            .collect();
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    })
}

/// Filled dot — live-source status.
pub fn dot_swatch(ui: &mut Ui, color: Color32) -> Response {
    swatch(ui, |painter, rect| {
        painter.circle_filled(rect.center(), SWATCH * 0.28, color);
    })
}

/// Open ring — a spike halo.
pub fn ring_swatch(ui: &mut Ui, color: Color32) -> Response {
    swatch(ui, |painter, rect| {
        painter.circle_stroke(rect.center(), SWATCH * 0.34, Stroke::new(1.5, color));
    })
}

/// Filled square — a shaded region rather than a point marker.
pub fn region_swatch(ui: &mut Ui, color: Color32) -> Response {
    swatch(ui, |painter, rect| {
        painter.rect_filled(rect.shrink(SWATCH * 0.18), 1.0, color);
    })
}

/// Tinted fill inside a dashed outline — the NOAA weather-alert encoding.
pub fn alert_swatch(ui: &mut Ui, fill: Color32, outline: Color32) -> Response {
    swatch(ui, |painter, rect| {
        let body = rect.shrink(SWATCH * 0.14);
        painter.rect_filled(body, 1.0, fill);
        let corners = [
            body.left_top(),
            body.right_top(),
            body.right_bottom(),
            body.left_bottom(),
            body.left_top(),
        ];
        let perimeter = body.width() * 2.0 + body.height() * 2.0;
        let period = perimeter / SWATCH_DASHES;
        let mut dashes = Vec::new();
        Shape::dashed_line_many(
            &corners,
            Stroke::new(1.0, outline),
            period * 0.55,
            period * 0.45,
            &mut dashes,
        );
        painter.extend(dashes);
    })
}
