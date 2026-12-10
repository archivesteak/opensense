//! The lights on the embedded controller: the keyboard (zoned RGB, or brightness alone), the light bars and the lid logo.

use opensense_contract::hardware::{KeyboardCapabilities, KeyboardEffect, LightBar, LightBarId, RgbColor};
use opensense_contract::lighting::{
    EffectTraits, LightingBackendKind, LightingDeviceInfo, LightingDirection, LightingEffect, LightingLocation,
    LightingReadbackKind, LightingSettings, ZoneSetting,
};

use super::{EcLight, clamp_speed, nearest_brightness};
use crate::error::Result;
use crate::hardware::acer_device::AcerDevice;
use crate::hardware::keyboard_protocol::{self, KeyboardDirection};
use crate::hardware::light_bar_protocol::{self, LightBarEffect};
use crate::hardware::logo_protocol::{self, LogoBehavior};

fn hex(color: &str) -> RgbColor {
    RgbColor::from_hex(Some(color))
}

// --- keyboard ----------------------------------------------------------------------------------

/// The keyboard's settings id.
pub const KEYBOARD_ID: &str = "Keyboard";

/// The zoned RGB keyboard on the embedded controller.
pub struct EcKeyboard {
    device: LightingDeviceInfo,
    caps: KeyboardCapabilities,
}

impl EcKeyboard {
    pub fn new(caps: KeyboardCapabilities) -> Self {
        EcKeyboard {
            device: Self::describe(&caps),
            caps,
        }
    }

    /// The light as Acer's software offers it on this keyboard.
    pub fn describe(caps: &KeyboardCapabilities) -> LightingDeviceInfo {
        LightingDeviceInfo {
            readback: LightingReadbackKind::FirmwareState,
            zones: caps.zones.max(1),
            // Where the firmware has no zone switches, a zone that is off goes out black.
            zone_switches: true,
            effects: caps.effects.iter().map(|e| keyboard_traits(*e)).collect(),
            brightness_levels: keyboard_protocol::BRIGHTNESS_LEVELS.to_vec(),
            ..LightingDeviceInfo::new(KEYBOARD_ID, LightingLocation::Keyboard, LightingBackendKind::EcKeyboard)
        }
    }

    /// The `SetGamingKBBacklight` payload [`EcLight::apply`] sends for `lighting`, with the colour as chosen (before the
    /// model's correction); None for an effect a zoned keyboard doesn't have.
    pub fn backlight_payload(lighting: &LightingSettings) -> Option<[u8; 16]> {
        let (effect, speed, direction, color) = backlight(lighting)?;
        Some(keyboard_protocol::backlight_payload(
            effect,
            speed,
            lighting.brightness,
            direction,
            color,
            Default::default(),
        ))
    }

    fn set_backlight(
        &self,
        device: &AcerDevice,
        effect: KeyboardEffect,
        speed: i32,
        brightness: i32,
        direction: KeyboardDirection,
        color: RgbColor,
    ) -> Result<bool> {
        device.set_keyboard_backlight(&keyboard_protocol::backlight_payload(
            effect,
            speed,
            brightness,
            direction,
            color,
            self.caps.payload_layout,
        ))
    }

    /// NitroSense's per-model colour correction.
    fn adjust(&self, color: RgbColor) -> RgbColor {
        let scale = |channel: u8, factor: f64| (channel as f64 * factor).floor().clamp(0.0, 255.0) as u8;
        let a = &self.caps.color_adjust;
        if a.len() < 3 {
            return color;
        }
        RgbColor::new(scale(color.r, a[0]), scale(color.g, a[1]), scale(color.b, a[2]))
    }

    /// The colour that [`EcKeyboard::adjust`] turned into `color`, as near as it can be told.
    fn unadjust(&self, color: RgbColor) -> RgbColor {
        let scale = |channel: u8, factor: f64| {
            if factor > 0.0 {
                (channel as f64 / factor).round_ties_even().clamp(0.0, 255.0) as u8
            } else {
                channel
            }
        };
        let a = &self.caps.color_adjust;
        if a.len() < 3 {
            return color;
        }
        RgbColor::new(scale(color.r, a[0]), scale(color.g, a[1]), scale(color.b, a[2]))
    }
}

