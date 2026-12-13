//! The lighting HID interface of 2024+ Predators (usage page FF5A, any vendor): a list of lights, each with an info
//! report and an update report. The reports' values are packed one after another, each as wide as the report
//! descriptor declares it (bits / 8); a value the descriptor lacks is left out.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::hardware::RgbColor;

use super::bus::{HidBus, HidDeviceInfo};
use super::channel::HidChannel;
use super::ec_hid::Sleep;

/// A light on the embedded controller's lighting HID interface, by its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kyd100Light {
    /// All of the light bar at once.
    LightBar = 0x20,
    Keyboard = 0x21,
    FrontLightBar = 0x22,
    LeftLightBar = 0x23,
    RightLightBar = 0x24,
    RearLightBar = 0x25,
    TurboKey = 0x64,
    ModeKey = 0x65,
    Logo = 0x80,
    CoverLogo = 0x83,
    BaseLogo = 0x84,
}

impl Kyd100Light {
    pub const ALL: [Kyd100Light; 11] = [
        Kyd100Light::LightBar,
        Kyd100Light::Keyboard,
        Kyd100Light::FrontLightBar,
        Kyd100Light::LeftLightBar,
        Kyd100Light::RightLightBar,
        Kyd100Light::RearLightBar,
        Kyd100Light::TurboKey,
        Kyd100Light::ModeKey,
        Kyd100Light::Logo,
        Kyd100Light::CoverLogo,
        Kyd100Light::BaseLogo,
    ];

    pub fn from_id(id: u8) -> Option<Kyd100Light> {
        Self::ALL.into_iter().find(|l| *l as u8 == id)
    }
}

/// The interface's modes (usage 0x41 of the update report).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kyd100Mode {
    Off = 1,
    Static = 2,
    Breathing = 4,
    Neon = 5,
    /// The firmware colours the light by the operating mode.
    FollowOperatingMode = 6,
    Wave = 7,
    Shifting = 8,
    Zoom = 9,
    Meteor = 10,
    Twinkling = 11,
    Combo = 12,
    Ripple = 13,
    Snake = 14,
    Disco = 15,
}

/// What the interface reports about one light: its number of LEDs and which modes it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kyd100LightInfo {
    pub id: Kyd100Light,
    pub leds: i32,
    pub attributes: u32,
}

/// One update of a light (the values of report 0xA4). `zones`: bit n addresses LED n; 0 addresses the whole light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kyd100Update {
    pub mode: Kyd100Mode,
    pub brightness: i32,
    pub speed: i32,
    pub direction: i32,
    pub color: RgbColor,
    pub zones: u16,
}

pub const USAGE_PAGE: u16 = 0xFF5A;

pub const LIST_REPORT: u8 = 0xA1;
pub const SELECT_REPORT: u8 = 0xA2;
pub const INFO_REPORT: u8 = 0xA3;
pub const UPDATE_REPORT: u8 = 0xA4;

pub const LEDS_USAGE: u16 = 0x35;
pub const ATTRIBUTES_USAGE: u16 = 0x31;

/// The info report's values after the light id, in order.
pub const INFO_USAGES: [u16; 5] = [0x34, 0x32, LEDS_USAGE, 0x33, ATTRIBUTES_USAGE];

/// The update report's values after the light id: mode, brightness, speed, direction, R, G, B, zones.
pub const UPDATE_USAGES: [u16; 8] = [0x41, 0x43, 0x42, 0x44, 0x45, 0x46, 0x47, 0x48];

/// Static colours go LED by LED, at most this many.
pub const MAX_ZONES: usize = 16;

pub const MIN_SPEED: i32 = 1;
pub const KEYBOARD_MAX_SPEED: i32 = 9;
pub const OTHER_MAX_SPEED: i32 = 5;

pub const DIRECTION_RIGHT: u8 = 1;
pub const DIRECTION_LEFT: u8 = 2;
pub const DIRECTION_UP: u8 = 3;
pub const DIRECTION_DOWN: u8 = 4;

/// The attribute bit that says a light has a mode.
pub fn attribute_bit(mode: Kyd100Mode) -> u32 {
    use Kyd100Mode::*;
    match mode {
        Breathing => 0x0008,
        Neon => 0x0010,
        FollowOperatingMode => 0x0020,
        Wave => 0x0040,
        Shifting => 0x0080,
        Zoom => 0x0100,
        Meteor => 0x0200,
        Twinkling => 0x0400,
        Combo => 0x0800,
        Ripple => 0x1000,
        Snake => 0x2000,
        Disco => 0x4000,
        Off | Static => 0,
    }
}

pub fn matches(device: &HidDeviceInfo) -> bool {
    device.usage_page == USAGE_PAGE && device.feature_length > 1
}

pub fn is_keyboard(light: Kyd100Light) -> bool {
    light == Kyd100Light::Keyboard
}

