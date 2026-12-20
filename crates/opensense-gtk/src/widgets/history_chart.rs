//! Thermal-gradient sparkline charts for Dashboard cards (segment-by-segment emerald -> amber ->
//! coral-red temperature curve, soft vertical translucent gradient fill, subtle dashed reference
//! lines, muted load trace, glowing current-value tip dot) plus the full rolling `HistoryChart`.

use std::cell::RefCell;
use std::f64::consts::TAU;
use std::rc::Rc;

use gtk4::cairo;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::format::{self, HistoryBuffer, Rgba};
#[allow(unused_imports)]
use crate::localization as l10n;

const TEMP_MIN: f64 = 25.0;
const TEMP_MAX: f64 = 100.0;
#[allow(dead_code)]
const BASE_RPM_MAX: f64 = 6000.0;

#[allow(dead_code)]
pub const FAN_COLORS: [Rgba; 4] = [
    Rgba::rgb(0x8E, 0x7C, 0xF5),
    Rgba::rgb(0x5E, 0xB5, 0xE0),
    Rgba::rgb(0xC0, 0x84, 0xFC),
    Rgba::rgb(0x94, 0xA3, 0xB8),
];

#[allow(dead_code)]
const CPU_COLOR: Rgba = Rgba::rgb(0xF0, 0x44, 0x38);
#[allow(dead_code)]
const GPU_COLOR: Rgba = Rgba::rgb(0xF5, 0x9F, 0x00);
#[allow(dead_code)]
const SYS_COLOR: Rgba = Rgba::rgb(0x2F, 0xBF, 0x71);

/// Emerald `#22C55E` cool -> Amber `#F59E0B` warm -> Coral-red `#F04438` hot.
fn thermal_rgb(celsius: f64) -> (f64, f64, f64) {
    const STOPS: [(f64, (f64, f64, f64)); 3] = [
        (48.0, (0x16 as f64 / 255.0, 0xA3 as f64 / 255.0, 0x4A as f64 / 255.0)),
        (68.0, (0xF5 as f64 / 255.0, 0x9E as f64 / 255.0, 0x0B as f64 / 255.0)),
        (88.0, (0xF0 as f64 / 255.0, 0x44 as f64 / 255.0, 0x38 as f64 / 255.0)),
    ];
    if celsius <= STOPS[0].0 {
        return STOPS[0].1;
    }
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if celsius <= t1 {
            let t = ((celsius - t0) / (t1 - t0)).clamp(0.0, 1.0);
            return (
                c0.0 + (c1.0 - c0.0) * t,
                c0.1 + (c1.1 - c0.1) * t,
                c0.2 + (c1.2 - c0.2) * t,
            );
        }
    }
    STOPS[STOPS.len() - 1].1
}

#[allow(dead_code)]
pub struct HistoryData {
    pub fahrenheit: bool,
    pub cpu_temp: HistoryBuffer,
    pub gpu_temp: HistoryBuffer,
    pub has_gpu: bool,
    pub sys_temp: HistoryBuffer,
    pub has_sys: bool,
    pub fans: Vec<(String, HistoryBuffer)>,
}

#[allow(dead_code)]
impl HistoryData {
    pub fn new(capacity: usize) -> Self {
        Self {
            fahrenheit: false,
            cpu_temp: HistoryBuffer::new(capacity),
            gpu_temp: HistoryBuffer::new(capacity),
            has_gpu: false,
            sys_temp: HistoryBuffer::new(capacity),
            has_sys: false,
            fans: Vec::new(),
        }
    }
}

#[allow(dead_code)]
#[derive(Clone)]
pub struct HistoryChart {
    area: gtk4::DrawingArea,
    data: Rc<RefCell<HistoryData>>,
}

