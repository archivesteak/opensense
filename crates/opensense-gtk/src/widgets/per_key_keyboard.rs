//! Interactive Cairo per-key keyboard editor (loading ANSI/ISO/JIS and Predator layouts from
//! `opensense-app/assets/Layouts/*.json`), plus realistic zoned keyboard, light bar / infinity
//! mirror, and lid logo previews with multi-layer neon RGB underglow.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::f64::consts::{FRAC_PI_2, PI};
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::cairo;
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::{KeyboardLayout, LightingEffect};

use crate::format::{Rgba, temperature_scale::lerp};

const CLUSTER_KEYS: usize = 12;
const EXTRA_ROW_HEIGHT: f64 = 0.65;
const EXTRA_ROW_GAP: f64 = 0.2;
const EXTRA_KEY_WIDTH: f64 = 1.25;

/// The numpad starts here in key units across the layout.
const PAD_LEFT: f64 = 15.25;

/// Where four zones meet: ~30% and ~65% of the main block, then the numpad gap.
const FOUR_ZONE_EDGES: [f64; 3] = [4.5, 9.75, PAD_LEFT];

/// Width, in key units, over which adjacent zones smoothly blend together.
const BLEND: f64 = 1.0;

/// Sleek dark recessed chassis tray & unlit hardware keycap colors (look crisp in both Light & Dark themes).
const CHASSIS_TOP: Rgba = Rgba::rgb(0x16, 0x16, 0x1C);
const CHASSIS_BASE: Rgba = Rgba::rgb(0x12, 0x12, 0x16);
const CHASSIS_BOTTOM: Rgba = Rgba::rgb(0x0E, 0x0E, 0x12);
const UNLIT_KEY: Rgba = Rgba::rgb(0x24, 0x24, 0x2A);
const UNLIT_KEY_TOP: Rgba = Rgba::rgb(0x2B, 0x2B, 0x33);
const UNLIT_KEY_BOTTOM: Rgba = Rgba::rgb(0x1D, 0x1D, 0x23);

const OUTER_MARGIN: f64 = 6.0;
const TRAY_RADIUS: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }

    fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }
}

#[derive(Clone)]
struct LayoutKey {
    code: String,
    legend: String,
    rects: Vec<Rect>,
}

impl LayoutKey {
    fn bounds(&self) -> Rect {
        self.rects[1..].iter().fold(self.rects[0], |a, b| a.union(b))
    }
}

struct KeyLayout {
    keys: Vec<LayoutKey>,
}

fn parse_layout(json: &str) -> KeyLayout {
    #[derive(serde::Deserialize)]
    struct RawLayout {
        keys: Vec<RawKey>,
    }
    #[derive(serde::Deserialize)]
    struct RawKey {
        #[serde(default)]
        code: String,
        #[serde(default)]
        legend: String,
        rects: Vec<[f64; 4]>,
    }
    let raw: RawLayout = serde_json::from_str(json).expect("valid embedded keyboard layout JSON");
    KeyLayout {
        keys: raw
            .keys
            .into_iter()
            .map(|k| LayoutKey {
                code: k.code,
                legend: k.legend,
                rects: k.rects.into_iter().map(|[x, y, w, h]| Rect { x, y, w, h }).collect(),
            })
            .collect(),
    }
}

fn standard_layout(kind: KeyboardLayout) -> &'static KeyLayout {
    static LAYOUTS: OnceLock<[KeyLayout; 3]> = OnceLock::new();
    let layouts = LAYOUTS.get_or_init(|| {
        [
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/ansi.json")),
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/iso.json")),
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/jis.json")),
        ]
    });
    match kind {
        KeyboardLayout::Ansi => &layouts[0],
        KeyboardLayout::Iso => &layouts[1],
        KeyboardLayout::Jis => &layouts[2],
    }
}

fn predator_layout(kind: KeyboardLayout) -> &'static KeyLayout {
    static LAYOUTS: OnceLock<[KeyLayout; 3]> = OnceLock::new();
    let layouts = LAYOUTS.get_or_init(|| {
        [
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/predator-ansi.json")),
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/predator-iso.json")),
            parse_layout(include_str!("../../../opensense-app/assets/Layouts/predator-jis.json")),
        ]
    });
    match kind {
        KeyboardLayout::Ansi => &layouts[0],
        KeyboardLayout::Iso => &layouts[1],
        KeyboardLayout::Jis => &layouts[2],
    }
}

fn on_any_layout(code: &str) -> bool {
    static CODES: OnceLock<HashSet<String>> = OnceLock::new();
    CODES
        .get_or_init(|| {
            [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis]
                .iter()
                .flat_map(|&l| standard_layout(l).keys.iter().map(|k| k.code.clone()))
                .collect()
        })
        .contains(code)
}

fn extra_legend(code: &str) -> &str {
    match code {
        "Power" => "⏻",
        "PredatorSense" => "PS",
        "MyKey" => "My",
        "AudioVolumeMute" => "Mute",
        "AudioVolumeDown" => "Vol−",
        "AudioVolumeUp" => "Vol+",
        "MediaTrackPrevious" => "⏮",
        "MediaPlayPause" => "⏯",
        "MediaTrackNext" => "⏭",
        "PageDown" => "PgDn",
        "End" => "End",
        other => other,
    }
}

fn extra_order(code: &str) -> (u8, &str) {
    let rank = match code {
        "MediaTrackPrevious" => 0,
        "MediaPlayPause" => 1,
        "MediaTrackNext" => 2,
        "AudioVolumeMute" => 3,
        "AudioVolumeDown" => 4,
        "AudioVolumeUp" => 5,
        "PredatorSense" => 6,
        "MyKey" => 7,
        "Power" => 8,
        _ => 9,
    };
    (rank, code)
}

fn use_predator_layout(device_keys: &HashSet<&str>) -> bool {
    let has_numpad =
        device_keys.contains("Numpad0") || device_keys.contains("Numpad7") || device_keys.contains("NumLock");
    let has_predator_keys = device_keys.contains("PredatorSense")
        && device_keys.contains("Power")
        && (device_keys.contains("MediaTrackPrevious")
            || device_keys.contains("MediaPlayPause")
            || device_keys.contains("MediaTrackNext"));
    let has_desktop_nav =
        device_keys.contains("Pause") || device_keys.contains("Home") || device_keys.contains("PageUp");
    has_numpad && has_predator_keys && !has_desktop_nav
}

