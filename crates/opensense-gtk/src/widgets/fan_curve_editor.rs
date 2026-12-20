//! Interactive Cairo temperature -> fan boost curve editor.
//! Drag points (10% snapping), double-click empty space to add, right-click to remove,
//! arrow keys to fine-tune (Shift for 5 °C steps), Tab to cycle points.
//! Adapts cleanly to stock libadwaita Light and Dark surfaces using GTK's native accent color,
//! vertical live-temperature pill indicator, and dashed Anti-throttle reference overlay.

use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

use gtk4::cairo;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use opensense_contract::control::{CurvePoint, FanCurve, fan_speed};

use crate::format::{self, temperature_scale};

const PAD_LEFT: f64 = 52.0;
const PAD_RIGHT: f64 = 22.0;
const PAD_TOP: f64 = 34.0;
const PAD_BOTTOM: f64 = 34.0;
const HIT_RADIUS: f64 = 15.0;
const MIN_POINTS: usize = 2;

const X_TICKS: [i32; 6] = [30, 45, 60, 75, 90, 100];
const Y_TICKS: [i32; 5] = [0, 25, 50, 75, 100];

type ChangeCallback = Rc<dyn Fn(FanCurve)>;

#[derive(Clone, Copy)]
struct Plot {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Plot {
    fn of(width: f64, height: f64) -> Self {
        Self {
            x: PAD_LEFT,
            y: PAD_TOP,
            w: (width - PAD_LEFT - PAD_RIGHT).max(1.0),
            h: (height - PAD_TOP - PAD_BOTTOM).max(1.0),
        }
    }

    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn x_of(&self, celsius: f64) -> f64 {
        let span = f64::from(FanCurve::MAX_TEMPERATURE - FanCurve::MIN_TEMPERATURE);
        self.x + (celsius - f64::from(FanCurve::MIN_TEMPERATURE)) / span * self.w
    }

    fn y_of(&self, percent: f64) -> f64 {
        self.y + self.h - percent / 100.0 * self.h
    }

    fn temp_at(&self, x: f64) -> f64 {
        let span = f64::from(FanCurve::MAX_TEMPERATURE - FanCurve::MIN_TEMPERATURE);
        f64::from(FanCurve::MIN_TEMPERATURE) + (x - self.x) / self.w * span
    }

    fn pct_at(&self, y: f64) -> f64 {
        (self.y + self.h - y) / self.h * 100.0
    }

    fn point(&self, p: CurvePoint) -> (f64, f64) {
        (self.x_of(f64::from(p.temperature)), self.y_of(f64::from(p.percent)))
    }
}

struct EditorState {
    points: Vec<CurvePoint>,
    anti_throttle_curve: Option<FanCurve>,
    live_temp: Option<f64>,
    live_percent: Option<f64>,
    fahrenheit: bool,
    hover: Option<usize>,
    selected: Option<usize>,
    dragging: Option<usize>,
    drag_start: (f64, f64),
    size: (f64, f64),
    on_change: ChangeCallback,
}

impl EditorState {
    fn hit_test(&self, x: f64, y: f64) -> Option<usize> {
        let plot = Plot::of(self.size.0, self.size.1);
        self.points.iter().position(|&p| {
            let (px, py) = plot.point(p);
            (x - px).powi(2) + (y - py).powi(2) <= HIT_RADIUS * HIT_RADIUS
        })
    }

    fn move_point(&mut self, index: usize, temp: f64, pct: f64, emit: bool) {
        let low = if index > 0 {
            self.points[index - 1].temperature + 1
        } else {
            FanCurve::MIN_TEMPERATURE
        };
        let high = if index + 1 < self.points.len() {
            self.points[index + 1].temperature - 1
        } else {
            FanCurve::MAX_TEMPERATURE
        };
        let temperature = temp.clamp(f64::from(low), f64::from(high.max(low))).round_ties_even() as i32;
        let percent = fan_speed::nearest(pct.clamp(0.0, 100.0).round_ties_even() as i32);
        self.points[index] = CurvePoint::new(temperature, percent);
        if emit {
            (self.on_change)(FanCurve::new(self.points.iter().copied()));
        }
    }

