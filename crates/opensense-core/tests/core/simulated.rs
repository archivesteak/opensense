//! A fake laptop that answers the Acer WMI protocol with a simple thermal model, and the engine's view of it (C#'s
//! SimulatedLaptop.cs).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use opensense_contract::DateTime;
use opensense_contract::bios;
use opensense_contract::boot::PixelSize;
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, BatteryHealth, FanBehavior, GamingRecord, GpuMode, KeyboardEffect,
    KeyboardPayloadLayout, LightBarId, OperatingMode, RgbColor, SensorId,
};
use opensense_contract::monitoring::{ChipSensor, SensorStatus, ThermalLimits};
use opensense_core::engine::Machine;
use opensense_core::hardware::acer_protocol::*;
use opensense_core::hardware::acpi::AcpiTable;
use opensense_core::hardware::boot::{BootLogoFolder, BootLogoStore};
use opensense_core::hardware::firmware_events::FirmwareEvents;
use opensense_core::hardware::hid::bus::HidBus;
use opensense_core::hardware::keyboard_protocol::{self, KeyboardDirection};
use opensense_core::hardware::system_info::PowerSource;
use opensense_core::hardware::system_power::SystemPower;
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport, WmiValue};
use opensense_core::hardware::{light_bar_protocol, logo_protocol};
use opensense_core::monitoring::direct::DirectSensors;
use opensense_core::monitoring::{GpuClockControl, LoadMonitor};
use opensense_core::time::Clock;
use opensense_core::{Error, Result};

