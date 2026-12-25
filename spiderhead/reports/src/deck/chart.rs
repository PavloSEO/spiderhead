//! Deck charts: horizontal grid, one Y axis, names at line ends.
//!
//! Drawn here rather than in [`crate::svg_charts`], whose area tint and peak labels
//! belong to the A4 dashboard.

use super::model::{Chart, Kind, Role, Series};
use super::Lang;
use crate::svg_charts::{nice_ceiling, text_width};
use crate::values::html_escape as escape;

/// 9.75 pt, above the 9.5 pt floor for chart text.
/// Widest bar, in CSS pixels.
const MAX_BAR: f64 = 96.0;
const FONT: f64 = 16.0;
const INK: &str = "#4A5562";
const GRID: &str = "#E3E6EA";
const LINE_END_LIMIT: usize = 4;
const BAR_LABEL_LIMIT: usize = 16;

fn color(role: Role, accent: &str) -> &str {
    match role {
        Role::Accent => accent,
        Role::Previous => "#9AA2AD",
        Role::Google => "#2A78D6",
        Role::Yandex => "#EB6834",
        Role::Neutral => INK,
    }
}

fn label(x: f64, y: f64, anchor: &str, text: &str) -> String {
    format!(
        "<text x=\"{x:.1}\" y=\"{y:.1}\" text-anchor=\"{anchor}\" font-size=\"{FONT}\" \
         fill=\"{INK}\">{}</text>",
        escape(text)
    )
}

fn rule(x1: f64, x2: f64, y: f64, stroke: &str, width: f64) -> String {
    format!(
        "<line x1=\"{x1:.1}\" y1=\"{y:.1}\" x2=\"{x2:.1}\" y2=\"{y:.1}\" stroke=\"{stroke}\" \
         stroke-width=\"{width}\"/>"
    )
}

/// The plot rectangle and the value at its top edge.
struct Plot {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    max: f64,
}

impl Plot {
    fn y(&self, value: f64) -> f64 {
        self.top + self.height - value / self.max * self.height
    }
}

/// A key row for charts whose series cannot be named at line ends.
fn legend(series: &[Series], width: f64, accent: &str, parts: &mut Vec<String>) -> f64 {
    let (mut x, mut y) = (0.0, FONT);
    for item in series {
        let item_width = text_width(&item.name, FONT) + 42.0;
        if x > 0.0 && x + item_width > width {
            x = 0.0;
            y += FONT * 1.6;
        }
        parts.push(rule(
            x,
            x + 14.0,
            y - FONT * 0.35,
            color(item.role, accent),
            3.0,
        ));
        parts.push(label(x + 20.0, y, "start", &item.name));
        x += item_width;
    }
    y + FONT
}

pub(super) fn svg(
    chart: &Chart,
    (width, height): (f64, f64),
    lang: Lang,
    accent: &str,
    title: &str,
) -> String {
    let mut parts = Vec::new();
    let line_ends = chart.kind == Kind::Line && chart.series.len() <= LINE_END_LIMIT;
    let keyed = !line_ends && chart.series.len() > 1;
    let mut top = if keyed {
        legend(&chart.series, width, accent, &mut parts)
    } else {
        0.0
    };
    if let Some(unit) = &chart.unit {
        top += FONT;
        parts.push(label(0.0, top, "start", unit));
        top += FONT * 0.5;
    }
    top += FONT * 1.5;

    let values = || chart.series.iter().flat_map(|s| s.values.iter().flatten());
    let peak = values().copied().fold(0.0, f64::max);
    let step = nice_ceiling(peak / 4.0);
    let intervals = (peak / step).ceil().max(1.0) as u32;
    let max = step * f64::from(intervals);

    // Bars carry either their values or a Y axis, never both.
    let count = chart.labels.len();
    let widest_value = values()
        .map(|v| text_width(&lang.number(*v), FONT))
        .fold(0.0, f64::max);
    let bar_share = 0.8 / chart.series.len() as f64;
    let valued = chart.kind == Kind::Bar
        && count * chart.series.len() <= BAR_LABEL_LIMIT
        && widest_value + 4.0 <= width / count as f64 * bar_share;

    let left = if valued {
        0.0
    } else {
        text_width(&lang.number(max), FONT) + 12.0
    };
    let right = if line_ends {
        chart
            .series
            .iter()
            .map(|s| text_width(&s.name, FONT))
            .fold(0.0, f64::max)
            + 30.0
    } else {
        // Room for half of the last X label.
        chart
            .labels
            .last()
            .map_or(0.0, |l| text_width(l, FONT) / 2.0)
    };
    let plot = Plot {
        left,
        top,
        width: width - left - right,
        height: height - top - FONT * 2.4,
        max,
    };
    let edge = plot.left + plot.width;

    if !valued {
        for tick in 0..=intervals {
            let value = step * f64::from(tick);
            let y = plot.y(value);
            parts.push(rule(plot.left, edge, y, GRID, 1.0));
            parts.push(label(
                plot.left - 8.0,
                y + FONT * 0.35,
                "end",
                &lang.number(value),
            ));
        }
    }
    parts.push(rule(plot.left, edge, plot.y(0.0), INK, 1.0));

    let (xs, slot) = match chart.kind {
        Kind::Bar => {
            let slot = plot.width / count as f64;
            let xs = (0..count)
                .map(|i| plot.left + slot * (i as f64 + 0.5))
                .collect::<Vec<_>>();
            bars(
                chart,
                &plot,
                &xs,
                (slot * bar_share).min(MAX_BAR),
                valued,
                lang,
                accent,
                &mut parts,
            );
            (xs, slot)
        }
        Kind::Line => {
            let slot = plot.width / (count.max(2) - 1) as f64;
            // Inset so that the first X label stays on the canvas.
            let inset = chart
                .labels
                .first()
                .map_or(0.0, |l| (text_width(l, FONT) / 2.0 - plot.left).max(0.0));
            let slot = slot - inset / (count.max(2) - 1) as f64;
            let xs = (0..count)
                .map(|i| {
                    if count > 1 {
                        plot.left + inset + slot * i as f64
                    } else {
                        plot.left + plot.width / 2.0
                    }
                })
                .collect::<Vec<_>>();
            lines(chart, &plot, &xs, accent, &mut parts);
            if line_ends {
                end_labels(chart, &plot, &xs, accent, &mut parts);
            }
            (xs, slot)
        }
    };

    let widest = chart
        .labels
        .iter()
        .map(|l| text_width(l, FONT))
        .fold(0.0, f64::max);
    let stride = ((widest + 8.0) / slot).ceil().max(1.0) as usize;
    for (text, x) in chart.labels.iter().zip(&xs).step_by(stride) {
        parts.push(label(*x, plot.y(0.0) + FONT * 1.6, "middle", text));
    }

    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width:.0} {height:.0}\" \
         width=\"{width:.0}\" height=\"{height:.0}\" role=\"img\" aria-label=\"{}\">{}</svg>",
        escape(title),
        parts.concat()
    )
}

