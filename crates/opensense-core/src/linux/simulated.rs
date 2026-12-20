//! Realistic simulated Acer laptop (`Acer Predator Helios Neo 16 (Simulated)`) for running and testing the full
//! OpenSense engine, daemon, and Linux UI without Acer hardware.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opensense_contract::bios;
use opensense_contract::boot::PixelSize;
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, BatteryHealth, FanBehavior, GamingRecord, GpuMode, KeyboardEffect,
    KeyboardPayloadLayout, LightBarId, OperatingMode, RgbColor, SensorId,
};
use opensense_contract::monitoring::{ChipSensor, SensorStatus, ThermalLimits};
use opensense_contract::settings::SavedPowerScheme;

use crate::engine::Machine;
use crate::error::{Error, Result};
use crate::hardware::acer_protocol::*;
use crate::hardware::acpi::AcpiTable;
use crate::hardware::boot::{BootLogoFolder, BootLogoStore};
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEventHandler, FirmwareEvents};
use crate::hardware::hid::bus::{HidBus, UnavailableHidBus};
use crate::hardware::keyboard_protocol::{self, KeyboardDirection};
use crate::hardware::system_info::{PowerSource, PowerStatus};
use crate::hardware::system_power::{PowerOverride, SystemPower};
use crate::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport, WmiValue};
use crate::hardware::{light_bar_protocol, logo_protocol};
use crate::monitoring::direct::DirectSensors;
use crate::monitoring::{GpuPowerState, LoadMonitor, TemperatureSensor};

const MODEL_NAME: &str = "Acer Predator Helios Neo 16 (Simulated)";
const BIOS_VERSION: &str = "V1.28";
const SERIAL_NUMBER: &str = "NHQKPAA0013420ABCD7600";
const CPU_NAME: &str = "Intel Core i7-13700HX (Simulated)";
const GPU_NAME: &str = "NVIDIA GeForce RTX 4060 Laptop GPU (Simulated)";
const REAR_BAR_ZONES: usize = 7;
const DUST_DEFENDER_DURATION: Duration = Duration::from_secs(30);
const INITIAL_ZONE_COLORS: [RgbColor; 4] = [
    RgbColor::new(0xFF, 0x2A, 0x2A), // Zone 1: vivid OpenSense crimson
    RgbColor::new(0xFF, 0x4D, 0x1A), // Zone 2: ember orange-red
    RgbColor::new(0xFF, 0x1E, 0x56), // Zone 3: neon ruby-rose
    RgbColor::new(0xD9, 0x1C, 0x42), // Zone 4: deep predator crimson
];
const INITIAL_BAR_COLORS: [RgbColor; REAR_BAR_ZONES] = [
    RgbColor::new(0xD9, 0x1C, 0x42),
    RgbColor::new(0xFF, 0x2A, 0x2A),
    RgbColor::new(0xFF, 0x3D, 0x22),
    RgbColor::new(0xFF, 0x52, 0x1A),
    RgbColor::new(0xFF, 0x38, 0x32),
    RgbColor::new(0xFF, 0x1E, 0x56),
    RgbColor::new(0xD9, 0x1C, 0x42),
];
const ERROR: u64 = 0x01;
const BIOS_RESTART: &str = "0x08 - Success and Reboot required to make function works";

const OFF_ON: [&str; 2] = ["Disabled", "Enabled"];
const BIOS_ORDER: [&str; 6] = [
    "Wi-Fi",
    "Lid Open Resume",
    "Battery Threshold",
    "Type C",
    "Fast Boot",
    "Wake on LAN",
];

fn bios_options(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "Wi-Fi" | "Lid Open Resume" | "Type C" | "Fast Boot" | "Wake on LAN" => Some(&OFF_ON),
        "Battery Threshold" => Some(&["10%", "20%", "30%"]),
        _ => None,
    }
}

fn ok(value: u64) -> u64 {
    value << 8
}

fn int_arg(args: &BTreeMap<String, WmiValue>, name: &str) -> u64 {
    args.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| match v {
            WmiValue::Integer(n) => Some(*n),
            _ => None,
        })
        .unwrap_or(0)
}

