//! The lights on HID and USB devices: the embedded controller's lighting interface (2024+), per-key USB keyboards with
//! their MagForce keys, and Darfon lights.

use std::collections::BTreeSet;
use std::sync::Arc;

use opensense_contract::hardware::{DeviceCapabilities, RgbColor};
use opensense_contract::lighting::{
    EffectTraits, LightingBackendKind, LightingDeviceInfo, LightingDirection, LightingEffect, LightingLocation,
    LightingSettings,
};

use super::worker::LightingWorker;
use super::{LightingBackend, WorkerBackend, WorkerLight, clamp_speed, random};
use crate::error::Result;
use crate::hardware::hid::bus::{HidBus, HidDeviceInfo};
use crate::hardware::hid::darfon::{self, DarfonDevice, DarfonEffect, DarfonModel, DarfonPart};
use crate::hardware::hid::darfon_keyboard;
use crate::hardware::hid::ec_hid::Sleep;
use crate::hardware::hid::kyd100::{self, Kyd100Device, Kyd100Light, Kyd100LightInfo, Kyd100Mode, Kyd100Update};
use crate::hardware::hid::usb_keyboard::UsbKeyboardDevice;
use crate::hardware::hid::usb_keyboard_protocol::{
    self as usb, MagKeyEffect, UsbKeyboardEffect, UsbKeyboardGeneration, UsbKeyboardMaker,
};

const LEVELS: [i32; 5] = [0, 25, 50, 75, 100];

fn hex(color: &str) -> RgbColor {
    RgbColor::from_hex(Some(color))
}

/// The zones' colours, black for a zone switched off.
fn zone_colors(lighting: &LightingSettings, zones: i32) -> Vec<RgbColor> {
    (0..zones.max(0) as usize)
        .map(|i| {
            let zone = lighting.zone(i);
            if zone.on { hex(&zone.color) } else { RgbColor::BLACK }
        })
        .collect()
}

fn four_directions() -> Vec<LightingDirection> {
    vec![
        LightingDirection::Left,
        LightingDirection::Right,
        LightingDirection::Up,
        LightingDirection::Down,
    ]
}

fn usb_direction(direction: LightingDirection) -> u8 {
    match direction {
        LightingDirection::Left => usb::DIRECTION_LEFT,
        LightingDirection::Up => usb::DIRECTION_UP,
        LightingDirection::Down => usb::DIRECTION_DOWN,
        _ => usb::DIRECTION_RIGHT,
    }
}

// --- the embedded controller's lighting interface --------------------------------------------------------------------

/// A light on the embedded controller's lighting HID interface: effects for the whole light, static colours LED by LED.
pub struct Kyd100Lighting {
    device: Arc<Kyd100Device>,
    info: LightingDeviceInfo,
}

pub fn kyd100_source(light: Kyd100Light) -> String {
    format!("kyd100:{:02X}", light as u8)
}

/// The light id behind a [`LightingDeviceInfo::source`]; None for another kind of light.
pub fn kyd100_light_of(source: Option<&str>) -> Option<Kyd100Light> {
    let id = source?.strip_prefix("kyd100:")?;
    Kyd100Light::from_id(u8::from_str_radix(id, 16).ok()?)
}

pub fn kyd100_location(light: Kyd100Light) -> LightingLocation {
    match light {
        Kyd100Light::Keyboard => LightingLocation::Keyboard,
        Kyd100Light::FrontLightBar => LightingLocation::FrontLightBar,
        Kyd100Light::LeftLightBar => LightingLocation::LeftLightBar,
        Kyd100Light::RightLightBar => LightingLocation::RightLightBar,
        Kyd100Light::RearLightBar => LightingLocation::RearLightBar,
        Kyd100Light::TurboKey => LightingLocation::TurboKey,
        Kyd100Light::ModeKey => LightingLocation::ModeKey,
        Kyd100Light::Logo => LightingLocation::Logo,
        Kyd100Light::CoverLogo => LightingLocation::CoverLogo,
        Kyd100Light::BaseLogo => LightingLocation::BaseLogo,
        Kyd100Light::LightBar => LightingLocation::LightBar,
    }
}

fn kyd100_to_lighting(mode: Kyd100Mode) -> LightingEffect {
    use Kyd100Mode as M;
    match mode {
        M::Breathing => LightingEffect::Breathing,
        M::Neon => LightingEffect::Neon,
        M::FollowOperatingMode => LightingEffect::FollowOperatingMode,
        M::Wave => LightingEffect::Wave,
        M::Shifting => LightingEffect::Shifting,
        M::Zoom => LightingEffect::Zoom,
        M::Meteor => LightingEffect::Meteor,
        M::Twinkling => LightingEffect::Twinkling,
        M::Combo => LightingEffect::Combo,
        M::Ripple => LightingEffect::Ripple,
        M::Snake => LightingEffect::Snake,
        M::Disco => LightingEffect::Disco,
        M::Off | M::Static => LightingEffect::Static,
    }
}