#[allow(clippy::too_many_arguments)]
fn bars(
    chart: &Chart,
    plot: &Plot,
    centers: &[f64],
    bar: f64,
    valued: bool,
    lang: Lang,
    accent: &str,
    parts: &mut Vec<String>,
) {
    let group = bar * chart.series.len() as f64;
    for (index, series) in chart.series.iter().enumerate() {
        for (value, center) in series.values.iter().zip(centers) {
            let Some(value) = *value else { continue };
            let x = center - group / 2.0 + bar * index as f64;
            let y = plot.y(value);
            parts.push(format!(
                "<rect x=\"{:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{}\"/>",
                x + 1.0,
                (bar - 2.0).max(0.8),
                plot.y(0.0) - y,
                color(series.role, accent)
            ));
            if valued {
                parts.push(label(x + bar / 2.0, y - 5.0, "middle", &lang.number(value)));
            }
        }
    }
}

/// Polylines broken at gaps; a point with no neighbour is drawn as a dot.
fn lines(chart: &Chart, plot: &Plot, xs: &[f64], accent: &str, parts: &mut Vec<String>) {
    // Reversed so that the first series is drawn on top.
    for series in chart.series.iter().rev() {
        let stroke = color(series.role, accent);
        let points: Vec<Option<(f64, f64)>> = series
            .values
            .iter()
            .zip(xs)
            .map(|(value, x)| value.map(|v| (*x, plot.y(v))))
            .collect();
        for run in points.split(Option::is_none) {
            let run: Vec<(f64, f64)> = run.iter().copied().flatten().collect();
            match run.as_slice() {
                [] => {}
                [(x, y)] => parts.push(format!(
                    "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"3\" fill=\"{stroke}\"/>"
                )),
                _ => {
                    let path: Vec<String> =
                        run.iter().map(|(x, y)| format!("{x:.1},{y:.1}")).collect();
                    parts.push(format!(
                        "<polyline points=\"{}\" fill=\"none\" stroke=\"{stroke}\" \
                         stroke-width=\"2.5\" stroke-linejoin=\"round\"/>",
                        path.join(" ")
                    ));
                }
            }
        }
    }
}

/// Series names beside their last points, pushed apart so they do not overlap.
fn end_labels(chart: &Chart, plot: &Plot, xs: &[f64], accent: &str, parts: &mut Vec<String>) {
    let mut ends: Vec<(f64, f64, &Series)> = chart
        .series
        .iter()
        .filter_map(|series| {
            series
                .values
                .iter()
                .zip(xs)
                .rev()
                .find_map(|(value, x)| value.map(|v| (*x, plot.y(v), series)))
        })
        .collect();
    ends.sort_by(|a, b| a.1.total_cmp(&b.1));
    let gap = FONT * 1.3;
    let mut floor = plot.top;
    for end in &mut ends {
        end.1 = end.1.max(floor);
        floor = end.1 + gap;
    }
    let mut ceiling = plot.y(0.0);
    for end in ends.iter_mut().rev() {
        end.1 = end.1.min(ceiling);
        ceiling = end.1 - gap;
    }
    for (x, y, series) in ends {
        parts.push(rule(x + 6.0, x + 16.0, y, color(series.role, accent), 3.0));
        parts.push(label(x + 21.0, y + FONT * 0.35, "start", &series.name));
    }
}