fn text_arg<'a>(args: &'a BTreeMap<String, WmiValue>, name: &str) -> &'a str {
    args.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| match v {
            WmiValue::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn approach(value: f64, target: f64, dt: f64, tau: f64) -> f64 {
    value + (target - value) * (1.0 - (-dt / tau).exp())
}

struct XorShift(u64);

impl XorShift {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range_i64(&mut self, min: i64, max: i64) -> i64 {
        min + (self.next_u64() % (max - min) as u64) as i64
    }
}

struct SimState {
    rng: XorShift,
    last_step: Instant,
    phase: f64,
    cpu_temp: f64,
    gpu_temp: f64,
    cpu_load: f64,
    gpu_load: f64,
    cpu_fan_pct: f64,
    gpu_fan_pct: f64,
    system_fan_pct: f64,
    cpu_behavior: FanBehavior,
    gpu_behavior: FanBehavior,
    cpu_custom: i32,
    gpu_custom: i32,
    dust_defender_until: Option<Instant>,
    cool_boost: bool,
    operating_mode: OperatingMode,
    gpu_mode: GpuMode,
    boot_animation: bool,
    custom_boot_logo: bool,
    fn_lock: bool,
    windows_key: bool,
    lcd_overdrive: bool,
    backlight: Vec<u8>,
    zone_colors: [RgbColor; 4],
    zones_on: u64,
    backlight_timeout: i32,
    backlight_brightness: i32,
    bar_colors: [RgbColor; REAR_BAR_ZONES],
    bar_zones_on: u8,
    bar_backlight: Vec<u8>,
    health_mode: bool,
    calibrating: bool,
    usb_charging: u64,
    bios_values: BTreeMap<String, String>,
    bios_password: String,
    event_handler: Option<FirmwareEventHandler>,
}

impl SimState {
    fn new() -> Self {
        let bios_values = [
            ("Wi-Fi", "Enabled"),
            ("Lid Open Resume", "Enabled"),
            ("Battery Threshold", "20%"),
            ("Type C", "Enabled"),
            ("Fast Boot", "Enabled"),
            ("Wake on LAN", "Disabled"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

        Self {
            rng: XorShift(0x5EED_ACED_2026_0001),
            last_step: Instant::now(),
            phase: 0.0,
            cpu_temp: 61.0,
            gpu_temp: 51.0,
            cpu_load: 33.5,
            gpu_load: 23.5,
            cpu_fan_pct: 55.0,
            gpu_fan_pct: 53.5,
            system_fan_pct: 52.0,
            cpu_behavior: FanBehavior::Auto,
            gpu_behavior: FanBehavior::Auto,
            cpu_custom: 50,
            gpu_custom: 50,
            dust_defender_until: None,
            cool_boost: false,
            operating_mode: OperatingMode::Balanced,
            gpu_mode: GpuMode::Hybrid,
            boot_animation: true,
            custom_boot_logo: true,
            fn_lock: false,
            windows_key: true,
            lcd_overdrive: true,
            backlight: keyboard_protocol::backlight_payload(
                KeyboardEffect::Static,
                0,
                100,
                KeyboardDirection::Right,
                INITIAL_ZONE_COLORS[0],
                KeyboardPayloadLayout::PredatorSense,
            )
            .to_vec(),
            zone_colors: INITIAL_ZONE_COLORS,
            zones_on: 0x0F,
            backlight_timeout: keyboard_protocol::AUTO_OFF_SECONDS,
            backlight_brightness: 100,
            bar_colors: INITIAL_BAR_COLORS,
            bar_zones_on: (1 << REAR_BAR_ZONES) - 1,
            bar_backlight: vec![0; 16],
            health_mode: false,
            calibrating: false,
            usb_charging: usb_charging_input(true, 20) & !0xFF,
            bios_values,
            bios_password: String::new(),
            event_handler: None,
        }
    }

    fn dust_defender_running(&mut self, now: Instant) -> bool {
        if let Some(until) = self.dust_defender_until {
            if now < until {
                return true;
            }
            self.dust_defender_until = None;
        }
        false
    }

    fn step(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_step).as_secs_f64().clamp(0.0, 5.0);
        self.last_step = now;
        if dt <= 0.0 {
            return;
        }

        self.phase += dt;
        let wave_a = (self.phase * 0.45).sin();
        let wave_b = (self.phase * 0.19 + 1.3).sin();
        let wave_c = (self.phase * 0.31 + 0.7).cos();

        let cpu_jitter = self.rng.next_f64() * 3.0 - 1.5;
        let gpu_jitter = self.rng.next_f64() * 2.0 - 1.0;
        let cpu_load_target = (33.5 + 6.5 * wave_a + 4.0 * wave_b + cpu_jitter).clamp(22.0, 45.0);
        let gpu_load_target = (23.5 + 5.0 * wave_c + 3.0 * wave_a + gpu_jitter).clamp(15.0, 32.0);
        self.cpu_load = approach(self.cpu_load, cpu_load_target, dt, 1.8);
        self.gpu_load = approach(self.gpu_load, gpu_load_target, dt, 2.2);

        let mode_heat = match self.operating_mode {
            OperatingMode::Eco => 0.70,
            OperatingMode::Quiet => 0.82,
            OperatingMode::Balanced => 1.00,
            OperatingMode::Performance => 1.15,
            OperatingMode::Turbo => 1.28,
        };
        let dust_active = self.dust_defender_running(now);
        self.cpu_fan_pct = approach(
            self.cpu_fan_pct,
            if dust_active {
                100.0
            } else {
                self.fan_target(self.cpu_behavior, self.cpu_custom, self.cpu_temp, 54.0)
            },
            dt,
            1.4,
        );
        self.gpu_fan_pct = approach(
            self.gpu_fan_pct,
            if dust_active {
                100.0
            } else {
                self.fan_target(self.gpu_behavior, self.gpu_custom, self.gpu_temp, 46.0)
            },
            dt,
            1.4,
        );
        let avg_temp = (self.cpu_temp + self.gpu_temp) * 0.5;
        self.system_fan_pct = approach(
            self.system_fan_pct,
            self.fan_target(FanBehavior::Auto, 0, avg_temp, 50.0),
            dt,
            1.6,
        );

        let cpu_eq = 43.5 + self.cpu_load * 0.56 * mode_heat - (self.cpu_fan_pct - 50.0) * 0.18 + 2.0 * wave_b;
        let gpu_eq = 39.5 + self.gpu_load * 0.49 * mode_heat - (self.gpu_fan_pct - 50.0) * 0.15 + 1.4 * wave_c;
        self.cpu_temp = approach(self.cpu_temp, cpu_eq, dt, 3.5).clamp(32.0, 97.0);
        self.gpu_temp = approach(self.gpu_temp, gpu_eq, dt, 4.5).clamp(30.0, 89.0);
    }

    fn fan_target(&self, behavior: FanBehavior, custom: i32, temp: f64, ref_temp: f64) -> f64 {
        let mode_floor = match self.operating_mode {
            OperatingMode::Eco => 28.0,
            OperatingMode::Quiet => 34.0,
            OperatingMode::Balanced => 51.0,
            OperatingMode::Performance => 64.0,
            OperatingMode::Turbo => 78.0,
        };
        let cool_boost_add = if self.cool_boost { 15.0 } else { 0.0 };
        let base_ramp = ((temp - ref_temp) * 0.55).clamp(0.0, 18.0);
        let hot_ramp = (temp - (ref_temp + 20.0)).max(0.0) * 2.2;
        let auto = (mode_floor + base_ramp + hot_ramp + cool_boost_add).clamp(mode_floor, 100.0);
        match behavior {
            FanBehavior::Max => 100.0,
            FanBehavior::Custom if custom >= 100 => 100.0,
            FanBehavior::Custom => {
                let pct = custom.clamp(0, 100) as f64 / 100.0;
                (auto + pct * (100.0 - auto)).clamp(mode_floor, 100.0)
            }
            _ => auto,
        }
    }

    fn rpm(&mut self, pct: f64) -> u64 {
        if pct < 1.0 {
            0
        } else {
            let jitter = self.rng.range_i64(-40, 41) as f64;
            ((pct / 100.0) * 6100.0 + jitter).clamp(0.0, 6800.0) as u64
        }
    }

    fn sensor_mask() -> u64 {
        // CPU temp (1), CPU fan (2), system temp (3), system fan (4), GPU fan (6), GPU temp (10).
        0x22F << 24
    }

    fn sys_info(&mut self, input: u64) -> u64 {
        if input == SUPPORTED_SENSORS_QUERY {
            return Self::sensor_mask();
        }
        if input == BATTERY_STATUS_QUERY {
            return 1 << 40;
        }
        if input & 0xFF != 0x01 {
            return ERROR;
        }
        match SensorId::from_number(((input >> 8) & 0xFF) as i64) {
            Some(SensorId::CpuTemperature) => ok(self.cpu_temp.round() as u64),
            Some(SensorId::GpuTemperature) => ok(self.gpu_temp.round() as u64),
            Some(SensorId::SystemTemperature) => ok(((self.cpu_temp + self.gpu_temp) * 0.5 - 5.0).round() as u64),
            Some(SensorId::CpuFanSpeed) => ok(self.rpm(self.cpu_fan_pct)),
            Some(SensorId::GpuFanSpeed) => ok(self.rpm(self.gpu_fan_pct)),
            Some(SensorId::SystemFanSpeed) => ok(self.rpm(self.system_fan_pct)),
            _ => ok(0),
        }
    }

    fn get_behavior(&self, input: u64) -> u64 {
        let mut value = 0u64;
        if input & 0x01 != 0 {
            value |= self.cpu_behavior as u64;
        }
        if input & 0x08 != 0 {
            value |= (self.gpu_behavior as u64) << 6;
        }
        ok(value)
    }

    fn set_behavior(&mut self, input: u64) -> u64 {
        let decode = |shift: u32| FanBehavior::from_number(((input >> shift) & 0x3) as i64);
        if input & 0x01 != 0 {
            self.cpu_behavior = decode(16).unwrap_or(FanBehavior::Auto);
        }
        if input & 0x08 != 0 {
            self.gpu_behavior = decode(22).unwrap_or(FanBehavior::Auto);
        }
        0
    }

    fn set_speed(&mut self, input: u64) -> u64 {
        let pct = ((input >> 8) & 0xFF).min(100) as i32;
        match input & 0xFF {
            1 => self.cpu_custom = pct,
            4 => self.gpu_custom = pct,
            _ => return ERROR,
        }
        0
    }

    fn supported_modes_mask() -> u64 {
        (1 << OperatingMode::Eco as u64)
            | (1 << OperatingMode::Quiet as u64)
            | (1 << OperatingMode::Balanced as u64)
            | (1 << OperatingMode::Performance as u64)
            | (1 << OperatingMode::Turbo as u64)
    }

    fn get_misc(&self, setting: u64) -> u64 {
        match setting {
            0x0B => ok(self.operating_mode as u64),
            0x0A => ok(Self::supported_modes_mask()),
            0x09 => ok(7), // Hybrid + Discrete + Automatic
            0x02 => ok(self.gpu_mode as u64),
            0x06 => ok(self.boot_animation as u64),
            0x08 => ok(self.custom_boot_logo as u64),
            0x0F => ok(if self.fn_lock { 1 } else { 2 }),
            _ => ERROR,
        }
    }

    fn set_misc(&mut self, setting: u64, value: u8) -> u64 {
        match setting {
            0x0B => {
                let Some(mode) = OperatingMode::from_number(value as i64) else {
                    return ERROR;
                };
                self.operating_mode = mode;
            }
            0x02 => {
                let Some(mode) = GpuMode::from_number(value as i64) else {
                    return ERROR;
                };
                self.gpu_mode = mode;
            }
            0x06 if value <= 1 => self.boot_animation = value == 1,
            0x08 if value <= 1 => self.custom_boot_logo = value == 1,
            0x0F if matches!(value, 1 | 2) => self.fn_lock = value == 1,
            _ => return ERROR,
        }
        0
    }

    fn get_zone_color(&self, input: u64) -> u64 {
        if input & 0x0F == 0 || input & !0x0F != 0 {
            return 2;
        }
        let color = self.zone_colors[(input & 0x0F).trailing_zeros() as usize];
        ok(color.r as u64 | (color.g as u64) << 8 | (color.b as u64) << 16)
    }

    fn set_zone_color(&mut self, input: u64) -> u64 {
        let mask = input & 0x0F;
        if mask == 0 {
            return ERROR;
        }
        let color = RgbColor::new((input >> 8) as u8, (input >> 16) as u8, (input >> 24) as u8);
        for (i, slot) in self.zone_colors.iter_mut().enumerate() {
            if mask & (1 << i) != 0 {
                *slot = color;
            }
        }
        0
    }

    fn set_zones(&mut self, input: u64) -> u64 {
        if input & 0xFF != 0x08 {
            return ERROR;
        }
        self.zones_on = (input >> 40) & 0x0F;
        0
    }

    fn bar_layout(&self) -> Vec<u8> {
        let mut output = vec![0u8; 15];
        output[5..11].fill(0xFF); // Rear bar only.
        let mut fields = 0u16;
        for zone in 0..8 {
            let value = if zone >= REAR_BAR_ZONES {
                0b11
            } else {
                ((self.bar_zones_on >> zone) & 1) as u16
            };
            fields |= value << (zone * 2);
        }
        output[11..13].copy_from_slice(&fields.to_le_bytes());
        output
    }

    fn set_bar_zones(&mut self, input: &[u8]) -> u64 {
        if input.len() < 14 || input[6..12].iter().any(|&b| b != 0xFF) {
            return ERROR;
        }
        let fields = u16::from_le_bytes([input[12], input[13]]);
        self.bar_zones_on = 0;
        for zone in 0..REAR_BAR_ZONES {
            self.bar_zones_on |= (((fields >> (zone * 2)) & 1) as u8) << zone;
        }
        0
    }

    fn set_bar_color(&mut self, input: u64) -> u64 {
        let bar = (input >> 32) & 0xFF;
        let zone_bits = (input >> 40) & 0xFF;
        if bar != LightBarId::Rear as u64 || zone_bits == 0 || input & 0xFF != 0 {
            return ERROR;
        }
        let zone = zone_bits.trailing_zeros() as usize;
        if zone >= REAR_BAR_ZONES {
            return ERROR;
        }
        self.bar_colors[zone] = RgbColor::new((input >> 8) as u8, (input >> 16) as u8, (input >> 24) as u8);
        0
    }

    fn bios_method(&mut self, method: &str, args: &BTreeMap<String, WmiValue>) -> String {
        if text_arg(args, "Password") != self.bios_password {
            return "0x02 - Incorrect Password".to_owned();
        }
        match method {
            "SetBiosSetting" => {
                let item = text_arg(args, "BiosItem");
                let value = text_arg(args, "BiosNewSetting");
                if item == bios::SUPERVISOR_PASSWORD {
                    self.bios_password = value.to_owned();
                } else if bios_options(item).is_some_and(|opts| opts.contains(&value)) {
                    self.bios_values.insert(item.to_owned(), value.to_owned());
                } else {
                    return "0x03 - Incorrect Parameters".to_owned();
                }
                BIOS_RESTART.to_owned()
            }
            "LoadBIOSDefault" => {
                for (name, value) in [
                    ("Wi-Fi", "Enabled"),
                    ("Lid Open Resume", "Enabled"),
                    ("Battery Threshold", "30%"),
                    ("Type C", "Enabled"),
                    ("Fast Boot", "Enabled"),
                    ("Wake on LAN", "Disabled"),
                ] {
                    self.bios_values.insert(name.to_owned(), value.to_owned());
                }
                BIOS_RESTART.to_owned()
            }
            "LoadUserDefault" => {
                self.bios_values.insert("Fast Boot".to_owned(), "Disabled".to_owned());
                BIOS_RESTART.to_owned()
            }
            _ => "0x01 - Control method not support".to_owned(),
        }
    }
}

struct SimTransport(Arc<Mutex<SimState>>);

impl WmiTransport for SimTransport {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        Ok(matches!(
            class,
            GAMING_CLASS | ACTION_CLASS | BATTERY_CLASS | bios::METHOD_CLASS | bios::LIST_CLASS
        ))
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        let mut s = crate::lock(&self.0);
        s.step();
        let now = Instant::now();
        let mut emit_dust = None;
        let out = match (class, method) {
            (GAMING_CLASS, "GetGamingSysInfo") => s.sys_info(input & 0xFFFF_FFFF),
            (GAMING_CLASS, "GetGamingFanBehavior") => s.get_behavior(input),
            (GAMING_CLASS, "SetGamingFanBehavior") => s.set_behavior(input),
            (GAMING_CLASS, "GetGamingFanSpeed") => match input & 0xFF {
                1 => ok(s.cpu_custom as u64),
                4 => ok(s.gpu_custom as u64),
                _ => ERROR,
            },
            (GAMING_CLASS, "SetGamingFanSpeed") => s.set_speed(input),
            (GAMING_CLASS, "GetGamingMiscSetting") => s.get_misc(input & 0xFF),
            (GAMING_CLASS, "SetGamingMiscSetting") => s.set_misc(input & 0xFF, (input >> 8) as u8),
            (GAMING_CLASS, "GetGamingRgbKb") => s.get_zone_color(input),
            (GAMING_CLASS, "SetGamingRgbKb") if (input >> 32) & 0xFF != 0 => s.set_bar_color(input),
            (GAMING_CLASS, "SetGamingRgbKb") => s.set_zone_color(input),
            (GAMING_CLASS, "SetGamingLED") => s.set_zones(input),
            (GAMING_CLASS, "GetGamingLEDBehavior") if input == logo_protocol::GROUP => 1,
            (GAMING_CLASS, "GetGamingProfile") if input == keyboard_protocol::PROFILE_QUERY => {
                ((s.windows_key as u64) << 24) | (1 << 32) | ((s.lcd_overdrive as u64) << 48)
            }
            (GAMING_CLASS, "SetGamingProfile") => match input & 0xFF {
                0x02 => {
                    s.windows_key = (input >> 24) & 1 == 1;
                    0
                }
                0x10 => {
                    s.lcd_overdrive = (input >> 48) & 1 == 1;
                    0
                }
                _ => ERROR,
            },
            (ACTION_CLASS, "GetFunction") if input == ACTION_FUNCTION_QUERY => ok(1 << 8),
            (ACTION_CLASS, "GetFunction") if input == COOL_BOOST_GET_INPUT => ok(s.cool_boost as u64),
            (ACTION_CLASS, "SetFunction") if input & 0xFFFF == 0x07 => {
                s.cool_boost = (input >> 16) & 1 == 1;
                0
            }
            (ACTION_CLASS, "GetFunction") if input == DUST_DEFENDER_QUERY => (1 << 24) | ok(0x100),
            (ACTION_CLASS, "GetFunction") if input == DUST_DEFENDER_STATUS_QUERY => {
                (u64::from(s.dust_defender_running(now)) << 24) | ok(0x100)
            }
            (ACTION_CLASS, "SetFunction") if input == DUST_DEFENDER_START_INPUT => {
                if !s.dust_defender_running(now) {
                    s.dust_defender_until = Some(now + DUST_DEFENDER_DURATION);
                    emit_dust = s.event_handler.clone();
                }
                0
            }
            (ACTION_CLASS, "GetFunction") if input & 0xFF == 0x01 && input & 0x80000 != 0 => {
                ((s.backlight_brightness as u64) << 32) | ((s.backlight_timeout as u64) << 40)
            }
            (ACTION_CLASS, "SetFunction") if input & 0xFF == 0x02 && input & 0x80000 != 0 => {
                s.backlight_brightness = ((input >> 32) & 0xFF) as i32;
                s.backlight_timeout = ((input >> 40) & 0xFF) as i32;
                0
            }
            (ACTION_CLASS, "GetFunction") if input == USB_CHARGING_QUERY => s.usb_charging,
            (ACTION_CLASS, "SetFunction") if input & 0xFF == 0x04 => {
                let state = (input >> 8) & 0xFF;
                let floor = (input >> 16) & 0xFF;
                if matches!(state, 0x0F | 0x1F) && matches!(floor, 10 | 20 | 30) {
                    s.usb_charging = input & !0xFF;
                    0
                } else {
                    0xE4
                }
            }
            _ => ERROR,
        };
        drop(s);
        if let Some(handler) = emit_dust
            && let Some(event) = FirmwareEvent::decode(Some(&[0x06, 0x01, 0x01]))
        {
            handler(&event);
        }
        Ok(out)
    }

    fn invoke_array(&self, _class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        let mut s = crate::lock(&self.0);
        Ok(match (method, input) {
            ("SetGamingKBBacklight", Some(data))
                if data.len() == 16 && data[9] == light_bar_protocol::BACKLIGHT_DEVICE =>
            {
                s.bar_backlight = data.to_vec();
                WmiArrayResult::new(0, None)
            }
            ("SetGamingKBBacklight", Some(data)) if data.len() == 16 => {
                s.backlight = data.to_vec();
                WmiArrayResult::new(0, None)
            }
            ("GetGamingKBBacklight", _) => WmiArrayResult::new(0, Some(s.backlight.clone())),
            ("SetGamingLED", Some(data)) if data.len() == 16 && data[0] == light_bar_protocol::ON_OFF_GROUP => {
                WmiArrayResult::new(s.set_bar_zones(data), None)
            }
            ("SetGamingLED", Some(data)) if data.len() >= 8 => {
                WmiArrayResult::new(s.set_zones(u64::from_le_bytes(data[..8].try_into().unwrap())), None)
            }
            _ => WmiArrayResult::new(ERROR, None),
        })
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        let mut s = crate::lock(&self.0);
        let args: BTreeMap<String, WmiValue> = inputs.iter().map(|a| (a.name.clone(), a.value.clone())).collect();
        match (class, method) {
            (BATTERY_CLASS, "GetBatteryHealthControlStatus") => Ok(WmiOutputs::new([
                ("uFunctionList".to_owned(), WmiValue::Integer(3)),
                (
                    "uFunctionStatus".to_owned(),
                    WmiValue::Bytes(vec![s.health_mode as u8, s.calibrating as u8, 0, 0, 0]),
                ),
                ("uReturn".to_owned(), WmiValue::Bytes(vec![0, 0])),
            ])),
            (BATTERY_CLASS, "SetBatteryHealthControl") => {
                let on = int_arg(&args, "uFunctionStatus") == 1;
                match int_arg(&args, "uFunctionMask") {
                    1 => s.health_mode = on,
                    2 => s.calibrating = on,
                    _ => {
                        return Ok(WmiOutputs::new([
                            ("uReturn".to_owned(), WmiValue::Integer(1)),
                            ("uReservedOut".to_owned(), WmiValue::Integer(0)),
                        ]));
                    }
                }
                Ok(WmiOutputs::new([
                    ("uReturn".to_owned(), WmiValue::Integer(0)),
                    ("uReservedOut".to_owned(), WmiValue::Integer(0)),
                ]))
            }
            (GAMING_CLASS, "GetGamingLED") if int_arg(&args, "gmInput") == light_bar_protocol::LAYOUT_QUERY => {
                Ok(WmiOutputs::new([
                    ("gmReturn".to_owned(), WmiValue::Integer(0)),
                    ("gmOutput".to_owned(), WmiValue::Bytes(s.bar_layout())),
                ]))
            }
            (GAMING_CLASS, "GetGamingLED") if int_arg(&args, "gmInput") == keyboard_protocol::ZONE_ENABLE_QUERY => {
                Ok(WmiOutputs::new([(
                    "gmOutput".to_owned(),
                    WmiValue::Integer(s.zones_on << 40),
                )]))
            }
            (bios::METHOD_CLASS, _) => Ok(WmiOutputs::new([(
                "Return".to_owned(),
                WmiValue::Text(s.bios_method(method, &args)),
            )])),
            _ => Err(Error::wmi(format!("{class}.{method} is not simulated."))),
        }
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        let s = crate::lock(&self.0);
        if class != bios::LIST_CLASS || property != bios::LIST_PROPERTY {
            return Ok(Vec::new());
        }
        let mut items: Vec<String> = BIOS_ORDER
            .iter()
            .filter_map(|name| {
                let current = s.bios_values.get(*name)?;
                let options: String = bios_options(name)?.iter().map(|o| format!("{o};")).collect();
                Some(format!("{name}, {current}[{options}]"))
            })
            .collect();
        items.push(format!("{}, Unsupported", bios::SUPERVISOR_PASSWORD));
        Ok(items)
    }
}

struct SimEvents(Arc<Mutex<SimState>>);

impl FirmwareEvents for SimEvents {
    fn start(&self, handler: FirmwareEventHandler) -> bool {
        crate::lock(&self.0).event_handler = Some(handler);
        true
    }

    fn stop(&self) {
        crate::lock(&self.0).event_handler = None;
    }
}

struct SimPowerSource;

impl PowerSource for SimPowerSource {
    fn read(&self) -> PowerStatus {
        PowerStatus {
            on_ac: true,
            battery_percent: Some(80),
            charging: Some(false),
        }
    }
}

struct SimSystemPower;

impl SystemPower for SimSystemPower {
    fn hold_awake(&self) {}
    fn release_awake(&self) {}

    fn override_settings(&self, _changes: &[PowerOverride]) -> Option<SavedPowerScheme> {
        None
    }

    fn restore(&self, _saved: &SavedPowerScheme) -> bool {
        true
    }
}

struct SimLoadMonitor(Arc<Mutex<SimState>>);

impl LoadMonitor for SimLoadMonitor {
    fn cpu_name(&self) -> Option<String> {
        Some(CPU_NAME.to_owned())
    }

    fn gpu_name(&self) -> Option<String> {
        Some(GPU_NAME.to_owned())
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        let mut s = crate::lock(&self.0);
        s.step();
        (
            Some(s.cpu_load.clamp(0.0, 100.0)),
            Some(s.gpu_load.clamp(0.0, 100.0)),
        )
    }
}

struct SimCpuSensor(Arc<Mutex<SimState>>);

impl TemperatureSensor for SimCpuSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::IntelPackage, Some(ThermalLimits::INTEL_CPU_DEFAULT))
    }

    fn read(&self) -> Result<Option<f64>> {
        let mut s = crate::lock(&self.0);
        s.step();
        Ok(Some(s.cpu_temp))
    }

    fn limit(&self) -> Option<i32> {
        Some(ThermalLimits::INTEL_CPU_DEFAULT)
    }
}