    fn add_point_at(&mut self, x: f64, y: f64) -> bool {
        if self.points.len() >= FanCurve::MAX_POINTS || self.hit_test(x, y).is_some() {
            return false;
        }
        let plot = Plot::of(self.size.0, self.size.1);
        let temperature = plot
            .temp_at(x)
            .clamp(
                f64::from(FanCurve::MIN_TEMPERATURE),
                f64::from(FanCurve::MAX_TEMPERATURE),
            )
            .round_ties_even() as i32;
        if self.points.iter().any(|p| p.temperature == temperature) {
            return false;
        }
        let percent = fan_speed::nearest(plot.pct_at(y).round_ties_even() as i32);
        let pos = self
            .points
            .iter()
            .position(|p| p.temperature > temperature)
            .unwrap_or(self.points.len());
        self.points.insert(pos, CurvePoint::new(temperature, percent));
        self.selected = Some(pos);
        (self.on_change)(FanCurve::new(self.points.iter().copied()));
        true
    }

    fn remove_point_at(&mut self, x: f64, y: f64) -> bool {
        if self.points.len() <= MIN_POINTS {
            return false;
        }
        let Some(idx) = self.hit_test(x, y) else {
            return false;
        };
        self.points.remove(idx);
        self.selected = None;
        self.hover = None;
        (self.on_change)(FanCurve::new(self.points.iter().copied()));
        true
    }
}

#[derive(Clone)]
pub struct FanCurveEditor {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<EditorState>>,
}

impl FanCurveEditor {
    pub fn new(
        initial: FanCurve,
        anti_throttle_curve: Option<FanCurve>,
        fahrenheit: bool,
        on_change: impl Fn(FanCurve) + 'static,
    ) -> Self {
        let state = Rc::new(RefCell::new(EditorState {
            points: initial.points().to_vec(),
            anti_throttle_curve,
            live_temp: None,
            live_percent: None,
            fahrenheit,
            hover: None,
            selected: None,
            dragging: None,
            drag_start: (0.0, 0.0),
            size: (440.0, 248.0),
            on_change: Rc::new(on_change),
        }));

        let area = gtk4::DrawingArea::builder()
            .content_height(248)
            .hexpand(true)
            .vexpand(false)
            .focusable(true)
            .build();

        // Drawing
        let st = Rc::clone(&state);
        area.set_draw_func(move |area, cr, width, height| {
            let mut s = st.borrow_mut();
            s.size = (f64::from(width), f64::from(height));
            draw_editor(area, cr, f64::from(width), f64::from(height), &s);
        });

        // Motion hover cursor
        let motion = gtk4::EventControllerMotion::new();
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            motion.connect_motion(move |_, x, y| {
                let mut s = st.borrow_mut();
                if s.dragging.is_some() {
                    return;
                }
                let hover = s.hit_test(x, y);
                if hover != s.hover {
                    s.hover = hover;
                    if let Some(area) = a.upgrade() {
                        area.set_cursor_from_name(if hover.is_some() { Some("move") } else { None });
                        area.queue_draw();
                    }
                }
            });
        }
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            motion.connect_leave(move |_| {
                let mut s = st.borrow_mut();
                if s.dragging.is_none() && s.hover.is_some() {
                    s.hover = None;
                    if let Some(area) = a.upgrade() {
                        area.set_cursor_from_name(None);
                        area.queue_draw();
                    }
                }
            });
        }
        area.add_controller(motion);