fn kyd100_mode(effect: LightingEffect) -> Option<Kyd100Mode> {
    use Kyd100Mode as M;
    Some(match effect {
        LightingEffect::Breathing => M::Breathing,
        LightingEffect::Neon => M::Neon,
        LightingEffect::FollowOperatingMode => M::FollowOperatingMode,
        LightingEffect::Wave => M::Wave,
        LightingEffect::Shifting => M::Shifting,
        LightingEffect::Zoom => M::Zoom,
        LightingEffect::Meteor => M::Meteor,
        LightingEffect::Twinkling => M::Twinkling,
        LightingEffect::Combo => M::Combo,
        LightingEffect::Ripple => M::Ripple,
        LightingEffect::Snake => M::Snake,
        LightingEffect::Disco => M::Disco,
        _ => return None,
    })
}

pub fn describe_kyd100(light: &Kyd100LightInfo) -> LightingDeviceInfo {
    let location = kyd100_location(light.id);
    let max_speed = kyd100::max_speed(light.id);
    LightingDeviceInfo {
        zones: light.leds.clamp(1, kyd100::MAX_ZONES as i32),
        effects: kyd100::modes(light.id, light.attributes)
            .into_iter()
            .map(|mode| EffectTraits {
                min_speed: kyd100::MIN_SPEED,
                max_speed,
                directions: if kyd100::uses_direction(mode) {
                    vec![LightingDirection::Left, LightingDirection::Right]
                } else {
                    Vec::new()
                },
                ..EffectTraits::new(kyd100_to_lighting(mode), kyd100::uses_color(mode), true)
            })
            .collect(),
        brightness_levels: LEVELS.to_vec(),
        source: Some(kyd100_source(light.id)),
        ..LightingDeviceInfo::new(location.name(), location, LightingBackendKind::Kyd100)
    }
}

impl Kyd100Lighting {
    fn light(&self) -> Kyd100Light {
        kyd100_light_of(self.info.source.as_deref()).unwrap_or(Kyd100Light::Keyboard)
    }
}

impl WorkerLight for Kyd100Lighting {
    fn device(&self) -> &LightingDeviceInfo {
        &self.info
    }

    fn apply(&self, lighting: &LightingSettings) -> Result<bool> {
        let light = self.light();
        if lighting.brightness == 0 {
            let off = Kyd100Update {
                mode: Kyd100Mode::Off,
                brightness: 0,
                speed: 0,
                direction: 0,
                color: RgbColor::BLACK,
                zones: 0,
            };
            return Ok(self.device.update(light, &off));
        }
        if lighting.effect == LightingEffect::Static {
            return Ok(self
                .device
                .set_static(light, lighting.brightness, &zone_colors(lighting, self.info.zones)));
        }
        let Some(mode) = kyd100_mode(lighting.effect) else {
            return Ok(false);
        };
        let direction = if lighting.direction == LightingDirection::Left {
            kyd100::DIRECTION_LEFT
        } else {
            kyd100::DIRECTION_RIGHT
        } as i32;
        let speed = clamp_speed(&self.info, lighting.effect, lighting.speed);
        let update = if mode == Kyd100Mode::FollowOperatingMode {
            // The firmware picks the colours; Acer's software sends no brightness or colour with it.
            Kyd100Update {
                mode,
                brightness: 0,
                speed,
                direction,
                color: RgbColor::BLACK,
                zones: 0,
            }
        } else {
            Kyd100Update {
                mode,
                brightness: lighting.brightness,
                speed,
                direction: if kyd100::uses_direction(mode) { direction } else { 0 },
                color: if kyd100::uses_color(mode) {
                    hex(&lighting.effect_color)
                } else {
                    RgbColor::BLACK
                },
                zones: 0,
            }
        };
        Ok(self.device.update(light, &update))
    }
}

// --- per-key USB keyboards -------------------------------------------------------------------------------------------

/// A per-key USB keyboard: one static colour, effects, or a colour per key.
pub struct UsbKeyboardLight {
    keyboard: Arc<UsbKeyboardDevice>,
    info: LightingDeviceInfo,
}

pub const USB_KEYBOARD_SOURCE: &str = "usb-keyboard";