use crate::fake_hid::FakeHidBus;
use crate::fakes::{
    FakeFirmwareEvents, FakeGpuPowerState, FakeGpuSensor, FakePower, FakeSystemPower, bytes, int, lock, outputs,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulatedModel {
    /// 2021-style Nitro: CPU + GPU fans, CoolBoost, no operating modes.
    Nitro2021,
    /// 2022+ Nitro: operating modes and GPU MUX switch, no CoolBoost.
    Nitro2022,
    /// 2024 Predator: like the 2022 Nitro plus Turbo, a second GPU fan, a system fan that only reports its speed, Dust
    /// Defender, a seven-zone rear light bar (the Infinity Mirror) and a lid logo.
    Predator2024,
}

/// A small deterministic generator (the C# simulation used `Random(seed)`; nothing depends on its exact numbers).
struct Random(u64);

impl Random {
    fn next_u64(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_double(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// In `min..max`.
    fn next(&mut self, min: i64, max: i64) -> i64 {
        min + (self.next_u64() % (max - min) as u64) as i64
    }
}

const MIRROR_ZONES: usize = 7;
const ERROR: u64 = 0x01;

fn ok(value: u64) -> u64 {
    value << 8
}

/// What every stored BIOS change answers: the BIOS applies it at the next start.
const BIOS_RESTART: &str = "0x08 - Success and Reboot required to make function works";

const OFF_ON: [&str; 2] = ["Disabled", "Enabled"];

fn bios_options(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "Wi-Fi" | "Lid Open Resume" | "Type C" => Some(&OFF_ON),
        "Battery Threshold" => Some(&["10%", "20%", "30%"]),
        _ => None,
    }
}

const BIOS_DEFAULTS: [(&str, &str); 4] = [
    ("Wi-Fi", "Enabled"),
    ("Lid Open Resume", "Enabled"),
    ("Battery Threshold", "30%"),
    ("Type C", "Enabled"),
];

pub struct Simulation {
    model: SimulatedModel,
    random: Random,
    last: DateTime,

    cpu_temp: f64,
    gpu_temp: f64,
    cpu_load: f64,
    gpu_load: f64,
    load_target: f64,
    cpu_fan_pct: f64,
    gpu_fan_pct: f64,
    gpu2_fan_pct: f64,
    system_fan_pct: f64,
    cpu_behavior: FanBehavior,
    gpu_behavior: FanBehavior,
    gpu2_behavior: FanBehavior,
    cpu_custom: i32,
    gpu_custom: i32,
    gpu2_custom: i32,
    dust_defender_until: DateTime,
    cool_boost: bool,
    op_mode: OperatingMode,
    gpu_mode: GpuMode,
    /// Answered on every model, as on the AN515-57.
    boot_animation: u8,
    /// The BIOS setup's "Customize POST animation", on, as on the AN515-57.
    pub custom_boot_logo: u8,
    /// The AN515-57's answer until something picks a curve.
    pub fan_table: u8,

    // Keyboard state.
    pub backlight: Vec<u8>,
    zone_colors: [RgbColor; 4],
    zones_on: u64,
    windows_key: bool,
    lcd_overdrive: bool,
    backlight_timeout: i32,
    backlight_brightness: i32,

    // The Predator's BIOS settings (interface 2.94): a few of them, and the supervisor password the BIOS asks for.
    pub bios: BTreeMap<String, String>,
    /// The BIOS supervisor password; empty when none is set.
    pub bios_password: String,
    /// Whether the laptop's BIOS has a saved set of user defaults to load.
    pub has_bios_user_defaults: bool,

    // The Predator's lights: a rear bar of seven zones (the Infinity Mirror) and the lid logo.
    mirror_colors: [RgbColor; MIRROR_ZONES],
    mirror_zones_on: i32,
    pub light_bar_backlight: Vec<u8>,
    logo_color: u64,
    logo_behavior: u64,

    // Battery and USB power.
    pub health_mode: bool,
    calibrating: bool,
    /// The AN515-57's factory answer: never set.
    pub usb_charging: u64,

    /// The BIOS has the setup's switch for the custom boot logo, as the AN515-57 V1.17 has; without it, misc 8 answers
    /// 0xFF like any id the firmware lacks.
    pub custom_boot_logo_switch: bool,
}

/// A fake laptop that answers the Acer WMI protocol with a simple thermal model.
pub struct SimulatedTransport {
    state: Mutex<Simulation>,
    clock: Clock,
}

impl SimulatedTransport {
    /// How long a Dust Defender run takes here.
    pub const DUST_DEFENDER_RUN: Duration = Duration::from_secs(30);

    pub fn new(model: SimulatedModel, seed: u64, clock: Option<Clock>) -> Arc<SimulatedTransport> {
        let clock = clock.unwrap_or_else(opensense_core::time::system_clock);
        let last = clock();
        let red = RgbColor::new(255, 0, 0);
        let bios = [
            ("Wi-Fi", "Enabled"),
            ("Lid Open Resume", "Disabled"),
            ("Battery Threshold", "20%"),
            ("Type C", "Enabled"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let simulation = Simulation {
            model,
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            last,
            cpu_temp: 46.0,
            gpu_temp: 41.0,
            cpu_load: 8.0,
            gpu_load: 2.0,
            load_target: 10.0,
            cpu_fan_pct: 0.0,
            gpu_fan_pct: 0.0,
            gpu2_fan_pct: 0.0,
            system_fan_pct: 0.0,
            cpu_behavior: FanBehavior::Auto,
            gpu_behavior: FanBehavior::Auto,
            gpu2_behavior: FanBehavior::Auto,
            cpu_custom: 50,
            gpu_custom: 50,
            gpu2_custom: 50,
            dust_defender_until: opensense_core::time::NEVER,
            cool_boost: false,
            op_mode: OperatingMode::Balanced,
            gpu_mode: GpuMode::Hybrid,
            boot_animation: 1,
            custom_boot_logo: 1,
            fan_table: 0,
            backlight: keyboard_protocol::backlight_payload(
                KeyboardEffect::Static,
                0,
                100,
                KeyboardDirection::Right,
                RgbColor::WHITE,
                KeyboardPayloadLayout::NitroSense,
            )
            .to_vec(),
            zone_colors: [red; 4],
            zones_on: 0xF,
            windows_key: true,
            lcd_overdrive: false,
            backlight_timeout: keyboard_protocol::AUTO_OFF_SECONDS,
            backlight_brightness: 100,
            bios,
            bios_password: String::new(),
            has_bios_user_defaults: false,
            mirror_colors: [RgbColor::BLACK; MIRROR_ZONES],
            mirror_zones_on: (1 << MIRROR_ZONES) - 1,
            light_bar_backlight: vec![0; 16],
            logo_color: 0,
            logo_behavior: 0,
            health_mode: false,
            calibrating: false,
            usb_charging: 0x6400,
            custom_boot_logo_switch: true,
        };
        Arc::new(SimulatedTransport {
            state: Mutex::new(simulation),
            clock,
        })
    }

    pub fn state(&self) -> MutexGuard<'_, Simulation> {
        lock(&self.state)
    }

    /// Current simulated CPU / GPU utilisation in percent.
    pub fn loads(&self) -> (Option<f64>, Option<f64>) {
        let now = (self.clock)();
        let mut s = self.state();
        s.step(now);
        (Some(s.cpu_load.clamp(0.0, 100.0)), Some(s.gpu_load.clamp(0.0, 100.0)))
    }

    /// The value the BIOS holds for a setting.
    pub fn bios_value(&self, name: &str) -> String {
        self.state().bios[name].clone()
    }

    pub fn bios_password(&self) -> String {
        self.state().bios_password.clone()
    }

    /// Colour zone `zone` (1..4) currently shows, or None when the zone is off.
    pub fn zone_color(&self, zone: i32) -> Option<RgbColor> {
        let s = self.state();
        (s.zones_on & (1 << (zone - 1)) != 0).then(|| s.zone_colors[(zone - 1) as usize])
    }

    /// The current 16-byte keyboard backlight record.
    pub fn backlight(&self) -> Vec<u8> {
        self.state().backlight.clone()
    }

    /// Someone else (Acer's agent) sets the keyboard backlight.
    pub fn overwrite_backlight(&self, payload: &[u8]) {
        self.state().backlight = payload.to_vec();
    }

    /// What Infinity Mirror zone `zone` (1..7) shows, or None when it is off.
    pub fn mirror_color(&self, zone: i32) -> Option<RgbColor> {
        let s = self.state();
        ((s.mirror_zones_on >> (zone - 1)) & 1 != 0).then(|| s.mirror_colors[(zone - 1) as usize])
    }

    /// The last effect record sent to the light bars.
    pub fn light_bar_backlight(&self) -> Vec<u8> {
        self.state().light_bar_backlight.clone()
    }

    /// The logo's last `SetGamingLEDColor` and `SetGamingLEDBehavior` inputs.
    pub fn logo(&self) -> (u64, u64) {
        let s = self.state();
        (s.logo_color, s.logo_behavior)
    }

    /// The fan curve the embedded controller runs (0 until something picks one).
    pub fn fan_table(&self) -> u8 {
        self.state().fan_table
    }

    /// The BIOS setup's switch for the custom boot logo.
    pub fn custom_boot_logo_shown(&self) -> bool {
        self.state().custom_boot_logo == 1
    }
}

impl Simulation {
    /// 2022 and later: operating modes and a GPU switch instead of CoolBoost.
    fn is_2022(&self) -> bool {
        matches!(self.model, SimulatedModel::Nitro2022 | SimulatedModel::Predator2024)
    }

    fn is_predator(&self) -> bool {
        self.model == SimulatedModel::Predator2024
    }

    /// Like the real AN515-57: bitmap at bit 24 lists CPU temp, CPU fan, system temp, GPU fan, GPU temp. The Predator
    /// adds the system fan (sensor 4) and the second GPU fan (sensor 9).
    fn sensor_mask(&self) -> u64 {
        (if self.is_predator() { 0x227 | 0x8 | 0x100 } else { 0x227 }) << 24
    }

    fn dust_defender_going(&self, now: DateTime) -> bool {
        now < self.dust_defender_until
    }

    fn sys_info(&mut self, input: u64) -> u64 {
        if input == SUPPORTED_SENSORS_QUERY {
            return self.sensor_mask();
        }
        if input == BATTERY_STATUS_QUERY {
            return 1 << 40; // battery boost available
        }
        if input & 0xFF != 0x01 {
            return ERROR;
        }
        let predator = self.is_predator();
        match SensorId::from_number(((input >> 8) & 0xFF) as i64) {
            Some(SensorId::CpuTemperature) => ok(self.cpu_temp.round() as u64),
            Some(SensorId::GpuTemperature) => ok(if self.gpu_load < 3.0 && self.gpu_mode == GpuMode::Hybrid {
                0
            } else {
                self.gpu_temp.round() as u64
            }),
            Some(SensorId::CpuFanSpeed) => ok(self.rpm(self.cpu_fan_pct)),
            Some(SensorId::GpuFanSpeed) => ok(self.rpm(self.gpu_fan_pct)),
            Some(SensorId::Gpu2FanSpeed) if predator => ok(self.rpm(self.gpu2_fan_pct)),
            Some(SensorId::SystemFanSpeed) if predator => ok(self.rpm(self.system_fan_pct)),
            Some(SensorId::SystemTemperature) => ok(((self.cpu_temp + self.gpu_temp) / 2.0 - 6.0).round() as u64),
            _ => ok(0), // real firmware answers "ok, 0" for sensors it does not have
        }
    }

    fn get_behavior(&self, input: u64) -> u64 {
        let mut value = 0u64;
        if input & 0x1 != 0 {
            value |= self.cpu_behavior as u64;
        }
        if input & 0x8 != 0 {
            value |= (self.gpu_behavior as u64) << 6;
        }
        if self.is_predator() && input & 0x10 != 0 {
            value |= (self.gpu2_behavior as u64) << 8;
        }
        ok(value)
    }

    fn rpm(&mut self, pct: f64) -> u64 {
        if pct < 1.0 {
            0
        } else {
            (pct / 100.0 * 5800.0 + self.random.next(-40, 40) as f64) as u64
        }
    }

    fn set_behavior(&mut self, input: u64) -> u64 {
        let behavior = |shift: u32| FanBehavior::from_number(((input >> shift) & 0x3) as i64);
        if input & 0x1 != 0 {
            self.cpu_behavior = behavior(16).unwrap_or(FanBehavior::Auto);
        }
        if input & 0x8 != 0 {
            self.gpu_behavior = behavior(22).unwrap_or(FanBehavior::Auto);
        }
        if input & 0x10 != 0 {
            if !self.is_predator() {
                return ERROR;
            }
            self.gpu2_behavior = behavior(24).unwrap_or(FanBehavior::Auto);
        }
        0
    }

    fn set_speed(&mut self, input: u64) -> u64 {
        let pct = ((input >> 8) & 0xFF).min(100) as i32;
        match input & 0xFF {
            1 => self.cpu_custom = pct,
            4 => self.gpu_custom = pct,
            5 if self.is_predator() => self.gpu2_custom = pct,
            _ => return ERROR,
        }
        0
    }

    fn get_misc(&self, setting: u64) -> u64 {
        let is_2022 = self.is_2022();
        match setting {
            0x0B if is_2022 => ok(self.op_mode as u64),
            0x0A if is_2022 => ok((1 << OperatingMode::Quiet as u64)
                | (1 << OperatingMode::Balanced as u64)
                | (1 << OperatingMode::Performance as u64)
                | if self.is_predator() {
                    1 << OperatingMode::Turbo as u64
                } else {
                    0
                }),
            // A bit per mode, as the BIOS answers: hybrid and discrete (3), and automatic selection with them (7, the
            // 2025 Predators).
            0x09 => ok(if self.is_predator() {
                7
            } else if is_2022 {
                3
            } else {
                0
            }),
            0x02 if is_2022 => ok(self.gpu_mode as u64),
            0x06 => ok(self.boot_animation as u64),
            0x08 => ok(if self.custom_boot_logo_switch {
                self.custom_boot_logo as u64
            } else {
                0xFF
            }),
            _ => ERROR,
        }
    }

    fn set_misc(&mut self, setting: u64, value: u8) -> u64 {
        match setting {
            0x0B if self.is_2022() && OperatingMode::from_number(value as i64).is_some() => {
                self.op_mode = OperatingMode::from_number(value as i64).unwrap();
            }
            0x02 if self.is_2022()
                && GpuMode::from_number(value as i64)
                    .is_some_and(|m| m != GpuMode::Automatic || self.is_predator()) =>
            {
                self.gpu_mode = GpuMode::from_number(value as i64).unwrap();
            }
            0x06 if value <= 1 => self.boot_animation = value,
            0x08 if self.custom_boot_logo_switch && value <= 1 => self.custom_boot_logo = value,
            _ => return ERROR,
        }
        0
    }

    fn get_zone_color(&self, input: u64) -> u64 {
        if input & 0xF == 0 || input & !0xF != 0 {
            return 2;
        }
        let color = self.zone_colors[(input & 0xF).trailing_zeros() as usize];
        ok(color.r as u64 | (color.g as u64) << 8 | (color.b as u64) << 16)
    }

    fn set_zone_color(&mut self, input: u64) -> u64 {
        let mask = input & 0xF;
        for (zone, color) in self.zone_colors.iter_mut().enumerate().take(4) {
            if mask & (1 << zone) != 0 {
                *color = RgbColor::new((input >> 8) as u8, (input >> 16) as u8, (input >> 24) as u8);
            }
        }
        if mask == 0 { ERROR } else { 0 }
    }

    fn set_zones(&mut self, input: u64) -> u64 {
        if input & 0xFF != 0x08 {
            return ERROR;
        }
        self.zones_on = (input >> 40) & 0xF;
        0
    }

    /// The 16-byte layout's answer (without the status): only the rear bar, two zone fields per zone.
    fn mirror_layout(&self) -> Vec<u8> {
        let mut output = vec![0u8; 15];
        output[5..11].fill(0xFF); // no front, left or right bar
        let mut fields = 0i32;
        for zone in 0..8 {
            fields |= (if zone >= MIRROR_ZONES {
                0b11
            } else {
                (self.mirror_zones_on >> zone) & 1
            }) << (zone * 2);
        }
        output[11] = fields as u8;
        output[12] = (fields >> 8) as u8;
        output
    }

    fn set_mirror_zones(&mut self, input: &[u8]) -> u64 {
        // Only the rear bar exists; the others' bytes must be 0xFF (left alone).
        if input[6..12].iter().any(|b| *b != 0xFF) {
            return ERROR;
        }
        let fields = input[12] as i32 | (input[13] as i32) << 8;
        self.mirror_zones_on = 0;
        for zone in 0..MIRROR_ZONES {
            self.mirror_zones_on |= ((fields >> (zone * 2)) & 1) << zone;
        }
        0
    }

    fn set_mirror_color(&mut self, input: u64) -> u64 {
        let bar = (input >> 32) & 0xFF;
        let zone_bits = (input >> 40) & 0xFF;
        if !self.is_predator() || bar != LightBarId::Rear as u64 || zone_bits == 0 || input & 0xFF != 0 {
            return ERROR;
        }
        let zone = zone_bits.trailing_zeros() as usize;
        if zone >= MIRROR_ZONES {
            return ERROR;
        }
        self.mirror_colors[zone] = RgbColor::new((input >> 8) as u8, (input >> 16) as u8, (input >> 24) as u8);
        0
    }

    fn set_profile(&mut self, input: u64) -> u64 {
        match input & 0xFF {
            0x02 => self.windows_key = (input >> 24) & 1 == 1,
            0x10 => self.lcd_overdrive = (input >> 48) & 1 == 1,
            _ => return ERROR,
        }
        0
    }

    fn set_usb_charging(&mut self, input: u64) -> u64 {
        let state = (input >> 8) & 0xFF;
        let floor = (input >> 16) & 0xFF;
        if !matches!(state, 0x0F | 0x1F) || !matches!(floor, 10 | 20 | 30) {
            return 0xE4;
        }
        self.usb_charging = input & !0xFF;
        0
    }

    fn bios_method(&mut self, method: &str, args: &BTreeMap<String, WmiValue>) -> String {
        if crate::fakes::text(args, "Password") != self.bios_password {
            return "0x02 - Incorrect Password".to_owned();
        }
        match method {
            "SetBiosSetting" => {
                let item = crate::fakes::text(args, "BiosItem").to_owned();
                let value = crate::fakes::text(args, "BiosNewSetting").to_owned();
                if item == bios::SUPERVISOR_PASSWORD {
                    self.bios_password = value;
                } else if bios_options(&item).is_some_and(|o| o.contains(&value.as_str())) {
                    self.bios.insert(item, value);
                } else {
                    return "0x03 - Incorrect Parameters".to_owned();
                }
                BIOS_RESTART.to_owned()
            }
            "LoadBIOSDefault" => {
                for (name, value) in BIOS_DEFAULTS {
                    self.bios.insert(name.to_owned(), value.to_owned());
                }
                BIOS_RESTART.to_owned()
            }
            "LoadUserDefault" if self.has_bios_user_defaults => {
                self.bios.insert("Wi-Fi".to_owned(), "Disabled".to_owned());
                BIOS_RESTART.to_owned()
            }
            _ => "0x01 - Control method not support".to_owned(),
        }
    }

    /// Advances the thermal model to `now`.
    fn step(&mut self, now: DateTime) {
        let dt = (opensense_core::time::between(self.last, now).as_secs_f64()).clamp(0.0, 5.0);
        self.last = now;
        if dt <= 0.0 {
            return;
        }

        // Load: drifts toward a target that occasionally jumps (idle / browsing / gaming bursts).
        if self.random.next_double() < dt / 12.0 {
            let r = self.random.next_double();
            self.load_target = if r < 0.45 {
                6.0
            } else if r < 0.75 {
                28.0
            } else {
                85.0
            };
        }
        let jitter = self.random.next_double() * 8.0 - 4.0;
        self.cpu_load = approach(self.cpu_load, self.load_target + jitter, dt, 1.5);
        let gpu_target = if self.load_target > 60.0 {
            92.0
        } else if self.load_target > 20.0 {
            12.0
        } else {
            0.0
        };
        self.gpu_load = approach(self.gpu_load, gpu_target, dt, 2.0);

        let mode_heat = match self.op_mode {
            OperatingMode::Quiet => 0.8,
            OperatingMode::Performance => 1.15,
            OperatingMode::Turbo => 1.25,
            _ => 1.0,
        };
        self.cpu_fan_pct = approach(
            self.cpu_fan_pct,
            self.fan_target(self.cpu_behavior, self.cpu_custom, self.cpu_temp),
            dt,
            1.2,
        );
        self.gpu_fan_pct = approach(
            self.gpu_fan_pct,
            self.fan_target(self.gpu_behavior, self.gpu_custom, self.gpu_temp),
            dt,
            1.2,
        );
        self.gpu2_fan_pct = approach(
            self.gpu2_fan_pct,
            self.fan_target(self.gpu2_behavior, self.gpu2_custom, self.gpu_temp),
            dt,
            1.2,
        );
        let average = (self.cpu_temp + self.gpu_temp) / 2.0;
        self.system_fan_pct = approach(
            self.system_fan_pct,
            self.fan_target(FanBehavior::Auto, 0, average),
            dt,
            1.2,
        );

        let cpu_eq = 36.0 + self.cpu_load * 0.62 * mode_heat - (self.cpu_fan_pct - 35.0) * 0.2;
        let gpu_eq = 34.0 + self.gpu_load * 0.5 * mode_heat - (self.gpu_fan_pct - 35.0) * 0.16;
        self.cpu_temp = approach(self.cpu_temp, cpu_eq, dt, 6.0).clamp(30.0, 99.0);
        self.gpu_temp = approach(self.gpu_temp, gpu_eq, dt, 9.0).clamp(30.0, 92.0);
    }

    /// Custom boosts Auto: it moves the fan `custom` % of the way to full speed, counted like the real embedded
    /// controller in whole tens of the percentage and of the room left above Auto, both rounded down.
    fn fan_target(&self, behavior: FanBehavior, custom: i32, temp: f64) -> f64 {
        let floor = if temp < 45.0 { 0.0 } else { 22.0 };
        let auto = ((temp - 42.0) * 1.9 + 22.0 + if self.cool_boost { 15.0 } else { 0.0 }).clamp(floor, 100.0);
        match behavior {
            FanBehavior::Max => 100.0,
            FanBehavior::Custom if custom >= 100 => 100.0,
            FanBehavior::Custom => auto + (custom / 10) as f64 * ((100.0 - auto) / 10.0).floor(),
            _ => auto,
        }
    }
}

fn approach(value: f64, target: f64, dt: f64, tau: f64) -> f64 {
    value + (target - value) * (1.0 - (-dt / tau).exp())
}

fn integer_arg(args: &BTreeMap<String, WmiValue>, name: &str) -> u64 {
    crate::fakes::integer(args, name)
}

impl WmiTransport for SimulatedTransport {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        let predator = self.state().is_predator();
        Ok(matches!(class, GAMING_CLASS | ACTION_CLASS | BATTERY_CLASS)
            || (predator && (class == bios::METHOD_CLASS || class == bios::LIST_CLASS)))
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        let now = (self.clock)();
        let mut s = self.state();
        s.step(now);
        let predator = s.is_predator();
        let is_2022 = s.is_2022();
        Ok(match (class, method) {
            (GAMING_CLASS, "GetGamingSysInfo") => s.sys_info(input & 0xFFFF_FFFF),
            (GAMING_CLASS, "SetGamingFanBehavior") => s.set_behavior(input),
            (GAMING_CLASS, "SetGamingFanSpeed") => s.set_speed(input),
            (GAMING_CLASS, "GetGamingFanBehavior") => s.get_behavior(input),
            // Like the real firmware: the last boost written, not what the fan is doing.
            (GAMING_CLASS, "GetGamingFanSpeed") => match input & 0xFF {
                1 => ok(s.cpu_custom as u64),
                4 => ok(s.gpu_custom as u64),
                5 if predator => ok(s.gpu2_custom as u64),
                _ => ERROR,
            },
            (GAMING_CLASS, "GetGamingMiscSetting") => s.get_misc(input & 0xFF),
            (GAMING_CLASS, "SetGamingMiscSetting") => s.set_misc(input & 0xFF, (input >> 8) as u8),
            (GAMING_CLASS, "SetGamingRgbKb") if (input >> 32) & 0xFF != 0 => s.set_mirror_color(input),
            (GAMING_CLASS, "SetGamingRgbKb") => s.set_zone_color(input),
            (GAMING_CLASS, "GetGamingRgbKb") => s.get_zone_color(input),
            (GAMING_CLASS, "SetGamingFanTable") => {
                // Like the AN515-57 V1.17, which keeps byte 0 whatever it is.
                s.fan_table = input as u8;
                0
            }
            (GAMING_CLASS, "GetGamingLEDBehavior") if input == logo_protocol::GROUP => {
                if predator {
                    0
                } else {
                    1
                }
            }
            (GAMING_CLASS, "SetGamingLEDColor") if predator && input & 0xFF == logo_protocol::GROUP => {
                s.logo_color = input;
                0
            }
            (GAMING_CLASS, "SetGamingLEDBehavior") if predator && input & 0xFF == logo_protocol::GROUP => {
                s.logo_behavior = input;
                0
            }
            (GAMING_CLASS, "SetGamingLED") => s.set_zones(input),
            (GAMING_CLASS, "GetGamingProfile") if input == keyboard_protocol::PROFILE_QUERY => {
                ((s.windows_key as u64) << 24) | (1 << 32) | ((s.lcd_overdrive as u64) << 48)
            }
            (GAMING_CLASS, "SetGamingProfile") => s.set_profile(input),
            (ACTION_CLASS, "GetFunction") if input & 0xFF == 0x01 && input & 0x80000 != 0 => {
                ((s.backlight_brightness as u64) << 32) | ((s.backlight_timeout as u64) << 40)
            }
            (ACTION_CLASS, "SetFunction") if input & 0xFF == 0x02 && input & 0x80000 != 0 => {
                s.backlight_brightness = ((input >> 32) & 0xFF) as i32;
                s.backlight_timeout = ((input >> 40) & 0xFF) as i32;
                0
            }
            (ACTION_CLASS, "GetFunction") if input == USB_CHARGING_QUERY => s.usb_charging,
            (ACTION_CLASS, "SetFunction") if input & 0xFF == 0x04 => s.set_usb_charging(input),
            // Every sub-function of function 7 answers, as on the AN515-57; byte 3 says what there is.
            (ACTION_CLASS, "GetFunction") if input == DUST_DEFENDER_QUERY => {
                (if predator { 1 << 24 } else { 0 }) | ok(0x100)
            }
            (ACTION_CLASS, "GetFunction") if input == DUST_DEFENDER_STATUS_QUERY => {
                (if s.dust_defender_going(now) { 1 << 24 } else { 0 }) | ok(0x100)
            }
            (ACTION_CLASS, "SetFunction") if predator && input == DUST_DEFENDER_START_INPUT => {
                if !s.dust_defender_going(now) {
                    s.dust_defender_until = opensense_core::time::add(now, SimulatedTransport::DUST_DEFENDER_RUN);
                }
                0
            }
            (ACTION_CLASS, "GetFunction") if !is_2022 && input == COOL_BOOST_GET_INPUT => ok(s.cool_boost as u64),
            (ACTION_CLASS, "SetFunction") if !is_2022 && input & 0xFFFF == 0x07 => {
                s.cool_boost = (input >> 16) & 1 == 1;
                0
            }
            _ => ERROR,
        })
    }

    fn invoke_array(&self, _class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        let mut s = self.state();
        let predator = s.is_predator();
        Ok(match (method, input) {
            // Byte 9 is the device: 2 the light bars (PredatorSense's layout), else the keyboard.
            ("SetGamingKBBacklight", Some(input))
                if input.len() == 16 && input[9] == light_bar_protocol::BACKLIGHT_DEVICE =>
            {
                if !predator {
                    return Ok(WmiArrayResult::new(ERROR, None));
                }
                s.light_bar_backlight = input.to_vec();
                WmiArrayResult::new(0, None)
            }
            ("SetGamingKBBacklight", Some(input)) if input.len() == 16 => {
                s.backlight = input.to_vec();
                WmiArrayResult::new(0, None)
            }
            ("GetGamingKBBacklight", _) => WmiArrayResult::new(0, Some(s.backlight.clone())),
            ("SetGamingLED", Some(input))
                if input.len() == 16 && input[0] == light_bar_protocol::ON_OFF_GROUP && predator =>
            {
                WmiArrayResult::new(s.set_mirror_zones(input), None)
            }
            ("SetGamingLED", Some(input)) if input.len() >= 8 => {
                WmiArrayResult::new(s.set_zones(u64::from_le_bytes(input[..8].try_into().unwrap())), None)
            }
            _ => WmiArrayResult::new(ERROR, None),
        })
    }

    /// Like the AN515-57: the 80 % limit and calibration.
    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        let mut s = self.state();
        let args: BTreeMap<String, WmiValue> = inputs.iter().map(|a| (a.name.clone(), a.value.clone())).collect();
        let gm_input = || integer_arg(&args, "gmInput");
        match (class, method) {
            (BATTERY_CLASS, "GetBatteryHealthControlStatus") => Ok(outputs(&[
                ("uFunctionList", int(3)),
                (
                    "uFunctionStatus",
                    bytes(&[s.health_mode as u8, s.calibrating as u8, 0, 0, 0]),
                ),
                ("uReturn", bytes(&[0, 0])),
            ])),
            (BATTERY_CLASS, "SetBatteryHealthControl") => {
                let on = integer_arg(&args, "uFunctionStatus") == 1;
                match integer_arg(&args, "uFunctionMask") {
                    1 => s.health_mode = on,
                    2 => s.calibrating = on,
                    _ => return Ok(outputs(&[("uReturn", int(1)), ("uReservedOut", int(0))])),
                }
                Ok(outputs(&[("uReturn", int(0)), ("uReservedOut", int(0))]))
            }
            // Firmware with light bars declares the answer as a byte array; the AN515-57's is an integer (status 2).
            (GAMING_CLASS, "GetGamingLED") if gm_input() == light_bar_protocol::LAYOUT_QUERY => {
                Ok(if s.is_predator() {
                    outputs(&[("gmReturn", int(0)), ("gmOutput", WmiValue::Bytes(s.mirror_layout()))])
                } else {
                    outputs(&[("gmOutput", int(2))])
                })
            }
            // The keyboard's zone switches, as the AN515-57 answers them (all four on: 0xF0000000000).
            (GAMING_CLASS, "GetGamingLED") if gm_input() == keyboard_protocol::ZONE_ENABLE_QUERY => {
                Ok(outputs(&[("gmOutput", int(s.zones_on << 40))]))
            }
            (GAMING_CLASS, "GetGamingFanTable") => Ok(outputs(&[("gmOutput", int(ok(s.fan_table as u64)))])),
            (bios::METHOD_CLASS, _) if s.is_predator() => {
                Ok(outputs(&[("Return", WmiValue::Text(s.bios_method(method, &args)))]))
            }
            _ => Err(Error::Wmi(format!("{class}.{method} is not simulated."))),
        }
    }

    /// The list as the BIOS gives it: a setting it lacks is an empty string, a password has no values.
    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        let s = self.state();
        if !s.is_predator() || class != bios::LIST_CLASS || property != bios::LIST_PROPERTY {
            return Ok(Vec::new());
        }
        // In the order the C# dictionary listed them.
        let order = ["Wi-Fi", "Lid Open Resume", "Battery Threshold", "Type C"];
        let mut list: Vec<String> = order
            .iter()
            .map(|name| {
                let options: String = bios_options(name).unwrap().iter().map(|o| format!("{o};")).collect();
                format!("{name}, {}[{options}]", s.bios[*name])
            })
            .collect();
        list.push("Camera Shutter, ".to_owned());
        list.push(format!("{}, Unsupported", bios::SUPERVISOR_PASSWORD));
        Ok(list)
    }

    fn has_array_input(&self, _class: &str, method: &str) -> Result<bool> {
        Ok(method == "SetGamingKBBacklight")
    }
}