fn keyboard_traits(effect: KeyboardEffect) -> EffectTraits {
    EffectTraits {
        min_speed: keyboard_protocol::MIN_SPEED,
        max_speed: keyboard_protocol::MAX_SPEED,
        directions: if keyboard_protocol::uses_direction(effect) {
            vec![LightingDirection::Left, LightingDirection::Right]
        } else {
            Vec::new()
        },
        ..EffectTraits::new(
            keyboard_to_lighting(effect),
            keyboard_protocol::uses_color(effect),
            true,
        )
    }
}

fn backlight(lighting: &LightingSettings) -> Option<(KeyboardEffect, i32, KeyboardDirection, RgbColor)> {
    match lighting_to_keyboard(lighting.effect)? {
        // Static's zone colours go separately.
        KeyboardEffect::Static => Some((KeyboardEffect::Static, 0, KeyboardDirection::Right, RgbColor::BLACK)),
        effect => Some((
            effect,
            lighting
                .speed
                .clamp(keyboard_protocol::MIN_SPEED, keyboard_protocol::MAX_SPEED),
            direction_to_keyboard(lighting.direction),
            hex(&lighting.effect_color),
        )),
    }
}

fn keyboard_to_lighting(effect: KeyboardEffect) -> LightingEffect {
    // The keyboard's effects carry the names settings version 1 gave them, which LightingEffect keeps.
    LightingEffect::from_name(effect.name()).unwrap_or(LightingEffect::Static)
}

/// None for an effect the keyboard doesn't have.
fn lighting_to_keyboard(effect: LightingEffect) -> Option<KeyboardEffect> {
    KeyboardEffect::from_name(effect.name())
}

fn direction_to_keyboard(direction: LightingDirection) -> KeyboardDirection {
    if direction == LightingDirection::Left {
        KeyboardDirection::Left
    } else {
        KeyboardDirection::Right
    }
}

impl EcLight for EcKeyboard {
    fn device(&self) -> &LightingDeviceInfo {
        &self.device
    }

    fn apply(&self, device: &AcerDevice, lighting: &LightingSettings) -> Result<bool> {
        if !self.device.offers(lighting.effect) {
            return Ok(false);
        }
        let Some((effect, speed, direction, color)) = backlight(lighting) else {
            return Ok(false);
        };
        if effect != KeyboardEffect::Static {
            return self.set_backlight(
                device,
                effect,
                speed,
                lighting.brightness,
                direction,
                self.adjust(color),
            );
        }

        let zones: Vec<ZoneSetting> = (0..self.caps.zones.max(0) as usize).map(|i| lighting.zone(i)).collect();
        // Firmware that puts its default colours back over an all-black keyboard gets dark as brightness 0, its colours
        // untouched.
        if self.caps.resets_black_static_colors && zones.iter().all(|z| !z.on || hex(&z.color) == RgbColor::BLACK) {
            return self.set_backlight(device, KeyboardEffect::Static, 0, 0, direction, RgbColor::BLACK);
        }
        let mut ok = !self.caps.zone_switches
            || device.set_zones_enabled(
                &zones.iter().map(|z| z.on).collect::<Vec<_>>(),
                self.caps.led_array_length,
            )?;
        ok &= self.set_backlight(
            device,
            KeyboardEffect::Static,
            speed,
            lighting.brightness,
            direction,
            color,
        )?;
        for (i, zone) in zones.iter().enumerate() {
            if zone.on {
                ok &= device.set_zone_color(i as i32 + 1, self.adjust(hex(&zone.color)))?;
            } else if !self.caps.zone_switches {
                ok &= device.set_zone_color(i as i32 + 1, RgbColor::BLACK)?;
            }
        }
        Ok(ok)
    }