fn usb_to_lighting(effect: UsbKeyboardEffect) -> LightingEffect {
    use UsbKeyboardEffect as E;
    match effect {
        E::Breathing => LightingEffect::Breathing,
        E::Wave => LightingEffect::Wave,
        E::Snake => LightingEffect::Snake,
        E::Ripple => LightingEffect::Ripple,
        E::Neon => LightingEffect::Neon,
        E::Raindrop => LightingEffect::Raindrop,
        E::Lightning => LightingEffect::Lightning,
        E::FollowOperatingMode => LightingEffect::FollowOperatingMode,
        E::Fireball => LightingEffect::Fireball,
        E::Snow => LightingEffect::Snow,
        E::Heartbeat => LightingEffect::Heartbeat,
        E::Dazzling => LightingEffect::Dazzling,
        E::Matrix => LightingEffect::Matrix,
        E::Swiping => LightingEffect::Swiping,
        E::Racing => LightingEffect::Racing,
        E::Sprouting => LightingEffect::Sprouting,
        E::Disco => LightingEffect::Disco,
        E::PingPong => LightingEffect::PingPong,
        E::RowWave => LightingEffect::RowWave,
        E::LightShow => LightingEffect::LightShow,
        E::Static => LightingEffect::Static,
    }
}

fn usb_effect(effect: LightingEffect) -> Option<UsbKeyboardEffect> {
    use UsbKeyboardEffect as E;
    Some(match effect {
        LightingEffect::Breathing => E::Breathing,
        LightingEffect::Wave => E::Wave,
        LightingEffect::Snake => E::Snake,
        LightingEffect::Ripple => E::Ripple,
        LightingEffect::Neon => E::Neon,
        LightingEffect::Raindrop => E::Raindrop,
        LightingEffect::Lightning => E::Lightning,
        LightingEffect::FollowOperatingMode => E::FollowOperatingMode,
        LightingEffect::Fireball => E::Fireball,
        LightingEffect::Snow => E::Snow,
        LightingEffect::Heartbeat => E::Heartbeat,
        LightingEffect::Dazzling => E::Dazzling,
        LightingEffect::Matrix => E::Matrix,
        LightingEffect::Swiping => E::Swiping,
        LightingEffect::Racing => E::Racing,
        LightingEffect::Sprouting => E::Sprouting,
        LightingEffect::Disco => E::Disco,
        LightingEffect::PingPong => E::PingPong,
        LightingEffect::RowWave => E::RowWave,
        LightingEffect::LightShow => E::LightShow,
        _ => return None,
    })
}

pub fn describe_usb_keyboard(keyboard: &UsbKeyboardDevice) -> LightingDeviceInfo {
    let model = keyboard.model();
    let sunrex = model.maker == UsbKeyboardMaker::Sunrex;
    let legacy_darfon = model.generation == UsbKeyboardGeneration::DarfonLegacy;
    let mut effects: Vec<EffectTraits> = usb::effects(model.generation)
        .into_iter()
        .map(|effect| EffectTraits {
            min_speed: usb::MIN_SPEED,
            max_speed: usb::MAX_SPEED,
            directions: if effect == UsbKeyboardEffect::Wave {
                if legacy_darfon {
                    vec![LightingDirection::Left, LightingDirection::Right]
                } else {
                    four_directions()
                }
            } else {
                Vec::new()
            },
            random_color: sunrex && usb::takes_random_color(effect),
            ..EffectTraits::new(usb_to_lighting(effect), usb::uses_color(effect), true)
        })
        .collect();
    if keyboard.leds().is_some_and(|l| !l.is_empty()) {
        effects.insert(0, EffectTraits::new(LightingEffect::PerKey, false, false));
    }
    let keys = keyboard.leds().map_or_else(Vec::new, |leds| {
        let mut keys: Vec<(&String, &i32)> = leds.iter().collect();
        keys.sort_by_key(|(_, led)| **led);
        keys.into_iter().map(|(key, _)| key.clone()).collect()
    });
    LightingDeviceInfo {
        zones: if legacy_darfon { darfon_keyboard::ZONE_COUNT } else { 1 },
        zone_switches: legacy_darfon,
        effects,
        brightness_levels: if legacy_darfon {
            darfon_keyboard::BRIGHTNESS_LEVELS.to_vec()
        } else {
            LEVELS.to_vec()
        },
        keys,
        layout: model.layout,
        source: Some(USB_KEYBOARD_SOURCE.to_owned()),
        ..LightingDeviceInfo::new(
            LightingLocation::Keyboard.name(),
            LightingLocation::Keyboard,
            LightingBackendKind::UsbKeyboard,
        )
    }
}

impl WorkerLight for UsbKeyboardLight {
    fn device(&self) -> &LightingDeviceInfo {
        &self.info
    }