/// The engine's view of a [`SimulatedTransport`] laptop. Set its fields, then [`SimulatedMachine::share`] it.
pub struct SimulatedMachine {
    pub model: SimulatedModel,
    /// Another model name than the simulated model's.
    pub model_name: Option<String>,
    pub events: Arc<FakeFirmwareEvents>,
    pub power: Arc<FakePower>,
    pub system_power: Arc<FakeSystemPower>,
    /// The AN515-57's battery as Windows reported it (2026-09-25).
    pub battery: Option<BatteryHealth>,
    pub hid: Arc<FakeHidBus>,
    pub smbios: AcerSmbios,
    /// The BIOS has the setup's switch for the custom boot logo (see [`Simulation::custom_boot_logo_switch`]).
    pub custom_boot_logo_switch: bool,
    /// The setup's switch at start: on, as on the AN515-57.
    pub custom_boot_logo_shown: bool,
    /// An NVIDIA driver with clock offsets, and its GPU on; none unless a test gives one.
    pub gpu_clocks: Option<Arc<dyn GpuClockControl>>,
    /// The temperature that driver says the GPU is held under; none unless a test gives one.
    pub gpu_limit: Option<i32>,
    /// A folder standing in for the EFI system partition; none unless a test gives one.
    pub system_partition: Option<PathBuf>,
    pub free_space: Arc<Mutex<Option<u64>>>,
    pub screen: Mutex<Option<PixelSize>>,
    laptop: Mutex<Option<Arc<SimulatedTransport>>>,
}

