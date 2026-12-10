//! The lid logo on the embedded controller, as PredatorSense drives it: `SetGamingLEDColor` carries the colour,
//! brightness and speed, then `SetGamingLEDBehavior` the behaviour. Byte 0 of both is the LED group, 1 for the logo.
//! Nothing reads the logo back.

use opensense_contract::hardware::RgbColor;

/// The lid logo's behaviours as `SetGamingLEDBehavior` numbers them (0 and 2 are never sent by Acer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LogoBehavior {
    Static = 1,
    Breathing = 3,
    Neon = 4,
}

/// The logo's LED group, also the input that asks whether there is one.
pub const GROUP: u64 = 0x01;

pub const MIN_SPEED: i32 = 1;
pub const MAX_SPEED: i32 = 5;

/// The logo's effects besides static, in Acer's order.
pub const EFFECTS: [LogoBehavior; 2] = [LogoBehavior::Breathing, LogoBehavior::Neon];

/// Neon runs through its own colours.
pub fn uses_color(behavior: LogoBehavior) -> bool {
    behavior != LogoBehavior::Neon
}

/// Group, R, G, B, brightness 0-100, speed 1-5 (static carries a speed too, as Acer's app sends it).
pub fn color_input(color: RgbColor, brightness: i32, speed: i32) -> u64 {
    GROUP
        | ((color.r as u64) << 8)
        | ((color.g as u64) << 16)
        | ((color.b as u64) << 24)
        | ((brightness.clamp(0, 100) as u64) << 32)
        | ((speed.clamp(MIN_SPEED, MAX_SPEED) as u64) << 40)
}

pub fn behavior_input(behavior: LogoBehavior) -> u64 {
    GROUP | ((behavior as u64) << 16)
}