struct SimGpuSensor(Arc<Mutex<SimState>>);

impl TemperatureSensor for SimGpuSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::NvidiaDriver, None)
    }

    fn read(&self) -> Result<Option<f64>> {
        let mut s = crate::lock(&self.0);
        s.step();
        Ok(Some(s.gpu_temp))
    }

    fn limit(&self) -> Option<i32> {
        Some(ThermalLimits::GPU_DEFAULT)
    }
}

struct SimGpuPower;

impl GpuPowerState for SimGpuPower {
    fn is_on(&self) -> Option<bool> {
        Some(true)
    }
}

/// Simulated Linux laptop backed by a dynamic thermal/fan model, 5 operating modes, CoolBoost, Dust Defender,
/// 4-zone RGB keyboard + rear light bar, battery health & calibration, USB charging, GPU MUX, LCD Overdrive,
/// Fn Lock, boot animation, and BIOS settings.
pub struct SimulatedLinuxMachine {
    state: Arc<Mutex<SimState>>,
    boot_logo_root: PathBuf,
}

impl Default for SimulatedLinuxMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedLinuxMachine {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SimState::new())),
            boot_logo_root: std::env::temp_dir().join("opensense-simulated-esp"),
        }
    }
}

impl Machine for SimulatedLinuxMachine {
    fn model(&self) -> Option<String> {
        Some(MODEL_NAME.to_owned())
    }

