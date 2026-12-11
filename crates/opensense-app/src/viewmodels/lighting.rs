//! The laptop's lights, one at a time: static zone colours, an effect or a colour per key, plus brightness (C#'s
//! `LightingViewModel`). Nothing here talks to the engine: the app sends [`LightingViewModel::config`] once a change has
//! settled ([`APPLY_DELAY`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::{
    EffectTraits, KeyboardLayout, LightingConfig, LightingDeviceInfo, LightingDirection, LightingEffect,
    LightingLocation, LightingSettings, ZoneSetting,
};

use crate::format;
use crate::localization::{self as l10n, names};
use crate::session::Session;

pub const APPLY_DELAY: Duration = Duration::from_millis(80);

const DEFAULT_COLOR: RgbColor = RgbColor::new(0xFF, 0x3B, 0x30);

/// Quick colour picks.
pub const SWATCHES: [RgbColor; 10] = [
    RgbColor::new(0xFF, 0x3B, 0x30),
    RgbColor::new(0xFF, 0x95, 0x00),
    RgbColor::new(0xFF, 0xD6, 0x0A),
    RgbColor::new(0x34, 0xC7, 0x59),
    RgbColor::new(0x00, 0xC7, 0xBE),
    RgbColor::new(0x0A, 0x84, 0xFF),
    RgbColor::new(0x5E, 0x5C, 0xE6),
    RgbColor::new(0xBF, 0x5A, 0xF2),
    RgbColor::new(0xFF, 0x2D, 0x55),
    RgbColor::new(0xFF, 0xFF, 0xFF),
];

/// The layouts the per-key editor can draw.
pub const LAYOUTS: [KeyboardLayout; 3] = [KeyboardLayout::Ansi, KeyboardLayout::Iso, KeyboardLayout::Jis];

/// The groups the per-key card's selection buttons pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyGroup {
    Wasd,
    Arrows,
    Functions,
    Numbers,
    All,
}

impl KeyGroup {
    /// The keys of the group (those of them the keyboard has are picked).
    fn keys(self) -> Vec<String> {
        match self {
            KeyGroup::Wasd => ["KeyW", "KeyA", "KeyS", "KeyD"].map(String::from).to_vec(),
            KeyGroup::Arrows => ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"]
                .map(String::from)
                .to_vec(),
            KeyGroup::Functions => (1..=12).map(|i| format!("F{i}")).collect(),
            KeyGroup::Numbers => (0..10).map(|i| format!("Digit{i}")).collect(),
            KeyGroup::All => Vec::new(),
        }
    }
}

/// What the light shows: its static colours, an effect, or a colour per key (C#'s ModeIndex 0, 1, 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LightingMode {
    #[default]
    Static,
    Effect,
    PerKey,
}

/// A zone of a light's static colours.
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub index: usize,
    pub on: bool,
    pub color: RgbColor,
    /// The colour the zone's button shows: [`Zone::color`], once the preview shows it ([`LightingViewModel::show_zones`]).
    pub shown_color: RgbColor,
    /// The zone can be switched off on its own (the keyboard's can; a light with one colour can't).
    pub switchable: bool,
}

impl Zone {
    pub fn name(&self) -> String {
        l10n::format("Lighting_Zone", &[&(self.index + 1)])
    }

