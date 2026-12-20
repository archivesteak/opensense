//! Metallic 3D-shaded 9-blade blower impeller with native-accent boost progress ring.
//! Adapts cleanly to both Light and Dark themes and supports pausing the tick callback cleanly.

use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use gtk4::cairo;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

const FULL_SPEED_RPM: f64 = 5500.0;
const VISUAL_SCALE: f64 = 0.022;
const MIN_TURNS_PER_SEC: f64 = 0.15;
const BLADES: usize = 9;
const SWEEP: f64 = 0.62;
const ROOT_THICKNESS: f64 = 0.16;
const TIP_THICKNESS: f64 = 0.12;

struct GaugeState {
    rpm: Option<i32>,
    target_boost: f64,
    shown_boost: f64,
    angle: f64,
    last_frame_us: Option<i64>,
    timer_running: bool,
    paused: bool,
    tick_id: Option<gtk4::TickCallbackId>,
}

#[derive(Clone)]
pub struct FanGauge {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<GaugeState>>,
}

impl FanGauge {
    pub fn new(size: i32) -> Self {
        let state = Rc::new(RefCell::new(GaugeState {
            rpm: None,
            target_boost: 0.0,
            shown_boost: 0.0,
            angle: 0.25,
            last_frame_us: None,
            timer_running: false,
            paused: false,
            tick_id: None,
        }));

        let area = gtk4::DrawingArea::builder()
            .content_width(size)
            .content_height(size)
            .hexpand(false)
            .vexpand(false)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();

        let draw_state = Rc::clone(&state);
        area.set_draw_func(move |area, cr, width, height| {
            let st = draw_state.borrow();
            draw_gauge(area, cr, f64::from(width), f64::from(height), &st);
        });

        let gauge = Self { area, state };
        let map_gauge = gauge.clone();
        gauge.area.connect_map(move |_| {
            map_gauge.ensure_timer();
        });
        let unmap_state = Rc::clone(&gauge.state);
        gauge.area.connect_unmap(move |_| {
            let tick_id = {
                let mut st = unmap_state.borrow_mut();
                st.timer_running = false;
                st.last_frame_us = None;
                st.tick_id.take()
            };
            if let Some(id) = tick_id {
                id.remove();
            }
        });
        gauge
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn update(&self, rpm: Option<i32>, boost: Option<i32>) {
        let target_boost = boost.map_or(0.0, |b| f64::from(b).clamp(0.0, 100.0));
        let (changed, paused) = {
            let mut st = self.state.borrow_mut();
            let changed = st.rpm != rpm
                || (st.target_boost - target_boost).abs() > 0.01
                || (st.paused && (st.shown_boost - target_boost).abs() > 0.01);
            st.rpm = rpm;
            st.target_boost = target_boost;
            if st.paused {
                st.shown_boost = target_boost;
            }
            (changed, st.paused)
        };
        if changed {
            self.area.queue_draw();
            if !paused {
                self.ensure_timer();
            }
        }
    }

    pub fn set_animations_paused(&self, paused: bool) {
        if paused {
            let (tick_id, needs_snap_draw) = {
                let mut st = self.state.borrow_mut();
                st.paused = true;
                st.timer_running = false;
                st.last_frame_us = None;
                let snapped = (st.shown_boost - st.target_boost).abs() > 0.01;
                if snapped {
                    st.shown_boost = st.target_boost;
                }
                (st.tick_id.take(), snapped)
            };
            if let Some(id) = tick_id {
                id.remove();
            }
            if needs_snap_draw {
                self.area.queue_draw();
            }
        } else {
            {
                let mut st = self.state.borrow_mut();
                st.paused = false;
            }
            self.ensure_timer();
        }
    }

    fn ensure_timer(&self) {
        {
            let mut st = self.state.borrow_mut();
            if st.paused || st.timer_running {
                return;
            }
            let needs_anim =
                st.rpm.unwrap_or(0) > 0 || (st.shown_boost - st.target_boost).abs() > 0.1;
            if !needs_anim || !self.area.is_mapped() {
                return;
            }
            st.timer_running = true;
            st.last_frame_us = None;
        }

        let weak_state = Rc::downgrade(&self.state);
        let id = self.area.add_tick_callback(move |area, clock| {
            let Some(state) = weak_state.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !area.is_mapped() {
                let mut st = state.borrow_mut();
                st.timer_running = false;
                st.last_frame_us = None;
                st.tick_id = None;
                return glib::ControlFlow::Break;
            }

            let now_us = clock.frame_time();
            let (keep_going, paused) = {
                let mut st = state.borrow_mut();
                if st.paused {
                    st.timer_running = false;
                    st.last_frame_us = None;
                    st.tick_id = None;
                    return glib::ControlFlow::Break;
                }
                let dt = st.last_frame_us.map_or(1.0 / 60.0, |prev| {
                    ((now_us - prev).max(0) as f64 / 1_000_000.0).min(0.1)
                });
                st.last_frame_us = Some(now_us);

                let rpm = st.rpm.unwrap_or(0);
                if rpm > 0 {
                    let tps = MIN_TURNS_PER_SEC.max(f64::from(rpm) / 60.0 * VISUAL_SCALE);
                    st.angle = (st.angle + tps * TAU * dt) % TAU;
                }

                let diff = st.target_boost - st.shown_boost;
                if diff.abs() > 0.1 {
                    st.shown_boost += diff * (dt * 7.5).min(1.0);
                } else {
                    st.shown_boost = st.target_boost;
                }

                let active = rpm > 0 || (st.shown_boost - st.target_boost).abs() > 0.1;
                if !active {
                    st.timer_running = false;
                    st.last_frame_us = None;
                    st.tick_id = None;
                }
                (active, st.paused)
            };

            if !paused {
                area.queue_draw();
            }
            if keep_going {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });

        let mut st = self.state.borrow_mut();
        if st.timer_running && !st.paused {
            st.tick_id = Some(id);
        } else {
            drop(st);
            id.remove();
        }
    }
}

fn draw_gauge(area: &gtk4::DrawingArea, cr: &cairo::Context, width: f64, height: f64, st: &GaugeState) {
    let diameter = width.min(height);
    if diameter < 28.0 {
        return;
    }
    let dark = adw::StyleManager::default().is_dark();
    let accent = super::accent_rgb(area, dark);
    let accent_hi = (
        accent.0 + (1.0 - accent.0) * 0.24,
        accent.1 + (1.0 - accent.1) * 0.24,
        accent.2 + (1.0 - accent.2) * 0.24,
    );
    let (cx, cy) = (width / 2.0, height / 2.0);
    let ring_stroke = (diameter * 0.040).clamp(3.6, 5.5);
    let ring_r = diameter / 2.0 - ring_stroke * 0.9 - 2.5;
    let well_r = (ring_r - ring_stroke * 0.95 - 3.5).max(12.0);
    let impeller_r = (well_r * 0.91).max(10.0);
    let hub_r = impeller_r * 0.34;
    let rpm_frac = (f64::from(st.rpm.unwrap_or(0)) / FULL_SPEED_RPM).clamp(0.0, 1.0);

    // Outer recessed boost track ring
    cr.set_line_width(ring_stroke);
    cr.set_line_cap(cairo::LineCap::Round);
    if dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.11);
    } else {
        cr.set_source_rgba(0.10, 0.12, 0.16, 0.11);
    }
    cr.arc(cx, cy, ring_r, 0.0, TAU);
    let _ = cr.stroke();