    fn bios_version(&self) -> Option<String> {
        Some(BIOS_VERSION.to_owned())
    }

    fn serial_number(&self) -> Option<String> {
        Some(SERIAL_NUMBER.to_owned())
    }

    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>> {
        Ok(Arc::new(SimTransport(self.state.clone())))
    }

    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents> {
        Arc::new(SimEvents(self.state.clone()))
    }

    fn open_power_source(&self) -> Arc<dyn PowerSource> {
        Arc::new(SimPowerSource)
    }

    fn open_system_power(&self) -> Arc<dyn SystemPower> {
        Arc::new(SimSystemPower)
    }

    fn read_battery_health(&self) -> Option<BatteryHealth> {
        Some(BatteryHealth {
            design_capacity: 90_000,
            full_charge_capacity: 82_800,
            cycle_count: Some(46),
            relative: false,
            manufacturer: Some("SMP".to_owned()),
            name: Some("AP21A7T".to_owned()),
        })
    }

    fn open_hid(&self) -> Result<Arc<dyn HidBus>> {
        Ok(Arc::new(UnavailableHidBus))
    }

    fn read_smbios(&self) -> AcerSmbios {
        AcerSmbios::new(
            Some(2),
            Some(0x5E), // 2.94: enables BIOS settings access.
            vec![
                AcerSmbiosRecord::new(GamingRecord::KeyboardType as u8, 4),
                AcerSmbiosRecord::new(GamingRecord::KeyboardColor as u8, 2),
                AcerSmbiosRecord::new(GamingRecord::CustomBootLogo as u8, 1),
                AcerSmbiosRecord::new(GamingRecord::OperatingModes as u8, 1),
                AcerSmbiosRecord::new(GamingRecord::LightBar as u8, 1),
            ],
            vec![AcerSmbiosRecord::new(0x84, 8)],
        )
    }

