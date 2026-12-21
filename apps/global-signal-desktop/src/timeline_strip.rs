//! Timeline histogram strip: a stacked per-bucket histogram of things that
//! happened (recorded events plus official alerts), two thin line overlays
//! each on its own scale — media attention and aggregate chatter — the
//! selected-window brush, day ticks, and a hover readout. Pure epaint drawing
//! (rects/lines), no meshes — a few hundred buckets at most, trivial per frame.
//!
//! The three lanes are in three different units (records, articles, posts) and
//! are never summed or drawn on a shared scale; that is the whole reason
//! attention and chatter are lines rather than more bar segments
//! (docs/SIGNAL_MODEL.md). The hover readout lists them on separate lines for
//! the same reason.
//!
//! Interaction: click a bar to centre the window on it, drag to slide the
//! window, double-click to go back to following "now".

use chrono::DateTime;
use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};
use renderer::MapStyle;

use crate::app::{HISTOGRAM_STACK_KINDS, HistogramBucket, Timeline};
use crate::style::{ACCENT, HAIRLINE, TEXT_DIM, TEXT_FAINT};

const V_PAD: f32 = 3.0;
/// Room under the plot for the day ticks.
const AXIS_H: f32 = 14.0;
const BRUSH_FILL: Color32 = Color32::from_rgba_premultiplied(40, 56, 96, 90);
const HOVER_FILL: Color32 = Color32::from_rgba_premultiplied(30, 34, 44, 60);
/// Never trim the view below this many buckets, so a fresh database still
/// shows a readable span rather than two fat bars.
const MIN_VISIBLE: i64 = 12;

/// What the strip asks the caller to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripAction {
    None,
    /// The window start moved (caller marks the window dirty).
    Moved,
    /// Double-click: resume following the current moment.
    FollowNow,
}

pub struct StripInput<'a> {
    pub histogram: &'a [HistogramBucket],
    pub style: &'a MapStyle,
    pub window_len_buckets: i64,
    pub max_start: i64,
    /// Epoch seconds of bucket 0.
    pub extent_start: i64,
    pub bucket_secs: i64,
    /// A selected record's timestamp, marked on the strip so the map's
    /// selection and the time axis point at the same moment.
    pub highlight_ts: Option<i64>,
}

/// First bucket worth showing: one before the first bucket with anything in
/// it, but never past the window and never fewer than [`MIN_VISIBLE`] buckets.
pub fn visible_start(histogram: &[HistogramBucket], start_bucket: i64) -> i64 {
    let total = histogram.len() as i64;
    let first = histogram
        .iter()
        .position(|b| {
            b.event_counts.iter().any(|&c| c > 0) || b.attention_count > 0 || b.chatter_count > 0
        })
        .map_or(0, |i| i as i64 - 1);
    first.min(start_bucket).min(total - MIN_VISIBLE).max(0)
}