    fn apply(&self, lighting: &LightingSettings) -> Result<bool> {
        let model = *self.keyboard.model();
        if lighting.brightness == 0 {
            return Ok(self.keyboard.send(&usb::off_sequence(&model)));
        }
        if model.generation == UsbKeyboardGeneration::DarfonLegacy && lighting.effect == LightingEffect::Static {
            // Older builds saved one whole-keyboard zone. Preserve that color across all four regions.
            let zone_count = darfon_keyboard::ZONE_COUNT as usize;
            let zones: Vec<_> = (0..zone_count)
                .map(|i| lighting.zone(if lighting.zones.len() == zone_count { i } else { 0 }))
                .collect();
            let colors: Vec<RgbColor> = zones
                .iter()
                .map(|zone| if zone.on { hex(&zone.color) } else { RgbColor::BLACK })
                .collect();
            if colors.iter().all(|c| *c == colors[0]) {
                let brightness = if zones.iter().any(|zone| zone.on) {
                    lighting.brightness
                } else {
                    0
                };
                return Ok(self
                    .keyboard
                    .send(&darfon_keyboard::static_sequence(colors[0], brightness)));
            }
            let Some(leds) = darfon_keyboard::zone_colors(&colors) else {
                return Ok(false);
            };
            return Ok(self.keyboard.upload(&leds, lighting.brightness));
        }
        if lighting.effect == LightingEffect::PerKey {
            let Some(leds) = self.keyboard.leds() else {
                return Ok(false);
            };
            let colors = leds
                .iter()
                .filter_map(|(key, led)| lighting.key_color(key).map(|color| (*led, hex(color))))
                .collect();
            return Ok(self.keyboard.upload(&colors, lighting.brightness));
        }
        let (effect, color) = if lighting.effect == LightingEffect::Static {
            (Some(UsbKeyboardEffect::Static), lighting.zone(0).color)
        } else {
            (usb_effect(lighting.effect), lighting.effect_color.clone())
        };
        let Some(effect) = effect else { return Ok(false) };
        let sequence = usb::effect_sequence(
            &model,
            effect,
            clamp_speed(&self.info, lighting.effect, lighting.speed),
            lighting.brightness,
            usb_direction(lighting.direction),
            hex(&color),
            random(&self.info, lighting),
        );
        if sequence.is_empty() {
            return Ok(false);
        }
        Ok(self.keyboard.send(&sequence))
    }
}

// --- MagForce keys ---------------------------------------------------------------------------------------------------

/// The MagForce keys' own lights (W, A, S, D), through the Sunrex keyboard they sit in.
pub struct MagKeyLight {
    keyboard: Arc<UsbKeyboardDevice>,
    info: LightingDeviceInfo,
}

pub const MAG_KEY_SOURCE: &str = "magkey";

fn mag_key_to_lighting(effect: MagKeyEffect) -> LightingEffect {
    use MagKeyEffect as E;
    match effect {
        E::Breathing => LightingEffect::Breathing,
        E::Wave => LightingEffect::Wave,
        E::Snake => LightingEffect::Snake,
        E::Neon => LightingEffect::Neon,
        E::Star => LightingEffect::Star,
        E::Rainbow => LightingEffect::Rainbow,
        E::Slash => LightingEffect::Slash,
        E::Blasting => LightingEffect::Blasting,
        E::RowWave => LightingEffect::RowWave,
        E::Swiping => LightingEffect::Swiping,
        E::PerKey => LightingEffect::PerKey,
        E::Off | E::Static => LightingEffect::Static,
    }
}

fn mag_key_effect(effect: LightingEffect) -> Option<MagKeyEffect> {
    use MagKeyEffect as E;
    Some(match effect {
        LightingEffect::Breathing => E::Breathing,
        LightingEffect::Wave => E::Wave,
        LightingEffect::Snake => E::Snake,
        LightingEffect::Neon => E::Neon,
        LightingEffect::Star => E::Star,
        LightingEffect::Rainbow => E::Rainbow,
        LightingEffect::Slash => E::Slash,
        LightingEffect::Blasting => E::Blasting,
        LightingEffect::RowWave => E::RowWave,
        LightingEffect::Swiping => E::Swiping,
        _ => return None,
    })
}

/// `model_2025`: the 2025 models' effect list (PH16-73, PH18-73) rather than 2024's.
pub fn describe_mag_key(model_2025: bool) -> LightingDeviceInfo {
    let mut effects = vec![EffectTraits::new(LightingEffect::PerKey, false, false)];
    effects.extend(usb::mag_key_effects(model_2025).into_iter().map(|effect| EffectTraits {
        min_speed: usb::MIN_SPEED,
        max_speed: usb::MAX_SPEED,
        directions: if effect == MagKeyEffect::Wave {
            four_directions()
        } else {
            Vec::new()
        },
        random_color: usb::mag_key_takes_random_color(effect),
        ..EffectTraits::new(mag_key_to_lighting(effect), usb::mag_key_uses_color(effect), true)
    }));
    LightingDeviceInfo {
        zones: 1,
        effects,
        brightness_levels: LEVELS.to_vec(),
        keys: usb::MAG_KEYS.iter().map(|k| (*k).to_owned()).collect(),
        source: Some(MAG_KEY_SOURCE.to_owned()),
        ..LightingDeviceInfo::new(
            LightingLocation::MagKey.name(),
            LightingLocation::MagKey,
            LightingBackendKind::MagKey,
        )
    }
}

