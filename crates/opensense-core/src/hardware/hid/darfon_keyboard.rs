//! Legacy Darfon RGB keyboard protocol for the Predator Helios 700 (PH717-71): `0D62:9A1A` (ANSI) and `0D62:9A1B`
//! (ISO).
//!
//! These keyboards use their `FF01` (usage `0001`, 9-byte feature report) command interface for RGB rather than the
//! newer keyboards' `FF02` lighting interface. Static, Breathing, Wave, Neon, Snake, Ripple and Raindrop were confirmed
//! on physical `9A1A` (issue #8) and `9A1B` (issue #33) keyboards. Wave direction 1 moves right and 2 moves left. A
//! 126-entry colour upload (eight 65-byte output reports) provides four verified left-to-right regions (LEDs 0..31,
//! 32..63, 64..95 and 96..125); individual key identities have not been mapped, so per-key editing is not offered.

use std::collections::BTreeMap;
use std::time::Duration;

use opensense_contract::hardware::RgbColor;

use super::bus::HidDeviceInfo;
use super::usb_keyboard_protocol::{
    self as usb, COMMAND_LENGTH, DARFON_VENDOR, DIRECTION_LEFT, DIRECTION_RIGHT, UsbKeyboardEffect,
};

/// The ANSI-layout PH717-71 keyboard.
pub const PRODUCT_ID: u16 = 0x9A1A;

/// The ISO-layout variant of the same keyboard.
pub const ISO_PRODUCT_ID: u16 = 0x9A1B;

pub const USAGE_PAGE: u16 = 0xFF01;
pub const USAGE: u16 = 0x0001;
pub const ZONE_COUNT: i32 = 4;
pub const ZONE_SIZE: usize = 32;
pub const LED_COUNT: usize = 126;

pub const COMMAND_DELAY: Duration = Duration::from_millis(50);
pub const UPLOAD_DELAY: Duration = Duration::from_millis(100);
pub const DATA_DELAY: Duration = Duration::from_millis(5);

pub const BRIGHTNESS_LEVELS: [i32; 11] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];

pub fn is_supported_product(product_id: u16) -> bool {
    matches!(product_id, PRODUCT_ID | ISO_PRODUCT_ID)
}

pub fn matches(device: &HidDeviceInfo) -> bool {
    device.vendor_id == DARFON_VENDOR
        && is_supported_product(device.product_id)
        && device.usage_page == USAGE_PAGE
        && device.usage == USAGE
        && device.feature_length == COMMAND_LENGTH as i32
}

/// Four physical regions verified on PH717-71: LEDs 0..31, 32..63, 64..95 and 96..125. Returns `None` unless exactly
/// four zone colours are given.
pub fn zone_colors(colors: &[RgbColor]) -> Option<BTreeMap<i32, RgbColor>> {
    if colors.len() != ZONE_COUNT as usize {
        return None;
    }
    Some(
        (0..LED_COUNT)
            .map(|led| (led as i32, colors[led / ZONE_SIZE]))
            .collect(),
    )
}

/// Clear the current effect, load colour slot zero, then select static and its 0..50 brightness.
pub fn static_sequence(color: RgbColor, brightness: i32) -> Vec<Vec<u8>> {
    effect_sequence(UsbKeyboardEffect::Static, 5, brightness, 0, color).expect("Static is a supported Darfon effect")
}

/// The verified legacy sequence: clear, load colour, then select effect, inverted speed and brightness. Returns `None`
/// for effects not verified on the legacy Darfon keyboard.
pub fn effect_sequence(
    effect: UsbKeyboardEffect,
    speed: i32,
    brightness: i32,
    direction: u8,
    rgb: RgbColor,
) -> Option<Vec<Vec<u8>>> {
    use UsbKeyboardEffect as E;
    if !matches!(
        effect,
        E::Static | E::Breathing | E::Wave | E::Neon | E::Snake | E::Ripple | E::Raindrop
    ) {
        return None;
    }
    let movement = match effect {
        E::Wave => {
            if direction == DIRECTION_LEFT {
                DIRECTION_LEFT
            } else {
                DIRECTION_RIGHT
            }
        }
        E::Snake => DIRECTION_RIGHT,
        _ => 0,
    };
    let speed_byte = if effect == E::Static { 5 } else { usb::speed_byte(speed) };
    Some(vec![
        usb::clear(),
        usb::color(0, rgb),
        usb::command(&[
            0x08,
            0x00,
            effect as u8,
            speed_byte,
            usb::brightness_byte(brightness),
            0x01,
            movement,
        ]),
    ])
}
