//! A keyboard with a light per key, drawn from the chosen layout (C#'s `PerKeyKeyboard`): in per-key mode keys are
//! picked by clicking (Ctrl adds or removes one) or dragging across them; in the other modes it previews the colours.
//! Keys the layout has and the keyboard lacks are drawn faint; keys the keyboard has that no layout places (Power,
//! PredatorSense, media keys) get a row of their own above the others. With only a few keys (the MagForce keys) just
//! those are drawn.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;

use opensense_contract::lighting::KeyboardLayout;
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL;
use windows_reactor::{
    Border, Callback, Component, ComponentContext, ElementObservation, ElementRef, Grid, InputModifiers,
    InputSystemCursorShape, LocalSender, PointerCallback, PointerEventInfo, RoutedCallback, View, ViewContext,
};

use super::canvas::{Color, HostedSurface, Painter, Palette, TextStyle};
use super::keyboard_layouts::{self, Rect};
use super::lighting_preview::{LightLook, hue};
use crate::format::temperature_scale::lerp;
use crate::localization as l10n;

/// With no more keys than this the keyboard is a cluster, drawn on its own.
const CLUSTER_KEYS: usize = 12;

const EXTRA_ROW_HEIGHT: f64 = 0.65;
const EXTRA_ROW_GAP: f64 = 0.2;
const EXTRA_KEY_WIDTH: f64 = 1.25;

/// The keypad starts here: it is drawn only when the keyboard has a key in it.
const PAD_LEFT: f64 = 15.25;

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

/// What the user does with the keys.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyPick {
    /// A key alone, or with Ctrl (`true`) added or removed.
    Select(String, bool),
    /// A key dragged over.
    Add(String),
    /// A press beside the keys.
    Clear,
}

#[derive(Clone, PartialEq)]
pub struct PerKeyInput {
    /// The keys the keyboard has.
    pub keys: Vec<String>,
    pub layout: KeyboardLayout,
    pub per_key: bool,
    pub key_colors: BTreeMap<String, Color>,
    pub selected: BTreeSet<String>,
    pub look: LightLook,
    pub palette: Palette,
    pub on_pick: Callback<KeyPick>,
}

pub struct PerKeyKeyboard {
    state: Rc<RefCell<State>>,
    host: ElementRef<Grid>,
    _host: ElementObservation,
    handlers: Handlers,
}

struct Handlers {
    pressed: PointerCallback,
    moved: PointerCallback,
    released: PointerCallback,
    capture_lost: Callback<()>,
}

struct State {
    input: PerKeyInput,
    /// Where each key was last drawn, in the element's coordinates, for hit testing.
    hits: Vec<(String, Vec<Rect>)>,
    dragging: bool,
    hand: bool,
    surface: HostedSurface,
}

pub enum PerKeyMsg {
    /// The pointer went onto or off a key: the cursor changes.
    Cursor,
}

impl Component for PerKeyKeyboard {
    type Input = PerKeyInput;
    type Message = PerKeyMsg;

    fn create(input: &PerKeyInput, context: &ComponentContext<Self>) -> Self {
        let state = Rc::new(RefCell::new(State {
            input: input.clone(),
            hits: Vec::new(),
            dragging: false,
            hand: false,
            surface: HostedSurface::default(),
        }));
        let host = ElementRef::<Grid>::new();
        let weak = Rc::downgrade(&state);
        let reference = host.clone();
        let observation = host.observe_composition_host(move |event| {
            let Some(state) = weak.upgrade() else { return };
            let mut state = state.borrow_mut();
            if state.surface.on_event(event, &reference) {
                state.redraw();
            }
        });
        let handlers = Handlers::new(&state, context.sender());
        Self {
            state,
            host,
            _host: observation,
            handlers,
        }
    }

    fn input_changed(&mut self, input: &PerKeyInput, _: &ComponentContext<Self>) {
        let mut state = self.state.borrow_mut();
        if state.input != *input {
            state.input = input.clone();
            state.redraw();
        }
    }

    fn update(&mut self, _: PerKeyMsg, _: &ComponentContext<Self>) {}

    fn view(&self, _: &PerKeyInput, _: &mut ViewContext<Self>) -> View {
        let hand = self.state.borrow().hand;
        let handlers = &self.handlers;
        Border::new()
            // Hit-testable where nothing is drawn too.
            .background(windows_reactor::Color::argb(0, 0, 0, 0))
            .capture_pointer_on_press(true)
            .pointer_cursor(if hand {
                InputSystemCursorShape::Hand
            } else {
                InputSystemCursorShape::Arrow
            })
            .on_pointer_pressed(handlers.pressed.clone())
            .on_pointer_moved(handlers.moved.clone())
            .on_pointer_released(handlers.released.clone())
            .on_pointer_capture_lost(handlers.capture_lost.clone())
            .content(Grid::new().element_ref(&self.host))
            .into()
    }
}

