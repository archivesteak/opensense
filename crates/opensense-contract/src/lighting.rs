//! The lights OpenSense drives and what each should show.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::wire::wire_enum;

wire_enum! {
    /// Where a light is. Built-in lights use the name as their settings id: append only.
    pub enum LightingLocation {
        Keyboard,
        LightBar,
        Logo,
        /// A rear light bar of five or more zones, with effects of its own (Predator Helios 16/18, 2024).
        InfinityMirror,
        // Lights on the lighting HID interface and USB lights (2024+).
        FrontLightBar,
        LeftLightBar,
        RightLightBar,
        RearLightBar,
        TurboKey,
        ModeKey,
        /// The logo on the lid.
        CoverLogo,
        /// The logo on the base.
        BaseLogo,
        /// The MagForce keys' own lights (W, A, S, D).
        MagKey,
        InfiniteRing,
    }
}

wire_enum! {
    /// What drives a light.
    pub enum LightingBackendKind {
        /// The keyboard backlight through the embedded controller (WMI).
        EcKeyboard,
        /// Light bars through the embedded controller (WMI).
        EcLightBar,
        /// The lid logo through the embedded controller (WMI).
        EcLogo,
        /// A light on the embedded controller's lighting HID interface (usage page FF5A).
        Kyd100,
        /// A per-key USB keyboard (Chicony, Sunrex).
        UsbKeyboard,
        /// The MagForce keys' lights, through the Sunrex keyboard.
        MagKey,
        /// A Darfon USB light: cover logo, light bar, InfiniteRing.
        Darfon,
        /// Keyboard brightness without RGB, through WMI or the brightness/timeout interface.
        EcKeyboardBrightness,
    }
}

wire_enum! {
    /// What a light's getter can establish; firmware state is not a measurement of the LEDs.
    #[derive(Default)]
    pub enum LightingReadbackKind {
        #[default]
        None,
        FirmwareState,
        Brightness,
    }
}

wire_enum! {
    /// The physical layout of a keyboard, as drawn by the per-key editor.
    pub enum KeyboardLayout {
        /// US.
        Ansi,
        /// UK and most of Europe.
        Iso,
        /// Japanese.
        Jis,
    }
}

wire_enum! {
    /// A lighting effect, whatever device shows it; each backend turns it into its own encoding. Stored by name (the
    /// first eight keep the names settings version 1 used for the keyboard): append only.
    #[derive(Default)]
    pub enum LightingEffect {
        #[default]
        Static,
        Breathing,
        Neon,
        Wave,
        Shifting,
        Zoom,
        Meteor,
        Twinkling,
        // The Infinity Mirror's.
        Snake,
        Lightning,
        Stack,
        MotionPoint,
        ZoomIn,
        // USB keyboards', the lighting HID interface's and Darfon lights'.
        Ripple,
        Raindrop,
        Fireball,
        Snow,
        Heartbeat,
        Dazzling,
        Matrix,
        Swiping,
        RowWave,
        Racing,
        Sprouting,
        Disco,
        PingPong,
        LightShow,
        /// The firmware colours the light by the operating mode.
        FollowOperatingMode,
        /// A colour per key ([`LightingSettings::key_colors`]).
        PerKey,
        Combo,
        // The MagForce keys'.
        Rainbow,
        Slash,
        Star,
        Blasting,
    }
}

wire_enum! {
    /// Which way an effect moves. Stored by name: append only.
    #[derive(Default)]
    pub enum LightingDirection {
        Left,
        #[default]
        Right,
        Up,
        Down,
    }
}

/// What an effect takes on a device.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct EffectTraits {
    pub effect: LightingEffect,
    pub color: bool,
    pub speed: bool,
    pub min_speed: i32,
    pub max_speed: i32,
    /// The directions offered; empty when the effect has none.
    pub directions: Vec<LightingDirection>,
    /// The light can pick random colours instead of the one set.
    pub random_color: bool,
}

impl Default for EffectTraits {
    fn default() -> Self {
        Self::new(LightingEffect::Static, false, true)
    }
}