impl SimulatedMachine {
    pub fn new(model: SimulatedModel) -> SimulatedMachine {
        SimulatedMachine {
            model,
            model_name: None,
            events: FakeFirmwareEvents::new(),
            power: FakePower::new(),
            system_power: FakeSystemPower::new(),
            battery: Some(BatteryHealth {
                design_capacity: 58751,
                full_charge_capacity: 37853,
                cycle_count: Some(74),
                relative: false,
                manufacturer: Some("SMP".to_owned()),
                name: Some("AP18E7M".to_owned()),
            }),
            hid: FakeHidBus::new(),
            smbios: if model == SimulatedModel::Predator2024 {
                predator_smbios()
            } else {
                nitro_smbios()
            },
            custom_boot_logo_switch: true,
            custom_boot_logo_shown: true,
            gpu_clocks: None,
            gpu_limit: None,
            system_partition: None,
            free_space: Arc::new(Mutex::new(None)),
            screen: Mutex::new(Some(PixelSize::new(1920, 1080))),
            laptop: Mutex::new(None),
        }
    }

    pub fn share(self) -> Arc<SimulatedMachine> {
        Arc::new(self)
    }

    /// The firmware the engine opened last.
    pub fn laptop(&self) -> Arc<SimulatedTransport> {
        lock(&self.laptop)
            .clone()
            .expect("the engine has not opened the firmware")
    }
}

