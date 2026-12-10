//! Light bars on the embedded controller (SMBIOS record 0x17 = 1), as PredatorSense drives them. Layout from
//! `GetGamingLED(0x10)`; each bar's zones switch on and off with `SetGamingLED` and take their colours from
//! `SetGamingRgbKb`, one bar at a time; effects and brightness go to every bar at once through `SetGamingKBBacklight`
//! (device byte 2), which has no bar id.

use opensense_contract::hardware::{LightBar, LightBarId, RgbColor};

/// Effects of the light bars as `SetGamingKBBacklight` numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LightBarEffect {
    Static = 0,
    Breathing = 1,
    Neon = 2,
    Wave = 3,
    Twinkling = 7,
    /// The rainbow snake (Acer's software sends it for "Snake").
    Snake = 9,
    Lightning = 10,
    Stack = 11,
    MotionPoint = 12,
    ZoomIn = 13,
}

pub const LAYOUT_QUERY: u64 = 0x10;

/// Group byte of the on/off command (the keyboard's is 0x08).
pub const ON_OFF_GROUP: u8 = 0x10;

/// Byte 9 of `SetGamingKBBacklight`: 1 keyboard, 2 light bars, 3 both.
pub const BACKLIGHT_DEVICE: u8 = 0x02;

pub const MIN_SPEED: i32 = 1;
pub const MAX_SPEED: i32 = 5;

/// A rear bar with this many zones is the Infinity Mirror, which has its own effects.
pub const INFINITY_MIRROR_ZONES: i32 = 5;

/// Before gaming interface 2.86 the on/off command is this fixed value whatever the bar (front zones 1-2 on, the others
/// left alone): Acer's software sends nothing else there.
pub const LEGACY_ON_OFF: u64 = 0xFFF5_0000_0000_0010;

/// The effects of an ordinary bar, in Acer's order.
pub const BAR_EFFECTS: [LightBarEffect; 4] = [
    LightBarEffect::Breathing,
    LightBarEffect::Wave,
    LightBarEffect::Neon,
    LightBarEffect::Twinkling,
];

/// The Infinity Mirror's effects, in Acer's order.
pub const INFINITY_MIRROR_EFFECTS: [LightBarEffect; 8] = [
    LightBarEffect::Breathing,
    LightBarEffect::Wave,
    LightBarEffect::Neon,
    LightBarEffect::Snake,
    LightBarEffect::Lightning,
    LightBarEffect::Stack,
    LightBarEffect::MotionPoint,
    LightBarEffect::ZoomIn,
];

/// Breathing and Twinkling take a colour; the others choose their own.
pub fn uses_color(effect: LightBarEffect) -> bool {
    matches!(effect, LightBarEffect::Breathing | LightBarEffect::Twinkling)
}

/// Only Wave has a direction, left or right.
pub fn uses_direction(effect: LightBarEffect) -> bool {
    effect == LightBarEffect::Wave
}

const IDS: [LightBarId; 4] = [LightBarId::Front, LightBarId::Left, LightBarId::Right, LightBarId::Rear];

/// The bars in a `GetGamingLED(0x10)` answer: its byte array (without the status) is the on/off command's layout from
/// byte 1, so bar bytes sit at 5-8 (one byte each) or 5-12 (two each, `wide`, gaming interface 2.91 on). Each byte holds
/// four 2-bit zone fields, `11` for "no zone".
pub fn decode_layout(output: &[u8], wide: bool) -> Vec<LightBar> {
    let mut bars = Vec::new();
    let width = if wide { 2 } else { 1 };
    for (i, &id) in IDS.iter().enumerate() {
        let offset = 5 + i * width;
        if offset + width > output.len() {
            break;
        }
        let fields = &output[offset..offset + width];
        // A bar reading all zeros is absent (as Acer's 11-byte check has it); otherwise count its zones.
        if fields.iter().all(|&b| b == 0) {
            continue;
        }
        let zones: i32 = fields
            .iter()
            .map(|&b| (0..8).step_by(2).filter(|&shift| (b >> shift) & 0b11 != 0b11).count() as i32)
            .sum();
        if zones > 0 {
            bars.push(LightBar { id, zones });
        }
    }
    bars
}

/// `SetGamingLED` for one bar in the array form (12 bytes from gaming interface 2.86, 16 from 2.91): group 0x10, the
/// bar's zone fields (`01` lit, `00` dark), every other bar 0xFF so it is left alone.
pub fn on_off_array(bar: LightBarId, zones_on: &[bool], length: i32) -> Vec<u8> {
    let wide = length >= 16;
    let width = if wide { 2 } else { 1 };
    let mut bytes = vec![0u8; if wide { 16 } else { 12 }];
    bytes[0] = ON_OFF_GROUP;
    for (i, &id) in IDS.iter().enumerate() {
        let offset = 6 + i * width;
        if id != bar {
            bytes[offset..offset + width].fill(0xFF);
            continue;
        }
        let mut fields = 0u32;
        for (zone, &on) in zones_on.iter().take(width * 4).enumerate() {
            if on {
                fields |= 1 << (zone * 2);
            }
        }
        bytes[offset] = fields as u8;
        if wide {
            bytes[offset + 1] = (fields >> 8) as u8;
        }
    }
    bytes
}

/// `SetGamingRgbKb` for zone `zone` (1-based) of a bar.
pub fn zone_color_input(bar: LightBarId, zone: i32, color: RgbColor) -> u64 {
    ((color.r as u64) << 8)
        | ((color.g as u64) << 16)
        | ((color.b as u64) << 24)
        | ((bar as u64) << 32)
        | (1u64 << (39 + zone))
}

/// `SetGamingKBBacklight` for every bar: effect, speed 1-5, brightness 0-100, direction, colour, then 03 02. Static
/// sends only the brightness (the colours go per zone).
pub fn backlight_payload(
    effect: LightBarEffect,
    speed: i32,
    brightness: i32,
    direction: u8,
    color: RgbColor,
) -> [u8; 16] {
    let mut payload = [0u8; 16];
    payload[0] = effect as u8;
    payload[2] = brightness.clamp(0, 100) as u8;
    if effect != LightBarEffect::Static {
        payload[1] = speed.clamp(MIN_SPEED, MAX_SPEED) as u8;
        payload[4] = if uses_direction(effect) { direction } else { 1 };
        if !matches!(effect, LightBarEffect::Neon | LightBarEffect::Wave) {
            payload[5] = color.r;
            payload[6] = color.g;
            payload[7] = color.b;
        }
    }
    payload[8] = 0x03;
    payload[9] = BACKLIGHT_DEVICE;
    payload
}

/// Wave's direction byte as PredatorSense numbers it: 1 right, 2 left (not verified on a light bar).
pub const DIRECTION_RIGHT: u8 = 1;
pub const DIRECTION_LEFT: u8 = 2;