impl EffectTraits {
    pub fn new(effect: LightingEffect, color: bool, speed: bool) -> Self {
        Self {
            effect,
            color,
            speed,
            min_speed: 1,
            max_speed: 9,
            directions: Vec::new(),
            random_color: false,
        }
    }

    pub fn direction(&self) -> bool {
        !self.directions.is_empty()
    }
}

/// A light OpenSense can drive, as detected.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LightingDeviceInfo {
    /// Its key in [`LightingConfig::devices`].
    pub id: String,
    pub location: LightingLocation,
    pub backend: LightingBackendKind,
    pub readback: LightingReadbackKind,
    /// Static colour zones (1: one colour for the whole light).
    pub zones: i32,
    /// Zones can be switched off one by one.
    pub zone_switches: bool,
    /// The effects besides static colours, in the order Acer's software lists them.
    pub effects: Vec<EffectTraits>,
    /// Brightness steps (0..100); the first may be 0, off.
    pub brightness_levels: Vec<i32>,
    /// The keys with a light of their own, for [`LightingEffect::PerKey`]: W3C `KeyboardEvent.code` names, plus `Fn`,
    /// `IntlHash` (the ISO # and Japanese む key, left of Enter), `PredatorSense`, `MyKey` and `Power`.
    pub keys: Vec<String>,
    /// The keyboard's layout as Acer's software knows it; `None` when it doesn't say.
    pub layout: Option<KeyboardLayout>,
    /// Where the engine finds a HID or USB light again (e.g. `kyd100:21`); `None` for the embedded controller's.
    pub source: Option<String>,
}

impl Default for LightingDeviceInfo {
    fn default() -> Self {
        Self::new("", LightingLocation::Keyboard, LightingBackendKind::EcKeyboard)
    }
}

impl LightingDeviceInfo {
    pub fn new(id: impl Into<String>, location: LightingLocation, backend: LightingBackendKind) -> Self {
        Self {
            id: id.into(),
            location,
            backend,
            readback: LightingReadbackKind::None,
            zones: 1,
            zone_switches: false,
            effects: Vec::new(),
            brightness_levels: vec![0, 25, 50, 75, 100],
            keys: Vec::new(),
            layout: None,
            source: None,
        }
    }

    pub fn traits(&self, effect: LightingEffect) -> Option<&EffectTraits> {
        self.effects.iter().find(|e| e.effect == effect)
    }

    pub fn offers(&self, effect: LightingEffect) -> bool {
        effect == LightingEffect::Static || self.traits(effect).is_some()
    }

    /// The nearest of the device's brightness steps.
    pub fn nearest_brightness(&self, value: i32) -> i32 {
        nearest_level(&self.brightness_levels, value).unwrap_or(value)
    }
}

/// The level nearest `value` (the first of two as near, as LINQ's MinBy).
fn nearest_level(levels: &[i32], value: i32) -> Option<i32> {
    levels.iter().copied().min_by_key(|l| (l - value).abs())
}

/// A zone's switch and colour.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ZoneSetting {
    pub on: bool,
    pub color: String,
}

impl ZoneSetting {
    pub fn new(on: bool, color: impl Into<String>) -> Self {
        Self {
            on,
            color: color.into(),
        }
    }
}

/// What one light (the keyboard, a light bar, a logo) should show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LightingSettings {
    pub effect: LightingEffect,
    /// 0..100, one of the device's [`LightingDeviceInfo::brightness_levels`].
    pub brightness: i32,
    pub speed: i32,
    pub direction: LightingDirection,
    /// The colour of an effect that takes one.
    pub effect_color: String,
    /// The effect picks random colours instead of `effect_color` (where it can).
    pub random_color: bool,
    /// Static colours: per zone on/off and colour.
    pub zones: Vec<ZoneSetting>,
    /// [`LightingEffect::PerKey`]'s colours by key ([`LightingDeviceInfo::keys`]); a key left out is dark.
    pub key_colors: BTreeMap<String, String>,
    /// The layout the per-key editor draws; `None` for the one Acer's software gives the keyboard.
    pub layout: Option<KeyboardLayout>,
}