    fn setting(&self) -> ZoneSetting {
        ZoneSetting::new(self.on, self.color.to_hex())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EffectOption {
    pub traits: EffectTraits,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct LightingViewModel {
    pub devices: Vec<LightingDeviceInfo>,
    /// The lights' names, two of a kind numbered ("Light bar 2").
    pub device_names: Vec<String>,
    pub device_index: Option<usize>,
    pub mode: LightingMode,
    /// The light has effects besides static colours.
    pub has_effects: bool,
    /// The light takes a colour per key.
    pub has_per_key: bool,
    /// The light has zones of its own colour (else one colour for all of it).
    pub has_zones: bool,
    pub effects: Vec<EffectOption>,
    pub effect_index: usize,
    pub random_color: bool,
    pub speed: f64,
    /// The directions this light's effects move in.
    pub direction_values: Vec<LightingDirection>,
    pub directions: Vec<String>,
    pub direction_index: usize,
    pub effect_color: RgbColor,
    /// This light's brightness steps, in its [`LightingDeviceInfo::brightness_levels`] order.
    pub brightness_names: Vec<String>,
    pub brightness_index: usize,
    /// The "any colour" picker of "all zones": what it picks goes to every zone.
    pub all_zones_color: RgbColor,
    pub layout_index: usize,
    /// The "any colour" picker of the per-key editor: what it picks goes to the selected keys.
    pub keys_color: RgbColor,
    pub zones: Vec<Zone>,
    key_colors: BTreeMap<String, RgbColor>,
    selected_keys: BTreeSet<String>,
    /// Changes whenever anything visible in the preview changes.
    pub preview_revision: u64,
    /// The last change, and whether it still waits to be sent (C#'s apply timer running).
    generation: u64,
    pending: bool,
}

impl Default for LightingViewModel {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            device_names: Vec::new(),
            device_index: None,
            mode: LightingMode::Static,
            has_effects: false,
            has_per_key: false,
            has_zones: false,
            effects: Vec::new(),
            effect_index: 0,
            random_color: false,
            speed: 5.0,
            direction_values: Vec::new(),
            directions: Vec::new(),
            direction_index: 0,
            effect_color: DEFAULT_COLOR,
            brightness_names: Vec::new(),
            brightness_index: 0,
            all_zones_color: DEFAULT_COLOR,
            layout_index: 0,
            keys_color: DEFAULT_COLOR,
            zones: Vec::new(),
            key_colors: BTreeMap::new(),
            selected_keys: BTreeSet::new(),
            preview_revision: 0,
            generation: 0,
            pending: false,
        }
    }
}

impl LightingViewModel {
    pub fn available(&self) -> bool {
        !self.devices.is_empty()
    }

    /// More than one light, so the page shows a way to switch between them.
    pub fn has_several_devices(&self) -> bool {
        self.devices.len() > 1
    }

    pub fn device(&self) -> Option<&LightingDeviceInfo> {
        self.device_index.and_then(|i| self.devices.get(i))
    }

    /// A light per key (a per-key keyboard, the MagForce keys): its preview is the per-key editor.
    pub fn has_keys(&self) -> bool {
        self.device().is_some_and(|d| !d.keys.is_empty())
    }

    /// A keyboard lit by zones.
    pub fn is_keyboard(&self) -> bool {
        self.device()
            .is_some_and(|d| d.location == LightingLocation::Keyboard && d.zones > 0)
            && !self.has_keys()
    }

    pub fn is_light_bar(&self) -> bool {
        use LightingLocation as L;
        self.device().is_some_and(|d| {
            matches!(
                d.location,
                L::LightBar
                    | L::InfinityMirror
                    | L::FrontLightBar
                    | L::LeftLightBar
                    | L::RightLightBar
                    | L::RearLightBar
                    | L::InfiniteRing
            )
        })
    }

    pub fn is_logo(&self) -> bool {
        use LightingLocation as L;
        self.device().is_some_and(|d| {
            matches!(
                d.location,
                L::Logo | L::CoverLogo | L::BaseLogo | L::TurboKey | L::ModeKey
            )
        })
    }

    pub fn is_static(&self) -> bool {
        self.mode == LightingMode::Static && self.device().is_some_and(|d| d.zones > 0)
    }

    pub fn is_effect(&self) -> bool {
        self.mode == LightingMode::Effect
    }

    pub fn is_per_key(&self) -> bool {
        self.mode == LightingMode::PerKey
    }

    /// There is more than static colours to choose from.
    pub fn has_modes(&self) -> bool {
        self.has_effects || self.has_per_key
    }

    pub fn is_single_color(&self) -> bool {
        !self.has_zones && self.device().is_some_and(|d| d.zones > 0)
    }

    fn selected_effect(&self) -> Option<&EffectOption> {
        self.effects.get(self.effect_index).or(self.effects.first())
    }

    pub fn effect(&self) -> LightingEffect {
        self.selected_effect()
            .map_or(LightingEffect::Breathing, |e| e.traits.effect)
    }

    pub fn effect_description(&self) -> &str {
        self.selected_effect().map_or("", |e| e.description.as_str())
    }

    pub fn effect_uses_color(&self) -> bool {
        self.selected_effect().is_some_and(|e| e.traits.color)
    }

    /// The effect can pick random colours instead of the one chosen.
    pub fn effect_takes_random_color(&self) -> bool {
        self.selected_effect().is_some_and(|e| e.traits.random_color)
    }

    /// The effect shows the colour chosen (not random ones).
    pub fn effect_color_chosen(&self) -> bool {
        !(self.random_color && self.effect_takes_random_color())
    }

    pub fn effect_uses_direction(&self) -> bool {
        self.selected_effect().is_some_and(|e| e.traits.direction())
    }