    // Outer boost progress arc using GTK's native accent color
    if st.shown_boost > 0.05 {
        let frac = (st.shown_boost / 100.0).clamp(0.0, 1.0);
        let alpha_scale = if st.shown_boost < 2.0 {
            st.shown_boost / 2.0
        } else {
            1.0
        };
        let start = -FRAC_PI_2;
        let end = start + TAU * frac;

        // Soft outer glow stroke
        cr.set_line_width(ring_stroke + 3.0);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_source_rgba(accent.0, accent.1, accent.2, (if dark { 0.24 } else { 0.16 }) * alpha_scale);
        cr.new_path();
        if frac >= 0.999 {
            cr.arc(cx, cy, ring_r, 0.0, TAU);
        } else {
            cr.arc(cx, cy, ring_r, start, end);
        }
        let _ = cr.stroke();

        // Primary crisp arc
        let arc_grad = cairo::LinearGradient::new(cx, cy - ring_r, cx, cy + ring_r);
        arc_grad.add_color_stop_rgba(0.0, accent_hi.0, accent_hi.1, accent_hi.2, 0.98 * alpha_scale);
        arc_grad.add_color_stop_rgba(1.0, accent.0, accent.1, accent.2, 0.98 * alpha_scale);
        cr.set_line_width(ring_stroke);
        let _ = cr.set_source(&arc_grad);
        cr.new_path();
        if frac >= 0.999 {
            cr.arc(cx, cy, ring_r, 0.0, TAU);
        } else {
            cr.arc(cx, cy, ring_r, start, end);
        }
        let _ = cr.stroke();
    }

    // Recessed circular blower housing cavity (dark slate in both themes so brushed metal pops)
    let well_grad = cairo::RadialGradient::new(cx, cy - well_r * 0.12, well_r * 0.08, cx, cy, well_r);
    if dark {
        well_grad.add_color_stop_rgba(0.0, 0.165, 0.173, 0.208, 1.0);
        well_grad.add_color_stop_rgba(0.76, 0.118, 0.122, 0.149, 1.0);
        well_grad.add_color_stop_rgba(1.0, 0.075, 0.078, 0.098, 1.0);
    } else {
        well_grad.add_color_stop_rgba(0.0, 0.235, 0.251, 0.298, 1.0);
        well_grad.add_color_stop_rgba(0.74, 0.165, 0.176, 0.212, 1.0);
        well_grad.add_color_stop_rgba(1.0, 0.110, 0.118, 0.145, 1.0);
    }
    let _ = cr.set_source(&well_grad);
    cr.arc(cx, cy, well_r, 0.0, TAU);
    let _ = cr.fill();