fn hue(t: f64) -> Rgba {
    let h = (t % 1.0 + 1.0) % 1.0 * 6.0;
    let x = (255.0 * (1.0 - (h % 2.0 - 1.0).abs())) as u8;
    match h as i32 {
        0 => Rgba::rgb(255, x, 0),
        1 => Rgba::rgb(x, 255, 0),
        2 => Rgba::rgb(0, 255, x),
        3 => Rgba::rgb(0, x, 255),
        4 => Rgba::rgb(x, 0, 255),
        _ => Rgba::rgb(255, 0, x),
    }
}

fn rgb_to_rgba(c: RgbColor) -> Rgba {
    Rgba::rgb(c.r, c.g, c.b)
}

fn is_black(c: RgbColor) -> bool {
    c.r == 0 && c.g == 0 && c.b == 0
}

/// Visual state shared by the per-key editor and all non-per-key lighting previews.
#[derive(Clone, Debug)]
pub struct LightingPreviewState {
    pub is_per_key: bool,
    pub is_static: bool,
    pub effect: LightingEffect,
    pub effect_uses_color: bool,
    pub effect_color_chosen: bool,
    pub effect_color: RgbColor,
    pub brightness: f64,
    pub zones: Vec<(bool, RgbColor)>,
    pub device_keys: Vec<String>,
    pub key_colors: BTreeMap<String, RgbColor>,
    pub selected_keys: BTreeSet<String>,
    pub layout: KeyboardLayout,
    pub mode: PreviewKind,
}

impl Default for LightingPreviewState {
    fn default() -> Self {
        Self {
            is_per_key: false,
            is_static: false,
            effect: LightingEffect::default(),
            effect_uses_color: false,
            effect_color_chosen: false,
            effect_color: RgbColor::default(),
            brightness: 0.0,
            zones: Vec::new(),
            device_keys: Vec::new(),
            key_colors: BTreeMap::new(),
            selected_keys: BTreeSet::new(),
            layout: KeyboardLayout::Ansi,
            mode: PreviewKind::default(),
        }
    }
}

impl LightingPreviewState {
    fn rainbow(&self) -> bool {
        !self.is_static && (!self.effect_uses_color || !self.effect_color_chosen)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewKind {
    #[default]
    ZonedKeyboard,
    PerKeyKeyboard,
    LightBar,
    Logo,
}

#[derive(Clone, Debug)]
pub enum KeyPick {
    Select(String, bool),
    Add(String),
    Clear,
}

struct PlacedKey {
    code: String,
    legend: String,
    rects: Vec<Rect>,
    union: Rect,
    present: bool,
    center_x_units: f64,
    unit: f64,
}

struct WidgetState {
    preview: LightingPreviewState,
    placed: Vec<PlacedKey>,
    tray: Rect,
    layout_bounds: Rect,
    cache_key: (Vec<String>, KeyboardLayout, i32, i32),
    dragging: bool,
    drag_start: (f64, f64),
    on_pick: Rc<dyn Fn(KeyPick)>,
}

#[derive(Clone)]
pub struct LightingCanvas {
    area: gtk4::DrawingArea,
    state: Rc<RefCell<WidgetState>>,
}

impl LightingCanvas {
    pub fn new(on_pick: impl Fn(KeyPick) + 'static) -> Self {
        let state = Rc::new(RefCell::new(WidgetState {
            preview: LightingPreviewState::default(),
            placed: Vec::new(),
            tray: Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            },
            layout_bounds: Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            cache_key: (Vec::new(), KeyboardLayout::Ansi, 0, 0),
            dragging: false,
            drag_start: (0.0, 0.0),
            on_pick: Rc::new(on_pick),
        }));

        let area = gtk4::DrawingArea::builder()
            .content_height(198)
            .hexpand(true)
            .vexpand(false)
            .build();
        area.add_css_class("keyboard-preview-canvas");

        let draw_state = Rc::clone(&state);
        area.set_draw_func(move |_area, cr, width, height| {
            let mut s = draw_state.borrow_mut();
            let w = f64::from(width);
            let h = f64::from(height);
            match s.preview.mode {
                PreviewKind::PerKeyKeyboard => {
                    ensure_placed(&mut s, width, height);
                    draw_per_key(cr, &s.preview, &s.placed, s.tray, s.layout_bounds);
                }
                PreviewKind::ZonedKeyboard => draw_zoned_keyboard(cr, w, h, &s.preview),
                PreviewKind::LightBar => draw_light_bar(cr, w, h, &s.preview),
                PreviewKind::Logo => draw_logo(cr, w, h, &s.preview),
            }
        });

        // Motion cursor for per-key editing
        let motion = gtk4::EventControllerMotion::new();
        {
            let st = Rc::clone(&state);
            let a = area.downgrade();
            motion.connect_motion(move |_, x, y| {
                let s = st.borrow();
                let interactive = s.preview.mode == PreviewKind::PerKeyKeyboard && s.preview.is_per_key;
                let hit = interactive && hit_key(&s.placed, x, y).is_some();
                if let Some(area) = a.upgrade() {
                    area.set_cursor_from_name(if hit { Some("pointer") } else { None });
                }
            });
        }
        area.add_controller(motion);

        // Click to select / Ctrl-toggle / clear
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        {
            let st = Rc::clone(&state);
            click.connect_pressed(move |gesture, _, x, y| {
                let s = st.borrow();
                if s.preview.mode != PreviewKind::PerKeyKeyboard || !s.preview.is_per_key {
                    return;
                }
                let mods = gesture.current_event_state();
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                match hit_key(&s.placed, x, y) {
                    Some(code) => (s.on_pick)(KeyPick::Select(code, ctrl)),
                    None if !ctrl => (s.on_pick)(KeyPick::Clear),
                    None => {}
                }
            });
        }
        area.add_controller(click);

        // Drag to multi-select / paint keys
        let drag = gtk4::GestureDrag::new();
        drag.set_button(1);
        {
            let st = Rc::clone(&state);
            drag.connect_drag_begin(move |_, x, y| {
                let mut s = st.borrow_mut();
                if s.preview.mode == PreviewKind::PerKeyKeyboard && s.preview.is_per_key {
                    s.dragging = true;
                    s.drag_start = (x, y);
                }
            });
        }
        {
            let st = Rc::clone(&state);
            drag.connect_drag_update(move |_, dx, dy| {
                let s = st.borrow();
                if !s.dragging || s.preview.mode != PreviewKind::PerKeyKeyboard || !s.preview.is_per_key {
                    return;
                }
                let (sx, sy) = s.drag_start;
                if let Some(code) = hit_key(&s.placed, sx + dx, sy + dy) {
                    (s.on_pick)(KeyPick::Add(code));
                }
            });
        }
        {
            let st = Rc::clone(&state);
            drag.connect_drag_end(move |_, _, _| {
                st.borrow_mut().dragging = false;
            });
        }
        area.add_controller(drag);

        Self { area, state }
    }

    pub fn widget(&self) -> &gtk4::DrawingArea {
        &self.area
    }

    pub fn set_state(&self, preview: LightingPreviewState) {
        let height = match preview.mode {
            PreviewKind::LightBar => 132,
            PreviewKind::Logo => 180,
            PreviewKind::ZonedKeyboard => 230,
            PreviewKind::PerKeyKeyboard => 250,
        };
        self.area.set_content_height(height);
        self.state.borrow_mut().preview = preview;
        self.area.queue_draw();
    }
}

fn hit_key(placed: &[PlacedKey], x: f64, y: f64) -> Option<String> {
    placed
        .iter()
        .filter(|k| k.present)
        .find(|k| k.rects.iter().any(|r| r.contains(x, y)))
        .map(|k| k.code.clone())
}

fn ensure_placed(s: &mut WidgetState, width: i32, height: i32) {
    let key = (s.preview.device_keys.clone(), s.preview.layout, width, height);
    if s.cache_key == key {
        return;
    }
    let (placed, tray, bounds) = compute_placed_with_tray(
        &s.preview.device_keys,
        s.preview.layout,
        f64::from(width.max(1)),
        f64::from(height.max(1)),
    );
    s.placed = placed;
    s.tray = tray;
    s.layout_bounds = bounds;
    s.cache_key = key;
}

#[cfg(test)]
fn compute_placed(device_list: &[String], layout_kind: KeyboardLayout, width: f64, height: f64) -> Vec<PlacedKey> {
    compute_placed_with_tray(device_list, layout_kind, width, height).0
}

fn compute_placed_with_tray(
    device_list: &[String],
    layout_kind: KeyboardLayout,
    width: f64,
    height: f64,
) -> (Vec<PlacedKey>, Rect, Rect) {
    let empty_rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };
    let pad_x = 22.0;
    let pad_y = 20.0;
    let avail_w = (width - pad_x * 2.0).max(1.0);
    let avail_h = (height - pad_y * 2.0).max(1.0);