impl Handlers {
    fn new(state: &Rc<RefCell<State>>, sender: LocalSender<PerKeyMsg>) -> Self {
        let pressed = {
            let weak = Rc::downgrade(state);
            RoutedCallback::new(move |info: PointerEventInfo| {
                let Some(state) = weak.upgrade() else { return false };
                let mut state = state.borrow_mut();
                if !state.input.per_key {
                    return false;
                }
                let control = info.modifiers.contains(InputModifiers::CONTROL);
                let Some(code) = state.hit(&info) else {
                    if !control {
                        state.input.on_pick.call(KeyPick::Clear);
                    }
                    return false;
                };
                state.input.on_pick.call(KeyPick::Select(code, control));
                state.dragging = info.capture_succeeded == Some(true);
                true
            })
        };
        let moved = {
            let weak = Rc::downgrade(state);
            RoutedCallback::new(move |info: PointerEventInfo| {
                let Some(state) = weak.upgrade() else { return false };
                let mut state = state.borrow_mut();
                let hit = if state.input.per_key { state.hit(&info) } else { None };
                if hit.is_some() != state.hand {
                    state.hand = hit.is_some();
                    let _ = sender.send(PerKeyMsg::Cursor);
                }
                if let Some(code) = hit
                    && state.dragging
                {
                    state.input.on_pick.call(KeyPick::Add(code));
                }
                false
            })
        };
        let released = {
            let weak = Rc::downgrade(state);
            RoutedCallback::new(move |_: PointerEventInfo| {
                if let Some(state) = weak.upgrade() {
                    state.borrow_mut().dragging = false;
                }
                false
            })
        };
        let weak = Rc::downgrade(state);
        let capture_lost = Callback::new(move |()| {
            if let Some(state) = weak.upgrade() {
                state.borrow_mut().dragging = false;
            }
        });
        Self {
            pressed: PointerCallback::Routed(pressed),
            moved: PointerCallback::Routed(moved),
            released: PointerCallback::Routed(released),
            capture_lost,
        }
    }
}

impl State {
    /// The key under the pointer; the picture stays left to right in a right-to-left window.
    fn hit(&self, info: &PointerEventInfo) -> Option<String> {
        let x = if l10n::is_right_to_left() {
            self.surface.size.0 - info.x
        } else {
            info.x
        };
        let point = (x, info.y);
        self.hits
            .iter()
            .find(|(_, rects)| rects.iter().any(|r| r.contains(point)))
            .map(|(code, _)| code.clone())
    }

    fn redraw(&mut self) {
        let State {
            input, hits, surface, ..
        } = self;
        let (width, height) = surface.size;
        *hits = layout_keys(input, width, height)
            .into_iter()
            .filter(|k| k.present)
            .map(|k| (k.code, k.rects))
            .collect();
        let input = &*input;
        surface.draw(&|painter, width, height| draw(input, painter, f64::from(width), f64::from(height)));
    }
}

/// A key as drawn: where, in the element (already inset), with its legend; `present` when the keyboard has it.
struct PlacedKey {
    code: String,
    legend: String,
    rects: Vec<Rect>,
    present: bool,
    /// Its middle across the keyboard (0..1), for the rainbow.
    along: f64,
    unit: f64,
}