    // Crisp housing bezel rim
    let bezel_grad = cairo::LinearGradient::new(cx - well_r, cy - well_r, cx + well_r, cy + well_r);
    if dark {
        bezel_grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.13);
        bezel_grad.add_color_stop_rgba(0.5, 1.0, 1.0, 1.0, 0.04);
        bezel_grad.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.42);
    } else {
        bezel_grad.add_color_stop_rgba(0.0, 0.78, 0.81, 0.86, 0.90);
        bezel_grad.add_color_stop_rgba(0.5, 0.54, 0.58, 0.64, 0.55);
        bezel_grad.add_color_stop_rgba(1.0, 0.92, 0.94, 0.96, 0.90);
    }
    cr.set_line_width(1.3);
    let _ = cr.set_source(&bezel_grad);
    cr.arc(cx, cy, well_r, 0.0, TAU);
    let _ = cr.stroke();

    // Clip blades strictly inside the blower well
    let _ = cr.save();
    cr.arc(cx, cy, well_r - 1.2, 0.0, TAU);
    cr.clip();

    // Subtle motion disc sheen at speed
    if rpm_frac > 0.02 {
        cr.set_source_rgba(0.84, 0.87, 0.92, (rpm_frac * 0.065).min(0.06));
        cr.arc(cx, cy, impeller_r, 0.0, TAU);
        let _ = cr.fill();
    }

    // Subtle trailing motion-blur pass when spinning briskly
    if rpm_frac > 0.18 {
        let smear = (TAU / BLADES as f64 * 0.28).min(rpm_frac * 0.24);
        let copies = if rpm_frac > 0.55 { 2 } else { 1 };
        for k in 1..=copies {
            let off = -smear * (f64::from(k) / f64::from(copies));
            let alpha = 0.11 / f64::from(k);
            cr.set_source_rgba(0.76, 0.80, 0.86, alpha);
            for i in 0..BLADES {
                let a = st.angle + off + i as f64 * TAU / BLADES as f64;
                trace_blade(cr, cx, cy, hub_r * 0.88, impeller_r, a);
                let _ = cr.fill();
            }
        }
    }

    // 9 curved swept metallic blower blades with individual highlight-to-shadow shading
    for i in 0..BLADES {
        let a = st.angle + i as f64 * TAU / BLADES as f64;

        // Soft cast shadow behind each blade
        cr.set_source_rgba(0.02, 0.02, 0.04, 0.45);
        trace_blade(cr, cx, cy, hub_r * 0.88, impeller_r, a - 0.045);
        let _ = cr.fill();

        // Linear gradient sweeping from leading brushed silver edge to trailing gunmetal shadow
        let mid_r = (hub_r + impeller_r) * 0.52;
        let lead_angle = a + SWEEP * 0.28 + ROOT_THICKNESS * 1.15;
        let trail_angle = a + SWEEP * 0.18 - 0.04;
        let lx = cx + mid_r * lead_angle.cos();
        let ly = cy + mid_r * lead_angle.sin();
        let tx = cx + mid_r * trail_angle.cos();
        let ty = cy + mid_r * trail_angle.sin();

        let blade_grad = cairo::LinearGradient::new(lx, ly, tx, ty);
        blade_grad.add_color_stop_rgba(0.0, 0.94, 0.95, 0.97, 0.96);
        blade_grad.add_color_stop_rgba(0.32, 0.72, 0.75, 0.80, 0.95);
        blade_grad.add_color_stop_rgba(0.72, 0.43, 0.46, 0.52, 0.95);
        blade_grad.add_color_stop_rgba(1.0, 0.20, 0.22, 0.26, 0.95);

        let _ = cr.set_source(&blade_grad);
        trace_blade(cr, cx, cy, hub_r * 0.88, impeller_r, a);
        let _ = cr.fill();

        // Thin specular gleam along leading curved edge
        cr.set_line_width(0.85);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.42);
        trace_blade_leading_edge(cr, cx, cy, hub_r * 0.90, impeller_r * 0.99, a);
        let _ = cr.stroke();
    }

    let _ = cr.restore();

    // Hub ambient shadow ring
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
    cr.arc(cx, cy + 1.0, hub_r + 1.6, 0.0, TAU);
    let _ = cr.fill();

    // Brushed metallic central hub cap
    let hub_grad = cairo::RadialGradient::new(
        cx - hub_r * 0.26,
        cy - hub_r * 0.30,
        hub_r * 0.08,
        cx,
        cy,
        hub_r,
    );
    hub_grad.add_color_stop_rgba(0.0, 0.34, 0.36, 0.42, 1.0);
    hub_grad.add_color_stop_rgba(0.58, 0.20, 0.21, 0.25, 1.0);
    hub_grad.add_color_stop_rgba(1.0, 0.11, 0.12, 0.15, 1.0);
    let _ = cr.set_source(&hub_grad);
    cr.arc(cx, cy, hub_r, 0.0, TAU);
    let _ = cr.fill();

    // Crisp specular hub rim ring
    let hub_rim = cairo::LinearGradient::new(cx - hub_r, cy - hub_r, cx + hub_r, cy + hub_r);
    hub_rim.add_color_stop_rgba(0.0, 0.90, 0.92, 0.96, 0.72);
    hub_rim.add_color_stop_rgba(0.45, 0.55, 0.58, 0.64, 0.35);
    hub_rim.add_color_stop_rgba(1.0, 0.22, 0.24, 0.28, 0.65);
    cr.set_line_width(1.1);
    let _ = cr.set_source(&hub_rim);
    cr.arc(cx, cy, hub_r - 0.55, 0.0, TAU);
    let _ = cr.stroke();

    // Inner recessed bearing cap
    let cap_r = hub_r * 0.46;
    let cap_grad = cairo::RadialGradient::new(cx - cap_r * 0.2, cy - cap_r * 0.25, 0.5, cx, cy, cap_r);
    cap_grad.add_color_stop_rgba(0.0, 0.25, 0.27, 0.32, 1.0);
    cap_grad.add_color_stop_rgba(1.0, 0.10, 0.11, 0.13, 1.0);
    let _ = cr.set_source(&cap_grad);
    cr.arc(cx, cy, cap_r, 0.0, TAU);
    let _ = cr.fill();

    cr.set_line_width(0.8);
    if st.shown_boost >= 5.0 {
        cr.set_source_rgba(accent.0, accent.1, accent.2, 0.60);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    }
    cr.arc(cx, cy, cap_r, 0.0, TAU);
    let _ = cr.stroke();
}