    let device_keys: HashSet<&str> = device_list.iter().map(String::as_str).collect();
    let mut keys: Vec<(String, String, Vec<Rect>, bool)> =
        if !device_keys.is_empty() && device_keys.len() <= CLUSTER_KEYS {
            standard_layout(layout_kind)
                .keys
                .iter()
                .filter(|k| device_keys.contains(k.code.as_str()))
                .map(|k| (k.code.clone(), k.legend.clone(), k.rects.clone(), true))
                .collect()
        } else {
            let predator = !device_keys.is_empty() && use_predator_layout(&device_keys);
            let layout = if predator {
                predator_layout(layout_kind)
            } else {
                standard_layout(layout_kind)
            };
            let has_pad = device_keys.is_empty()
                || predator
                || layout
                    .keys
                    .iter()
                    .any(|k| k.bounds().x >= PAD_LEFT && device_keys.contains(k.code.as_str()));
            let my_key_top_row = predator && !device_keys.contains("Insert") && device_keys.contains("MyKey");
            let mut keys: Vec<_> = layout
                .keys
                .iter()
                .filter(|k| has_pad || k.bounds().x < PAD_LEFT || device_keys.contains(k.code.as_str()))
                .map(|k| {
                    let (code, legend) = if my_key_top_row && k.code == "PrintScreen" {
                        ("MyKey".to_owned(), extra_legend("MyKey").to_owned())
                    } else if my_key_top_row && k.code == "Insert" {
                        ("PrintScreen".to_owned(), "PrtSc".to_owned())
                    } else {
                        (k.code.clone(), k.legend.clone())
                    };
                    let present = device_keys.is_empty() || device_keys.contains(code.as_str());
                    (code, legend, k.rects.clone(), present)
                })
                .collect();
            if !device_keys.is_empty() {
                let placed_codes: HashSet<&str> = keys.iter().map(|(c, ..)| c.as_str()).collect();
                let mut extras: Vec<&String> = device_list
                    .iter()
                    .filter(|k| !placed_codes.contains(k.as_str()) && !on_any_layout(k))
                    .collect();
                extras.sort_by(|a, b| extra_order(a).cmp(&extra_order(b)));
                for (i, extra) in extras.into_iter().enumerate() {
                    let rect = Rect {
                        x: i as f64 * EXTRA_KEY_WIDTH,
                        y: -(EXTRA_ROW_HEIGHT + EXTRA_ROW_GAP),
                        w: EXTRA_KEY_WIDTH,
                        h: EXTRA_ROW_HEIGHT,
                    };
                    keys.push((extra.clone(), extra_legend(extra).to_owned(), vec![rect], true));
                }
            }
            keys
        };

    if keys.is_empty() {
        return (Vec::new(), empty_rect, empty_rect);
    }

    let all_rects: Vec<&Rect> = keys.iter().flat_map(|k| k.2.iter()).collect();
    let bounds = all_rects[1..].iter().fold(*all_rects[0], |a, r| a.union(r));
    let mut unit = (avail_w / bounds.w).min(avail_h / bounds.h);
    if !device_keys.is_empty() && device_keys.len() <= CLUSTER_KEYS {
        unit = unit.min(avail_h / 3.2);
    }
    let ox = pad_x + (avail_w - bounds.w * unit) / 2.0 - bounds.x * unit;
    let oy = pad_y + (avail_h - bounds.h * unit) / 2.0 - bounds.y * unit;
    let inset = (unit * 0.068).clamp(0.8, 2.4);

    let kb_left = ox + bounds.x * unit;
    let kb_top = oy + bounds.y * unit;
    let kb_w = bounds.w * unit;
    let kb_h = bounds.h * unit;
    let tray_pad_x = (unit * 0.48).clamp(11.0, 20.0);
    let tray_pad_y = (unit * 0.42).clamp(10.0, 17.0);
    let tx = (kb_left - tray_pad_x).max(OUTER_MARGIN);
    let ty = (kb_top - tray_pad_y).max(OUTER_MARGIN);
    let tr = (kb_left + kb_w + tray_pad_x).min(width - OUTER_MARGIN);
    let tb = (kb_top + kb_h + tray_pad_y).min(height - OUTER_MARGIN);
    let tray = Rect {
        x: tx,
        y: ty,
        w: (tr - tx).max(1.0),
        h: (tb - ty).max(1.0),
    };