    /// The firmware's current effect, and each zone's colour and switch where the firmware answers them (else the
    /// model's default colours). A static effect whose zone switches can't be read isn't adopted: all lit would be a
    /// guess.
    fn read(&self, device: &AcerDevice) -> Result<Option<LightingSettings>> {
        let Some(record) = device.get_keyboard_backlight()?.filter(|r| r.len() >= 8) else {
            return Ok(None);
        };
        let defaults = LightingSettings::default();
        let effect = KeyboardEffect::from_number(record[0] as i64);
        let zones = self.caps.zones.max(1);
        let mut switches = None;
        if self.caps.zone_switches {
            switches = if self.caps.zone_switch_readback {
                device.get_zones_enabled(zones)?
            } else {
                None
            };
            if switches.is_none() && effect == Some(KeyboardEffect::Static) {
                return Ok(None);
            }
        }
        let zone_colors = if self.caps.default_zone_colors.is_empty() {
            vec![hex(&defaults.effect_color)]
        } else {
            self.caps.default_zone_colors.clone()
        };
        // The colour as chosen, before the model's correction; black is a colour an effect can have.
        let color = self.unadjust(RgbColor::new(record[5], record[6], record[7]));
        let mut zone_settings = Vec::with_capacity(zones as usize);
        for i in 0..zones as usize {
            let stored = device.get_zone_color(i as i32 + 1)?;
            // With switches, black counts as not set: a zone is darkened with its switch. Without, black is off.
            let on = if self.caps.zone_switches {
                switches.as_ref().and_then(|s| s.get(i).copied()).unwrap_or(true)
            } else {
                stored != Some(RgbColor::BLACK)
            };
            let shown = match stored {
                Some(zone) if zone != RgbColor::BLACK => self.unadjust(zone),
                _ => zone_colors[i.min(zone_colors.len() - 1)],
            };
            zone_settings.push(ZoneSetting::new(on, shown.to_hex()));
        }
        let speed = record[1] as i32;
        Ok(Some(LightingSettings {
            effect: effect.map(keyboard_to_lighting).unwrap_or(defaults.effect),
            brightness: nearest_brightness(&self.device, record[2] as i32),
            speed: if (keyboard_protocol::MIN_SPEED..=keyboard_protocol::MAX_SPEED).contains(&speed) {
                speed
            } else {
                defaults.speed
            },
            direction: match record[4] {
                1 => LightingDirection::Right,
                2 => LightingDirection::Left,
                _ => defaults.direction,
            },
            effect_color: if effect.is_some_and(keyboard_protocol::uses_color) || color != RgbColor::BLACK {
                color.to_hex()
            } else {
                defaults.effect_color.clone()
            },
            zones: zone_settings,
            ..defaults
        }))
    }
}

// --- keyboard brightness -----------------------------------------------------------------------

/// The keyboard's brightness, where the firmware has no effective WMI RGB control.
pub struct EcKeyboardBrightness {
    device: LightingDeviceInfo,
    caps: KeyboardCapabilities,
}

impl EcKeyboardBrightness {
    pub fn new(caps: KeyboardCapabilities) -> Self {
        EcKeyboardBrightness {
            device: Self::describe(),
            caps,
        }
    }

    pub fn describe() -> LightingDeviceInfo {
        LightingDeviceInfo {
            zones: 0,
            readback: LightingReadbackKind::Brightness,
            brightness_levels: keyboard_protocol::BRIGHTNESS_LEVELS.to_vec(),
            ..LightingDeviceInfo::new(
                KEYBOARD_ID,
                LightingLocation::Keyboard,
                LightingBackendKind::EcKeyboardBrightness,
            )
        }
    }
}

impl EcLight for EcKeyboardBrightness {
    fn device(&self) -> &LightingDeviceInfo {
        &self.device
    }

    fn apply(&self, device: &AcerDevice, lighting: &LightingSettings) -> Result<bool> {
        let brightness = nearest_brightness(&self.device, lighting.brightness);
        // Saved RGB settings can outlive a BIOS/backend change. Apply their brightness without inventing RGB support.
        if self.caps.wmi_backlight_brightness {
            return match device.get_keyboard_backlight()?.filter(|r| r.len() >= 9) {
                Some(record) => device.set_keyboard_brightness(brightness, &record),
                None => Ok(false),
            };
        }
        match device.get_backlight_timeout(&self.caps)? {
            Some((_, timeout)) => device.set_backlight_timeout(&self.caps, brightness, timeout),
            None => Ok(false),
        }
    }

    fn read(&self, device: &AcerDevice) -> Result<Option<LightingSettings>> {
        let brightness = if self.caps.wmi_backlight_brightness {
            device
                .get_keyboard_backlight()?
                .filter(|r| r.len() >= 9)
                .map(|r| r[2] as i32)
        } else {
            device
                .get_backlight_timeout(&self.caps)?
                .map(|(brightness, _)| brightness)
        };
        Ok(brightness.map(|level| LightingSettings {
            brightness: nearest_brightness(&self.device, level),
            zones: Vec::new(),
            ..LightingSettings::default()
        }))
    }
}