    pub fn effect_uses_speed(&self) -> bool {
        self.selected_effect().is_some_and(|e| e.traits.speed)
    }

    pub fn speed_minimum(&self) -> f64 {
        self.selected_effect().map_or(1.0, |e| f64::from(e.traits.min_speed))
    }

    pub fn speed_maximum(&self) -> f64 {
        self.selected_effect().map_or(9.0, |e| f64::from(e.traits.max_speed))
    }

    /// 0..1, for the previews.
    pub fn brightness_fraction(&self) -> f64 {
        match self.device() {
            Some(d) if !d.brightness_levels.is_empty() => {
                let levels = &d.brightness_levels;
                f64::from(levels[self.brightness_index.min(levels.len() - 1)]) / 100.0
            }
            _ => 1.0,
        }
    }

    pub fn layout(&self) -> KeyboardLayout {
        LAYOUTS[self.layout_index.min(LAYOUTS.len() - 1)]
    }

    /// The per-key editor lets the layout be chosen (a keyboard with the MagForce keys alone has none to choose).
    pub fn layout_choice(&self) -> bool {
        self.device().is_some_and(|d| d.keys.len() > 4)
    }

    /// Keys are selected (else the colour buttons colour every key).
    pub fn has_selection(&self) -> bool {
        !self.selected_keys.is_empty()
    }

    /// A key's colour in the per-key editor; `None` when it is dark.
    pub fn key_color(&self, key: &str) -> Option<RgbColor> {
        self.key_colors.get(key).copied()
    }

    pub fn is_key_selected(&self, key: &str) -> bool {
        self.selected_keys.contains(key)
    }

    // ----- Loading -----

    /// Called once the device session is ready, and whenever it changes. A change still waiting to be sent is dropped.
    pub fn attach(&mut self, session: &Session) {
        let shown = self.device().map(|d| d.id.clone());
        self.pending = false;
        self.generation += 1;
        let lights = &session.capabilities().lights;
        self.devices = lights.clone();
        self.device_names = lights.iter().map(|light| device_name(light, lights)).collect();
        let index = self.devices.iter().position(|d| Some(&d.id) == shown.as_ref());
        self.device_index = index.or(if self.devices.is_empty() { None } else { Some(0) });
        self.load(session);
    }

    /// Shows the selected light's settings: the user's, else what it showed at start, else plain colours.
    fn load(&mut self, session: &Session) {
        let Some(device) = self.device().cloned() else {
            self.effects.clear();
            self.zones.clear();
            return;
        };
        let lighting = session
            .settings()
            .lighting
            .get(&device.id)
            .or_else(|| session.initial_lighting().and_then(|initial| initial.get(&device.id)))
            .cloned()
            .unwrap_or_else(|| LightingSettings::for_device(&device));

        let effects: Vec<&EffectTraits> = device
            .effects
            .iter()
            .filter(|e| e.effect != LightingEffect::PerKey)
            .collect();
        self.has_effects = !effects.is_empty();
        self.has_per_key = device.offers(LightingEffect::PerKey);
        self.has_zones = device.zones > 1 || device.zone_switches;
        self.brightness_names = device
            .brightness_levels
            .iter()
            .map(|&l| {
                if l == 0 {
                    l10n::get("Brightness_Off").to_owned()
                } else {
                    format::percent(Some(f64::from(l)))
                }
            })
            .collect();
        let level = device.nearest_brightness(lighting.brightness);
        self.brightness_index = device.brightness_levels.iter().position(|&l| l == level).unwrap_or(0);

        let mut directions: Vec<LightingDirection> =
            effects.iter().flat_map(|e| e.directions.iter().copied()).collect();
        directions.sort();
        directions.dedup();
        self.directions = directions.iter().map(|&d| names::direction(d).to_owned()).collect();
        self.direction_values = directions;
        self.effects = effects
            .iter()
            .map(|&t| EffectOption {
                traits: t.clone(),
                name: names::effect(t.effect),
                description: names::effect_description(t, device.backend).to_owned(),
            })
            .collect();
        self.mode = match lighting.effect {
            LightingEffect::PerKey if self.has_per_key => LightingMode::PerKey,
            LightingEffect::Static => LightingMode::Static,
            _ if self.has_effects => LightingMode::Effect,
            _ => LightingMode::Static,
        };
        self.effect_index = self
            .effects
            .iter()
            .position(|e| e.traits.effect == lighting.effect)
            .unwrap_or(0);
        let (low, high) = (self.speed_minimum(), self.speed_maximum());
        self.speed = f64::from(lighting.speed).max(low).min(high.max(low));
        self.direction_index = self
            .direction_values
            .iter()
            .position(|&d| d == lighting.direction)
            .unwrap_or(0);
        self.effect_color = RgbColor::from_hex(Some(&lighting.effect_color));
        self.random_color = lighting.random_color;

        self.key_colors = lighting
            .key_colors
            .iter()
            .map(|(key, color)| (key.clone(), RgbColor::from_hex(Some(color))))
            .collect();
        self.selected_keys.clear();
        let layout = lighting.layout.or(device.layout).unwrap_or(KeyboardLayout::Ansi);
        self.layout_index = LAYOUTS.iter().position(|&l| l == layout).unwrap_or(0);

        self.zones = (0..device.zones.max(0) as usize)
            .map(|i| {
                let setting = lighting.zone(i);
                let color = RgbColor::from_hex(Some(&setting.color));
                Zone {
                    index: i,
                    on: setting.on || !device.zone_switches,
                    color,
                    shown_color: color,
                    switchable: device.zone_switches,
                }
            })
            .collect();
        if let Some(zone) = self.zones.first() {
            self.all_zones_color = zone.color;
        }
        self.preview_revision += 1;
    }

