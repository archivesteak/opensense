//! A keyboard with a light per key, drawn from the chosen layout: in per-key mode keys are picked by clicking (Ctrl
//! adds or removes one) or dragging across them; in the other modes it previews the colours. Keys the layout has and
//! the keyboard lacks are drawn faint; keys the keyboard has that no layout places (Power, PredatorSense, media keys)
//! get a row of their own above the others. With only a few keys (the MagForce keys) just those are drawn.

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

/// Natural left-to-right order for keys drawn in the extra row above the keyboard.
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

/// Predator full-size per-key keyboards (Chicony 0117/0119/011A, Sunrex 666/667/668/866/867/868) place the media and
/// power keys above the keypad, PredatorSense beside NumLock and full-height inverted-T arrows instead of desktop
/// Pause/Home/PgUp keys.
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

struct LayoutCache {
    keys: Vec<String>,
    layout: KeyboardLayout,
    size_bits: (u64, u64),
    placed: Vec<PlacedKey>,
}

struct State {
    input: PerKeyInput,
    /// Cached key layout for hit testing and drawing, keyed by `(keys, layout, size)`.
    layout_cache: Option<LayoutCache>,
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
            layout_cache: None,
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
        self.layout_cache
            .as_ref()?
            .placed
            .iter()
            .filter(|k| k.present)
            .find(|k| k.rects.iter().any(|r| r.contains(point)))
            .map(|k| k.code.clone())
    }

    fn redraw(&mut self) {
        let State {
            input,
            layout_cache,
            surface,
            ..
        } = self;
        let (width, height) = surface.size;
        let size_bits = (width.to_bits(), height.to_bits());
        let cache_hit = layout_cache
            .as_ref()
            .is_some_and(|c| c.size_bits == size_bits && c.layout == input.layout && c.keys == input.keys);
        if !cache_hit {
            *layout_cache = Some(LayoutCache {
                keys: input.keys.clone(),
                layout: input.layout,
                size_bits,
                placed: layout_keys(input, width, height),
            });
        }
        let placed = layout_cache.as_ref().map_or(&[][..], |c| c.placed.as_slice());
        let input = &*input;
        surface.draw(&mut |painter, _, _| draw(input, placed, painter));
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
    let mut keys: Vec<(String, String, Vec<Rect>, bool)> = if device_keys.len() <= CLUSTER_KEYS {
        let layout = keyboard_layouts::get(input.layout);
        layout
            .keys
            .iter()
            .filter(|k| device_keys.contains(k.code.as_str()))
            .map(|k| (k.code.clone(), k.legend.clone(), k.rects.clone(), true))
            .collect()
    } else {
        let predator = use_predator_layout(&device_keys);
        let layout = if predator {
            keyboard_layouts::predator(input.layout)
        } else {
            keyboard_layouts::get(input.layout)
        };
        let has_pad = predator
            || layout
                .keys
                .iter()
                .any(|k| k.bounds().x >= PAD_LEFT && device_keys.contains(k.code.as_str()));
        // 2025/2026 Sunrex 668/868 keyboards put MyKey between F12 and PrintScreen in place of Insert.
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
                let present = device_keys.contains(code.as_str());
                (code, legend, k.rects.clone(), present)
            })
            .collect();
        let placed: HashSet<&str> = keys.iter().map(|(code, ..)| code.as_str()).collect();
        let mut extras: Vec<&String> = input
            .keys
            .iter()
            .filter(|k| !placed.contains(k.as_str()) && !keyboard_layouts::on_any_layout(k))
            .collect();
        extras.sort_by(|a, b| extra_order(a).cmp(&extra_order(b)));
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