pub fn show(
    ui: &mut Ui,
    width: f32,
    height: f32,
    input: &StripInput<'_>,
    timeline: &mut Timeline,
) -> StripAction {
    let (response, painter) = ui.allocate_painter(
        Vec2::new(width.max(1.0), height.max(AXIS_H + 8.0)),
        Sense::click_and_drag(),
    );
    let outer = response.rect;
    let histogram = input.histogram;
    let total = histogram.len() as i64;
    if histogram.is_empty() {
        painter.text(
            outer.left_center(),
            Align2::LEFT_CENTER,
            "Waiting for the first live records…",
            FontId::proportional(12.0),
            TEXT_DIM,
        );
        return StripAction::None;
    }

    let v0 = visible_start(histogram, timeline.start_bucket);
    let shown = (total - v0).max(1);
    let plot = Rect::from_min_max(outer.min, Pos2::new(outer.max.x, outer.max.y - AXIS_H));
    painter.rect_filled(plot, 4.0, Color32::from_rgb(18, 21, 28));
    let col_w = plot.width() / shown as f32;
    let x_of = |bucket: i64| plot.min.x + (bucket - v0) as f32 * col_w;
    let plot_h = plot.height() - 2.0 * V_PAD;
    let gap = if col_w > 5.0 { 1.0 } else { 0.0 };

    // Bars: records and alerts only, square-root scaled so a quiet bucket is
    // still visible next to a busy one. Attention and chatter are never mixed
    // into this stack (docs/VISUALIZATION.md V1 item 1).
    let max_stack = histogram[v0 as usize..]
        .iter()
        .map(|b| b.event_counts.iter().sum::<u32>())
        .max()
        .unwrap_or(0)
        .max(1) as f32;
    for (i, b) in histogram.iter().enumerate().skip(v0 as usize) {
        let sum: u32 = b.event_counts.iter().sum();
        if sum == 0 {
            continue;
        }
        let x0 = x_of(i as i64) + gap * 0.5;
        let x1 = x0 + col_w - gap;
        let full = ((sum as f32 / max_stack).sqrt() * plot_h).max(2.0);
        let mut y = plot.max.y - V_PAD;
        for (slot, &kind) in HISTOGRAM_STACK_KINDS.iter().enumerate() {
            let count = b.event_counts[slot];
            if count == 0 {
                continue;
            }
            let h = full * count as f32 / sum as f32;
            let bar = Rect::from_min_max(Pos2::new(x0, y - h), Pos2::new(x1, y));
            painter.rect_filled(bar, 1.0, input.style.marker_color(kind));
            y -= h;
        }
    }

    // Attention and chatter: thin lines, each against its own maximum, drawn
    // only where the lane has something — a flat line along the floor would
    // read as "measured zero" for a lane that may simply not be collecting.
    let overlay = |value: fn(&HistogramBucket) -> u32, color: Color32| {
        let max = histogram[v0 as usize..]
            .iter()
            .map(value)
            .max()
            .unwrap_or(0);
        if max == 0 {
            return;
        }
        let point = |i: usize| {
            let t = (value(&histogram[i]) as f32 / max as f32).sqrt();
            Pos2::new(
                x_of(i as i64) + col_w * 0.5,
                plot.max.y - V_PAD - t * plot_h,
            )
        };
        for i in (v0 as usize)..histogram.len().saturating_sub(1) {
            if value(&histogram[i]) > 0 || value(&histogram[i + 1]) > 0 {
                painter.line_segment([point(i), point(i + 1)], Stroke::new(1.5, color));
            }
        }
    };
    overlay(|b| b.attention_count, input.style.marker_attention);
    overlay(|b| b.chatter_count, input.style.marker_chatter);

    // Day ticks at UTC midnights.
    let px_per_day = col_w * (86_400 / input.bucket_secs.max(1)) as f32;
    let label_every = if px_per_day >= 46.0 {
        1
    } else if px_per_day >= 24.0 {
        2
    } else {
        7
    };
    let mut day_index = 0;
    for i in v0..total {
        let ts = input.extent_start + i * input.bucket_secs;
        if ts.rem_euclid(86_400) != 0 {
            continue;
        }
        let x = x_of(i);
        painter.line_segment(
            [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
            Stroke::new(1.0, HAIRLINE),
        );
        if day_index % label_every == 0
            && let Some(dt) = DateTime::from_timestamp(ts, 0)
        {
            painter.text(
                Pos2::new(x + 3.0, plot.max.y + 1.0),
                Align2::LEFT_TOP,
                dt.format("%a %d %b").to_string(),
                FontId::proportional(10.5),
                TEXT_FAINT,
            );
        }
        day_index += 1;
    }

    // Current-window brush with crisp edges.
    let bx0 = x_of(timeline.start_bucket);
    let bx1 = x_of((timeline.start_bucket + input.window_len_buckets).min(total));
    let brush = Rect::from_min_max(Pos2::new(bx0, plot.min.y), Pos2::new(bx1, plot.max.y));
    painter.rect_filled(brush, 2.0, BRUSH_FILL);
    painter.rect_stroke(
        brush,
        2.0,
        Stroke::new(1.5, ACCENT),
        egui::StrokeKind::Inside,
    );

    // Linked selection: the selected record's bucket.
    if let Some(ts) = input.highlight_ts {
        let i = (ts - input.extent_start).div_euclid(input.bucket_secs.max(1));
        if (v0..total).contains(&i) {
            let x = x_of(i) + col_w * 0.5;
            painter.add(Shape::convex_polygon(
                vec![
                    Pos2::new(x - 5.0, plot.min.y),
                    Pos2::new(x + 5.0, plot.min.y),
                    Pos2::new(x, plot.min.y + 7.0),
                ],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
    }

    let bucket_at = |pos: Pos2| -> i64 {
        (v0 + ((pos.x - plot.min.x) / col_w).floor() as i64).clamp(0, total - 1)
    };

    // Hover: highlight the column and read out its lanes, each in its own unit.
    if let Some(pos) = response.hover_pos() {
        let i = bucket_at(pos);
        let col = Rect::from_min_max(
            Pos2::new(x_of(i), plot.min.y),
            Pos2::new(x_of(i) + col_w, plot.max.y),
        );
        painter.rect_filled(col, 0.0, HOVER_FILL);
        painter.line_segment(
            [Pos2::new(pos.x, plot.min.y), Pos2::new(pos.x, plot.max.y)],
            Stroke::new(1.0, Color32::from_white_alpha(90)),
        );
        ui.ctx().set_cursor_icon(if response.dragged() {
            CursorIcon::Grabbing
        } else {
            CursorIcon::PointingHand
        });
        let b = &histogram[i as usize];
        let start = input.extent_start + i * input.bucket_secs;
        let style = input.style;
        response.clone().on_hover_ui_at_pointer(|ui| {
            let fmt = |t: i64| {
                DateTime::from_timestamp(t, 0)
                    .map(|d| d.format("%a %d %b %H:%M").to_string())
                    .unwrap_or_default()
            };
            ui.label(
                egui::RichText::new(format!(
                    "{} – {} UTC",
                    fmt(start),
                    fmt(start + input.bucket_secs)
                ))
                .strong(),
            );
            let mut any = false;
            for (slot, &kind) in HISTOGRAM_STACK_KINDS.iter().enumerate() {
                let c = b.event_counts[slot];
                if c > 0 {
                    any = true;
                    ui.horizontal(|ui| {
                        crate::style::dot_swatch(ui, style.marker_color(kind));
                        ui.label(format!("{c} {}", kind.label()));
                    });
                }
            }
            if !any {
                ui.label(egui::RichText::new("no event records").color(TEXT_DIM));
            }
            if b.attention_count > 0 {
                ui.horizontal(|ui| {
                    crate::style::dot_swatch(ui, style.marker_attention);
                    ui.label(format!("{} media-attention records", b.attention_count));
                });
            }
            if b.chatter_count > 0 {
                ui.horizontal(|ui| {
                    crate::style::dot_swatch(ui, style.marker_chatter);
                    ui.label(format!("{} chatter windows (volume only)", b.chatter_count));
                });
            }
            ui.label(
                egui::RichText::new("click to jump here · double-click for now")
                    .small()
                    .color(TEXT_DIM),
            );
        });
    }

    if response.double_clicked() {
        return StripAction::FollowNow;
    }
    if (response.dragged() || response.clicked())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let centred = bucket_at(pos) - input.window_len_buckets / 2;
        let start = centred.clamp(0, input.max_start.max(0));
        if start != timeline.start_bucket {
            timeline.start_bucket = start;
            return StripAction::Moved;
        }
    }
    StripAction::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(n: u32) -> HistogramBucket {
        HistogramBucket {
            event_counts: [n, 0, 0, 0, 0],
            attention_count: 0,
            chatter_count: 0,
        }
    }

    #[test]
    fn visible_start_trims_leading_empty_history() {
        let mut h: Vec<_> = (0..28).map(|_| bucket(0)).collect();
        h[20] = bucket(3);
        assert_eq!(visible_start(&h, 24), 16, "keeps MIN_VISIBLE buckets");
        h[5] = bucket(1);
        assert_eq!(
            visible_start(&h, 24),
            4,
            "one bucket of air before the first data"
        );
    }

    #[test]
    fn visible_start_never_hides_the_window() {
        let mut h: Vec<_> = (0..28).map(|_| bucket(0)).collect();
        h[25] = bucket(3);
        assert_eq!(visible_start(&h, 2), 2);
    }

    #[test]
    fn visible_start_handles_short_and_empty_histograms() {
        let h: Vec<_> = (0..5).map(|_| bucket(0)).collect();
        assert_eq!(visible_start(&h, 0), 0);
        assert_eq!(visible_start(&[], 0), 0);
    }
}