    fn read_acpi_tables(&self) -> Vec<AcpiTable> {
        Vec::new()
    }

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>> {
        Ok(Arc::new(SimLoadMonitor(self.state.clone())))
    }

    fn open_sensors(&self) -> Result<DirectSensors> {
        Ok(DirectSensors::new(
            Some(Arc::new(SimCpuSensor(self.state.clone()))),
            Some(Arc::new(SimGpuSensor(self.state.clone()))),
            Some(Arc::new(SimGpuPower)),
            SensorStatus::new(ChipSensor::IntelPackage, Some(ThermalLimits::INTEL_CPU_DEFAULT)),
            SensorStatus::new(ChipSensor::NvidiaDriver, None),
            None,
            ThermalLimits::INTEL_CPU_DEFAULT,
        ))
    }

    fn open_boot_logo(&self, _log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
        Some(Arc::new(BootLogoFolder::new(
            &self.boot_logo_root,
            Box::new(|| Some(512 * 1024 * 1024)),
        )))
    }

    fn read_internal_screen(&self) -> Option<PixelSize> {
        Some(PixelSize::new(2560, 1600))
    }
}

#[cfg(test)]
mod tests {
    use opensense_contract::control::FanControlMode;
    use opensense_contract::hardware::{FanId, OperatingMode};
    use opensense_contract::ipc::{EngineState, OpenSenseService};