#[allow(dead_code)]
impl HistoryChart {
    pub fn new(capacity: usize, height: i32) -> Self {
        let data = Rc::new(RefCell::new(HistoryData::new(capacity)));
        let area = gtk4::DrawingArea::builder()
            .content_height(height)
            .hexpand(true)
            .vexpand(false)
            .build();
        area.add_css_class("canvas-frame");

        let draw_data = Rc::clone(&data);
        area.set_draw_func(move |_area, cr, width, height| {
            let d = draw_data.borrow();
            draw_chart(cr, f64::from(width), f64::from(height), &d);
        });

        Self { area, data }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn with_data_mut(&self, f: impl FnOnce(&mut HistoryData)) {
        f(&mut self.data.borrow_mut());
        self.area.queue_draw();
    }
}

struct SparkState {
    temp: HistoryBuffer,
    load: HistoryBuffer,
    fahrenheit: bool,
}

/// Full-width thermal-gradient temperature sparkline with optional subtle load trace behind it.
#[derive(Clone)]
pub struct SparklineChart {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<SparkState>>,
}

impl SparklineChart {
    pub fn new(capacity: usize, height: i32) -> Self {
        let state = Rc::new(RefCell::new(SparkState {
            temp: HistoryBuffer::new(capacity),
            load: HistoryBuffer::new(capacity),
            fahrenheit: false,
        }));
        let area = gtk4::DrawingArea::builder()
            .content_height(height)
            .hexpand(true)
            .vexpand(false)
            .build();
        let draw_state = Rc::clone(&state);
        area.set_draw_func(move |_area, cr, width, height| {
            let st = draw_state.borrow();
            draw_sparkline(cr, f64::from(width), f64::from(height), &st);
        });
        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_fahrenheit(&self, fahrenheit: bool) {
        let mut st = self.state.borrow_mut();
        if st.fahrenheit != fahrenheit {
            st.fahrenheit = fahrenheit;
            drop(st);
            self.area.queue_draw();
        }
    }

    pub fn replace_history(&self, temp: &HistoryBuffer, load: &HistoryBuffer, fahrenheit: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.temp = temp.clone();
            st.load = load.clone();
            st.fahrenheit = fahrenheit;
        }
        self.area.queue_draw();
    }