// --- light bars --------------------------------------------------------------------------------

/// The light bars on the embedded controller, as one light: effects and brightness reach every bar at once, so only the
/// static colours are per zone (the bars' zones one after another, front to rear). A rear bar of five or more zones
/// makes it the Infinity Mirror, with that one's effects.
pub struct EcLightBars {
    device: LightingDeviceInfo,
    bars: Vec<LightBar>,
    led_array_length: i32,
}

impl EcLightBars {
    pub fn new(bars: Vec<LightBar>, led_array_length: i32) -> Self {
        EcLightBars {
            device: Self::describe(&bars, led_array_length),
            bars,
            led_array_length,
        }
    }

    pub fn describe(bars: &[LightBar], led_array_length: i32) -> LightingDeviceInfo {
        let mirror = bars
            .iter()
            .any(|b| b.id == LightBarId::Rear && b.zones >= light_bar_protocol::INFINITY_MIRROR_ZONES);
        let location = if mirror {
            LightingLocation::InfinityMirror
        } else {
            LightingLocation::LightBar
        };
        let effects: &[LightBarEffect] = if mirror {
            &light_bar_protocol::INFINITY_MIRROR_EFFECTS
        } else {
            &light_bar_protocol::BAR_EFFECTS
        };
        LightingDeviceInfo {
            zones: bars.iter().map(|b| b.zones).sum::<i32>().max(1),
            // Before interface 2.86 Acer's software only ever sends a fixed "front zones on" value.
            zone_switches: led_array_length > 8,
            effects: effects.iter().map(|e| light_bar_traits(*e)).collect(),
            brightness_levels: vec![0, 25, 50, 75, 100],
            ..LightingDeviceInfo::new(location.name(), location, LightingBackendKind::EcLightBar)
        }
    }
}

fn light_bar_traits(effect: LightBarEffect) -> EffectTraits {
    EffectTraits {
        min_speed: light_bar_protocol::MIN_SPEED,
        max_speed: light_bar_protocol::MAX_SPEED,
        directions: if light_bar_protocol::uses_direction(effect) {
            vec![LightingDirection::Left, LightingDirection::Right]
        } else {
            Vec::new()
        },
        ..EffectTraits::new(
            light_bar_to_lighting(effect),
            light_bar_protocol::uses_color(effect),
            true,
        )
    }
}

fn light_bar_to_lighting(effect: LightBarEffect) -> LightingEffect {
    match effect {
        LightBarEffect::Breathing => LightingEffect::Breathing,
        LightBarEffect::Neon => LightingEffect::Neon,
        LightBarEffect::Wave => LightingEffect::Wave,
        LightBarEffect::Twinkling => LightingEffect::Twinkling,
        LightBarEffect::Snake => LightingEffect::Snake,
        LightBarEffect::Lightning => LightingEffect::Lightning,
        LightBarEffect::Stack => LightingEffect::Stack,
        LightBarEffect::MotionPoint => LightingEffect::MotionPoint,
        LightBarEffect::ZoomIn => LightingEffect::ZoomIn,
        LightBarEffect::Static => LightingEffect::Static,
    }
}

/// None for an effect the light bars don't have.
fn lighting_to_light_bar(effect: LightingEffect) -> Option<LightBarEffect> {
    Some(match effect {
        LightingEffect::Static => LightBarEffect::Static,
        LightingEffect::Breathing => LightBarEffect::Breathing,
        LightingEffect::Neon => LightBarEffect::Neon,
        LightingEffect::Wave => LightBarEffect::Wave,
        LightingEffect::Twinkling => LightBarEffect::Twinkling,
        LightingEffect::Snake => LightBarEffect::Snake,
        LightingEffect::Lightning => LightBarEffect::Lightning,
        LightingEffect::Stack => LightBarEffect::Stack,
        LightingEffect::MotionPoint => LightBarEffect::MotionPoint,
        LightingEffect::ZoomIn => LightBarEffect::ZoomIn,
        _ => return None,
    })
}

impl EcLight for EcLightBars {
    fn device(&self) -> &LightingDeviceInfo {
        &self.device
    }

