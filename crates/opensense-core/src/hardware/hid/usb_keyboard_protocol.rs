//! Per-key USB keyboards (docs/PROTOCOL.md "Per-key USB keyboards"): 8-byte feature reports with a checksum for
//! commands, 64-byte output reports for per-key colours. Pure encoding; [`super::usb_keyboard::UsbKeyboardDevice`]
//! sends them.

use std::collections::BTreeMap;
use std::time::Duration;

use opensense_contract::hardware::RgbColor;
use opensense_contract::lighting::KeyboardLayout;

use super::bus::HidDeviceInfo;
use super::darfon_keyboard;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbKeyboardMaker {
    Chicony,
    Sunrex,
    /// Darfon keyboards: settings, and legacy lighting on the verified Helios 700 keyboards.
    Darfon,
}

/// Which of Acer's effect lists a per-key keyboard gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbKeyboardGeneration {
    /// No verified USB lighting transport (other Darfon keyboards).
    None,
    Chicony,
    /// Sunrex 766x.
    Sunrex2023,
    /// Sunrex 666x, 866x.
    Sunrex2024,
    /// Sunrex 667x, 867x, 767x, 668x, 868x.
    Sunrex2025,
    /// Helios 700 9A1A (ANSI) and 9A1B (ISO): RGB through the FF01 settings interface.
    DarfonLegacy,
}

/// Effects as the per-key keyboards number them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UsbKeyboardEffect {
    Static = 1,
    Breathing = 2,
    Wave = 3,
    Snake = 5,
    Ripple = 6,
    Neon = 8,
    Raindrop = 10,
    Lightning = 18,
    FollowOperatingMode = 34,
    Fireball = 39,
    Snow = 40,
    Heartbeat = 41,
    Dazzling = 42,
    Matrix = 43,
    Swiping = 44,
    Racing = 45,
    Sprouting = 46,
    Disco = 47,
    PingPong = 48,
    RowWave = 49,
    LightShow = 50,
}

/// The MagForce keys' effects, set through the Sunrex keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MagKeyEffect {
    Off = 0x40,
    Static = 0x41,
    Breathing = 0x42,
    Wave = 0x43,
    Snake = 0x44,
    Neon = 0x45,
    Star = 0x47,
    Rainbow = 0x48,
    /// Goes out as 0x4C.
    Slash = 0x49,
    Blasting = 0x4A,
    /// The colours uploaded for the MagForce keys.
    PerKey = 0x4F,
    RowWave = 0x50,
    Swiping = 0x51,
}

/// A USB keyboard Acer's software knows, by vendor and product. `layout` is as Acer's keyboard-type table gives it;
/// None for the one type it doesn't name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbKeyboardModel {
    pub vendor_id: u16,
    pub product_id: u16,
    pub maker: UsbKeyboardMaker,
    pub generation: UsbKeyboardGeneration,
    pub layout: Option<KeyboardLayout>,
}

impl UsbKeyboardModel {
    /// OpenSense drives its lights.
    pub fn lighting(&self) -> bool {
        self.generation != UsbKeyboardGeneration::None
    }

    /// The per-key upload carries this many LEDs (Chicony 512 bytes, Sunrex 504).
    pub fn leds(&self) -> i32 {
        if self.maker == UsbKeyboardMaker::Chicony {
            128
        } else {
            126
        }
    }
}

pub const CHICONY_VENDOR: u16 = 0x04F2;
pub const SUNREX_VENDOR: u16 = 0x05AF;
pub const DARFON_VENDOR: u16 = 0x0D62;

/// The lighting interface's usage page.
pub const LIGHTING_USAGE_PAGE: u16 = 0xFF02;

/// A command's feature report: report id 0 and eight bytes.
pub const COMMAND_LENGTH: usize = 9;

pub const DATA_LENGTH: usize = 64;
pub const DATA_REPORTS: usize = 8;
pub const MAG_KEY_DATA_LENGTH: usize = 48;

pub const MAX_BRIGHTNESS: i32 = 50;
pub const MIN_SPEED: i32 = 1;
pub const MAX_SPEED: i32 = 9;