fn draw(input: &PerKeyInput, keys: &[PlacedKey], painter: &mut Painter) {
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
    for key in keys {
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

#[cfg(test)]
mod tests {
    use opensense_contract::lighting::LightingEffect;
    use opensense_core::hardware::hid::usb_keyboard_leds;
    use opensense_core::hardware::hid::usb_keyboard_protocol::{CHICONY_VENDOR, SUNREX_VENDOR};

    use super::*;

    fn input_for(keys: Vec<String>, layout: KeyboardLayout) -> PerKeyInput {
        PerKeyInput {
            keys,
            layout,
            per_key: true,
            key_colors: BTreeMap::new(),
            selected: BTreeSet::new(),
            look: LightLook {
                zones: Vec::new(),
                is_static: false,
                effect: LightingEffect::PerKey,
                effect_uses_color: false,
                effect_color_chosen: false,
                effect_color: Color::WHITE,
                brightness: 1.0,
            },
            palette: Palette {
                light: false,
                accent: Color::WHITE,
            },
            on_pick: Callback::new(|_| {}),
        }
    }

    fn keyboard_keys(vendor: u16, product: u16) -> Vec<String> {
        let leds = usb_keyboard_leds::for_keyboard(vendor, product).unwrap();
        let mut pairs: Vec<(String, i32)> = leds.into_iter().collect();
        pairs.sort_by_key(|(_, led)| *led);
        pairs.into_iter().map(|(code, _)| code).collect()
    }

    #[test]
    fn chicony_per_key_keyboards_place_every_key_on_the_predator_layout_with_no_ghosts() {
        for (product, layout, expected) in [
            (0x0117, KeyboardLayout::Ansi, 103),
            (0x011A, KeyboardLayout::Iso, 104),
            (0x0119, KeyboardLayout::Jis, 107),
        ] {
            let placed = layout_keys(&input_for(keyboard_keys(CHICONY_VENDOR, product), layout), 950.0, 300.0);
            assert_eq!(expected, placed.len(), "{product:04X}");
            assert!(placed.iter().all(|k| k.present), "{product:04X} has faint ghost keys");
            let by_code: BTreeMap<&str, &PlacedKey> = placed.iter().map(|k| (k.code.as_str(), k)).collect();
            // Top-right media + power sit in physical left-to-right order above the keypad.
            assert!(by_code["MediaTrackPrevious"].rects[0].x < by_code["MediaPlayPause"].rects[0].x);
            assert!(by_code["MediaPlayPause"].rects[0].x < by_code["MediaTrackNext"].rects[0].x);
            assert!(by_code["MediaTrackNext"].rects[0].x < by_code["Power"].rects[0].x);
            assert_eq!("⏮", by_code["MediaTrackPrevious"].legend);
            assert_eq!("⏯", by_code["MediaPlayPause"].legend);
            assert_eq!("⏭", by_code["MediaTrackNext"].legend);
            assert_eq!("PS", by_code["PredatorSense"].legend);
            assert_eq!("⏻", by_code["Power"].legend);
            // PredatorSense sits directly below MediaTrackPrevious and left of NumLock.
            assert!((by_code["PredatorSense"].rects[0].x - by_code["MediaTrackPrevious"].rects[0].x).abs() < 1e-6);
            assert!(by_code["PredatorSense"].rects[0].x < by_code["NumLock"].rects[0].x);
            // No dead Pause/Home/PgUp/PgDn keys.
            for ghost in ["Pause", "Home", "PageUp", "PageDown"] {
                assert!(
                    !by_code.contains_key(ghost),
                    "{product:04X} unexpectedly placed {ghost}"
                );
            }
        }
    }

    #[test]
    fn sunrex_668_places_mykey_in_the_top_row_without_an_extra_row() {
        let placed = layout_keys(
            &input_for(keyboard_keys(SUNREX_VENDOR, 0x668A), KeyboardLayout::Ansi),
            950.0,
            300.0,
        );
        assert_eq!(103, placed.len());
        assert!(placed.iter().all(|k| k.present));
        let by_code: BTreeMap<&str, &PlacedKey> = placed.iter().map(|k| (k.code.as_str(), k)).collect();
        assert!(by_code["F12"].rects[0].x < by_code["MyKey"].rects[0].x);
        assert!(by_code["MyKey"].rects[0].x < by_code["PrintScreen"].rects[0].x);
        assert!(by_code["PrintScreen"].rects[0].x < by_code["Delete"].rects[0].x);
    }

    #[test]
    fn tkl_per_key_keyboard_orders_media_and_special_keys_logically_in_the_extra_row() {
        let placed = layout_keys(
            &input_for(keyboard_keys(SUNREX_VENDOR, 0x766C), KeyboardLayout::Ansi),
            950.0,
            300.0,
        );
        let min_y = placed.iter().map(|k| k.rects[0].y).fold(f64::INFINITY, f64::min);
        let mut extra_row: Vec<&PlacedKey> = placed.iter().filter(|k| (k.rects[0].y - min_y).abs() < 1e-6).collect();
        extra_row.sort_by(|a, b| a.rects[0].x.total_cmp(&b.rects[0].x));
        let codes: Vec<&str> = extra_row.iter().map(|k| k.code.as_str()).collect();
        assert_eq!(
            vec![
                "MediaTrackPrevious",
                "MediaPlayPause",
                "MediaTrackNext",
                "PredatorSense",
                "Power"
            ],
            codes
        );
    }
}