/// Acer's SMBIOS tables for the Predator: interface 2.91, RGB keyboard, EC light bars.
pub fn predator_smbios() -> AcerSmbios {
    AcerSmbios::new(
        Some(2),
        Some(0x5B),
        vec![
            AcerSmbiosRecord::new(0x08, 4),
            AcerSmbiosRecord::new(0x0A, 2),
            AcerSmbiosRecord::new(GamingRecord::LightBar as u8, 1),
        ],
        Vec::new(),
    )
}

/// The AN515-57's: interface 2.83, a four-zone RGB keyboard, operating modes, the backlight function 0x84.
pub fn nitro_smbios() -> AcerSmbios {
    AcerSmbios::new(
        Some(2),
        Some(0x53),
        vec![
            AcerSmbiosRecord::new(0x08, 4),
            AcerSmbiosRecord::new(0x0A, 2),
            AcerSmbiosRecord::new(0x0F, 1),
        ],
        vec![AcerSmbiosRecord::new(0x84, 8)],
    )
}

/// What the engine is given: a handle on the shared machine.
pub struct SharedMachine(pub Arc<SimulatedMachine>);

impl SimulatedMachine {
    pub fn boxed(self: &Arc<Self>) -> Box<dyn Machine> {
        Box::new(SharedMachine(self.clone()))
    }
}