fn trace_blade(cr: &cairo::Context, cx: f64, cy: f64, inner: f64, outer: f64, a: f64) {
    let at = |r: f64, angle: f64| (cx + r * angle.cos(), cy + r * angle.sin());
    let (x0, y0) = at(inner, a);
    let (c1x, c1y) = at((inner + outer) * 0.52, a + SWEEP * 0.22);
    let (x1, y1) = at(outer, a + SWEEP);
    let (x2, y2) = at(outer, a + SWEEP + TIP_THICKNESS);
    let (c2x, c2y) = at((inner + outer) * 0.50, a + SWEEP * 0.20 + ROOT_THICKNESS * 1.35);
    let (x3, y3) = at(inner, a + ROOT_THICKNESS);

    cr.new_path();
    cr.move_to(x0, y0);
    // Trailing edge (quadratic Bezier promoted to cubic)
    cr.curve_to(
        x0 + (2.0 / 3.0) * (c1x - x0),
        y0 + (2.0 / 3.0) * (c1y - y0),
        x1 + (2.0 / 3.0) * (c1x - x1),
        y1 + (2.0 / 3.0) * (c1y - y1),
        x1,
        y1,
    );
    // Outer blade tip
    cr.line_to(x2, y2);
    // Leading edge returning to hub
    cr.curve_to(
        x2 + (2.0 / 3.0) * (c2x - x2),
        y2 + (2.0 / 3.0) * (c2y - y2),
        x3 + (2.0 / 3.0) * (c2x - x3),
        y3 + (2.0 / 3.0) * (c2y - y3),
        x3,
        y3,
    );
    cr.close_path();
}

fn trace_blade_leading_edge(cr: &cairo::Context, cx: f64, cy: f64, inner: f64, outer: f64, a: f64) {
    let at = |r: f64, angle: f64| (cx + r * angle.cos(), cy + r * angle.sin());
    let (x2, y2) = at(outer, a + SWEEP + TIP_THICKNESS);
    let (c2x, c2y) = at((inner + outer) * 0.50, a + SWEEP * 0.20 + ROOT_THICKNESS * 1.35);
    let (x3, y3) = at(inner, a + ROOT_THICKNESS);

    cr.new_path();
    cr.move_to(x3, y3);
    cr.curve_to(
        x3 + (2.0 / 3.0) * (c2x - x3),
        y3 + (2.0 / 3.0) * (c2y - y3),
        x2 + (2.0 / 3.0) * (c2x - x2),
        y2 + (2.0 / 3.0) * (c2y - y2),
        x2,
        y2,
    );
}