pub const DIRECTION_RIGHT: u8 = 1;
pub const DIRECTION_LEFT: u8 = 2;
pub const DIRECTION_UP: u8 = 3;
pub const DIRECTION_DOWN: u8 = 4;

/// Between the reports of a command sequence.
pub const COMMAND_DELAY: Duration = Duration::from_millis(15);

/// Before and after the per-key data, and before reading an answer.
pub const UPLOAD_DELAY: Duration = Duration::from_millis(20);

/// Between the per-key data reports.
pub const DATA_DELAY: Duration = Duration::from_millis(2);

/// The MagForce keys, and the order of their colours in the upload (three LEDs each).
pub const MAG_KEYS: [&str; 4] = ["KeyW", "KeyA", "KeyS", "KeyD"];

fn darfon_keyboard(product_id: u16) -> Option<Option<KeyboardLayout>> {
    use KeyboardLayout::*;
    Some(match product_id {
        0xFABC | 0x0ABA | 0x6A0C | 0x6666 | 0x9A1A | 0x7CB0 | 0x9CBA | 0x0B9D | 0x0B9F => Some(Ansi),
        0xFABE | 0x0ABB | 0x6A0D | 0x9A1B | 0x7CB1 | 0x9CBB | 0x0B9E | 0x0BA0 => Some(Iso),
        0x0ABC => Some(Jis),
        0x0ABD => None,
        _ => return None,
    })
}

/// Acer's keyboard-type table (0 US, 1 UK, 2 Japanese; Darfon 0ABD's type 3 isn't named).
pub fn find(vendor_id: u16, product_id: u16) -> Option<UsbKeyboardModel> {
    use KeyboardLayout::*;
    let model = |maker, generation, layout| UsbKeyboardModel {
        vendor_id,
        product_id,
        maker,
        generation,
        layout,
    };
    match vendor_id {
        CHICONY_VENDOR if matches!(product_id, 0x0117 | 0x011A | 0x0119) => Some(model(
            UsbKeyboardMaker::Chicony,
            UsbKeyboardGeneration::Chicony,
            Some(match product_id {
                0x0117 => Ansi,
                0x011A => Iso,
                _ => Jis,
            }),
        )),
        SUNREX_VENDOR if (0xA..=0xE).contains(&(product_id & 0xF)) => {
            let family = product_id >> 4;
            let generation = match family {
                0x766 => UsbKeyboardGeneration::Sunrex2023,
                0x666 | 0x866 => UsbKeyboardGeneration::Sunrex2024,
                0x667 | 0x867 | 0x767 | 0x668 | 0x868 => UsbKeyboardGeneration::Sunrex2025,
                _ => return None,
            };
            // The 766 keyboards' letters stand for other layouts than the later families'.
            let layout = if family == 0x766 {
                match product_id & 0xF {
                    0xA | 0xE => Iso,
                    0xB => Jis,
                    _ => Ansi,
                }
            } else {
                match product_id & 0xF {
                    0xB | 0xE => Iso,
                    0xC => Jis,
                    _ => Ansi,
                }
            };
            Some(model(UsbKeyboardMaker::Sunrex, generation, Some(layout)))
        }
        DARFON_VENDOR if darfon_keyboard::is_supported_product(product_id) => Some(model(
            UsbKeyboardMaker::Darfon,
            UsbKeyboardGeneration::DarfonLegacy,
            Some(if product_id == darfon_keyboard::ISO_PRODUCT_ID {
                Iso
            } else {
                Ansi
            }),
        )),
        DARFON_VENDOR => darfon_keyboard(product_id)
            .map(|layout| model(UsbKeyboardMaker::Darfon, UsbKeyboardGeneration::None, layout)),
        _ => None,
    }
}

/// The interface that takes the keyboard's commands (Acer's software picks the one with 9-byte feature reports).
pub fn is_command_interface(device: &HidDeviceInfo) -> bool {
    find(device.vendor_id, device.product_id).is_some_and(|model| {
        device.feature_length == COMMAND_LENGTH as i32
            && (model.generation != UsbKeyboardGeneration::DarfonLegacy || darfon_keyboard::matches(device))
    })
}