impl WorkerLight for MagKeyLight {
    fn device(&self) -> &LightingDeviceInfo {
        &self.info
    }

    fn apply(&self, lighting: &LightingSettings) -> Result<bool> {
        let model = *self.keyboard.model();
        let direction = usb_direction(lighting.direction);
        if lighting.brightness == 0 {
            return Ok(self.keyboard.send(&usb::mag_key_sequence(
                &model,
                MagKeyEffect::Off,
                lighting.speed,
                0,
                direction,
                RgbColor::BLACK,
                false,
            )));
        }
        if lighting.effect == LightingEffect::PerKey {
            let colors: Vec<RgbColor> = usb::MAG_KEYS
                .iter()
                .map(|k| lighting.key_color(k).map_or(RgbColor::BLACK, hex))
                .collect();
            return Ok(self.keyboard.upload_mag_keys(&colors, lighting.brightness));
        }
        let (effect, color) = if lighting.effect == LightingEffect::Static {
            (Some(MagKeyEffect::Static), lighting.zone(0).color)
        } else {
            (mag_key_effect(lighting.effect), lighting.effect_color.clone())
        };
        let Some(effect) = effect else { return Ok(false) };
        Ok(self.keyboard.send(&usb::mag_key_sequence(
            &model,
            effect,
            clamp_speed(&self.info, lighting.effect, lighting.speed),
            lighting.brightness,
            direction,
            hex(&color),
            random(&self.info, lighting),
        )))
    }
}

// --- Darfon lights ---------------------------------------------------------------------------------------------------

/// A Darfon light: the cover logo (three static colours), the light bar or the InfiniteRing (one).
pub struct DarfonLight {
    device: Arc<DarfonDevice>,
    part: DarfonPart,
    info: LightingDeviceInfo,
}

pub fn darfon_source(product_id: u16, part: DarfonPart) -> String {
    format!("darfon:{product_id:04X}:{part:?}")
}

fn darfon_to_lighting(effect: DarfonEffect) -> LightingEffect {
    use DarfonEffect as E;
    match effect {
        E::Breathing => LightingEffect::Breathing,
        E::LogoWave => LightingEffect::Wave,
        E::LogoSnake | E::Snake => LightingEffect::Snake,
        E::LogoSwiping | E::Swiping => LightingEffect::Swiping,
        E::LogoNeon => LightingEffect::Neon,
        E::Dazzling => LightingEffect::Dazzling,
        E::Ripple => LightingEffect::Ripple,
        E::RowWave => LightingEffect::RowWave,
        E::Racing => LightingEffect::Racing,
        E::Disco => LightingEffect::Disco,
        E::Static => LightingEffect::Static,
    }
}

pub fn describe_darfon(model: &DarfonModel, part: DarfonPart) -> LightingDeviceInfo {
    let location = match part {
        DarfonPart::CoverLogo => LightingLocation::CoverLogo,
        DarfonPart::LightBar => LightingLocation::LightBar,
        DarfonPart::InfiniteRing => LightingLocation::InfiniteRing,
    };
    LightingDeviceInfo {
        zones: if part == DarfonPart::CoverLogo {
            darfon::LOGO_LEDS as i32
        } else {
            1
        },
        effects: darfon::effects(part, model.model_2025)
            .into_iter()
            .map(|effect| EffectTraits {
                min_speed: darfon::MIN_SPEED,
                max_speed: darfon::MAX_SPEED,
                directions: if darfon::uses_direction(effect) {
                    vec![LightingDirection::Left, LightingDirection::Right]
                } else {
                    Vec::new()
                },
                random_color: darfon::takes_random_color(effect),
                ..EffectTraits::new(darfon_to_lighting(effect), darfon::uses_color(effect), true)
            })
            .collect(),
        brightness_levels: LEVELS.to_vec(),
        source: Some(darfon_source(model.product_id, part)),
        ..LightingDeviceInfo::new(location.name(), location, LightingBackendKind::Darfon)
    }
}

impl DarfonLight {
    fn effect(&self, effect: LightingEffect) -> Option<DarfonEffect> {
        use DarfonEffect as E;
        let logo = self.part == DarfonPart::CoverLogo;
        Some(match (logo, effect) {
            (_, LightingEffect::Breathing) => E::Breathing,
            (true, LightingEffect::Wave) => E::LogoWave,
            (true, LightingEffect::Snake) => E::LogoSnake,
            (true, LightingEffect::Swiping) => E::LogoSwiping,
            (true, LightingEffect::Neon) => E::LogoNeon,
            (false, LightingEffect::Snake) => E::Snake,
            (false, LightingEffect::Swiping) => E::Swiping,
            (false, LightingEffect::Dazzling) => E::Dazzling,
            (false, LightingEffect::Ripple) => E::Ripple,
            (false, LightingEffect::RowWave) => E::RowWave,
            (false, LightingEffect::Racing) => E::Racing,
            (false, LightingEffect::Disco) => E::Disco,
            _ => return None,
        })
    }
}