        // Clicks: double-click add, right-click remove, left-click select/deselect
        let click = gtk4::GestureClick::new();
        click.set_button(0);
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            click.connect_pressed(move |gesture, n_press, x, y| {
                let btn = gesture.current_button();
                if let Some(area) = a.upgrade() {
                    area.grab_focus();
                }
                let mut s = st.borrow_mut();
                let redraw = if btn == 3 {
                    s.remove_point_at(x, y)
                } else if btn == 1 && n_press == 2 {
                    s.add_point_at(x, y)
                } else if btn == 1 {
                    let hit = s.hit_test(x, y);
                    let changed = hit != s.selected;
                    s.selected = hit;
                    changed
                } else {
                    false
                };
                if redraw && let Some(area) = a.upgrade() {
                    area.queue_draw();
                }
            });
        }
        area.add_controller(click);

        // Dragging points
        let drag = gtk4::GestureDrag::new();
        drag.set_button(1);
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            drag.connect_drag_begin(move |_, x, y| {
                let mut s = st.borrow_mut();
                if let Some(idx) = s.hit_test(x, y) {
                    s.dragging = Some(idx);
                    s.selected = Some(idx);
                    s.drag_start = (x, y);
                    if let Some(area) = a.upgrade() {
                        area.set_cursor_from_name(Some("grabbing"));
                        area.queue_draw();
                    }
                }
            });
        }
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            drag.connect_drag_update(move |_, dx, dy| {
                let mut s = st.borrow_mut();
                if let Some(idx) = s.dragging {
                    let (sx, sy) = s.drag_start;
                    let plot = Plot::of(s.size.0, s.size.1);
                    s.move_point(idx, plot.temp_at(sx + dx), plot.pct_at(sy + dy), false);
                    if let Some(area) = a.upgrade() {
                        area.queue_draw();
                    }
                }
            });
        }
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                let mut s = st.borrow_mut();
                if s.dragging.take().is_some() {
                    let curve = FanCurve::new(s.points.iter().copied());
                    (s.on_change)(curve);
                    if let Some(area) = a.upgrade() {
                        area.set_cursor_from_name(None);
                        area.queue_draw();
                    }
                }
            });
        }
        area.add_controller(drag);

        // Keyboard fine-tuning
        let key_ctrl = gtk4::EventControllerKey::new();
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            key_ctrl.connect_key_pressed(move |_, key, _code, mods| {
                let mut s = st.borrow_mut();
                let count = s.points.len();
                let Some(idx) = s.selected.filter(|&i| i < count) else {
                    if matches!(key, gdk::Key::Left | gdk::Key::Right) && count > 0 {
                        s.selected = Some(if key == gdk::Key::Left { count - 1 } else { 0 });
                        if let Some(area) = a.upgrade() {
                            area.queue_draw();
                        }
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                };
                let temp_step = if mods.contains(gdk::ModifierType::SHIFT_MASK) {
                    5.0
                } else {
                    1.0
                };
                let speed_step = f64::from(fan_speed::STEP);
                let pt = s.points[idx];
                let (t, p) = (f64::from(pt.temperature), f64::from(pt.percent));
                match key {
                    gdk::Key::Left => s.move_point(idx, t - temp_step, p, true),
                    gdk::Key::Right => s.move_point(idx, t + temp_step, p, true),
                    gdk::Key::Up => s.move_point(idx, t, p + speed_step, true),
                    gdk::Key::Down => s.move_point(idx, t, p - speed_step, true),
                    gdk::Key::Tab if count > 1 => s.selected = Some((idx + 1) % count),
                    gdk::Key::ISO_Left_Tab if count > 1 => s.selected = Some((idx + count - 1) % count),
                    _ => return glib::Propagation::Proceed,
                }
                if let Some(area) = a.upgrade() {
                    area.queue_draw();
                }
                glib::Propagation::Stop
            });
        }
        area.add_controller(key_ctrl);

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_curve(&self, curve: &FanCurve) {
        let mut s = self.state.borrow_mut();
        if s.dragging.is_none() && s.points != curve.points() {
            s.points = curve.points().to_vec();
            s.selected = s.selected.filter(|&i| i < s.points.len());
            drop(s);
            self.area.queue_draw();
        }
    }

    pub fn set_anti_throttle(&self, curve: Option<FanCurve>) {
        let mut s = self.state.borrow_mut();
        if s.anti_throttle_curve != curve {
            s.anti_throttle_curve = curve;
            drop(s);
            self.area.queue_draw();
        }
    }

    pub fn set_live(&self, temp: Option<f64>, percent: Option<f64>, fahrenheit: bool) {
        let mut s = self.state.borrow_mut();
        s.live_temp = temp;
        s.live_percent = percent;
        s.fahrenheit = fahrenheit;
        drop(s);
        self.area.queue_draw();
    }
}