/// The keyboard's lighting interface: FF02, or the legacy Darfon FF01 command interface.
pub fn is_lighting_interface(device: &HidDeviceInfo) -> bool {
    find(device.vendor_id, device.product_id)
        .filter(UsbKeyboardModel::lighting)
        .is_some_and(|model| {
            if model.generation == UsbKeyboardGeneration::DarfonLegacy {
                darfon_keyboard::matches(device)
            } else {
                device.usage_page == LIGHTING_USAGE_PAGE && device.feature_length >= COMMAND_LENGTH as i32
            }
        })
}

/// A command report: report id 0, the seven bytes, then 0xFF minus their sum.
pub fn command(bytes: &[u8]) -> Vec<u8> {
    let mut report = vec![0u8; COMMAND_LENGTH];
    let n = bytes.len().min(7);
    report[1..1 + n].copy_from_slice(&bytes[..n]);
    let sum: u32 = report[1..8].iter().map(|b| *b as u32).sum();
    report[8] = 0xFFu32.wrapping_sub(sum) as u8;
    report
}

pub fn prepare() -> Vec<u8> {
    command(&[0xB1])
}

pub fn clear() -> Vec<u8> {
    command(&[0x08, 0x02])
}

pub fn color(slot: u8, color: RgbColor) -> Vec<u8> {
    command(&[0x14, 0x00, slot, color.r, color.g, color.b, 0x00])
}

pub fn effect(effect: u8, speed: i32, brightness: i32, color: u8, direction: u8) -> Vec<u8> {
    command(&[
        0x08,
        0x02,
        effect,
        speed_byte(speed),
        brightness_byte(brightness),
        color,
        direction,
    ])
}

pub fn sunrex_off() -> Vec<u8> {
    command(&[0x08, 0x01])
}

pub fn upload_start(mag_key: bool) -> Vec<u8> {
    command(&[if mag_key { 0x13 } else { 0x12 }, 0x00, 0x00, 0x08])
}

pub fn show_upload(brightness: i32, mag_key: bool) -> Vec<u8> {
    let effect = if mag_key { MagKeyEffect::PerKey as u8 } else { 0x33 };
    command(&[0x08, 0x02, effect, 0x05, brightness_byte(brightness), 0x08, 0x01])
}

/// Backlight off after 30 s without typing.
pub fn auto_off(on: bool) -> Vec<u8> {
    command(&[0x30, 0x01, on as u8])
}

pub fn read_auto_off() -> Vec<u8> {
    command(&[0xB0])
}

/// The Windows and Menu keys: locked (3) or working (0).
pub fn windows_keys(locked: bool) -> Vec<u8> {
    command(&[0x03, if locked { 3 } else { 0 }])
}

pub fn read_windows_keys() -> Vec<u8> {
    command(&[0x83])
}

pub fn read_state() -> Vec<u8> {
    command(&[0x88])
}

/// The answer to [`read_auto_off`] (report id first).
pub fn decode_auto_off(answer: &[u8]) -> bool {
    answer.len() > 3 && answer[3] != 0
}

pub fn decode_windows_keys_locked(answer: &[u8]) -> bool {
    answer.len() > 2 && answer[2] & 1 != 0
}

/// The brightness in [`read_state`]'s answer, 0..100.
pub fn decode_brightness(answer: &[u8]) -> i32 {
    if answer.len() > 5 {
        (answer[5] as i32 * 100 / MAX_BRIGHTNESS).clamp(0, 100)
    } else {
        0
    }
}

/// 0..100 as the keyboard's 0..50.
pub fn brightness_byte(brightness: i32) -> u8 {
    ((brightness * MAX_BRIGHTNESS + 50) / 100).clamp(0, MAX_BRIGHTNESS) as u8
}

/// Speed 1..9 (higher is faster) goes out as 10 − speed.
pub fn speed_byte(speed: i32) -> u8 {
    (10 - speed.clamp(MIN_SPEED, MAX_SPEED)) as u8
}

