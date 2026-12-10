//! Bit-level encoding of keyboard lighting and keyboard/display settings.

use opensense_contract::hardware::{KeyboardEffect, KeyboardPayloadLayout, RgbColor};

use super::model_profile::AcerModelProfile;

/// Wave's and Shifting's direction byte, as NitroSense and PredatorSense name it. The controller only tells 1 from the
/// rest, so a zoned keyboard has no up or down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyboardDirection {
    Right = 1,
    Left = 2,
}

pub const MIN_SPEED: i32 = 1;
pub const MAX_SPEED: i32 = 9;

/// NitroSense offers five brightness steps; the firmware takes 0..100.
pub const BRIGHTNESS_LEVELS: [i32; 5] = [0, 25, 50, 75, 100];

/// The effects of a zoned keyboard (three or four zones), in the order Acer's software lists them.
pub const ZONED_EFFECTS: [KeyboardEffect; 7] = [
    KeyboardEffect::Breathing,
    KeyboardEffect::Neon,
    KeyboardEffect::Wave,
    KeyboardEffect::Shifting,
    KeyboardEffect::Zoom,
    KeyboardEffect::Meteor,
    KeyboardEffect::Twinkling,
];

/// The effects of an embedded controller that has no Meteor or Twinkling (AN515-45 V1.13: its effect code handles 1–5,
/// and 6 or 7 leaves the keyboard dark), as NitroSense offers them.
pub const FIVE_ZONED_EFFECTS: [KeyboardEffect; 5] = [
    KeyboardEffect::Breathing,
    KeyboardEffect::Neon,
    KeyboardEffect::Wave,
    KeyboardEffect::Shifting,
    KeyboardEffect::Zoom,
];

/// Neon and Wave are rainbow effects: the firmware draws its own colours.
pub fn uses_color(effect: KeyboardEffect) -> bool {
    !matches!(
        effect,
        KeyboardEffect::Static | KeyboardEffect::Neon | KeyboardEffect::Wave
    )
}

pub fn uses_direction(effect: KeyboardEffect) -> bool {
    matches!(effect, KeyboardEffect::Wave | KeyboardEffect::Shifting)
}

pub fn uses_speed(effect: KeyboardEffect) -> bool {
    effect != KeyboardEffect::Static
}

/// The 16-byte `SetGamingKBBacklight` payload as Acer's software for the model sends it: an 8-byte record (effect,
/// speed, brightness, flags, direction, R, G, B), then more.
/// - NitroSense repeats the record, with byte 9 set to 1, and flags Wave with `0x08` in byte 3. It has effects 0-5;
///   Meteor and Twinkling get PredatorSense's tail, without which Twinkling stays dark (AN515-57).
/// - PredatorSense sends `03 01` and zeros after the record, nothing in byte 3, and the direction with every effect but
///   static.
pub fn backlight_payload(
    effect: KeyboardEffect,
    speed: i32,
    brightness: i32,
    direction: KeyboardDirection,
    color: RgbColor,
    layout: KeyboardPayloadLayout,
) -> [u8; 16] {
    let predator = layout == KeyboardPayloadLayout::PredatorSense;
    let direction_byte = if predator {
        effect != KeyboardEffect::Static
    } else {
        uses_direction(effect)
    };
    let colored = uses_color(effect);
    let record = [
        effect as u8,
        if uses_speed(effect) {
            speed.clamp(MIN_SPEED, MAX_SPEED) as u8
        } else {
            0
        },
        brightness.clamp(0, 100) as u8,
        if effect == KeyboardEffect::Wave && !predator {
            0x08
        } else {
            0
        },
        if direction_byte { direction as u8 } else { 0 },
        if colored { color.r } else { 0 },
        if colored { color.g } else { 0 },
        if colored { color.b } else { 0 },
    ];
    let mut payload = [0u8; 16];
    payload[..8].copy_from_slice(&record);
    if predator || matches!(effect, KeyboardEffect::Meteor | KeyboardEffect::Twinkling) {
        payload[8] = 0x03;
    } else {
        payload[8..].copy_from_slice(&record);
    }
    payload[9] = 1;
    payload
}

/// NitroSense's layout on the Nitros whose own software is NitroSense ([`AcerModelProfile::keyboard_layout`]),
/// PredatorSense's on every other model, and NitroSense's when the model can't be read. What is installed on the
/// laptop plays no part.
pub fn payload_layout(model: Option<&str>) -> KeyboardPayloadLayout {
    match model {
        None => KeyboardPayloadLayout::NitroSense,
        Some(model) => AcerModelProfile::for_model(Some(model))
            .keyboard_layout
            .unwrap_or(KeyboardPayloadLayout::PredatorSense),
    }
}