    // ----- What the user changes; each returns the change to send later -----

    /// Shows another light. What the light shown so far was set to goes out first, if it still waited.
    pub fn select_device(&mut self, index: usize, session: &Session) -> Option<LightingConfig> {
        if Some(index) == self.device_index || index >= self.devices.len() {
            return None;
        }
        let waiting = if self.pending {
            self.config(self.generation, session)
        } else {
            None
        };
        self.device_index = Some(index);
        self.load(session);
        waiting
    }

    pub fn set_mode(&mut self, mode: LightingMode) -> Option<u64> {
        if mode == self.mode {
            return None;
        }
        self.mode = mode;
        // The first time per key: every key in the static colour, rather than all dark.
        if mode == LightingMode::PerKey
            && self.key_colors.is_empty()
            && let Some(device) = self.device()
        {
            let color = self.zones.iter().find(|z| z.on).map_or(self.effect_color, |z| z.color);
            let keys = device.keys.clone();
            for key in keys {
                self.key_colors.insert(key, color);
            }
        }
        self.changed()
    }

    pub fn set_effect(&mut self, index: usize) -> Option<u64> {
        if index == self.effect_index || index >= self.effects.len() {
            return None;
        }
        self.effect_index = index;
        self.changed()
    }

    pub fn set_random_color(&mut self, on: bool) -> Option<u64> {
        if on == self.random_color {
            return None;
        }
        self.random_color = on;
        self.changed()
    }

    pub fn set_layout(&mut self, index: usize) -> Option<u64> {
        if index == self.layout_index || index >= LAYOUTS.len() {
            return None;
        }
        self.layout_index = index;
        self.changed()
    }

    /// The per-key picker's colour: it goes to the selected keys at once.
    pub fn set_keys_color(&mut self, color: RgbColor) -> Option<u64> {
        if color == self.keys_color {
            return None;
        }
        self.keys_color = color;
        self.paint_keys(color)
    }

    pub fn set_speed(&mut self, speed: f64) -> Option<u64> {
        if speed == self.speed {
            return None;
        }
        self.speed = speed;
        self.changed()
    }

    pub fn set_direction(&mut self, index: usize) -> Option<u64> {
        if index == self.direction_index || index >= self.direction_values.len() {
            return None;
        }
        self.direction_index = index;
        self.changed()
    }

    pub fn set_effect_color(&mut self, color: RgbColor) -> Option<u64> {
        if color == self.effect_color {
            return None;
        }
        self.effect_color = color;
        self.changed()
    }

    pub fn set_brightness(&mut self, index: usize) -> Option<u64> {
        if index == self.brightness_index || index >= self.brightness_names.len() {
            return None;
        }
        self.brightness_index = index;
        self.changed()
    }

    /// The "all zones" picker's colour: it goes to every zone that is on.
    pub fn set_all_zones_color(&mut self, color: RgbColor) -> Option<u64> {
        if color == self.all_zones_color {
            return None;
        }
        self.all_zones_color = color;
        self.set_all_zones(color)
    }

    /// Colours the zones that are on; zones turned off stay off.
    pub fn set_all_zones(&mut self, color: RgbColor) -> Option<u64> {
        let mut changed = false;
        for zone in self.zones.iter_mut().filter(|z| z.on) {
            changed |= zone.color != color;
            zone.color = color;
        }
        if changed { self.changed() } else { None }
    }