/// An effect: on Chicony prepare, the colour (slot 0), the effect; on Sunrex prepare, clear, the effect, the colour
/// (the 766 keyboards take it all twice). Sunrex takes random colours and a direction for Wave only.
pub fn effect_sequence(
    model: &UsbKeyboardModel,
    effect_value: UsbKeyboardEffect,
    speed: i32,
    brightness: i32,
    direction: u8,
    rgb: RgbColor,
    random: bool,
) -> Vec<Vec<u8>> {
    if model.generation == UsbKeyboardGeneration::DarfonLegacy {
        return darfon_keyboard::effect_sequence(effect_value, speed, brightness, direction, rgb).unwrap_or_default();
    }
    if model.maker == UsbKeyboardMaker::Chicony {
        if effect_value == UsbKeyboardEffect::FollowOperatingMode {
            return vec![
                color(0x01, rgb),
                command(&[
                    0x08,
                    0x03,
                    UsbKeyboardEffect::FollowOperatingMode as u8,
                    0x05,
                    0x32,
                    0x02,
                    0x01,
                ]),
            ];
        }
        return vec![
            prepare(),
            color(0x00, rgb),
            effect(effect_value as u8, speed, brightness, 0x01, direction + 1),
        ];
    }
    let direction = if effect_value == UsbKeyboardEffect::Wave {
        direction + 1
    } else {
        0
    };
    sunrex_sequence(
        model,
        effect_value as u8,
        speed,
        brightness,
        direction,
        rgb,
        0x00,
        random,
    )
}

/// Everything dark.
pub fn off_sequence(model: &UsbKeyboardModel) -> Vec<Vec<u8>> {
    if model.generation == UsbKeyboardGeneration::DarfonLegacy {
        darfon_keyboard::static_sequence(RgbColor::BLACK, 0)
    } else if model.maker == UsbKeyboardMaker::Chicony {
        vec![
            prepare(),
            clear(),
            color(0x00, RgbColor::BLACK),
            command(&[0x08, 0x02, 0x01, 0x01, 0x00, 0x01, 0x00]),
        ]
    } else {
        vec![sunrex_off()]
    }
}

/// A MagForce key effect: Sunrex's sequence, the colour in slot 1 (Slash, which has none, in slot 0).
pub fn mag_key_sequence(
    model: &UsbKeyboardModel,
    effect_value: MagKeyEffect,
    speed: i32,
    brightness: i32,
    direction: u8,
    rgb: RgbColor,
    random: bool,
) -> Vec<Vec<u8>> {
    let value = if effect_value == MagKeyEffect::Slash {
        0x4C
    } else {
        effect_value as u8
    };
    let slot = if (0x40..=0x4F).contains(&(effect_value as u8)) && effect_value != MagKeyEffect::Slash {
        0x01
    } else {
        0x00
    };
    let direction = if effect_value == MagKeyEffect::Wave {
        direction + 1
    } else {
        0
    };
    sunrex_sequence(model, value, speed, brightness, direction, rgb, slot, random)
}

#[allow(clippy::too_many_arguments)]
fn sunrex_sequence(
    model: &UsbKeyboardModel,
    effect_value: u8,
    speed: i32,
    brightness: i32,
    direction: u8,
    rgb: RgbColor,
    slot: u8,
    random: bool,
) -> Vec<Vec<u8>> {
    let once = vec![
        prepare(),
        clear(),
        effect(
            effect_value,
            speed,
            brightness,
            if random { 0xE0 } else { 0x00 },
            direction,
        ),
        color(slot, rgb),
    ];
    if model.generation == UsbKeyboardGeneration::Sunrex2023 {
        once.iter().chain(&once).cloned().collect()
    } else {
        once
    }
}

/// The per-key colours as eight output reports (report id 0, 64 bytes each): LED n's colour at bytes 4n+1..4n+3. LEDs
/// past what the keyboard's upload carries are left out.
pub fn upload_data(model: &UsbKeyboardModel, leds: &BTreeMap<i32, RgbColor>) -> Vec<Vec<u8>> {
    let mut data = vec![0u8; DATA_LENGTH * DATA_REPORTS];
    for (&led, rgb) in leds {
        if led < 0 || led >= model.leds() {
            continue;
        }
        let at = 4 * led as usize;
        data[at + 1] = rgb.r;
        data[at + 2] = rgb.g;
        data[at + 3] = rgb.b;
    }
    data.chunks(DATA_LENGTH)
        .map(|chunk| {
            let mut report = vec![0u8; DATA_LENGTH + 1];
            report[1..].copy_from_slice(chunk);
            report
        })
        .collect()
}