    let placed = keys
        .drain(..)
        .map(|(code, legend, raw_rects, present)| {
            let key_bounds = raw_rects[1..].iter().fold(raw_rects[0], |a, r| a.union(r));
            let center_x_units = key_bounds.x + key_bounds.w / 2.0;
            let rects: Vec<Rect> = raw_rects
                .into_iter()
                .map(|r| Rect {
                    x: ox + r.x * unit + inset,
                    y: oy + r.y * unit + inset,
                    w: (r.w * unit - inset * 2.0).max(0.0),
                    h: (r.h * unit - inset * 2.0).max(0.0),
                })
                .collect();
            let union = rects[1..].iter().fold(rects[0], |a, r| a.union(r));
            PlacedKey {
                code,
                legend,
                rects,
                union,
                present,
                center_x_units,
                unit,
            }
        })
        .collect();

    (placed, tray, bounds)
}

/// Computes horizontal zone blend boundaries in key units across the layout.
fn zone_edges(zones: usize, bounds: &Rect) -> Vec<f64> {
    if zones <= 1 {
        return Vec::new();
    }
    if zones == 4 {
        return FOUR_ZONE_EDGES.to_vec();
    }
    (1..zones)
        .map(|i| bounds.x + i as f64 * bounds.w / zones as f64)
        .collect()
}

/// Samples the keyboard's horizontal light color and zone-level lit strength (`0.0..=1.0`)
/// at `x_units` in layout coordinates, using smooth premultiplied transitions of width [`BLEND`].
fn sample_zone_light(state: &LightingPreviewState, x_units: f64, bounds: &Rect, edges: &[f64]) -> Option<(Rgba, f64)> {
    let b = state.brightness.clamp(0.0, 1.0);
    if b <= 0.0 || bounds.w <= 0.0 {
        return None;
    }
    let along = ((x_units - bounds.x) / bounds.w).clamp(0.0, 1.0);
    if state.is_static {
        if state.zones.is_empty() {
            return None;
        }
        let samples: Vec<(f64, f64, f64, f64)> = state
            .zones
            .iter()
            .map(|&(on, c)| {
                if on && !is_black(c) {
                    (f64::from(c.r), f64::from(c.g), f64::from(c.b), 1.0)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                }
            })
            .collect();
        let (pr, pg, pb, pa) = blend_premul(&samples, x_units, edges, BLEND);
        if pa <= 0.004 {
            return None;
        }
        let color = Rgba::rgb(
            (pr / pa).round().clamp(0.0, 255.0) as u8,
            (pg / pa).round().clamp(0.0, 255.0) as u8,
            (pb / pa).round().clamp(0.0, 255.0) as u8,
        );
        Some((color, pa.clamp(0.0, 1.0)))
    } else if state.rainbow() {
        Some((hue(along), 1.0))
    } else if state.effect == LightingEffect::Meteor {
        if is_black(state.effect_color) {
            return None;
        }
        let fade = 1.0 - (along * 1.6 - (along * 1.6).floor());
        let strength = (fade * fade).clamp(0.0, 1.0);
        if strength <= 0.01 {
            return None;
        }
        Some((rgb_to_rgba(state.effect_color), strength))
    } else if is_black(state.effect_color) {
        None
    } else {
        Some((rgb_to_rgba(state.effect_color), 1.0))
    }
}

/// Linearly interpolates premultiplied `(r, g, b, a)` zone colors across `edges` with transition width `blend`.
fn blend_premul(samples: &[(f64, f64, f64, f64)], x: f64, edges: &[f64], blend: f64) -> (f64, f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    if samples.len() == 1 || edges.is_empty() {
        return samples[0];
    }
    let half = blend / 2.0;
    for (i, &edge) in edges.iter().enumerate() {
        let next_idx = (i + 1).min(samples.len() - 1);
        if x <= edge - half {
            return samples[i];
        }
        if x < edge + half {
            let t = ((x - (edge - half)) / blend).clamp(0.0, 1.0);
            let a = samples[i];
            let b = samples[next_idx];
            return (
                a.0 + (b.0 - a.0) * t,
                a.1 + (b.1 - a.1) * t,
                a.2 + (b.2 - a.2) * t,
                a.3 + (b.3 - a.3) * t,
            );
        }
    }
    samples[samples.len() - 1]
}

