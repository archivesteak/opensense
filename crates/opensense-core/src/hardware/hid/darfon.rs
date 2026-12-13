//! Darfon lights (vendor 0D62, usage page FF01): the per-key keyboards' 8-byte checksummed commands with commands of
//! their own. [`DarfonDevice`] sends them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::hardware::RgbColor;

use super::bus::{HidBus, HidDeviceInfo};
use super::channel::HidChannel;
use super::ec_hid::Sleep;
use super::usb_keyboard_protocol::{COMMAND_LENGTH, DARFON_VENDOR, command};

/// A Darfon light: the lid logo, the light bar next to it ("MilkyWay"), the InfiniteRing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DarfonPart {
    CoverLogo,
    LightBar,
    InfiniteRing,
}

/// Effects as Darfon lights number them (the logo's differ from the light bar's and ring's).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DarfonEffect {
    Static = 1,
    Breathing = 2,

    // The cover logo's.
    LogoWave = 3,
    LogoSnake = 5,
    LogoSwiping = 7,
    LogoNeon = 8,

    // The light bar's and the InfiniteRing's.
    Dazzling = 10,
    Snake = 87,
    Ripple = 88,
    RowWave = 93,
    Racing = 94,
    Swiping = 97,
    Disco = 99,
}

/// A Darfon USB device Acer's software drives, and which of its lights it has. `model_2025`: a 2025 or later device
/// (its cover logo swipes instead of neon).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DarfonModel {
    pub product_id: u16,
    pub parts: Vec<DarfonPart>,
    pub model_2025: bool,
}

pub const VENDOR_ID: u16 = DARFON_VENDOR;
pub const USAGE_PAGE: u16 = 0xFF01;

pub const MIN_SPEED: i32 = 1;
pub const MAX_SPEED: i32 = 5;

/// The cover logo's static colours are three LEDs.
pub const LOGO_LEDS: usize = 3;

/// Between the reports of an effect or the logo's colours.
pub const COMMAND_DELAY: Duration = Duration::from_millis(50);

/// Between the reports of the light bar's and ring's static colour, and after opening.
pub const SHORT_DELAY: Duration = Duration::from_millis(20);

pub fn find(vendor_id: u16, product_id: u16) -> Option<DarfonModel> {
    use DarfonPart::*;
    if vendor_id != VENDOR_ID {
        return None;
    }
    let (parts, model_2025) = match product_id {
        0xBA51 => (vec![CoverLogo], false),
        0xA00A | 0xA01A | 0xA54A => (vec![CoverLogo, LightBar], true),
        0xA20A | 0xA21A | 0xA55A => (vec![InfiniteRing], true),
        _ => return None,
    };
    Some(DarfonModel {
        product_id,
        parts,
        model_2025,
    })
}

pub fn matches(device: &HidDeviceInfo) -> bool {
    find(device.vendor_id, device.product_id).is_some()
        && device.usage_page == USAGE_PAGE
        && device.feature_length >= COMMAND_LENGTH as i32
}

/// The output report Acer's software sends when it opens the device (65 bytes: report id 0, then 41 01).
pub fn hello() -> Vec<u8> {
    let mut report = vec![0u8; 65];
    report[1] = 0x41;
    report[2] = 0x01;
    report
}

/// Which light a command addresses on its device.
pub fn sub_id(part: DarfonPart) -> u8 {
    if part == DarfonPart::LightBar { 5 } else { 0 }
}

/// Speed 1..5 (higher is faster) goes out as 11 − 2 × speed.
pub fn speed_byte(speed: i32) -> u8 {
    (11 - 2 * speed.clamp(MIN_SPEED, MAX_SPEED)) as u8
}

fn percent(brightness: i32) -> u8 {
    brightness.clamp(0, 100) as u8
}

/// An effect: its colour, then the effect itself (m = 8 for random colours; the direction + 1).
pub fn effect_sequence(
    part: DarfonPart,
    effect: DarfonEffect,
    speed: i32,
    brightness: i32,
    direction: u8,
    color: RgbColor,
    random: bool,
) -> Vec<Vec<u8>> {
    let sub = sub_id(part);
    vec![
        command(&[0x14, effect as u8, sub, color.r, color.g, color.b, 0x00]),
        command(&[
            0x08,
            sub,
            effect as u8,
            speed_byte(speed),
            percent(brightness),
            if random { 0x08 } else { 0x00 },
            direction + 1,
        ]),
    ]
}

pub fn off_sequence(part: DarfonPart) -> Vec<Vec<u8>> {
    vec![
        command(&[0x14, 0x01]),
        command(&[0x08, sub_id(part), 0x01, 0x01, 0x00, 0x01, 0x00]),
    ]
}