impl Machine for SharedMachine {
    fn model(&self) -> Option<String> {
        let m = &self.0;
        Some(m.model_name.clone().unwrap_or_else(|| {
            match m.model {
                SimulatedModel::Nitro2022 => "Nitro AN515-58 (simulated)",
                SimulatedModel::Predator2024 => "Predator PHN16-72 (simulated)",
                SimulatedModel::Nitro2021 => "Nitro AN515-57 (simulated)",
            }
            .to_owned()
        }))
    }

    fn bios_version(&self) -> Option<String> {
        Some("simulated".to_owned())
    }

    /// Made up, in the format of an Acer label.
    fn serial_number(&self) -> Option<String> {
        Some("NHQ7PEU00A1230ABCD7600".to_owned())
    }

    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>> {
        let laptop = SimulatedTransport::new(self.0.model, 1, None);
        {
            let mut s = laptop.state();
            s.custom_boot_logo_switch = self.0.custom_boot_logo_switch;
            s.custom_boot_logo = self.0.custom_boot_logo_shown as u8;
        }
        *lock(&self.0.laptop) = Some(laptop.clone());
        Ok(laptop)
    }

    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents> {
        self.0.events.clone()
    }

    fn open_power_source(&self) -> Arc<dyn PowerSource> {
        self.0.power.clone()
    }