fn draw_chassis_tray(cr: &cairo::Context, tray: Rect, radius: f64) {
    let dark = adw::StyleManager::default().is_dark();

    // Soft grounding drop shadow so the dark hardware deck sits crisply in both Light & Dark themes.
    rounded_rect(cr, tray.x, tray.y + 1.5, tray.w, tray.h, radius);
    cr.set_source_rgba(0.0, 0.0, 0.0, if dark { 0.42 } else { 0.16 });
    let _ = cr.fill();

    // Recessed keyboard tray body (#121216 with subtle vertical sheen).
    let grad = cairo::LinearGradient::new(0.0, tray.y, 0.0, tray.bottom());
    let (tr, tg, tb, _) = CHASSIS_TOP.to_f64();
    let (mr, mg, mb, _) = CHASSIS_BASE.to_f64();
    let (br, bg, bb, _) = CHASSIS_BOTTOM.to_f64();
    grad.add_color_stop_rgb(0.0, tr, tg, tb);
    grad.add_color_stop_rgb(0.45, mr, mg, mb);
    grad.add_color_stop_rgb(1.0, br, bg, bb);
    rounded_rect(cr, tray.x, tray.y, tray.w, tray.h, radius);
    let _ = cr.set_source(&grad);
    let _ = cr.fill();

    // Subtle inner bevel border rgba(255,255,255,0.08).
    rounded_rect(
        cr,
        tray.x + 0.5,
        tray.y + 0.5,
        (tray.w - 1.0).max(0.0),
        (tray.h - 1.0).max(0.0),
        (radius - 0.5).max(1.0),
    );
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

/// Draws the 3-layer soft neon underglow halo behind all lit keys, clipped strictly inside `tray`.
fn draw_key_glows(cr: &cairo::Context, tray: Rect, unit: f64, key_radius: f64, lit_rects: &[(&[Rect], Rgba, f64)]) {
    if lit_rects.is_empty() {
        return;
    }
    let layers = [
        ((unit * 0.20).clamp(3.8, 6.4), 0.08),
        ((unit * 0.11).clamp(2.2, 3.7), 0.15),
        ((unit * 0.048).clamp(1.0, 1.7), 0.26),
    ];
    let _ = cr.save();
    rounded_rect(
        cr,
        tray.x + 1.0,
        tray.y + 1.0,
        (tray.w - 2.0).max(0.0),
        (tray.h - 2.0).max(0.0),
        (TRAY_RADIUS - 1.0).max(1.0),
    );
    cr.clip();

    for &(expand, base_alpha) in &layers {
        for &(rects, color, glow_strength) in lit_rects {
            if glow_strength <= 0.01 {
                continue;
            }
            let (r, g, b, _) = color.to_f64();
            cr.set_source_rgba(r, g, b, base_alpha * glow_strength);
            for rect in rects {
                rounded_rect(
                    cr,
                    rect.x - expand,
                    rect.y - expand,
                    rect.w + expand * 2.0,
                    rect.h + expand * 2.0,
                    key_radius + expand * 0.72,
                );
                let _ = cr.fill();
            }
        }
    }
    let _ = cr.restore();
}

fn draw_keycap(cr: &cairo::Context, rects: &[Rect], union: Rect, radius: f64, lit: Option<(Rgba, f64)>) {
    if let Some((fill, strength)) = lit {
        let top = lerp(fill, Rgba::rgb(255, 255, 255), 0.20 * (0.4 + 0.6 * strength));
        let bottom = lerp(fill, Rgba::rgb(0, 0, 0), 0.10);
        let grad = cairo::LinearGradient::new(0.0, union.y, 0.0, union.bottom());
        let (tr, tg, tb, _) = top.to_f64();
        let (mr, mg, mb, _) = fill.to_f64();
        let (br, bg, bb, _) = bottom.to_f64();
        grad.add_color_stop_rgb(0.0, tr, tg, tb);
        grad.add_color_stop_rgb(0.48, mr, mg, mb);
        grad.add_color_stop_rgb(1.0, br, bg, bb);

        for r in rects {
            rounded_rect(cr, r.x, r.y, r.w, r.h, radius);
            let _ = cr.set_source(&grad);
            let _ = cr.fill();
        }

        // Crisp 0.7px inner rim highlight for luminescent keycap bevel.
        let rim = lerp(fill, Rgba::rgb(255, 255, 255), 0.52);
        let (rr, rg, rb, _) = rim.to_f64();
        cr.set_source_rgba(rr, rg, rb, 0.30 * (0.4 + 0.6 * strength));
        cr.set_line_width(0.7);
        for r in rects {
            rounded_rect(
                cr,
                r.x + 0.35,
                r.y + 0.35,
                (r.w - 0.7).max(0.0),
                (r.h - 0.7).max(0.0),
                (radius - 0.35).max(0.5),
            );
            let _ = cr.stroke();
        }
    } else {
        // Subtle dim dark keycap (#24242A) when off or brightness == 0.
        let grad = cairo::LinearGradient::new(0.0, union.y, 0.0, union.bottom());
        let (tr, tg, tb, _) = UNLIT_KEY_TOP.to_f64();
        let (mr, mg, mb, _) = UNLIT_KEY.to_f64();
        let (br, bg, bb, _) = UNLIT_KEY_BOTTOM.to_f64();
        grad.add_color_stop_rgb(0.0, tr, tg, tb);
        grad.add_color_stop_rgb(0.5, mr, mg, mb);
        grad.add_color_stop_rgb(1.0, br, bg, bb);

        for r in rects {
            rounded_rect(cr, r.x, r.y, r.w, r.h, radius);
            let _ = cr.set_source(&grad);
            let _ = cr.fill();
        }
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.06);
        cr.set_line_width(0.7);
        for r in rects {
            rounded_rect(
                cr,
                r.x + 0.35,
                r.y + 0.35,
                (r.w - 0.7).max(0.0),
                (r.h - 0.7).max(0.0),
                (radius - 0.35).max(0.5),
            );
            let _ = cr.stroke();
        }
    }
}

fn draw_zoned_keyboard(cr: &cairo::Context, w: f64, h: f64, state: &LightingPreviewState) {
    let (placed, tray, bounds) = compute_placed_with_tray(&state.device_keys, state.layout, w, h);
    let Some(unit) = placed.first().map(|k| k.unit) else {
        return;
    };
    let radius = (unit * 0.115).clamp(2.5, 4.0);
    let zones = state.zones.len().max(1);
    let edges = zone_edges(zones, &bounds);
    let brightness = state.brightness.clamp(0.0, 1.0);

    draw_chassis_tray(cr, tray, TRAY_RADIUS);

    // Precompute per-key light samples so all glow layers render behind all keycaps.
    let samples: Vec<Option<(Rgba, Rgba, f64)>> = placed
        .iter()
        .map(|key| {
            sample_zone_light(state, key.center_x_units, &bounds, &edges).map(|(base, zone_alpha)| {
                let glow_strength = (brightness * zone_alpha).clamp(0.0, 1.0);
                let key_mix = ((0.25 + 0.75 * brightness) * zone_alpha).clamp(0.0, 1.0);
                let fill = lerp(UNLIT_KEY, base, key_mix);
                (base, fill, glow_strength)
            })
        })
        .collect();

    let lit_glows: Vec<(&[Rect], Rgba, f64)> = placed
        .iter()
        .zip(&samples)
        .filter_map(|(key, sample)| sample.map(|(glow_color, _, gs)| (key.rects.as_slice(), glow_color, gs)))
        .collect();
    draw_key_glows(cr, tray, unit, radius, &lit_glows);

    for (key, sample) in placed.iter().zip(&samples) {
        let lit = sample.map(|(_, fill, gs)| (fill, gs));
        draw_keycap(cr, &key.rects, key.union, radius, lit);
    }
}