impl Default for LightingSettings {
    fn default() -> Self {
        Self {
            effect: LightingEffect::Static,
            brightness: 100,
            speed: 5,
            direction: LightingDirection::Right,
            effect_color: Self::DEFAULT_COLOR.to_owned(),
            random_color: false,
            zones: vec![ZoneSetting::new(true, Self::DEFAULT_COLOR); 4],
            key_colors: BTreeMap::new(),
            layout: None,
        }
    }
}

impl LightingSettings {
    pub const DEFAULT_COLOR: &'static str = "#FF3B30";

    pub fn zone(&self, index: usize) -> ZoneSetting {
        self.zones
            .get(index)
            .cloned()
            .unwrap_or_else(|| ZoneSetting::new(true, Self::DEFAULT_COLOR))
    }

    /// A key's colour in [`LightingEffect::PerKey`]; `None` when it is dark.
    pub fn key_color(&self, key: &str) -> Option<&str> {
        self.key_colors.get(key).map(String::as_str)
    }

    /// The nearest look `device` can show ("apply to all lights"): the same effect where it has it, else static colours;
    /// the colour, brightness, speed and direction within what it takes; zone for zone when the zone counts match, else
    /// every zone in the first lit zone's colour; key colours for the keys it has.
    pub fn adapt_to(&self, device: &LightingDeviceInfo) -> LightingSettings {
        let effect = if device.offers(self.effect) {
            self.effect
        } else {
            LightingEffect::Static
        };
        let traits = device.traits(effect);
        let color = if self.effect == LightingEffect::Static {
            self.zones
                .iter()
                .find(|z| z.on)
                .map(|z| z.color.clone())
                .unwrap_or_else(|| self.effect_color.clone())
        } else {
            self.effect_color.clone()
        };
        let zones = if self.effect == LightingEffect::Static && self.zones.len() as i32 == device.zones {
            self.zones.clone()
        } else {
            vec![ZoneSetting::new(true, color.clone()); device.zones.max(0) as usize]
        };
        let direction = match traits {
            Some(t) if !t.directions.is_empty() && !t.directions.contains(&self.direction) => t.directions[0],
            _ => self.direction,
        };
        LightingSettings {
            effect,
            brightness: nearest_level(&device.brightness_levels, self.brightness).unwrap_or(self.brightness),
            speed: match traits {
                Some(t) => self.speed.max(t.min_speed).min(t.max_speed.max(t.min_speed)),
                None => self.speed,
            },
            direction,
            effect_color: color,
            random_color: self.random_color && traits.is_some_and(|t| t.random_color),
            zones,
            key_colors: self
                .key_colors
                .iter()
                .filter(|(k, _)| device.keys.contains(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            layout: if device.keys.is_empty() { None } else { self.layout },
        }
    }

    /// What a light shows before anyone set it or read it: static colours, every zone lit.
    pub fn for_device(device: &LightingDeviceInfo) -> LightingSettings {
        LightingSettings {
            brightness: device.brightness_levels.last().copied().unwrap_or(100),
            zones: vec![ZoneSetting::new(true, Self::DEFAULT_COLOR); device.zones.max(1) as usize],
            ..LightingSettings::default()
        }
    }
}

/// The lights OpenSense owns, by [`LightingDeviceInfo::id`]. A light missing here is left as the firmware has it, so a
/// first launch never overwrites what Acer's software configured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LightingConfig {
    pub devices: BTreeMap<String, LightingSettings>,
}

impl LightingConfig {
    pub fn get(&self, device: &str) -> Option<&LightingSettings> {
        self.devices.get(device)
    }

    pub fn with(&self, device: &str, settings: LightingSettings) -> LightingConfig {
        let mut devices = self.devices.clone();
        devices.insert(device.to_owned(), settings);
        LightingConfig { devices }
    }
}