impl WorkerLight for DarfonLight {
    fn device(&self) -> &LightingDeviceInfo {
        &self.info
    }

    fn apply(&self, lighting: &LightingSettings) -> Result<bool> {
        if lighting.brightness == 0 {
            return Ok(self.device.send(&darfon::off_sequence(self.part)));
        }
        if lighting.effect == LightingEffect::Static {
            let colors = zone_colors(lighting, self.info.zones);
            return Ok(if self.part == DarfonPart::CoverLogo {
                self.device
                    .send(&darfon::logo_static_sequence(lighting.brightness, &colors))
            } else {
                let first = colors.first().copied().unwrap_or(RgbColor::BLACK);
                self.device
                    .send_steps(&darfon::bar_static_steps(self.part, lighting.brightness, first))
            });
        }
        let Some(effect) = self.effect(lighting.effect) else {
            return Ok(false);
        };
        let direction = if lighting.direction == LightingDirection::Left {
            usb::DIRECTION_LEFT
        } else {
            usb::DIRECTION_RIGHT
        };
        Ok(self.device.send(&darfon::effect_sequence(
            self.part,
            effect,
            clamp_speed(&self.info, lighting.effect, lighting.speed),
            lighting.brightness,
            direction,
            hex(&lighting.effect_color),
            random(&self.info, lighting),
        )))
    }
}

// --- the lot ---------------------------------------------------------------------------------------------------------

type Create = Box<dyn Fn(Arc<LightingWorker>, LightingDeviceInfo) -> Arc<dyn LightingBackend> + Send + Sync>;

/// The lights on HID and USB devices, opened for one engine session: the embedded controller's lighting interface
/// (2024+), a per-key USB keyboard (with its MagForce keys on the models that have them) and Darfon lights. A light
/// appears only when its device answers. Dropped when the devices come or go, and found again.
#[derive(Default)]
pub struct HidLights {
    lights: Vec<(LightingDeviceInfo, Create)>,
    pub kyd100: Option<Arc<Kyd100Device>>,
    /// The lights the lighting interface lists and describes.
    pub kyd100_lights: Vec<Kyd100LightInfo>,
    /// A USB keyboard Acer's software knows (lights and settings, or settings only).
    pub keyboard: Option<Arc<UsbKeyboardDevice>>,
    /// The keyboard answered its Windows key lock.
    pub keyboard_windows_key: bool,
    /// The keyboard answered its backlight auto-off.
    pub keyboard_auto_off: bool,
    pub darfon: Vec<Arc<DarfonDevice>>,
    /// The MagForce keys' light, which a Sunrex keyboard can have; None without one.
    pub mag_key_light: Option<LightingDeviceInfo>,
    /// The model is one Acer's software gives MagForce keys.
    pub mag_key_detected: bool,
    /// The HID interfaces that make up these lights (lower case), to tell whether an arrival or removal concerns them.
    pub paths: BTreeSet<String>,
}

/// An interface OpenSense would drive lights (or keyboard settings) through.
pub fn relevant(device: &HidDeviceInfo) -> bool {
    kyd100::matches(device)
        || usb::is_command_interface(device)
        || usb::is_lighting_interface(device)
        || darfon::matches(device)
}

/// `id`, or with a number after it when a light already has it (a second light bar: "LightBar2").
fn unique_id(lights: &[LightingDeviceInfo], id: &str) -> String {
    let mut unique = id.to_owned();
    let mut n = 2;
    while lights.iter().any(|l| l.id == unique) {
        unique = format!("{id}{n}");
        n += 1;
    }
    unique
}

impl HidLights {
    pub fn none() -> HidLights {
        HidLights::default()
    }

    /// The keyboard answered one of its settings (the Windows key, backlight auto-off), which then goes through it.
    pub fn keyboard_settings(&self) -> bool {
        self.keyboard_windows_key || self.keyboard_auto_off
    }

    /// The lights found (the MagForce keys' only when detected), ids unique among them.
    pub fn lights(&self) -> Vec<LightingDeviceInfo> {
        self.lights
            .iter()
            .map(|(light, _)| light)
            .filter(|l| l.backend != LightingBackendKind::MagKey || self.mag_key_detected)
            .cloned()
            .collect()
    }