    pub fn push(&self, temp: Option<f64>, load: Option<f64>) {
        {
            let mut st = self.state.borrow_mut();
            st.temp.add(temp);
            st.load.add(load);
        }
        self.area.queue_draw();
    }
}

fn draw_sparkline(cr: &cairo::Context, w: f64, h: f64, st: &SparkState) {
    if w < 16.0 || h < 16.0 {
        return;
    }
    let dark = adw::StyleManager::default().is_dark();
    let plot_top = 12.0;
    let plot_bottom = h - 4.0;
    let plot_left = 0.0;
    let plot_right = w - 8.0;
    let plot_w = (plot_right - plot_left).max(4.0);
    let plot_h = (plot_bottom - plot_top).max(4.0);

    // Subtle auto-expansion outside the clean 25..100 °C default band
    let mut t_min = TEMP_MIN;
    let mut t_max = TEMP_MAX;
    for i in 0..st.temp.len() {
        if let Some(v) = st.temp.get(i) {
            if v < t_min {
                t_min = (v / 5.0).floor() * 5.0;
            }
            if v > t_max {
                t_max = (v / 5.0).ceil() * 5.0;
            }
        }
    }
    let y_of =
        |val: f64, min: f64, max: f64| plot_bottom - ((val - min) / (max - min).max(1.0)).clamp(0.0, 1.0) * plot_h;

    // Crisp subtle dashed horizontal reference lines (50°, 75°, 100°)
    let grid_rgba = if dark {
        (1.0, 1.0, 1.0, 0.09)
    } else {
        (0.08, 0.11, 0.18, 0.09)
    };
    let label_rgba = if dark {
        (0.86, 0.89, 0.94, 0.48)
    } else {
        (0.20, 0.24, 0.32, 0.54)
    };
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size(9.5);
    cr.set_line_width(1.0);
    cr.set_dash(&[3.0, 4.0], 0.0);
    for ref_c in [50.0, 75.0, 100.0] {
        let y = y_of(ref_c, t_min, t_max);
        cr.set_source_rgba(grid_rgba.0, grid_rgba.1, grid_rgba.2, grid_rgba.3);
        cr.move_to(plot_left, y);
        cr.line_to(plot_right, y);
        let _ = cr.stroke();

        let lbl = format!(
            "{}°",
            format::integer(format::round_i64(format::to_display(ref_c, st.fahrenheit)))
        );
        cr.set_source_rgba(label_rgba.0, label_rgba.1, label_rgba.2, label_rgba.3);
        cr.move_to(plot_left + 1.0, (y - 4.0).max(9.5));
        let _ = cr.show_text(&lbl);
    }
    cr.set_dash(&[], 0.0);

    // Subtle bottom baseline
    cr.set_source_rgba(grid_rgba.0, grid_rgba.1, grid_rgba.2, grid_rgba.3 * 0.8);
    cr.move_to(plot_left, plot_bottom);
    cr.line_to(plot_right, plot_bottom);
    let _ = cr.stroke();

    // Secondary load trace (thin, subtle semi-transparent line at alpha 0.28 behind temperature)
    let load_points = collect_points(&st.load, plot_left, plot_w, 0.0, 100.0, &y_of);
    if load_points.len() > 1 {
        let load_rgba = if dark {
            (0.86, 0.89, 0.94, 0.28)
        } else {
            (0.22, 0.27, 0.36, 0.28)
        };
        cr.set_source_rgba(load_rgba.0, load_rgba.1, load_rgba.2, load_rgba.3);
        cr.set_line_width(1.25);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        let mut pen_down = false;
        cr.new_path();
        for pt in &load_points {
            if let Some((px, py, _)) = pt {
                if pen_down {
                    cr.line_to(*px, *py);
                } else {
                    cr.move_to(*px, *py);
                    pen_down = true;
                }
            } else {
                pen_down = false;
            }
        }
        let _ = cr.stroke();
    } else if let Some(Some((_, py, _))) = load_points.first() {
        let load_rgba = if dark {
            (0.86, 0.89, 0.94, 0.24)
        } else {
            (0.22, 0.27, 0.36, 0.24)
        };
        cr.set_source_rgba(load_rgba.0, load_rgba.1, load_rgba.2, load_rgba.3);
        cr.set_line_width(1.1);
        cr.move_to(plot_left, *py);
        cr.line_to(plot_right, *py);
        let _ = cr.stroke();
    }

    // Collect temperature samples (stretching smoothly across width while filling up)
    let temp_points = collect_points(&st.temp, plot_left, plot_w, t_min, t_max, &y_of);
    let valid_count = temp_points.iter().filter(|p| p.is_some()).count();
    if valid_count == 0 {
        return;
    }

    // Build vertical thermal gradient for the translucent area fill under the curve
    let grad_area = cairo::LinearGradient::new(0.0, plot_top, 0.0, plot_bottom);
    let top_alpha = if dark { 0.32 } else { 0.26 };
    const STOPS: usize = 10;
    for i in 0..=STOPS {
        let t = i as f64 / STOPS as f64;
        let temp_at_y = t_max - t * (t_max - t_min);
        let (r, g, b) = thermal_rgb(temp_at_y);
        let a = top_alpha * (1.0 - t * 0.92).max(0.01);
        grad_area.add_color_stop_rgba(t, r, g, b, a);
    }

    if valid_count == 1 {
        // Single sample: crisp horizontal baseline + subtle area fill + glowing dot at right tip
        if let Some((_sx, sy, sv)) = temp_points.iter().flatten().copied().next() {
            let (r, g, b) = thermal_rgb(sv);
            cr.new_path();
            cr.move_to(plot_left, plot_bottom);
            cr.line_to(plot_left, sy);
            cr.line_to(plot_right, sy);
            cr.line_to(plot_right, plot_bottom);
            cr.close_path();
            let _ = cr.set_source(&grad_area);
            let _ = cr.fill();

            cr.set_source_rgba(r, g, b, 0.92);
            cr.set_line_width(2.1);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(plot_left, sy);
            cr.line_to(plot_right, sy);
            let _ = cr.stroke();

            draw_tip_dot(cr, plot_right, sy, (r, g, b), dark);
        }
        return;
    }

    // Soft vertical gradient fill below every contiguous run of temperature points
    let mut run_start_x = 0.0;
    let mut last_x = 0.0;
    let mut open = false;
    cr.new_path();
    for pt in &temp_points {
        if let Some((px, py, _)) = pt {
            if open {
                cr.line_to(*px, *py);
            } else {
                cr.move_to(*px, plot_bottom);
                cr.line_to(*px, *py);
                run_start_x = *px;
                open = true;
            }
            last_x = *px;
        } else if open {
            cr.line_to(last_x, plot_bottom);
            cr.line_to(run_start_x, plot_bottom);
            cr.close_path();
            open = false;
        }
    }
    if open {
        cr.line_to(last_x, plot_bottom);
        cr.line_to(run_start_x, plot_bottom);
        cr.close_path();
    }
    let _ = cr.set_source(&grad_area);
    let _ = cr.fill();

    // Temperature stroke colored segment-by-segment along the thermal ramp
    cr.set_line_width(2.4);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    let mut prev: Option<(f64, f64, f64)> = None;
    for pt in &temp_points {
        match (*pt, prev) {
            (Some((x1, y1, v1)), Some((x0, y0, v0))) => {
                let (r0, g0, b0) = thermal_rgb(v0);
                let (r1, g1, b1) = thermal_rgb(v1);
                let seg_grad = cairo::LinearGradient::new(x0, y0, x1, y1);
                seg_grad.add_color_stop_rgba(0.0, r0, g0, b0, 0.98);
                seg_grad.add_color_stop_rgba(1.0, r1, g1, b1, 0.98);
                let _ = cr.set_source(&seg_grad);
                cr.new_path();
                cr.move_to(x0, y0);
                cr.line_to(x1, y1);
                let _ = cr.stroke();
                prev = Some((x1, y1, v1));
            }
            (Some(cur), None) => {
                prev = Some(cur);
            }
            (None, _) => {
                prev = None;
            }
        }
    }

    // Glowing current-value dot at the rightmost valid reading
    if let Some((tx, ty, tv)) = temp_points.iter().rev().flatten().copied().next() {
        draw_tip_dot(cr, tx, ty, thermal_rgb(tv), dark);
    }
}

fn collect_points(
    buf: &HistoryBuffer,
    left: f64,
    w: f64,
    min: f64,
    max: f64,
    y_of: &impl Fn(f64, f64, f64) -> f64,
) -> Vec<Option<(f64, f64, f64)>> {
    let len = buf.len();
    if len == 0 {
        return Vec::new();
    }
    let denom = (len.saturating_sub(1)).max(1) as f64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let x = if len == 1 {
            left + w
        } else {
            left + (i as f64 / denom) * w
        };
        out.push(buf.get(i).map(|v| (x, y_of(v, min, max), v)));
    }
    out
}