    fn open_system_power(&self) -> Arc<dyn SystemPower> {
        self.0.system_power.clone()
    }

    fn read_battery_health(&self) -> Option<BatteryHealth> {
        self.0.battery.clone()
    }

    fn open_hid(&self) -> Result<Arc<dyn HidBus>> {
        Ok(self.0.hid.clone())
    }

    fn read_smbios(&self) -> AcerSmbios {
        self.0.smbios.clone()
    }

    fn read_acpi_tables(&self) -> Vec<AcpiTable> {
        Vec::new()
    }

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>> {
        let laptop = lock(&self.0.laptop)
            .clone()
            .ok_or_else(|| Error::Other("Open the firmware first.".to_owned()))?;
        Ok(Arc::new(SimulatedLoadMonitor(laptop)))
    }

    fn open_sensors(&self) -> Result<DirectSensors> {
        Ok(match &self.0.gpu_clocks {
            Some(clocks) => DirectSensors::new(
                None,
                Some(FakeGpuSensor::new(Some(62.0), self.0.gpu_limit)),
                Some(Arc::new(FakeGpuPowerState(Some(true)))),
                SensorStatus::NOT_USED,
                SensorStatus::new(ChipSensor::NvidiaDriver, None),
                Some(clocks.clone()),
                ThermalLimits::INTEL_CPU_DEFAULT,
            ),
            None => DirectSensors::none(),
        })
    }

    fn open_boot_logo(&self, _log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
        let root = self.0.system_partition.clone()?;
        let free_space = self.0.free_space.clone();
        Some(Arc::new(BootLogoFolder::new(
            root,
            Box::new(move || *lock(&free_space)),
        )))
    }

    fn read_internal_screen(&self) -> Option<PixelSize> {
        *lock(&self.0.screen)
    }
}

/// Reads the simulated laptop's load.
pub struct SimulatedLoadMonitor(pub Arc<SimulatedTransport>);

impl LoadMonitor for SimulatedLoadMonitor {
    fn cpu_name(&self) -> Option<String> {
        Some("Intel Core i7-11800H (simulated)".to_owned())
    }

    fn gpu_name(&self) -> Option<String> {
        Some("NVIDIA GeForce RTX 3060 Laptop GPU (simulated)".to_owned())
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        self.0.loads()
    }
}