/// The MagForce keys' colours (W, A, S, D, three LEDs each as 00 R G B) as one output report.
pub fn mag_key_data(keys: &[RgbColor]) -> Vec<u8> {
    let mut report = vec![0u8; MAG_KEY_DATA_LENGTH + 1];
    for (key, rgb) in keys.iter().take(MAG_KEYS.len()).enumerate() {
        for led in 0..3 {
            let at = 1 + (key * 3 + led) * 4;
            report[at + 1] = rgb.r;
            report[at + 2] = rgb.g;
            report[at + 3] = rgb.b;
        }
    }
    report
}

/// The effects Acer's software offers on a keyboard besides static colours, in its order.
pub fn effects(generation: UsbKeyboardGeneration) -> Vec<UsbKeyboardEffect> {
    use UsbKeyboardEffect::*;
    match generation {
        UsbKeyboardGeneration::DarfonLegacy => vec![Breathing, Wave, Neon, Snake, Ripple, Raindrop],
        UsbKeyboardGeneration::Chicony | UsbKeyboardGeneration::Sunrex2023 => vec![
            Breathing,
            Wave,
            Snake,
            Ripple,
            Neon,
            Raindrop,
            Lightning,
            Fireball,
            Snow,
            Heartbeat,
            FollowOperatingMode,
        ],
        UsbKeyboardGeneration::Sunrex2024 => vec![
            Breathing,
            Wave,
            Snake,
            Ripple,
            Neon,
            Raindrop,
            Lightning,
            Fireball,
            Snow,
            Heartbeat,
            Dazzling,
            Matrix,
            FollowOperatingMode,
        ],
        UsbKeyboardGeneration::Sunrex2025 => vec![
            Breathing,
            Wave,
            Snake,
            Ripple,
            Raindrop,
            Fireball,
            Dazzling,
            Swiping,
            Racing,
            Sprouting,
            Disco,
            PingPong,
            LightShow,
            FollowOperatingMode,
        ],
        UsbKeyboardGeneration::None => Vec::new(),
    }
}

pub fn uses_color(effect: UsbKeyboardEffect) -> bool {
    use UsbKeyboardEffect::*;
    matches!(
        effect,
        Static | Breathing | Snake | Ripple | Raindrop | Lightning | Fireball | Snow | Heartbeat | Dazzling | Matrix
    )
}

/// Sunrex keyboards can pick random colours for these.
pub fn takes_random_color(effect: UsbKeyboardEffect) -> bool {
    use UsbKeyboardEffect::*;
    matches!(
        effect,
        Breathing | Snake | Ripple | Raindrop | Lightning | Fireball | Snow | Heartbeat | Matrix
    )
}

/// The MagForce keys' effects besides static colours, in Acer's order: the 2024 models' or the 2025 models'.
pub fn mag_key_effects(model_2025: bool) -> Vec<MagKeyEffect> {
    use MagKeyEffect::*;
    if model_2025 {
        vec![Breathing, Wave, Snake, Star, Blasting, Swiping, Rainbow, Slash]
    } else {
        vec![Breathing, Wave, Snake, Neon, Star, Blasting, Rainbow, Slash]
    }
}

pub fn mag_key_uses_color(effect: MagKeyEffect) -> bool {
    use MagKeyEffect::*;
    matches!(effect, Static | Breathing | Snake | Star | Blasting)
}

pub fn mag_key_takes_random_color(effect: MagKeyEffect) -> bool {
    use MagKeyEffect::*;
    matches!(effect, Breathing | Snake | Star | Blasting)
}

/// The Predator Helios models with MagForce keys: 2024's (PH16-72, PH18-72) and 2025's (PH16-73, PH18-73).
pub fn mag_key_model_2025(model: Option<&str>) -> Option<bool> {
    let model = model?.to_ascii_uppercase();
    if model.contains("PH16-72") || model.contains("PH18-72") {
        Some(false)
    } else if model.contains("PH16-73") || model.contains("PH18-73") {
        Some(true)
    } else {
        None
    }
}