    fn apply(&self, device: &AcerDevice, lighting: &LightingSettings) -> Result<bool> {
        if !self.device.offers(lighting.effect) {
            return Ok(false);
        }
        let Some(effect) = lighting_to_light_bar(lighting.effect) else {
            return Ok(false);
        };
        let direction = if lighting.direction == LightingDirection::Left {
            light_bar_protocol::DIRECTION_LEFT
        } else {
            light_bar_protocol::DIRECTION_RIGHT
        };
        if effect != LightBarEffect::Static {
            return device.set_light_bar_backlight(
                effect,
                clamp_speed(&self.device, lighting.effect, lighting.speed),
                lighting.brightness,
                direction,
                hex(&lighting.effect_color),
            );
        }

        // As Acer's software does it: zones on and off, the brightness, then each zone's colour.
        let switches = self.device.zone_switches;
        let mut ok = true;
        let mut first = 0usize;
        let mut zones: Vec<(LightBarId, i32, ZoneSetting)> = Vec::new();
        for bar in &self.bars {
            let settings: Vec<ZoneSetting> = (first..first + bar.zones.max(0) as usize)
                .map(|i| lighting.zone(i))
                .collect();
            ok &= device.set_light_bar_zones(
                bar.id,
                &settings.iter().map(|z| z.on || !switches).collect::<Vec<_>>(),
                self.led_array_length,
            )?;
            zones.extend(settings.into_iter().enumerate().map(|(i, z)| (bar.id, i as i32 + 1, z)));
            first += bar.zones.max(0) as usize;
        }
        ok &= device.set_light_bar_backlight(LightBarEffect::Static, 0, lighting.brightness, 0, RgbColor::BLACK)?;
        for (bar, zone, setting) in zones {
            if setting.on || !switches {
                ok &= device.set_light_bar_zone_color(bar, zone, hex(&setting.color))?;
            }
        }
        Ok(ok)
    }

    /// Nothing reads the light bars back.
    fn read(&self, _device: &AcerDevice) -> Result<Option<LightingSettings>> {
        Ok(None)
    }
}

// --- logo --------------------------------------------------------------------------------------

/// The logo's settings id.
pub const LOGO_ID: &str = "Logo";

/// The lid logo on the embedded controller: one colour, Breathing or Neon, brightness 0 is off.
pub struct EcLogo {
    device: LightingDeviceInfo,
}

impl Default for EcLogo {
    fn default() -> Self {
        EcLogo {
            device: Self::describe(),
        }
    }
}

impl EcLogo {
    pub fn describe() -> LightingDeviceInfo {
        LightingDeviceInfo {
            zones: 1,
            effects: logo_protocol::EFFECTS
                .iter()
                .map(|b| EffectTraits {
                    min_speed: logo_protocol::MIN_SPEED,
                    max_speed: logo_protocol::MAX_SPEED,
                    ..EffectTraits::new(logo_to_lighting(*b), logo_protocol::uses_color(*b), true)
                })
                .collect(),
            brightness_levels: vec![0, 25, 50, 75, 100],
            ..LightingDeviceInfo::new(LOGO_ID, LightingLocation::Logo, LightingBackendKind::EcLogo)
        }
    }
}

fn logo_to_lighting(behavior: LogoBehavior) -> LightingEffect {
    match behavior {
        LogoBehavior::Breathing => LightingEffect::Breathing,
        LogoBehavior::Neon => LightingEffect::Neon,
        LogoBehavior::Static => LightingEffect::Static,
    }
}

impl EcLight for EcLogo {
    fn device(&self) -> &LightingDeviceInfo {
        &self.device
    }

    fn apply(&self, device: &AcerDevice, lighting: &LightingSettings) -> Result<bool> {
        let speed = clamp_speed(&self.device, lighting.effect, lighting.speed);
        match lighting.effect {
            LightingEffect::Static => device.set_logo(
                LogoBehavior::Static,
                hex(&lighting.zone(0).color),
                lighting.brightness,
                speed.clamp(logo_protocol::MIN_SPEED, logo_protocol::MAX_SPEED),
            ),
            LightingEffect::Breathing => device.set_logo(
                LogoBehavior::Breathing,
                hex(&lighting.effect_color),
                lighting.brightness,
                speed,
            ),
            LightingEffect::Neon => device.set_logo(LogoBehavior::Neon, RgbColor::BLACK, lighting.brightness, speed),
            _ => Ok(false),
        }
    }

    /// Nothing reads the logo back.
    fn read(&self, _device: &AcerDevice) -> Result<Option<LightingSettings>> {
        Ok(None)
    }
}