    use super::*;
    use crate::engine::OpenSenseEngine;

    #[test]
    fn simulated_linux_machine_exposes_expected_capabilities_and_bios_settings() {
        let dir = std::env::temp_dir().join(format!("opensense-sim-linux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = OpenSenseEngine::new(Box::new(SimulatedLinuxMachine::new()), dir.join("settings.json"));
        engine.start();

        let service: &dyn OpenSenseService = &*engine;
        let snap = service.get_snapshot().unwrap();
        assert_eq!(EngineState::Ready, snap.state);
        assert_eq!(Some(MODEL_NAME), snap.device_name.as_deref());
        assert_eq!(Some(BIOS_VERSION), snap.bios_version.as_deref());
        assert_eq!(Some(CPU_NAME), snap.cpu_name.as_deref());
        assert_eq!(Some(GPU_NAME), snap.gpu_name.as_deref());
        assert_eq!(
            vec![FanId::Cpu, FanId::Gpu, FanId::System],
            snap.capabilities.fans.iter().map(|f| f.id).collect::<Vec<_>>()
        );
        assert!(snap.capabilities.operating_modes.contains(&OperatingMode::Eco));
        assert!(snap.capabilities.operating_modes.contains(&OperatingMode::Turbo));
        assert!(snap.capabilities.dust_defender);
        assert!(snap.capabilities.gpu_mode_switch);
        assert!(snap.capabilities.gpu_mode_automatic);
        assert!(snap.capabilities.battery.charge_limit);
        assert!(snap.capabilities.usb_charging);
        assert!(snap.capabilities.boot_animation);
        assert_eq!(4, snap.capabilities.keyboard.zones);
        assert!(snap.capabilities.keyboard.lcd_overdrive);
        assert!(!snap.capabilities.light_bars.is_empty());
        assert_eq!(FanControlMode::Auto, snap.settings.profile.mode);

        let health = service.read_battery_health().unwrap().unwrap();
        assert_eq!(92, health.percent());
        assert_eq!(Some(46), health.cycle_count);

        let bios = service.read_bios_settings().unwrap();
        assert!(bios.iter().any(|b| b.name == "Fast Boot"));
        assert!(bios.iter().any(|b| b.name == "Wake on LAN"));

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