fn draw_per_key(cr: &cairo::Context, state: &LightingPreviewState, placed: &[PlacedKey], tray: Rect, bounds: Rect) {
    let Some(unit) = placed.first().map(|k| k.unit) else {
        return;
    };
    let radius = (unit * 0.115).clamp(2.5, 4.0);
    let brightness = state.brightness.clamp(0.0, 1.0);
    let zones = state.zones.len().max(1);
    let edges = zone_edges(zones, &bounds);
    let accent = (0.31, 0.65, 1.0);

    draw_chassis_tray(cr, tray, TRAY_RADIUS);

    let samples: Vec<Option<(Rgba, Rgba, f64)>> = placed
        .iter()
        .map(|key| {
            if !key.present {
                return None;
            }
            per_key_sample(state, key, &bounds, &edges).map(|(base, alpha)| {
                let glow_strength = (brightness * alpha).clamp(0.0, 1.0);
                let key_mix = ((0.25 + 0.75 * brightness) * alpha).clamp(0.0, 1.0);
                let fill = lerp(UNLIT_KEY, base, key_mix);
                (base, fill, glow_strength)
            })
        })
        .collect();

    let lit_glows: Vec<(&[Rect], Rgba, f64)> = placed
        .iter()
        .zip(&samples)
        .filter_map(|(key, sample)| sample.map(|(glow_color, _, gs)| (key.rects.as_slice(), glow_color, gs)))
        .collect();
    draw_key_glows(cr, tray, unit, radius, &lit_glows);

    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
    cr.set_font_size((unit * 0.24).clamp(7.0, 11.5));

    for (key, sample) in placed.iter().zip(&samples) {
        if !key.present {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            cr.set_line_width(0.8);
            for r in &key.rects {
                rounded_rect(cr, r.x, r.y, r.w, r.h, radius);
                let _ = cr.stroke();
            }
            continue;
        }

        let lit = sample.map(|(_, fill, gs)| (fill, gs));
        draw_keycap(cr, &key.rects, key.union, radius, lit);

        if state.is_per_key && state.selected_keys.contains(&key.code) {
            cr.set_source_rgba(accent.0, accent.1, accent.2, 0.95);
            cr.set_line_width((unit * 0.068).clamp(1.6, 2.4));
            for r in &key.rects {
                rounded_rect(
                    cr,
                    r.x + 0.4,
                    r.y + 0.4,
                    (r.w - 0.8).max(0.0),
                    (r.h - 0.8).max(0.0),
                    radius,
                );
                let _ = cr.stroke();
            }
        }

        if !key.legend.is_empty() {
            let r = key.rects[0];
            if let Some((_, fill, _)) = sample {
                let lum = (0.299 * f64::from(fill.r) + 0.587 * f64::from(fill.g) + 0.114 * f64::from(fill.b)) / 255.0;
                if lum > 0.58 {
                    cr.set_source_rgba(0.05, 0.05, 0.08, 0.84);
                } else {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
                }
            } else {
                cr.set_source_rgba(0.86, 0.86, 0.92, 0.58);
            }
            if let Ok(ext) = cr.text_extents(&key.legend) {
                cr.move_to(
                    r.x + (r.w - ext.width()) / 2.0 - ext.x_bearing(),
                    r.y + (r.h + ext.height()) / 2.0 - 1.0,
                );
                let _ = cr.show_text(&key.legend);
            }
        }
    }
}

fn per_key_sample(state: &LightingPreviewState, key: &PlacedKey, bounds: &Rect, edges: &[f64]) -> Option<(Rgba, f64)> {
    if state.brightness <= 0.0 {
        return None;
    }
    if state.is_per_key {
        let color = *state.key_colors.get(&key.code)?;
        if is_black(color) {
            return None;
        }
        Some((rgb_to_rgba(color), 1.0))
    } else {
        sample_zone_light(state, key.center_x_units, bounds, edges)
    }
}

fn draw_light_bar(cr: &cairo::Context, w: f64, h: f64, state: &LightingPreviewState) {
    let tray_w = (w - OUTER_MARGIN * 2.0 - 8.0).min(h * 8.0).max(80.0);
    let tray_h = (h - OUTER_MARGIN * 2.0 - 10.0).clamp(56.0, 102.0);
    let tray = Rect {
        x: (w - tray_w) / 2.0,
        y: (h - tray_h) / 2.0,
        w: tray_w,
        h: tray_h,
    };
    draw_chassis_tray(cr, tray, TRAY_RADIUS);

    // Subtle recessed rear exhaust vent slots along the upper edge for authentic laptop-rear silhouette.
    let vent_h = (tray.h * 0.10).clamp(4.0, 7.0);
    let vent_y = tray.y + tray.h * 0.18;
    let vent_w = tray.w * 0.16;
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.52);
    for vx in [tray.x + tray.w * 0.08, tray.right() - tray.w * 0.08 - vent_w] {
        rounded_rect(cr, vx, vent_y, vent_w, vent_h, vent_h / 2.0);
        let _ = cr.fill();
    }

    let strip_w = (tray.w * 0.86).max(40.0);
    let strip_h = (tray.h * 0.24).clamp(11.0, 20.0);
    let strip_x = (w - strip_w) / 2.0;
    let strip_y = tray.y + tray.h * 0.56 - strip_h / 2.0;
    let strip_r = strip_h * 0.45;

    let brightness = state.brightness.clamp(0.0, 1.0);
    let zones = state.zones.len().max(1);
    let bounds = Rect {
        x: 0.0,
        y: 0.0,
        w: zones as f64,
        h: 1.0,
    };
    let edges: Vec<f64> = (1..zones).map(|i| i as f64).collect();
    let sample_count = 32usize;

    let mut stops: Vec<(f64, Rgba, f64)> = Vec::with_capacity(sample_count + 1);
    let mut any_lit = false;
    for i in 0..=sample_count {
        let t = i as f64 / sample_count as f64;
        let x_u = t * bounds.w;
        if let Some((base, zone_alpha)) = sample_zone_light(state, x_u, &bounds, &edges) {
            any_lit = true;
            stops.push((t, base, (brightness * zone_alpha).clamp(0.0, 1.0)));
        } else {
            stops.push((t, UNLIT_KEY, 0.0));
        }
    }

    // Soft layered neon glow + reflected ambient deck spill clipped to the rear chassis silhouette.
    if any_lit && brightness > 0.0 {
        let _ = cr.save();
        rounded_rect(
            cr,
            tray.x + 1.0,
            tray.y + 1.0,
            (tray.w - 2.0).max(0.0),
            (tray.h - 2.0).max(0.0),
            (TRAY_RADIUS - 1.0).max(1.0),
        );
        cr.clip();

        for (expand_x, expand_y, alpha) in [
            (18.0, 22.0, 0.08),
            (10.0, 12.0, 0.14),
            (4.5, 5.5, 0.24),
            (1.5, 2.0, 0.34),
        ] {
            let grad = cairo::LinearGradient::new(strip_x, 0.0, strip_x + strip_w, 0.0);
            for &(t, color, gs) in &stops {
                let (r, g, b, _) = color.to_f64();
                grad.add_color_stop_rgba(t, r, g, b, alpha * gs);
            }
            rounded_rect(
                cr,
                strip_x - expand_x,
                strip_y - expand_y,
                strip_w + expand_x * 2.0,
                strip_h + expand_y * 2.0,
                strip_r + expand_y * 0.7,
            );
            let _ = cr.set_source(&grad);
            let _ = cr.fill();
        }
        let _ = cr.restore();
    }

    // Diffused light strip core (smooth linear gradient across all zones).
    let core_grad = cairo::LinearGradient::new(strip_x, 0.0, strip_x + strip_w, 0.0);
    for &(t, color, gs) in &stops {
        if gs > 0.005 {
            let key_mix = (0.25 + 0.75 * gs).clamp(0.0, 1.0);
            let fill = lerp(UNLIT_KEY, color, key_mix);
            let (r, g, b, _) = fill.to_f64();
            core_grad.add_color_stop_rgb(t, r, g, b);
        } else {
            let (r, g, b, _) = UNLIT_KEY.to_f64();
            core_grad.add_color_stop_rgb(t, r, g, b);
        }
    }
    rounded_rect(cr, strip_x, strip_y, strip_w, strip_h, strip_r);
    let _ = cr.set_source(&core_grad);
    let _ = cr.fill();

    // Subtle frosted-acrylic top specular sheen & rim highlight.
    let sheen = cairo::LinearGradient::new(0.0, strip_y, 0.0, strip_y + strip_h);
    sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, if any_lit { 0.34 * brightness } else { 0.08 });
    sheen.add_color_stop_rgba(0.45, 1.0, 1.0, 1.0, 0.0);
    sheen.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.14);
    rounded_rect(cr, strip_x, strip_y, strip_w, strip_h, strip_r);
    let _ = cr.set_source(&sheen);
    let _ = cr.fill();

    rounded_rect(
        cr,
        strip_x + 0.4,
        strip_y + 0.4,
        (strip_w - 0.8).max(0.0),
        (strip_h - 0.8).max(0.0),
        (strip_r - 0.4).max(0.5),
    );
    cr.set_source_rgba(1.0, 1.0, 1.0, if any_lit { 0.24 } else { 0.07 });
    cr.set_line_width(0.8);
    let _ = cr.stroke();
}