fn draw_tip_dot(cr: &cairo::Context, x: f64, y: f64, rgb: (f64, f64, f64), dark: bool) {
    let (r, g, b) = rgb;
    cr.set_source_rgba(r, g, b, if dark { 0.28 } else { 0.22 });
    cr.arc(x, y, 7.2, 0.0, TAU);
    let _ = cr.fill();

    cr.set_source_rgba(r, g, b, 0.98);
    cr.arc(x, y, 3.6, 0.0, TAU);
    let _ = cr.fill();

    cr.set_line_width(1.2);
    if dark {
        cr.set_source_rgba(0.14, 0.14, 0.17, 0.95);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    }
    cr.arc(x, y, 3.6, 0.0, TAU);
    let _ = cr.stroke();
}

#[allow(dead_code)]
fn draw_chart(cr: &cairo::Context, width: f64, height: f64, data: &HistoryData) {
    if width < 80.0 || height < 80.0 {
        return;
    }
    let dark = adw::StyleManager::default().is_dark();
    let grid_rgba = if dark {
        (1.0, 1.0, 1.0, 0.09)
    } else {
        (0.08, 0.11, 0.18, 0.09)
    };
    let text_muted = if dark {
        (0.86, 0.89, 0.94, 0.62)
    } else {
        (0.18, 0.22, 0.28, 0.68)
    };
    let text_primary = if dark {
        (0.95, 0.96, 0.98, 0.92)
    } else {
        (0.10, 0.12, 0.16, 0.92)
    };

    let pad_left = 48.0;
    let pad_right = if data.fans.is_empty() { 18.0 } else { 56.0 };
    let pad_top = 34.0;
    let pad_bottom = 26.0;
    let plot_w = (width - pad_left - pad_right).max(10.0);
    let plot_h = (height - pad_top - pad_bottom).max(10.0);

    draw_legend(cr, pad_left, 18.0, data, text_primary);

    let mut rpm_max = BASE_RPM_MAX;
    for (_, buf) in &data.fans {
        for i in 0..buf.len() {
            if let Some(v) = buf.get(i)
                && v > rpm_max
            {
                rpm_max = ((v / 1000.0).ceil() * 1000.0).max(BASE_RPM_MAX);
            }
        }
    }

    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size(10.5);
    let steps = 4;
    for i in 0..=steps {
        let frac = f64::from(i) / f64::from(steps);
        let y = pad_top + plot_h * (1.0 - frac);

        cr.set_line_width(1.0);
        cr.set_dash(&[3.0, 4.0], 0.0);
        cr.set_source_rgba(grid_rgba.0, grid_rgba.1, grid_rgba.2, grid_rgba.3);
        cr.move_to(pad_left, y);
        cr.line_to(pad_left + plot_w, y);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);

        let c = TEMP_MIN + frac * (TEMP_MAX - TEMP_MIN);
        let label = format!(
            "{}°",
            format::integer(format::round_i64(format::to_display(c, data.fahrenheit)))
        );
        cr.set_source_rgba(text_muted.0, text_muted.1, text_muted.2, text_muted.3);
        if let Ok(ext) = cr.text_extents(&label) {
            cr.move_to(pad_left - ext.width() - 8.0, y + ext.height() / 2.0 - 1.0);
            let _ = cr.show_text(&label);
        }

        if !data.fans.is_empty() {
            let rpm = (frac * rpm_max).round() as i64;
            let rlabel = format::grouped(rpm);
            if let Ok(ext) = cr.text_extents(&rlabel) {
                cr.move_to(pad_left + plot_w + 8.0, y + ext.height() / 2.0 - 1.0);
                let _ = cr.show_text(&rlabel);
            }
        }
    }

    let cap = data.cpu_temp.capacity().max(2);
    for (frac, label) in [
        (0.0, format!("-{cap}s")),
        (0.5, format!("-{}s", cap / 2)),
        (1.0, "0s".into()),
    ] {
        let x = pad_left + plot_w * frac;
        cr.set_line_width(1.0);
        cr.set_source_rgba(grid_rgba.0, grid_rgba.1, grid_rgba.2, grid_rgba.3 * 0.7);
        cr.move_to(x, pad_top);
        cr.line_to(x, pad_top + plot_h);
        let _ = cr.stroke();

        cr.set_source_rgba(text_muted.0, text_muted.1, text_muted.2, text_muted.3);
        if let Ok(ext) = cr.text_extents(&label) {
            let lx = (x - ext.width() / 2.0).clamp(pad_left, pad_left + plot_w - ext.width());
            cr.move_to(lx, pad_top + plot_h + 16.0);
            let _ = cr.show_text(&label);
        }
    }

    let _ = cr.save();
    cr.rectangle(pad_left, pad_top, plot_w, plot_h);
    cr.clip();

    cr.set_dash(&[4.0, 4.0], 0.0);
    for (idx, (_, buf)) in data.fans.iter().enumerate() {
        if buf.len() <= 1 {
            continue;
        }
        let (r, g, b, _) = FAN_COLORS[idx % FAN_COLORS.len()].to_f64();
        cr.set_source_rgba(r, g, b, 0.72);
        cr.set_line_width(1.5);
        trace_series(cr, buf, pad_left, pad_top, plot_w, plot_h, 0.0, rpm_max, false);
        let _ = cr.stroke();
    }
    cr.set_dash(&[], 0.0);

    if data.has_sys && data.sys_temp.len() > 1 {
        draw_temp_series(cr, &data.sys_temp, pad_left, pad_top, plot_w, plot_h, SYS_COLOR, 0.14);
    }
    if data.has_gpu && data.gpu_temp.len() > 1 {
        draw_temp_series(cr, &data.gpu_temp, pad_left, pad_top, plot_w, plot_h, GPU_COLOR, 0.18);
    }
    if data.cpu_temp.len() > 1 {
        draw_temp_series(cr, &data.cpu_temp, pad_left, pad_top, plot_w, plot_h, CPU_COLOR, 0.24);
    }

    let _ = cr.restore();
}

