//! Area chart of recent temperatures (newest on the right), coloured by height on the temperature scale, with an
//! optional faint second series.

use crate::controls::canvas::{Brush, Color, Drawing, Painter, Palette, Path, Stroke};
use crate::format::{HistoryBuffer, HistorySeries, temperature_scale};

const MINIMUM: f64 = 25.0;
const MAXIMUM: f64 = 100.0;

#[derive(Clone, PartialEq)]
pub struct HistoryChart {
    pub series: HistorySeries,
    /// Drawn as a thin line on a 0–100 scale (e.g. load %).
    pub secondary: Option<HistorySeries>,
}

impl Drawing for HistoryChart {
    fn draw(&self, painter: &mut Painter, w: f32, h: f32, palette: &Palette) {
        if w < 4.0 || h < 4.0 {
            return;
        }
        for i in 1..=3 {
            let y = h * i as f32 / 4.0;
            painter.line(0.0, y, w, y, palette.grid_line(), 1.0);
        }

        if let Some(secondary) = &self.secondary {
            let secondary = secondary.borrow();
            if secondary.len() > 1
                && let Some(line) = path(painter, &secondary, w, h, 0.0, 100.0, false)
            {
                painter.stroke_path(&line, palette.text_tertiary(), 1.2, Stroke::Plain);
            }
        }

        let series = self.series.borrow();
        if series.len() <= 1 {
            return;
        }
        if let Some(area) = path(painter, &series, w, h, MINIMUM, MAXIMUM, true) {
            let fill = gradient(painter, h, 0x55, true);
            painter.fill_path_with(&area, &fill);
        }
        if let Some(line) = path(painter, &series, w, h, MINIMUM, MAXIMUM, false) {
            let stroke = gradient(painter, h, 0xFF, false);
            painter.stroke_path_with(&line, &stroke, 2.0, Stroke::RoundJoin);
        }
    }
}

/// Top-to-bottom brush following the temperature scale by height, so the line shifts smoothly from cool to hot colours
/// as it rises. With `fade` it also fades out towards the bottom (for the area under the line).
fn gradient(painter: &mut Painter, h: f32, alpha: u8, fade: bool) -> Brush {
    const SAMPLES: usize = 12;
    let stops: Vec<(f32, Color)> = (0..=SAMPLES)
        .map(|i| {
            let position = i as f32 / SAMPLES as f32;
            let color = temperature_scale::color_for(MAXIMUM - f64::from(position) * (MAXIMUM - MINIMUM));
            let alpha = if fade {
                (f32::from(alpha) * (1.0 - position)) as u8
            } else {
                alpha
            };
            (position, color.with_alpha(alpha))
        })
        .collect();
    painter.linear_gradient(&stops, (0.0, 0.0), (0.0, h))
}

/// The series' path; gaps (no reading) break the line.
fn path(
    painter: &mut Painter,
    buffer: &HistoryBuffer,
    w: f32,
    h: f32,
    min: f64,
    max: f64,
    close: bool,
) -> Option<Path> {
    let mut builder = painter.path();
    let step = w / (buffer.capacity() - 1) as f32;
    let offset = (buffer.capacity() - buffer.len()) as f32 * step;
    let mut open = false;
    let (mut first_x, mut last_x) = (0.0, 0.0);
    let mut any = false;
    let finish = |builder: crate::controls::canvas::PathBuilder, first_x: f32, last_x: f32| {
        if close {
            builder.line_to(last_x, h).line_to(first_x, h).end(true)
        } else {
            builder.end(false)
        }
    };

    for i in 0..buffer.len() {
        let Some(value) = buffer.get(i) else {
            if open {
                builder = finish(builder, first_x, last_x);
                open = false;
            }
            continue;
        };
        let x = offset + i as f32 * step;
        let y = h - ((value - min) / (max - min)).clamp(0.0, 1.0) as f32 * (h - 2.0) - 1.0;
        if open {
            builder = builder.line_to(x, y);
        } else {
            builder = if close {
                builder.begin(x, h, true).line_to(x, y)
            } else {
                builder.begin(x, y, false)
            };
            first_x = x;
            open = true;
        }
        last_x = x;
        any = true;
    }
    if open {
        builder = finish(builder, first_x, last_x);
    }
    let path = builder.build();
    any.then_some(path)
}