fn draw_logo(cr: &cairo::Context, w: f64, h: f64, state: &LightingPreviewState) {
    let lid_h = (h - OUTER_MARGIN * 2.0 - 8.0).max(60.0);
    let lid_w = (w - OUTER_MARGIN * 2.0 - 16.0).min(lid_h * 1.72).max(100.0);
    let lid = Rect {
        x: (w - lid_w) / 2.0,
        y: (h - lid_h) / 2.0,
        w: lid_w,
        h: lid_h,
    };
    draw_chassis_tray(cr, lid, TRAY_RADIUS);

    // Subtle anodized lid hinge seam near bottom edge.
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.05);
    cr.set_line_width(1.0);
    cr.move_to(lid.x + lid.w * 0.12, lid.bottom() - 10.0);
    cr.line_to(lid.right() - lid.w * 0.12, lid.bottom() - 10.0);
    let _ = cr.stroke();

    let scale = lid_h * 0.30;
    let (cx, cy) = (lid.x + lid_w / 2.0, lid.y + lid_h * 0.48);
    let at = |px: f64, py: f64| (cx + px * scale, cy + py * scale);
    let trace = |cr: &cairo::Context| {
        cr.new_path();
        for fig in [
            &[
                (-1.0, -0.55),
                (0.0, 0.35),
                (1.0, -0.55),
                (0.62, -0.55),
                (0.0, 0.02),
                (-0.62, -0.55),
            ][..],
            &[(-0.34, 0.50), (0.34, 0.50), (0.26, 0.64), (-0.26, 0.64)][..],
        ] {
            let (x0, y0) = at(fig[0].0, fig[0].1);
            cr.move_to(x0, y0);
            for &(px, py) in &fig[1..] {
                let (x, y) = at(px, py);
                cr.line_to(x, y);
            }
            cr.close_path();
        }
    };

    let brightness = state.brightness.clamp(0.0, 1.0);
    let zones = state.zones.len().max(1);
    let bounds = Rect {
        x: 0.0,
        y: 0.0,
        w: zones as f64,
        h: 1.0,
    };
    let edges: Vec<f64> = (1..zones).map(|i| i as f64).collect();
    let sample_count = 12usize;
    let mut stops: Vec<(f64, Rgba, f64)> = Vec::with_capacity(sample_count + 1);
    let mut any_lit = false;
    for i in 0..=sample_count {
        let t = i as f64 / sample_count as f64;
        if let Some((base, zone_alpha)) = sample_zone_light(state, t * bounds.w, &bounds, &edges) {
            any_lit = true;
            stops.push((t, base, (brightness * zone_alpha).clamp(0.0, 1.0)));
        } else {
            stops.push((t, UNLIT_KEY, 0.0));
        }
    }

    if any_lit && brightness > 0.0 {
        let _ = cr.save();
        rounded_rect(
            cr,
            lid.x + 1.0,
            lid.y + 1.0,
            (lid.w - 2.0).max(0.0),
            (lid.h - 2.0).max(0.0),
            (TRAY_RADIUS - 1.0).max(1.0),
        );
        cr.clip();

        // Ambient radial wash centered behind emblem.
        let mid = stops[stops.len() / 2];
        let (mr, mg, mb, _) = mid.1.to_f64();
        let radial = cairo::RadialGradient::new(cx, cy, 2.0, cx, cy, scale * 2.2);
        radial.add_color_stop_rgba(0.0, mr, mg, mb, 0.22 * mid.2);
        radial.add_color_stop_rgba(1.0, mr, mg, mb, 0.0);
        let _ = cr.set_source(&radial);
        let _ = cr.paint();

        // Multi-layer glowing stroke halo hugging the chevron emblem.
        cr.set_line_join(cairo::LineJoin::Round);
        cr.set_line_cap(cairo::LineCap::Round);
        for (lw, alpha) in [(scale * 0.28, 0.08), (scale * 0.16, 0.15), (scale * 0.07, 0.26)] {
            let grad = cairo::LinearGradient::new(cx - scale, cy, cx + scale, cy);
            for &(t, color, gs) in &stops {
                let (r, g, b, _) = color.to_f64();
                grad.add_color_stop_rgba(t, r, g, b, alpha * gs);
            }
            trace(cr);
            let _ = cr.set_source(&grad);
            cr.set_line_width(lw);
            let _ = cr.stroke();
        }
        let _ = cr.restore();
    }

    trace(cr);
    let fill_grad = cairo::LinearGradient::new(cx - scale, cy, cx + scale, cy);
    for &(t, color, gs) in &stops {
        if gs > 0.005 {
            let fill = lerp(UNLIT_KEY, color, (0.25 + 0.75 * gs).clamp(0.0, 1.0));
            let (r, g, b, _) = fill.to_f64();
            fill_grad.add_color_stop_rgb(t, r, g, b);
        } else {
            let (r, g, b, _) = UNLIT_KEY_TOP.to_f64();
            fill_grad.add_color_stop_rgb(t, r, g, b);
        }
    }
    let _ = cr.set_source(&fill_grad);
    let _ = cr.fill();

    // Subtle crisp emblem edge highlight.
    trace(cr);
    cr.set_source_rgba(1.0, 1.0, 1.0, if any_lit { 0.22 * brightness } else { 0.08 });
    cr.set_line_width(0.8);
    let _ = cr.stroke();
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_layouts_parse_with_keys_and_rects() {
        for kind in [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis] {
            let std_layout = standard_layout(kind);
            let pred_layout = predator_layout(kind);
            assert!(std_layout.keys.len() > 60);
            assert!(pred_layout.keys.len() > 60);
            for k in std_layout.keys.iter().chain(&pred_layout.keys) {
                assert!(!k.code.is_empty());
                assert!(!k.rects.is_empty());
                for r in &k.rects {
                    assert!(r.w > 0.0 && r.h > 0.0);
                }
            }
        }
    }

    #[test]
    fn predator_layout_detection_and_placement_bounds() {
        let keys: HashSet<&str> = ["Numpad0", "PredatorSense", "Power", "MediaPlayPause"]
            .into_iter()
            .collect();
        assert!(use_predator_layout(&keys));
        let desktop_keys: HashSet<&str> = ["Numpad0", "PredatorSense", "Power", "MediaPlayPause", "Pause"]
            .into_iter()
            .collect();
        assert!(!use_predator_layout(&desktop_keys));

        let device_list: Vec<String> = standard_layout(KeyboardLayout::Ansi)
            .keys
            .iter()
            .map(|k| k.code.clone())
            .collect();
        let placed = compute_placed(&device_list, KeyboardLayout::Ansi, 800.0, 250.0);
        assert!(!placed.is_empty());
        for k in &placed {
            for r in &k.rects {
                assert!(r.x >= 0.0 && r.y >= 0.0);
                assert!(r.right() <= 800.5 && r.bottom() <= 250.5);
            }
        }

        let cluster = vec![
            "KeyW".to_owned(),
            "KeyA".to_owned(),
            "KeyS".to_owned(),
            "KeyD".to_owned(),
        ];
        let placed_cluster = compute_placed(&cluster, KeyboardLayout::Iso, 400.0, 200.0);
        assert_eq!(placed_cluster.len(), 4);

        // Empty device_keys (zoned keyboard) yields the full physical ANSI layout.
        let zoned = compute_placed(&[], KeyboardLayout::Ansi, 900.0, 230.0);
        assert!(zoned.len() > 80);
        assert!(zoned.iter().any(|k| k.code == "Numpad0"));
    }

    #[test]
    fn four_zone_edges_and_smooth_blending() {
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            w: 19.5,
            h: 5.85,
        };
        let edges = zone_edges(4, &bounds);
        assert_eq!(edges, vec![4.5, 9.75, 15.25]);

        let state = LightingPreviewState {
            is_static: true,
            brightness: 1.0,
            zones: vec![
                (true, RgbColor::new(255, 0, 0)),
                (true, RgbColor::new(0, 0, 255)),
                (false, RgbColor::new(0, 255, 0)),
                (true, RgbColor::new(255, 255, 0)),
            ],
            ..Default::default()
        };

        // Pure Zone 1
        assert_eq!(
            sample_zone_light(&state, 2.0, &bounds, &edges),
            Some((Rgba::rgb(255, 0, 0), 1.0))
        );
        // Midpoint between Zone 1 (red) and Zone 2 (blue)
        let mid12 = sample_zone_light(&state, 4.5, &bounds, &edges).expect("blended midpoint");
        assert!((i16::from(mid12.0.r) - 128).abs() <= 1);
        assert_eq!(mid12.0.g, 0);
        assert!((i16::from(mid12.0.b) - 128).abs() <= 1);
        assert!((mid12.1 - 1.0).abs() < 1e-6);

        // Midpoint between Zone 2 (blue, on) and Zone 3 (off) keeps pure blue hue at 50% strength.
        let mid23 = sample_zone_light(&state, 9.75, &bounds, &edges).expect("fade into off zone");
        assert_eq!(mid23.0, Rgba::rgb(0, 0, 255));
        assert!((mid23.1 - 0.5).abs() < 1e-6);

        // Pure Zone 3 (off) is unlit.
        assert_eq!(sample_zone_light(&state, 12.0, &bounds, &edges), None);

        // Pure Zone 4 (numpad)
        assert_eq!(
            sample_zone_light(&state, 17.0, &bounds, &edges),
            Some((Rgba::rgb(255, 255, 0), 1.0))
        );
    }

    #[test]
    fn three_zone_one_zone_and_zero_brightness() {
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            w: 19.5,
            h: 5.85,
        };
        let edges3 = zone_edges(3, &bounds);
        assert_eq!(edges3.len(), 2);
        assert!((edges3[0] - 6.5).abs() < 1e-6);
        assert!((edges3[1] - 13.0).abs() < 1e-6);

        let edges1 = zone_edges(1, &bounds);
        assert!(edges1.is_empty());

        let mut state = LightingPreviewState {
            is_static: true,
            brightness: 1.0,
            zones: vec![(true, RgbColor::new(255, 40, 80))],
            ..Default::default()
        };
        assert_eq!(
            sample_zone_light(&state, 1.0, &bounds, &edges1),
            Some((Rgba::rgb(255, 40, 80), 1.0))
        );
        assert_eq!(
            sample_zone_light(&state, 18.0, &bounds, &edges1),
            Some((Rgba::rgb(255, 40, 80), 1.0))
        );

        state.brightness = 0.0;
        assert_eq!(sample_zone_light(&state, 1.0, &bounds, &edges1), None);
    }
}