fn layout_keys(input: &PerKeyInput, width: f64, height: f64) -> Vec<PlacedKey> {
    let device_keys: HashSet<&str> = input.keys.iter().map(String::as_str).collect();
    let layout = keyboard_layouts::get(input.layout);
    let mut keys: Vec<(String, String, Vec<Rect>, bool)> = if device_keys.len() <= CLUSTER_KEYS {
        layout
            .keys
            .iter()
            .filter(|k| device_keys.contains(k.code.as_str()))
            .map(|k| (k.code.clone(), k.legend.clone(), k.rects.clone(), true))
            .collect()
    } else {
        let has_pad = layout
            .keys
            .iter()
            .any(|k| k.bounds().x >= PAD_LEFT && device_keys.contains(k.code.as_str()));
        let mut keys: Vec<_> = layout
            .keys
            .iter()
            .filter(|k| has_pad || k.bounds().x < PAD_LEFT || device_keys.contains(k.code.as_str()))
            .map(|k| {
                (
                    k.code.clone(),
                    k.legend.clone(),
                    k.rects.clone(),
                    device_keys.contains(k.code.as_str()),
                )
            })
            .collect();
        let extras: Vec<&String> = input
            .keys
            .iter()
            .filter(|k| !keyboard_layouts::on_any_layout(k))
            .collect();
        for (i, extra) in extras.into_iter().enumerate() {
            let rect = Rect {
                x: i as f64 * EXTRA_KEY_WIDTH,
                y: -(EXTRA_ROW_HEIGHT + EXTRA_ROW_GAP),
                width: EXTRA_KEY_WIDTH,
                height: EXTRA_ROW_HEIGHT,
            };
            keys.push((extra.clone(), extra_legend(extra).to_owned(), vec![rect], true));
        }
        keys
    };
    if keys.is_empty() {
        return Vec::new();
    }
    let all: Vec<&Rect> = keys.iter().flat_map(|k| k.2.iter()).collect();
    let bounds = all[1..].iter().fold(*all[0], |a, r| a.union(r));
    let mut unit = (width / bounds.width).min(height / bounds.height);
    if device_keys.len() <= CLUSTER_KEYS {
        unit = unit.min(height / 3.2);
    }
    let origin_x = (width - bounds.width * unit) / 2.0 - bounds.x * unit;
    let origin_y = (height - bounds.height * unit) / 2.0 - bounds.y * unit;
    let inset = unit * 0.07;
    keys.drain(..)
        .map(|(code, legend, rects, present)| {
            let along = (rects[0].x + rects[0].width / 2.0 - bounds.x) / bounds.width;
            let rects = rects
                .iter()
                .map(|r| Rect {
                    x: origin_x + r.x * unit + inset,
                    y: origin_y + r.y * unit + inset,
                    width: (r.width * unit - inset * 2.0).max(0.0),
                    height: (r.height * unit - inset * 2.0).max(0.0),
                })
                .collect();
            PlacedKey {
                code,
                legend,
                rects,
                present,
                along,
                unit,
            }
        })
        .collect()
}

fn draw(input: &PerKeyInput, painter: &mut Painter, width: f64, height: f64) {
    let keys = layout_keys(input, width, height);
    let Some(unit) = keys.first().map(|k| k.unit) else {
        return;
    };
    let palette = &input.palette;
    let radius = (unit * 0.12) as f32;
    let style = TextStyle {
        family: "Segoe UI",
        size: (unit * 0.26).max(7.0) as f32,
        weight: DWRITE_FONT_WEIGHT_NORMAL,
        ..TextStyle::default()
    };
    let off = if palette.light {
        Color::argb(0x26, 0, 0, 0)
    } else {
        Color::argb(0x24, 0xFF, 0xFF, 0xFF)
    };
    let faint = if palette.light {
        Color::argb(0x30, 0, 0, 0)
    } else {
        Color::argb(0x30, 0xFF, 0xFF, 0xFF)
    };
    for key in &keys {
        if !key.present {
            for r in &key.rects {
                painter.stroke_rounded_rect(
                    r.x as f32,
                    r.y as f32,
                    r.width as f32,
                    r.height as f32,
                    radius,
                    faint,
                    1.0,
                );
            }
            continue;
        }
        let color = key_color(input, &key.code, key.along).unwrap_or(off);
        for r in &key.rects {
            painter.fill_rounded_rect(r.x as f32, r.y as f32, r.width as f32, r.height as f32, radius, color);
        }
        if input.per_key && input.selected.contains(&key.code) {
            let stroke = (unit * 0.06).max(2.0) as f32;
            for r in &key.rects {
                let (x, y, w, h) = (r.x as f32, r.y as f32, r.width as f32, r.height as f32);
                painter.stroke_rounded_rect(x, y, w, h, radius, palette.accent, stroke);
            }
        }
        if !key.legend.is_empty() {
            let r = key.rects[0];
            let legend = legend_color(color, palette);
            painter.text_in(
                &key.legend,
                r.x as f32,
                r.y as f32,
                r.width as f32,
                r.height as f32,
                &style,
                legend,
            );
        }
    }
}

/// A key's colour as the light will show it; `None` when it is dark.
fn key_color(input: &PerKeyInput, code: &str, along: f64) -> Option<Color> {
    let look = &input.look;
    if look.brightness <= 0.0 {
        return None;
    }
    let color = if input.per_key {
        *input.key_colors.get(code)?
    } else if look.is_static {
        match look.zones.first() {
            Some(&(true, color)) => color,
            _ => return None,
        }
    } else if !look.effect_uses_color || !look.effect_color_chosen {
        hue(along)
    } else {
        look.effect_color
    };
    Some(lerp(Color::rgb(0x20, 0x20, 0x20), color, 0.35 + 0.65 * look.brightness))
}

fn legend_color(key: Color, palette: &Palette) -> Color {
    if key.a < 0x80 {
        return palette.text_secondary();
    }
    let luminance = (0.299 * f64::from(key.r) + 0.587 * f64::from(key.g) + 0.114 * f64::from(key.b)) / 255.0;
    if luminance > 0.6 {
        Color::argb(0xD0, 0, 0, 0)
    } else {
        Color::argb(0xE0, 0xFF, 0xFF, 0xFF)
    }
}