    pub fn set_zone_on(&mut self, index: usize, on: bool) -> Option<u64> {
        let zone = self.zones.get_mut(index)?;
        if zone.on == on {
            return None;
        }
        zone.on = on;
        self.changed()
    }

    pub fn set_zone_color(&mut self, index: usize, color: RgbColor) -> Option<u64> {
        let zone = self.zones.get_mut(index)?;
        if zone.color == color {
            return None;
        }
        zone.color = color;
        self.changed()
    }

    /// Gives the selected keys (every key, when none is selected) `color`.
    pub fn paint_keys(&mut self, color: RgbColor) -> Option<u64> {
        for key in self.keys_to_change() {
            self.key_colors.insert(key, color);
        }
        self.changed()
    }

    /// Darkens the selected keys (every key, when none is selected).
    pub fn turn_off_keys(&mut self) -> Option<u64> {
        for key in self.keys_to_change() {
            self.key_colors.remove(&key);
        }
        self.changed()
    }

    fn keys_to_change(&self) -> Vec<String> {
        if self.selected_keys.is_empty() {
            self.device().map(|d| d.keys.clone()).unwrap_or_default()
        } else {
            self.selected_keys.iter().cloned().collect()
        }
    }

    /// Selects `key` alone, or with `toggle` adds or removes it.
    pub fn select_key(&mut self, key: &str, toggle: bool) {
        if !toggle {
            self.selected_keys.clear();
        }
        if !toggle || !self.selected_keys.remove(key) {
            self.selected_keys.insert(key.to_owned());
        }
        self.preview_revision += 1;
    }

    /// Adds a key dragged over to the selection.
    pub fn add_key_to_selection(&mut self, key: &str) {
        if self.selected_keys.insert(key.to_owned()) {
            self.preview_revision += 1;
        }
    }

    /// Selects a group of keys.
    pub fn select_keys(&mut self, group: KeyGroup) {
        let Some(device) = self.device() else { return };
        let keys: Vec<String> = if group == KeyGroup::All {
            device.keys.clone()
        } else {
            group.keys().into_iter().filter(|k| device.keys.contains(k)).collect()
        };
        self.selected_keys = keys.into_iter().collect();
        self.preview_revision += 1;
    }

    pub fn clear_key_selection(&mut self) {
        self.selected_keys.clear();
        self.preview_revision += 1;
    }

    /// The zones' buttons take up their colours: the keyboard's preview asks for this when it shows a change, which it
    /// does as late as the keyboard does, so the buttons don't change before the preview.
    pub fn show_zones(&mut self) {
        for zone in &mut self.zones {
            zone.shown_color = zone.color;
        }
    }

    fn changed(&mut self) -> Option<u64> {
        self.preview_revision += 1;
        self.generation += 1;
        self.pending = true;
        Some(self.generation)
    }

    // ----- What goes to the engine -----

    /// The lighting to send for change `generation`; `None` when a later change will send its own.
    pub fn config(&mut self, generation: u64, session: &Session) -> Option<LightingConfig> {
        if generation != self.generation || !self.pending {
            return None;
        }
        self.pending = false;
        let device = self.device()?;
        Some(session.settings().lighting.with(&device.id, self.current()?))
    }

    /// Gives every other light the nearest look it can show to this one's.
    pub fn apply_to_all(&mut self, session: &Session) -> Option<LightingConfig> {
        let device = self.device()?.clone();
        let current = self.current()?;
        self.pending = false;
        self.generation += 1;
        let mut config = session.settings().lighting.with(&device.id, current.clone());
        for other in self.devices.iter().filter(|d| d.id != device.id) {
            config = config.with(&other.id, current.adapt_to(other));
        }
        Some(config)
    }