pub fn is_light_bar(light: Kyd100Light) -> bool {
    use Kyd100Light::*;
    matches!(
        light,
        LightBar | FrontLightBar | LeftLightBar | RightLightBar | RearLightBar
    )
}

/// The modes besides static colours a light offers, in Acer's order: the keyboard any the interface reports, the light
/// bars breathing, neon, operating mode, wave and twinkling, logos and keys breathing, neon and operating mode.
pub fn modes(light: Kyd100Light, attributes: u32) -> Vec<Kyd100Mode> {
    use Kyd100Mode::*;
    let candidates: &[Kyd100Mode] = if is_keyboard(light) {
        &[
            Breathing,
            Neon,
            Wave,
            Shifting,
            Zoom,
            Meteor,
            Twinkling,
            Ripple,
            Snake,
            Combo,
            Disco,
            FollowOperatingMode,
        ]
    } else if is_light_bar(light) {
        &[Breathing, Neon, Wave, Twinkling, FollowOperatingMode]
    } else {
        &[Breathing, Neon, FollowOperatingMode]
    };
    candidates
        .iter()
        .copied()
        .filter(|m| attributes & attribute_bit(*m) != 0)
        .collect()
}

pub fn uses_color(mode: Kyd100Mode) -> bool {
    use Kyd100Mode::*;
    matches!(mode, Static | Breathing | Shifting | Zoom | Meteor | Twinkling)
}

pub fn uses_direction(mode: Kyd100Mode) -> bool {
    matches!(mode, Kyd100Mode::Wave | Kyd100Mode::Shifting)
}

pub fn max_speed(light: Kyd100Light) -> i32 {
    if is_keyboard(light) {
        KEYBOARD_MAX_SPEED
    } else {
        OTHER_MAX_SPEED
    }
}

/// How many bytes a value takes in a report; 0 when the descriptor doesn't declare it.
pub fn width(device: &HidDeviceInfo, report: u8, usage: u16) -> usize {
    device
        .feature_value(report, USAGE_PAGE, usage)
        .map_or(0, |field| (field.bit_size / 8).max(0) as usize)
}

/// A feature report buffer for `report`, as long as the interface's.
pub fn buffer(device: &HidDeviceInfo, report: u8) -> Vec<u8> {
    let mut buffer = vec![0u8; device.feature_length.max(2) as usize];
    buffer[0] = report;
    buffer
}

fn listed(report: &[u8]) -> &[u8] {
    if report.len() < 2 || report[0] != LIST_REPORT {
        return &[];
    }
    let count = (report[1] as usize).min(report.len() - 2);
    &report[2..2 + count]
}

/// The ids of report 0xA1 (count, then one byte each); ids OpenSense doesn't know are left out.
pub fn decode_list(report: &[u8]) -> Vec<Kyd100Light> {
    let mut lights = Vec::new();
    for light in listed(report).iter().filter_map(|id| Kyd100Light::from_id(*id)) {
        if !lights.contains(&light) {
            lights.push(light);
        }
    }
    lights
}

/// The ids of report 0xA1 as sent, for diagnostics.
pub fn raw_list(report: &[u8]) -> Vec<u8> {
    listed(report).to_vec()
}

pub fn select(device: &HidDeviceInfo, id: u8) -> Vec<u8> {
    let mut report = buffer(device, SELECT_REPORT);
    report[1] = id;
    report
}

/// Report 0xA3 of light `id`; None when it answers for another light.
pub fn decode_info(device: &HidDeviceInfo, report: &[u8], id: Kyd100Light) -> Option<Kyd100LightInfo> {
    if report.len() < 2 || report[0] != INFO_REPORT || report[1] != id as u8 {
        return None;
    }
    let mut offset = 2;
    let (mut leds, mut attributes) = (0i64, 0i64);
    for usage in INFO_USAGES {
        let width = width(device, INFO_REPORT, usage);
        if width == 0 {
            continue;
        }
        if offset + width > report.len() {
            return None;
        }
        let value = read(&report[offset..offset + width]);
        if usage == LEDS_USAGE {
            leds = value;
        } else if usage == ATTRIBUTES_USAGE {
            attributes = value;
        }
        offset += width;
    }
    Some(Kyd100LightInfo {
        id,
        leds: leds.min(i32::MAX as i64) as i32,
        attributes: attributes as u32,
    })
}