    /// Opens them all. `model` is the laptop's model name (MagForce keys are told by it); `sleep` waits between reports
    /// (tests pass a no-op).
    pub fn open(
        bus: Arc<dyn HidBus>,
        model: Option<&str>,
        log: &mut dyn FnMut(&str),
        sleep: Option<Sleep>,
    ) -> HidLights {
        let mut found = HidLights::default();

        if let Some(kyd) = Kyd100Device::open(bus.clone(), sleep.clone()) {
            let kyd = Arc::new(kyd);
            let info = kyd.info();
            found.paths.insert(info.path.to_lowercase());
            let values: Vec<String> = info
                .feature_values
                .iter()
                .map(|v| format!("{:02X}/{:02X}:{}x{}", v.report_id, v.usage, v.bit_size, v.report_count))
                .collect();
            log(&format!("Lighting HID: {info}; values {}", values.join(" ")));
            let ids = kyd.read_light_ids();
            log(&format!(
                "Lighting HID lights: {}",
                match &ids {
                    None => "no answer".to_owned(),
                    Some(ids) => ids.iter().map(|i| format!("{i:02X}")).collect::<Vec<_>>().join(" "),
                }
            ));
            let mut lights = Vec::new();
            for id in ids.unwrap_or_default() {
                let Some(light) = Kyd100Light::from_id(id) else {
                    continue;
                };
                let info = kyd.read_info(light);
                log(&format!(
                    "Lighting HID light {id:02X}: {}",
                    match &info {
                        Some(i) => format!("{} LEDs, attributes 0x{:X}", i.leds, i.attributes),
                        None => "no answer".to_owned(),
                    }
                ));
                if let Some(info) = info {
                    lights.push(info);
                }
            }
            for light in &lights {
                let device = kyd.clone();
                found.add(
                    describe_kyd100(light),
                    Box::new(move |worker, info| {
                        Arc::new(WorkerBackend::new(
                            worker,
                            Kyd100Lighting {
                                device: device.clone(),
                                info,
                            },
                        ))
                    }),
                );
            }
            found.kyd100_lights = lights;
            found.kyd100 = Some(kyd);
        } else {
            // Nothing opened: say what Windows does list on vendor pages, to tell a missing interface from one held by
            // another program.
            let mut vendor: Vec<String> = Vec::new();
            for device in bus.enumerate().iter().filter(|d| d.usage_page >= 0xFF00) {
                let text = device.to_string();
                if !vendor.contains(&text) {
                    vendor.push(text);
                }
            }
            log(&format!(
                "Lighting HID: none opened; vendor-page interfaces: {}",
                if vendor.is_empty() {
                    "none".to_owned()
                } else {
                    vendor.join("; ")
                }
            ));
        }

        if let Some(keyboard) = UsbKeyboardDevice::open(bus.clone(), sleep.clone()) {
            let keyboard = Arc::new(keyboard);
            found.paths.insert(keyboard.info().path.to_lowercase());
            let usb_model = *keyboard.model();
            let windows_key = keyboard.read_windows_key_enabled();
            let auto_off = keyboard.read_auto_off();
            found.keyboard_windows_key = windows_key.is_some();
            found.keyboard_auto_off = auto_off.is_some();
            log(&format!(
                "USB keyboard: {}; {:?} {:?} {}; lighting interface {}; per-key table {}; Windows key {}; auto-off {}",
                keyboard.info(),
                usb_model.maker,
                usb_model.generation,
                usb_model.layout.map_or("unnamed layout", |l| l.name()),
                if keyboard.has_lighting() { "yes" } else { "no" },
                keyboard
                    .leds()
                    .map_or_else(|| "none".to_owned(), |l| format!("{} keys", l.len())),
                match windows_key {
                    Some(true) => "on",
                    Some(false) => "locked",
                    None => "no answer",
                },
                match auto_off {
                    Some(true) => "on",
                    Some(false) => "off",
                    None => "no answer",
                },
            ));
            if usb_model.lighting() && keyboard.has_lighting() {
                let device = keyboard.clone();
                found.add(
                    describe_usb_keyboard(&keyboard),
                    Box::new(move |worker, info| {
                        Arc::new(WorkerBackend::new(
                            worker,
                            UsbKeyboardLight {
                                keyboard: device.clone(),
                                info,
                            },
                        ))
                    }),
                );
                if usb_model.maker == UsbKeyboardMaker::Sunrex {
                    let year = usb::mag_key_model_2025(model);
                    found.mag_key_detected = year.is_some();
                    // Forced on for a model Acer's software doesn't name: the newest list.
                    let light = describe_mag_key(year.unwrap_or(true));
                    found.mag_key_light = Some(light.clone());
                    let device = keyboard.clone();
                    found.add(
                        light,
                        Box::new(move |worker, info| {
                            Arc::new(WorkerBackend::new(
                                worker,
                                MagKeyLight {
                                    keyboard: device.clone(),
                                    info,
                                },
                            ))
                        }),
                    );
                    log(&format!(
                        "MagForce keys: {}",
                        match year {
                            None => "not this model",
                            Some(true) => "2025 model",
                            Some(false) => "2024 model",
                        }
                    ));
                }
            }
            found.keyboard = Some(keyboard);
        }

        for device in DarfonDevice::open_all(bus, sleep) {
            let device = Arc::new(device);
            found.paths.insert(device.info().path.to_lowercase());
            let parts: Vec<String> = device.model().parts.iter().map(|p| format!("{p:?}")).collect();
            log(&format!("Darfon light: {}; {}", device.info(), parts.join(", ")));
            for part in device.model().parts.clone() {
                let shared = device.clone();
                found.add(
                    describe_darfon(device.model(), part),
                    Box::new(move |worker, info| {
                        Arc::new(WorkerBackend::new(
                            worker,
                            DarfonLight {
                                device: shared.clone(),
                                part,
                                info,
                            },
                        ))
                    }),
                );
            }
            found.darfon.push(device);
        }
        found
    }