    /// What the light is being set to, as it goes to the service (for the previews too); `None` without a light.
    pub fn current(&self) -> Option<LightingSettings> {
        let device = self.device()?;
        let levels = &device.brightness_levels;
        Some(LightingSettings {
            effect: if self.is_per_key() && self.has_per_key {
                LightingEffect::PerKey
            } else if self.is_static() || !self.has_effects {
                LightingEffect::Static
            } else {
                self.effect()
            },
            brightness: if levels.is_empty() {
                100
            } else {
                levels[self.brightness_index.min(levels.len() - 1)]
            },
            speed: self.speed.round_ties_even() as i32,
            direction: if self.direction_values.is_empty() {
                LightingDirection::Right
            } else {
                self.direction_values[self.direction_index.min(self.direction_values.len() - 1)]
            },
            effect_color: self.effect_color.to_hex(),
            random_color: self.random_color,
            zones: self.zones.iter().map(Zone::setting).collect(),
            key_colors: self
                .key_colors
                .iter()
                .map(|(key, color)| (key.clone(), color.to_hex()))
                .collect(),
            // Kept only when it differs from the layout Acer's software gives the keyboard.
            layout: (self.has_keys() && self.layout() != device.layout.unwrap_or(KeyboardLayout::Ansi))
                .then(|| self.layout()),
        })
    }
}

/// A light's name; two of the same kind are numbered ("Light bar 2").
fn device_name(light: &LightingDeviceInfo, all: &[LightingDeviceInfo]) -> String {
    let same: Vec<&LightingDeviceInfo> = all.iter().filter(|l| l.location == light.location).collect();
    if same.len() > 1 {
        let number = same.iter().position(|l| *l == light).map_or(0, |i| i + 1);
        l10n::format("Lighting_NumberedLight", &[&names::light(light.location), &number])
    } else {
        names::light(light.location).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opensense_contract::hardware::DeviceCapabilities;
    use opensense_contract::ipc::EngineSnapshot;
    use opensense_contract::lighting::{KeyboardLayout, LightingDirection, LightingEffect};
    use opensense_core::hardware::hid::bus::{HidBus, HidChanged, HidDevice, HidDeviceInfo};
    use opensense_core::hardware::hid::darfon_keyboard;
    use opensense_core::hardware::hid::usb_keyboard_protocol as usb;
    use opensense_core::lighting::hid::HidLights;

    use super::*;
    use crate::session::Session;

    struct DummyHid(HidDeviceInfo);

    impl HidDevice for DummyHid {
        fn info(&self) -> &HidDeviceInfo {
            &self.0
        }
        fn get_feature(&mut self, _: &mut [u8]) -> bool {
            false
        }
        fn set_feature(&mut self, _: &[u8]) -> bool {
            true
        }
        fn write(&mut self, _: &[u8]) -> bool {
            true
        }
    }

    struct SingleBus(HidDeviceInfo);

    impl HidBus for SingleBus {
        fn enumerate(&self) -> Vec<HidDeviceInfo> {
            vec![self.0.clone()]
        }
        fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
            (device == &self.0).then(|| Box::new(DummyHid(self.0.clone())) as Box<dyn HidDevice>)
        }
        fn watch(&self, _: Option<HidChanged>) {}
    }

    #[test]
    fn darfon_9a1b_exposes_four_switchable_zones_iso_layout_and_six_effects_in_ui() {
        let info = HidDeviceInfo::new(
            "darfon-9a1b-ff01",
            usb::DARFON_VENDOR,
            darfon_keyboard::ISO_PRODUCT_ID,
            0x3318,
            darfon_keyboard::USAGE_PAGE,
            darfon_keyboard::USAGE,
            65,
            65,
            usb::COMMAND_LENGTH as i32,
        );
        let hid = HidLights::open(
            Arc::new(SingleBus(info)),
            Some("Predator PH717-71"),
            &mut |_| {},
            Some(Arc::new(|_| {})),
        );
        let caps = hid.merge(&DeviceCapabilities::none());
        let mut session = Session::new(Arc::new(|_| {}));
        session.set_snapshot_for_test(EngineSnapshot {
            capabilities: caps,
            ..Default::default()
        });

        let mut vm = LightingViewModel::default();
        vm.attach(&session);

        assert!(vm.available());
        assert!(vm.is_keyboard());
        assert!(!vm.has_keys());
        assert!(vm.has_zones);
        assert!(vm.has_effects);
        assert!(!vm.has_per_key);
        assert_eq!(KeyboardLayout::Iso, vm.layout());
        assert_eq!(4, vm.zones.len());
        assert!(vm.zones.iter().all(|z| z.switchable));
        assert_eq!(11, vm.brightness_names.len());
        assert_eq!(
            vec![LightingDirection::Left, LightingDirection::Right],
            vm.direction_values
        );
        assert_eq!(
            vec![
                LightingEffect::Breathing,
                LightingEffect::Wave,
                LightingEffect::Neon,
                LightingEffect::Snake,
                LightingEffect::Ripple,
                LightingEffect::Raindrop,
            ],
            vm.effects.iter().map(|e| e.traits.effect).collect::<Vec<_>>()
        );
    }
}