/// `SetGamingRgbKb`: zone 1..4 and its colour.
pub fn zone_color_input(zone: i32, color: RgbColor) -> u64 {
    (1u64 << (zone - 1)) | ((color.r as u64) << 8) | ((color.g as u64) << 16) | ((color.b as u64) << 24)
}

/// `GetGamingRgbKb` takes the zone's bit, as the setter does.
pub fn zone_color_query(zone: i32) -> u64 {
    1u64 << (zone - 1)
}

/// The colour in a `GetGamingRgbKb` answer: R, G, B in bytes 1-3 (AN515-57: `0x552DFF00` is #FF2D55).
pub fn zone_color_value(output: u64) -> RgbColor {
    RgbColor::new((output >> 8) as u8, (output >> 16) as u8, (output >> 24) as u8)
}

/// `GetGamingLED` with the keyboard's group answers the zones' switches as the setter takes them.
pub const ZONE_ENABLE_QUERY: u64 = 0x08;

/// Which zones a [`ZONE_ENABLE_QUERY`] answer has lit: bit 40 + n for zone n + 1 (AN515-57, all four: `0xF0000000000`).
pub fn zone_enable_value(output: u64, zones: i32) -> Vec<bool> {
    (0..zones.clamp(0, 4))
        .map(|i| output & (1u64 << (40 + i)) != 0)
        .collect()
}

/// `SetGamingLED`: which zones are lit.
pub fn zone_enable_input(zones_on: &[bool]) -> u64 {
    let mut input = 0x08u64;
    for (i, &on) in zones_on.iter().take(4).enumerate() {
        if on {
            input |= 1u64 << (40 + i);
        }
    }
    input
}

/// Array form of [`zone_enable_input`] (`AcerSmbios.LedArrayLength`: 12 or 16 bytes): the integer's bytes and zeros, as
/// PredatorSense sends it. NitroSense repeated bytes 0-3 in 8-11, which on the 12-byte form are the right and rear light
/// bars' bytes.
pub fn zone_enable_array(input: u64, length: i32) -> Vec<u8> {
    let mut bytes = vec![0u8; length.max(8) as usize];
    bytes[..8].copy_from_slice(&input.to_le_bytes());
    bytes
}

// --- backlight auto-off (APGeAction, per-model hotkey function number) -----------------

pub fn backlight_timeout_query(hotkey: u8) -> u64 {
    0x01 | ((hotkey as u64) << 8) | 0x80000
}

/// The brightness goes out as the nearest of [`BRIGHTNESS_LEVELS`]: the firmware keeps four levels and off, and turns
/// any other value into 50 % (AN515-57 V1.17). Bit 3 of bytes 2–3 (the `0x80000`) is an on flag the firmware keeps apart
/// from the timeout; NitroSense always sets it too.
pub fn backlight_timeout_input(hotkey: u8, brightness_percent: i32, timeout_seconds: i32) -> u64 {
    0x02 | ((hotkey as u64) << 8)
        | 0x80000
        | ((nearest_level(brightness_percent) as u8 as u64) << 32)
        | ((timeout_seconds as u8 as u64) << 40)
}

/// The level of [`BRIGHTNESS_LEVELS`] closest to `percent` (the first of two as close).
pub fn nearest_level(percent: i32) -> i32 {
    let mut best = BRIGHTNESS_LEVELS[0];
    for level in BRIGHTNESS_LEVELS {
        if (level - percent).abs() < (best - percent).abs() {
            best = level;
        }
    }
    best
}

pub fn backlight_brightness_value(output: u64) -> i32 {
    ((output >> 32) & 0xFF) as i32
}

pub fn backlight_timeout_value(output: u64) -> i32 {
    ((output >> 40) & 0xFF) as i32
}

/// The only auto-off delay NitroSense offers.
pub const AUTO_OFF_SECONDS: i32 = 30;

// --- gaming profile settings (Windows key, LCD overdrive) ------------------------------

pub const PROFILE_QUERY: u64 = 0;

pub fn windows_key_input(enabled: bool) -> u64 {
    0x02 | ((enabled as u64) << 24)
}

pub fn windows_key_value(output: u64) -> Option<bool> {
    match (output >> 24) & 0xFF {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

pub fn lcd_overdrive_input(on: bool) -> u64 {
    0x10 | ((on as u64) << 48)
}

/// 1 = on; anything else = off.
pub fn lcd_overdrive_value(output: u64) -> bool {
    ((output >> 48) & 0xFF) == 1
}

/// Overdrive depends on the panel, not the model: the firmware answers 0 or 1 for the panels that have it and 0xFF for
/// the others (AN515-57 V1.17, which knows its panels by their EDID).
pub fn lcd_overdrive_supported(output: u64) -> bool {
    matches!((output >> 48) & 0xFF, 0 | 1)
}