    /// The embedded controller's capabilities with these lights: the lighting interface's keyboard (or a per-key USB
    /// keyboard) replaces the embedded controller's keyboard light (colours or brightness alone), any other light of
    /// the lighting interface its light bars and logo, as in Acer's software. A USB keyboard takes each of its settings
    /// it answers: the Windows key, and backlight auto-off unless the embedded controller's HID interface keeps that.
    /// The keyboard brightness that went out with the firmware's auto-off goes with it.
    pub fn merge(&self, ec: &DeviceCapabilities) -> DeviceCapabilities {
        let mut lights = ec.lights.clone();
        if self.kyd100_lights.iter().any(|l| l.id == Kyd100Light::Keyboard)
            || self
                .lights
                .iter()
                .any(|(l, _)| l.backend == LightingBackendKind::UsbKeyboard)
        {
            lights.retain(|l| {
                !matches!(
                    l.backend,
                    LightingBackendKind::EcKeyboard | LightingBackendKind::EcKeyboardBrightness
                )
            });
        }
        if self.kyd100_lights.iter().any(|l| l.id != Kyd100Light::Keyboard) {
            lights.retain(|l| !matches!(l.backend, LightingBackendKind::EcLightBar | LightingBackendKind::EcLogo));
        }
        for light in self.lights() {
            let id = unique_id(&lights, &light.id);
            lights.push(LightingDeviceInfo { id, ..light });
        }

        let mut keyboard = ec.keyboard.clone();
        if self.keyboard_windows_key {
            keyboard.windows_key = true;
            keyboard.usb_windows_key = true;
        }
        if self.keyboard_auto_off && !keyboard.ec_hid_backlight_timeout {
            keyboard.usb_backlight_timeout = true;
            keyboard.backlight_hotkey = None;
            // A brightness set with the auto-off function has nothing left to go through, and the USB keyboard keeps
            // its own backlight (the PH717-71's BIOS ignores that brightness anyway): every change would be refused.
            if !keyboard.wmi_backlight_brightness {
                lights.retain(|l| l.backend != LightingBackendKind::EcKeyboardBrightness);
            }
        }
        let mag_key_light = self.mag_key_light.as_ref().map(|mag| {
            let others: Vec<LightingDeviceInfo> = lights.iter().filter(|l| l.source != mag.source).cloned().collect();
            LightingDeviceInfo {
                id: unique_id(&others, &mag.id),
                ..mag.clone()
            }
        });
        DeviceCapabilities {
            lights,
            keyboard,
            mag_key_light,
            ..ec.clone()
        }
    }

    /// A backend for each light in `lights` that is one of these (found by its source).
    pub fn create_backends(
        &self,
        worker: &Arc<LightingWorker>,
        lights: &[LightingDeviceInfo],
    ) -> Vec<Arc<dyn LightingBackend>> {
        let mut backends = Vec::new();
        for light in lights {
            let Some(source) = &light.source else { continue };
            if let Some((_, create)) = self.lights.iter().find(|(l, _)| l.source.as_ref() == Some(source)) {
                backends.push(create(worker.clone(), light.clone()));
            }
        }
        backends
    }

    fn add(&mut self, light: LightingDeviceInfo, create: Create) {
        let taken: Vec<LightingDeviceInfo> = self.lights.iter().map(|(l, _)| l.clone()).collect();
        let id = unique_id(&taken, &light.id);
        self.lights.push((LightingDeviceInfo { id, ..light }, create));
    }

    /// Closes the devices (backends that still hold them get refusals from then on).
    pub fn close(&self) {
        if let Some(kyd) = &self.kyd100 {
            kyd.close();
        }
        if let Some(keyboard) = &self.keyboard {
            keyboard.close();
        }
        for device in &self.darfon {
            device.close();
        }
    }
}