/// The cover logo's static colours: the brightness, then each of its three LEDs (1..3).
pub fn logo_static_sequence(brightness: i32, leds: &[RgbColor]) -> Vec<Vec<u8>> {
    let mut reports = vec![command(&[0x08, 0x01, 0x01, 0x05, percent(brightness), 0x01, 0x00])];
    for led in 0..LOGO_LEDS {
        let color = if leds.is_empty() {
            RgbColor::BLACK
        } else {
            leds[led.min(leds.len() - 1)]
        };
        reports.push(command(&[0x14, 0x01, (led + 1) as u8, color.r, color.g, color.b, 0x03]));
    }
    reports
}

/// The light bar's and ring's static colour (one for the whole light), in three steps 20 ms apart.
pub fn bar_static_steps(part: DarfonPart, brightness: i32, color: RgbColor) -> Vec<Vec<Vec<u8>>> {
    vec![
        vec![
            command(&[0x08, 0x02]),
            command(&[0x08, 0x00, 0x01, 0x05, percent(brightness), 0x01, 0x00]),
        ],
        vec![command(&[0x3A])],
        vec![command(&[0x14, 0x00, sub_id(part), color.r, color.g, color.b, 0x00])],
    ]
}

/// The effects Acer's software offers besides static colours (the light bar's and ring's "Wave" is their row wave).
pub fn effects(part: DarfonPart, model_2025: bool) -> Vec<DarfonEffect> {
    use DarfonEffect::*;
    if part == DarfonPart::CoverLogo {
        vec![
            Breathing,
            LogoWave,
            LogoSnake,
            if model_2025 { LogoSwiping } else { LogoNeon },
        ]
    } else {
        vec![Breathing, RowWave, Snake, Ripple, Dazzling, Swiping, Racing, Disco]
    }
}

pub fn uses_color(effect: DarfonEffect) -> bool {
    use DarfonEffect::*;
    matches!(effect, Static | Breathing | LogoSnake | Snake)
}

pub fn takes_random_color(effect: DarfonEffect) -> bool {
    effect == DarfonEffect::Breathing
}

pub fn uses_direction(effect: DarfonEffect) -> bool {
    effect == DarfonEffect::LogoWave
}

/// A Darfon light device. The engine uses it on the lighting thread.
pub struct DarfonDevice {
    model: DarfonModel,
    channel: Mutex<HidChannel>,
    sleep: Sleep,
}

impl DarfonDevice {
    /// Opens every Darfon light device present, greeting each as Acer's software does. `sleep` waits between reports
    /// (tests pass a no-op).
    pub fn open_all(bus: Arc<dyn HidBus>, sleep: Option<Sleep>) -> Vec<DarfonDevice> {
        let devices = bus.enumerate();
        Self::open_all_from(bus, &devices, sleep)
    }

    /// Opens every Darfon light device in a pre-enumerated HID snapshot.
    pub fn open_all_from(
        bus: Arc<dyn HidBus>,
        enumerated: &[HidDeviceInfo],
        sleep: Option<Sleep>,
    ) -> Vec<DarfonDevice> {
        let sleep = sleep.unwrap_or_else(|| Arc::new(std::thread::sleep));
        let mut devices: Vec<DarfonDevice> = Vec::new();
        for info in enumerated.iter().filter(|d| matches(d)) {
            if devices.iter().any(|d| d.model.product_id == info.product_id) {
                continue;
            }
            let product = info.product_id;
            let Some(mut channel) = HidChannel::open_info(
                bus.clone(),
                info,
                Arc::new(move |d: &HidDeviceInfo| matches(d) && d.product_id == product),
            ) else {
                continue;
            };
            channel.write(&hello());
            devices.push(DarfonDevice {
                model: find(info.vendor_id, info.product_id).expect("matched"),
                channel: Mutex::new(channel),
                sleep: sleep.clone(),
            });
            sleep(SHORT_DELAY);
        }
        devices
    }

    pub fn model(&self) -> &DarfonModel {
        &self.model
    }

    fn channel(&self) -> std::sync::MutexGuard<'_, HidChannel> {
        self.channel.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn info(&self) -> HidDeviceInfo {
        self.channel().info().clone()
    }

    /// Sends reports [`COMMAND_DELAY`] apart.
    pub fn send(&self, reports: &[Vec<u8>]) -> bool {
        let mut channel = self.channel();
        let mut ok = true;
        for (i, report) in reports.iter().enumerate() {
            if i > 0 {
                (self.sleep)(COMMAND_DELAY);
            }
            ok &= channel.set_feature(report);
        }
        ok
    }

    /// The light bar's or ring's static colour: its steps 20 ms apart.
    pub fn send_steps(&self, steps: &[Vec<Vec<u8>>]) -> bool {
        let mut channel = self.channel();
        let mut ok = true;
        for (i, step) in steps.iter().enumerate() {
            if i > 0 {
                (self.sleep)(SHORT_DELAY);
            }
            for report in step {
                ok &= channel.set_feature(report);
            }
        }
        ok
    }

    pub fn close(&self) {
        self.channel().close();
    }
}

impl Drop for DarfonDevice {
    fn drop(&mut self) {
        self.close();
    }
}