/// Report 0xA4 for light `id`.
pub fn update(device: &HidDeviceInfo, id: Kyd100Light, update: &Kyd100Update) -> Vec<u8> {
    let mut report = buffer(device, UPDATE_REPORT);
    report[1] = id as u8;
    let values: [i64; 8] = [
        update.mode as i64,
        update.brightness.clamp(0, 100) as i64,
        update.speed as i64,
        update.direction as i64,
        update.color.r as i64,
        update.color.g as i64,
        update.color.b as i64,
        update.zones as i64,
    ];
    let mut offset = 2;
    for (usage, value) in UPDATE_USAGES.iter().zip(values) {
        let width = width(device, UPDATE_REPORT, *usage);
        if width == 0 {
            continue;
        }
        if offset + width > report.len() {
            break;
        }
        write(&mut report[offset..offset + width], value);
        offset += width;
    }
    report
}

/// A little-endian value of up to eight bytes.
fn read(bytes: &[u8]) -> i64 {
    let mut value = [0u8; 8];
    let n = bytes.len().min(8);
    value[..n].copy_from_slice(&bytes[..n]);
    i64::from_le_bytes(value)
}

fn write(bytes: &mut [u8], value: i64) {
    let buffer = value.to_le_bytes();
    let n = bytes.len().min(8);
    bytes[..n].copy_from_slice(&buffer[..n]);
}

const ATTEMPTS: usize = 5;

/// How long the interface is given to answer, and the wait between tries and between LEDs.
pub const DELAY: Duration = Duration::from_millis(20);

/// The embedded controller's lighting HID interface. Every exchange is tried up to five times, 20 ms apart, as Acer's
/// software does. The engine uses it on the lighting thread.
pub struct Kyd100Device {
    channel: Mutex<HidChannel>,
    sleep: Sleep,
}

impl Kyd100Device {
    /// Opens the interface; None when the laptop has none. `sleep` waits between reports (tests pass a no-op).
    pub fn open(bus: Arc<dyn HidBus>, sleep: Option<Sleep>) -> Option<Kyd100Device> {
        let devices = bus.enumerate();
        Self::open_from(bus, &devices, sleep)
    }

    /// Opens the interface from a pre-enumerated HID snapshot.
    pub fn open_from(bus: Arc<dyn HidBus>, devices: &[HidDeviceInfo], sleep: Option<Sleep>) -> Option<Kyd100Device> {
        let channel = HidChannel::open_from(bus, devices, Arc::new(matches))?;
        Some(Kyd100Device {
            channel: Mutex::new(channel),
            sleep: sleep.unwrap_or_else(|| Arc::new(std::thread::sleep)),
        })
    }

    fn channel(&self) -> std::sync::MutexGuard<'_, HidChannel> {
        self.channel.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn info(&self) -> HidDeviceInfo {
        self.channel().info().clone()
    }

    /// The light ids as the interface lists them (report 0xA1); None when it doesn't answer.
    pub fn read_light_ids(&self) -> Option<Vec<u8>> {
        let mut channel = self.channel();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                (self.sleep)(DELAY);
            }
            let mut report = buffer(channel.info(), LIST_REPORT);
            if channel.get_feature(&mut report) {
                return Some(raw_list(&report));
            }
        }
        None
    }

    /// Selects the light, then reads its info 20 ms later; None when no answer names it.
    pub fn read_info(&self, id: Kyd100Light) -> Option<Kyd100LightInfo> {
        let mut channel = self.channel();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                (self.sleep)(DELAY);
            }
            let request = select(channel.info(), id as u8);
            if !channel.set_feature(&request) {
                continue;
            }
            (self.sleep)(DELAY);
            let mut report = buffer(channel.info(), INFO_REPORT);
            if channel.get_feature(&mut report)
                && let Some(info) = decode_info(channel.info(), &report, id)
            {
                return Some(info);
            }
        }
        None
    }

    pub fn update(&self, id: Kyd100Light, values: &Kyd100Update) -> bool {
        let mut channel = self.channel();
        self.update_with(&mut channel, id, values)
    }

    fn update_with(&self, channel: &mut HidChannel, id: Kyd100Light, values: &Kyd100Update) -> bool {
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                (self.sleep)(DELAY);
            }
            let report = update(channel.info(), id, values);
            if channel.set_feature(&report) {
                return true;
            }
        }
        false
    }

    /// Static colours, LED by LED (mode static, that LED's bit), 20 ms apart.
    pub fn set_static(&self, id: Kyd100Light, brightness: i32, colors: &[RgbColor]) -> bool {
        let mut channel = self.channel();
        let mut ok = true;
        for (led, color) in colors.iter().take(MAX_ZONES).enumerate() {
            if led > 0 {
                (self.sleep)(DELAY);
            }
            let values = Kyd100Update {
                mode: Kyd100Mode::Static,
                brightness,
                speed: 0,
                direction: 0,
                color: *color,
                zones: 1 << led,
            };
            ok &= self.update_with(&mut channel, id, &values);
        }
        ok
    }

    pub fn close(&self) {
        self.channel().close();
    }
}

impl Drop for Kyd100Device {
    fn drop(&mut self) {
        self.close();
    }
}