#[allow(dead_code, clippy::too_many_arguments)]
fn draw_temp_series(
    cr: &cairo::Context,
    buf: &HistoryBuffer,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    color: Rgba,
    fill_alpha: f64,
) {
    let (r, g, b, _) = color.to_f64();
    let grad = cairo::LinearGradient::new(0.0, y, 0.0, y + h);
    grad.add_color_stop_rgba(0.0, r, g, b, fill_alpha);
    grad.add_color_stop_rgba(1.0, r, g, b, 0.01);
    trace_series(cr, buf, x, y, w, h, TEMP_MIN, TEMP_MAX, true);
    let _ = cr.set_source(&grad);
    let _ = cr.fill();

    trace_series(cr, buf, x, y, w, h, TEMP_MIN, TEMP_MAX, false);
    cr.set_source_rgba(r, g, b, 0.96);
    cr.set_line_width(2.4);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);
    let _ = cr.stroke();
}

#[allow(dead_code)]
fn draw_legend(
    cr: &cairo::Context,
    start_x: f64,
    baseline_y: f64,
    data: &HistoryData,
    text_rgba: (f64, f64, f64, f64),
) {
    let mut items: Vec<(Rgba, String, bool)> = Vec::new();
    let latest = |buf: &HistoryBuffer| {
        if buf.len() == 0 { None } else { buf.get(buf.len() - 1) }
    };

    items.push((
        CPU_COLOR,
        format!(
            "{} {}",
            l10n::get("Chip_Cpu"),
            format::temperature_opt_with_unit(latest(&data.cpu_temp), data.fahrenheit)
        ),
        false,
    ));
    if data.has_gpu {
        items.push((
            GPU_COLOR,
            format!(
                "{} {}",
                l10n::get("Chip_Gpu"),
                format::temperature_opt_with_unit(latest(&data.gpu_temp), data.fahrenheit)
            ),
            false,
        ));
    }
    if data.has_sys {
        items.push((
            SYS_COLOR,
            format!(
                "{} {}",
                l10n::get("Chip_System"),
                format::temperature_opt_with_unit(latest(&data.sys_temp), data.fahrenheit)
            ),
            false,
        ));
    }
    for (idx, (name, buf)) in data.fans.iter().enumerate() {
        let rpm_val = latest(buf).map(|v| v.round() as i32);
        items.push((
            FAN_COLORS[idx % FAN_COLORS.len()],
            format!("{name} {}", format::rpm(rpm_val)),
            true,
        ));
    }

    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size(11.0);
    let mut x = start_x;
    for (color, label, dashed) in items {
        let (r, g, b, _) = color.to_f64();
        cr.set_source_rgba(r, g, b, 0.95);
        cr.set_line_width(2.5);
        if dashed {
            cr.set_dash(&[3.0, 2.0], 0.0);
        }
        cr.move_to(x, baseline_y - 3.5);
        cr.line_to(x + 14.0, baseline_y - 3.5);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);

        x += 19.0;
        cr.set_source_rgba(text_rgba.0, text_rgba.1, text_rgba.2, text_rgba.3);
        cr.move_to(x, baseline_y);
        let _ = cr.show_text(&label);
        if let Ok(ext) = cr.text_extents(&label) {
            x += ext.x_advance() + 16.0;
        } else {
            x += 80.0;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
fn trace_series(
    cr: &cairo::Context,
    buf: &HistoryBuffer,
    left: f64,
    top: f64,
    w: f64,
    h: f64,
    min: f64,
    max: f64,
    close: bool,
) {
    cr.new_path();
    let cap = buf.capacity();
    if cap < 2 || buf.len() == 0 {
        return;
    }
    let step = w / (cap - 1) as f64;
    let offset = (cap - buf.len()) as f64 * step;
    let bottom = top + h;
    let mut open = false;
    let (mut first_x, mut last_x) = (0.0, 0.0);

    for i in 0..buf.len() {
        let Some(value) = buf.get(i) else {
            if open && close {
                cr.line_to(last_x, bottom);
                cr.line_to(first_x, bottom);
                cr.close_path();
            }
            open = false;
            continue;
        };
        let px = left + offset + i as f64 * step;
        let py = bottom - ((value - min) / (max - min)).clamp(0.0, 1.0) * (h - 2.0) - 1.0;
        if open {
            cr.line_to(px, py);
        } else {
            if close {
                cr.move_to(px, bottom);
                cr.line_to(px, py);
            } else {
                cr.move_to(px, py);
            }
            first_x = px;
            open = true;
        }
        last_x = px;
    }
    if open && close {
        cr.line_to(last_x, bottom);
        cr.line_to(first_x, bottom);
        cr.close_path();
    }
}