fn draw_editor(area: &gtk4::DrawingArea, cr: &cairo::Context, width: f64, height: f64, s: &EditorState) {
    if width < 60.0 || height < 60.0 {
        return;
    }
    let plot = Plot::of(width, height);
    let dark = adw::StyleManager::default().is_dark();

    // Subtle recessed chart canvas harmonizing with stock libadwaita cards
    let canvas_bg = if dark {
        (0.0, 0.0, 0.0, 0.22)
    } else {
        (0.0, 0.0, 0.0, 0.03)
    };
    let canvas_border = if dark {
        (1.0, 1.0, 1.0, 0.10)
    } else {
        (0.0, 0.0, 0.0, 0.09)
    };
    let grid = if dark {
        (1.0, 1.0, 1.0, 0.08)
    } else {
        (0.0, 0.0, 0.0, 0.08)
    };
    let label_rgba = if dark {
        (0.88, 0.90, 0.94, 0.58)
    } else {
        (0.28, 0.32, 0.39, 0.85)
    };
    let text_primary = if dark {
        (0.96, 0.97, 0.98, 0.96)
    } else {
        (0.11, 0.13, 0.18, 0.95)
    };
    let pill_bg = if dark {
        (0.16, 0.17, 0.21, 0.96)
    } else {
        (1.0, 1.0, 1.0, 0.98)
    };
    // Native GTK/libadwaita accent color (fallback: Adwaita blue)
    let accent = super::accent_rgb(area, dark);

    rounded_rect(cr, 0.5, 0.5, width - 1.0, height - 1.0, 12.0);
    cr.set_source_rgba(canvas_bg.0, canvas_bg.1, canvas_bg.2, canvas_bg.3);
    let _ = cr.fill();

    rounded_rect(cr, 0.5, 0.5, width - 1.0, height - 1.0, 12.0);
    cr.set_line_width(1.0);
    cr.set_source_rgba(canvas_border.0, canvas_border.1, canvas_border.2, canvas_border.3);
    let _ = cr.stroke();

    // Horizontal Y-axis gridlines & labels (0%, 25%, 50%, 75%, 100%)
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size(10.5);
    for pct in Y_TICKS {
        let y = plot.y_of(f64::from(pct));
        cr.set_line_width(1.0);
        cr.set_source_rgba(grid.0, grid.1, grid.2, grid.3);
        cr.move_to(plot.x, y);
        cr.line_to(plot.right(), y);
        let _ = cr.stroke();

        let label = format::percent(Some(f64::from(pct)));
        cr.set_source_rgba(label_rgba.0, label_rgba.1, label_rgba.2, label_rgba.3);
        if let Ok(ext) = cr.text_extents(&label) {
            cr.move_to(plot.x - ext.width() - 9.0, y + ext.height() / 2.0 - 1.0);
            let _ = cr.show_text(&label);
        }
    }

    // Subtle vertical X-axis gridlines & labels (30°, 45°, 60°, 75°, 90°, 100°)
    for temp in X_TICKS {
        let x = plot.x_of(f64::from(temp));
        cr.set_line_width(1.0);
        cr.set_source_rgba(grid.0, grid.1, grid.2, grid.3);
        cr.move_to(x, plot.y);
        cr.line_to(x, plot.bottom());
        let _ = cr.stroke();

        let shown = format::round_i64(format::to_display(f64::from(temp), s.fahrenheit));
        let label = format!("{}°", format::integer(shown));
        cr.set_source_rgba(label_rgba.0, label_rgba.1, label_rgba.2, label_rgba.3);
        if let Ok(ext) = cr.text_extents(&label) {
            let lx = (x - ext.width() / 2.0).clamp(plot.x, width - ext.width() - 6.0);
            cr.move_to(lx, plot.bottom() + 20.0);
            let _ = cr.show_text(&label);
        }
    }

    // Left vertical axis hairline
    cr.set_line_width(1.0);
    cr.set_source_rgba(grid.0, grid.1, grid.2, grid.3);
    cr.move_to(plot.x, plot.y);
    cr.line_to(plot.x, plot.bottom());
    let _ = cr.stroke();

    // Dashed Anti-throttle reference curve when active
    if let Some(overlay) = &s.anti_throttle_curve
        && let (Some(first), Some(last)) = (overlay.points().first(), overlay.points().last())
    {
        cr.set_dash(&[5.0, 4.0], 0.0);
        cr.set_line_width(1.5);
        cr.set_source_rgba(0.96, 0.62, 0.0, if dark { 0.52 } else { 0.60 });
        cr.new_path();
        cr.move_to(plot.x, plot.y_of(f64::from(first.percent)));
        for &pt in overlay.points() {
            let (px, py) = plot.point(pt);
            cr.line_to(px, py);
        }
        cr.line_to(plot.right(), plot.y_of(f64::from(last.percent)));
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }

    let (Some(first), Some(last)) = (s.points.first(), s.points.last()) else {
        return;
    };

    // Soft vertical translucent accent area fill underneath the main curve
    let grad = cairo::LinearGradient::new(0.0, plot.y, 0.0, plot.bottom());
    grad.add_color_stop_rgba(0.0, accent.0, accent.1, accent.2, if dark { 0.28 } else { 0.22 });
    grad.add_color_stop_rgba(1.0, accent.0, accent.1, accent.2, 0.015);

    cr.new_path();
    cr.move_to(plot.x, plot.bottom());
    cr.line_to(plot.x, plot.y_of(f64::from(first.percent)));
    for &pt in &s.points {
        let (px, py) = plot.point(pt);
        cr.line_to(px, py);
    }
    cr.line_to(plot.right(), plot.y_of(f64::from(last.percent)));
    cr.line_to(plot.right(), plot.bottom());
    cr.close_path();
    let _ = cr.set_source(&grad);
    let _ = cr.fill();

    // Smooth native-accent main curve stroke (2.5px)
    cr.new_path();
    cr.move_to(plot.x, plot.y_of(f64::from(first.percent)));
    for &pt in &s.points {
        let (px, py) = plot.point(pt);
        cr.line_to(px, py);
    }
    cr.line_to(plot.right(), plot.y_of(f64::from(last.percent)));
    cr.set_source_rgba(accent.0, accent.1, accent.2, 0.98);
    cr.set_line_width(2.5);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);
    let _ = cr.stroke();

    // Vertical dashed live-temperature indicator line + top floating pill badge (e.g. "54°")
    if let Some(live_temp) = s.live_temp {
        let clamped = live_temp.clamp(
            f64::from(FanCurve::MIN_TEMPERATURE),
            f64::from(FanCurve::MAX_TEMPERATURE),
        );
        let pct = s.live_percent.unwrap_or_else(|| {
            f64::from(fan_speed::nearest(
                FanCurve::new(s.points.iter().copied()).evaluate(clamped),
            ))
        });
        let (lx, ly) = (plot.x_of(clamped), plot.y_of(pct));
        let (tr, tg, tb, _) = temperature_scale::color_for(live_temp).to_f64();

        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.set_line_width(1.3);
        cr.set_source_rgba(tr, tg, tb, if dark { 0.72 } else { 0.80 });
        cr.move_to(lx, plot.y);
        cr.line_to(lx, plot.bottom());
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);

        // Glowing intersection marker
        cr.set_source_rgba(tr, tg, tb, 0.28);
        cr.arc(lx, ly, 8.5, 0.0, TAU);
        let _ = cr.fill();
        cr.set_source_rgba(tr, tg, tb, 1.0);
        cr.arc(lx, ly, 4.0, 0.0, TAU);
        let _ = cr.fill();

        // Top floating pill badge showing current temperature
        let temp_pill = format::temperature(Some(live_temp), s.fahrenheit);
        draw_pill_badge(
            cr,
            lx,
            8.0,
            &temp_pill,
            &plot,
            width,
            (tr, tg, tb),
            pill_bg,
            text_primary,
        );
    }

    // Draggable control handles: soft shadow, accent ring, pure white inner core, halo on hover/drag
    for (i, &pt) in s.points.iter().enumerate() {
        let (px, py) = plot.point(pt);
        let active = Some(i) == s.dragging || Some(i) == s.hover || Some(i) == s.selected;
        let r = if active { 7.2 } else { 5.8 };

        // Expanded translucent halo when hovered, dragged, or selected
        if active {
            cr.set_source_rgba(accent.0, accent.1, accent.2, if dark { 0.28 } else { 0.20 });
            cr.arc(px, py, 13.5, 0.0, TAU);
            let _ = cr.fill();
        }

        // Soft drop shadow
        cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.42 } else { 0.16 });
        cr.arc(px, py + 1.4, r + 1.0, 0.0, TAU);
        let _ = cr.fill();

        // Pure white inner core + crisp accent outer ring
        cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        cr.arc(px, py, r, 0.0, TAU);
        let _ = cr.fill();

        cr.set_line_width(if active { 2.8 } else { 2.4 });
        cr.set_source_rgba(accent.0, accent.1, accent.2, 1.0);
        cr.arc(px, py, r, 0.0, TAU);
        let _ = cr.stroke();
    }

    // Floating tooltip while hovering, dragging, or selecting a point (e.g. "65° → 50%")
    if let Some(pt) = s.dragging.or(s.hover).or(s.selected).and_then(|i| s.points.get(i)) {
        let (px, py) = plot.point(*pt);
        let text = format!(
            "{} \u{2192} {}",
            format::temperature(Some(f64::from(pt.temperature)), s.fahrenheit),
            format::percent(Some(f64::from(pt.percent)))
        );
        let top = if py - 36.0 >= plot.y { py - 36.0 } else { py + 16.0 };
        draw_pill_badge(cr, px, top, &text, &plot, width, accent, pill_bg, text_primary);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_pill_badge(
    cr: &cairo::Context,
    anchor_x: f64,
    top_y: f64,
    text: &str,
    plot: &Plot,
    canvas_w: f64,
    border_rgb: (f64, f64, f64),
    bg_rgba: (f64, f64, f64, f64),
    text_rgba: (f64, f64, f64, f64),
) {
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(10.5);
    let Ok(ext) = cr.text_extents(text) else {
        return;
    };
    let w = (ext.width() + 16.0).min(plot.w);
    let h = 20.0;
    let x = (anchor_x - w / 2.0).clamp(plot.x - 4.0, (canvas_w - w - 6.0).max(plot.x - 4.0));
    let y = top_y.clamp(6.0, plot.bottom() - h);

    // Subtle badge shadow
    rounded_rect(cr, x, y + 1.0, w, h, h / 2.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
    let _ = cr.fill();

    rounded_rect(cr, x, y, w, h, h / 2.0);
    cr.set_source_rgba(bg_rgba.0, bg_rgba.1, bg_rgba.2, bg_rgba.3);
    let _ = cr.fill();

    rounded_rect(cr, x, y, w, h, h / 2.0);
    cr.set_line_width(1.2);
    cr.set_source_rgba(border_rgb.0, border_rgb.1, border_rgb.2, 0.92);
    let _ = cr.stroke();

    cr.set_source_rgba(text_rgba.0, text_rgba.1, text_rgba.2, text_rgba.3);
    cr.move_to(
        x + (w - ext.width()) / 2.0 - ext.x_bearing(),
        y + (h + ext.height()) / 2.0 - 0.5,
    );
    let _ = cr.show_text(text);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}
