//! What the laptop is and has: firmware encodings, fans, GPU clocks, Acer's SMBIOS structures, the detected
//! capabilities and the firmware's state.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::control::{ControlProfile, FanControlMode, ManualFanSetting, ModeRules};
use crate::lighting::LightingDeviceInfo;
use crate::wire::{wire_enum, with_computed};

wire_enum! {
    /// Sensor ids understood by `GetGamingSysInfo`.
    pub enum SensorId: u8 {
        CpuTemperature = 1,
        CpuFanSpeed = 2,
        SystemTemperature = 3,
        SystemFanSpeed = 4,
        FrostCore = 5,
        GpuFanSpeed = 6,
        System2Temperature = 7,
        System2FanSpeed = 8,
        Gpu2FanSpeed = 9,
        GpuTemperature = 10,
        Gpu2Temperature = 11,
    }
}

wire_enum! {
    /// Per-fan behaviour as encoded by `SetGamingFanBehavior`.
    pub enum FanBehavior: u8 {
        Auto = 1,
        Max = 2,
        Custom = 3,
    }
}

wire_enum! {
    /// Firmware operating modes (2022+ models). Values are the firmware encoding.
    pub enum OperatingMode: u8 {
        Quiet = 0,
        Balanced = 1,
        Performance = 4,
        Turbo = 5,
        Eco = 6,
    }
}

wire_enum! {
    /// The embedded controller's fan curves, set with `SetGamingFanTable`. NitroSense picks them with its GPU overclock
    /// level (normal 1, faster 2, turbo 3); firmware where nothing has picked one reads 0. Settings store these by name.
    pub enum FanTable: u8 {
        Standard = 1,
        Faster = 2,
        Fastest = 3,
    }
}

wire_enum! {
    /// GPU (MUX) mode. Values are the firmware encoding.
    pub enum GpuMode: u8 {
        Hybrid = 1,
        Discrete = 2,
        /// The laptop picks the GPU that drives the display itself ("Automatic Selection"); only where the BIOS lists it.
        Automatic = 3,
    }
}

wire_enum! {
    /// How asking the firmware for a Dust Defender run went.
    pub enum DustDefenderStart {
        Started,
        /// The embedded controller turned it down for now (Acer: it is off under heavy load).
        Busy,
        /// A run is going already.
        Running,
        Failed,
    }
}

wire_enum! {
    /// What `APGeAction` function 7 is on this firmware, as its sub-function 0 says.
    pub enum ActionFunction {
        /// Answers, but with neither marker (stubs answer all zeros).
        Unknown,
        /// CoolBoost (and Dust Defender's sub-functions): the AN515-45 and AN515-57.
        CoolBoost,
        /// The operating mode: the PHN16-73 and NL16-71G.
        OperatingMode,
    }
}

/// Power-off USB charging as the firmware has it: on or off, and the battery level it stops at (`None`: none set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UsbChargingState {
    pub on: bool,
    pub floor: Option<i32>,
}

wire_enum! {
    /// The fans a model can have. Settings store these by name; add new ones at the end.
    pub enum FanId {
        Cpu,
        Gpu,
        Gpu2,
        System,
        System2,
    }
}

wire_enum! {
    /// What a fan cools, and so which temperature its curve follows.
    pub enum FanChip {
        Cpu,
        Gpu,
        System,
    }
}

/// A fan as the firmware addresses it: the sensor that reports its RPM and, for fans OpenSense can drive, a bit in the
/// behaviour mask and an id for speed commands. GPU fans continue from bit 3 and speed id 4, one per fan. System fans
/// only report their speed: the firmware has no known control for them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FanChannel {
    pub id: FanId,
    pub name: Cow<'static, str>,
    pub chip: FanChip,
    pub rpm_sensor: SensorId,
    #[serde(default)]
    pub group_bit: Option<i32>,
    #[serde(default)]
    pub speed_id: Option<u8>,
}

impl FanChannel {
    pub const CPU: FanChannel =
        FanChannel::new(FanId::Cpu, "CPU", FanChip::Cpu, SensorId::CpuFanSpeed, Some(0), Some(1));
    pub const GPU: FanChannel =
        FanChannel::new(FanId::Gpu, "GPU", FanChip::Gpu, SensorId::GpuFanSpeed, Some(3), Some(4));
    pub const GPU2: FanChannel = FanChannel::new(
        FanId::Gpu2,
        "GPU 2",
        FanChip::Gpu,
        SensorId::Gpu2FanSpeed,
        Some(4),
        Some(5),
    );
    pub const SYSTEM: FanChannel = FanChannel::new(
        FanId::System,
        "System",
        FanChip::System,
        SensorId::SystemFanSpeed,
        None,
        None,
    );
    pub const SYSTEM2: FanChannel = FanChannel::new(
        FanId::System2,
        "System 2",
        FanChip::System,
        SensorId::System2FanSpeed,
        None,
        None,
    );

    pub const KNOWN: [FanChannel; 5] = [Self::CPU, Self::GPU, Self::GPU2, Self::SYSTEM, Self::SYSTEM2];

    const fn new(
        id: FanId,
        name: &'static str,
        chip: FanChip,
        rpm_sensor: SensorId,
        group_bit: Option<i32>,
        speed_id: Option<u8>,
    ) -> Self {
        Self {
            id,
            name: Cow::Borrowed(name),
            chip,
            rpm_sensor,
            group_bit,
            speed_id,
        }
    }

    /// OpenSense can set this fan's behaviour and boost.
    pub fn controllable(&self) -> bool {
        self.group_bit.is_some() && self.speed_id.is_some()
    }

    pub fn get(id: FanId) -> FanChannel {
        Self::KNOWN
            .into_iter()
            .find(|f| f.id == id)
            .expect("every FanId has a channel")
    }
}

/// Offsets added to the discrete GPU's clocks, in MHz, as its driver takes them. The core offset moves the whole speed
/// curve (NVIDIA drivers in 15 MHz steps); the memory offset is in double-data-rate MHz, as MSI Afterburner shows it
/// (+100 raises the memory clock by 50 MHz).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ClockOffsets {
    pub core_mhz: i32,
    pub memory_mhz: i32,
}

impl ClockOffsets {
    pub const NONE: ClockOffsets = ClockOffsets {
        core_mhz: 0,
        memory_mhz: 0,
    };

    pub const fn new(core_mhz: i32, memory_mhz: i32) -> Self {
        Self { core_mhz, memory_mhz }
    }

    pub fn is_none(&self) -> bool {
        self.core_mhz == 0 && self.memory_mhz == 0
    }

    pub fn add(&self, other: ClockOffsets) -> ClockOffsets {
        ClockOffsets::new(self.core_mhz + other.core_mhz, self.memory_mhz + other.memory_mhz)
    }
}

/// The offsets the driver accepts, in MHz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GpuClockLimits {
    pub core_min: i32,
    pub core_max: i32,
    pub memory_min: i32,
    pub memory_max: i32,
}

impl GpuClockLimits {
    pub const fn new(core_min: i32, core_max: i32, memory_min: i32, memory_max: i32) -> Self {
        Self {
            core_min,
            core_max,
            memory_min,
            memory_max,
        }
    }

    pub fn clamp(&self, offsets: ClockOffsets) -> ClockOffsets {
        // Math.Clamp throws when min > max; a driver never reports that, and clamping to min first keeps it total.
        ClockOffsets::new(
            offsets
                .core_mhz
                .max(self.core_min)
                .min(self.core_max.max(self.core_min)),
            offsets
                .memory_mhz
                .max(self.memory_min)
                .min(self.memory_max.max(self.memory_min)),
        )
    }
}

wire_enum! {
    pub enum GpuClock {
        Core,
        Memory,
    }
}

/// The offsets in force and the driver's limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GpuClockReading {
    pub offsets: ClockOffsets,
    pub limits: GpuClockLimits,
}

wire_enum! {
    /// Keyboard backlight effects understood by `SetGamingKBBacklight`. Values are the firmware encoding.
    pub enum KeyboardEffect: u8 {
        Static = 0,
        Breathing = 1,
        Neon = 2,
        Wave = 3,
        Shifting = 4,
        Zoom = 5,
        Meteor = 6,
        Twinkling = 7,
    }
}

wire_enum! {
    /// How Acer's software for the model lays out `SetGamingKBBacklight`.
    #[derive(Default)]
    pub enum KeyboardPayloadLayout {
        /// NitroSense 3.01, on the Nitros whose own software it is.
        #[default]
        NitroSense,
        /// PredatorSense 5.1, the same on every model Acer's current software drives.
        PredatorSense,
    }
}

/// A colour as the firmware takes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const WHITE: RgbColor = RgbColor::new(255, 255, 255);
    pub const BLACK: RgbColor = RgbColor::new(0, 0, 0);

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn to_hex(&self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// `#RRGGBB` (the # is optional); white for anything else, so a damaged saved colour can't stop the lighting.
    pub fn from_hex(hex: Option<&str>) -> RgbColor {
        let s = hex.unwrap_or("").trim_start_matches('#');
        // Hex digits only: from_str_radix would also take a sign.
        if s.len() == 6
            && s.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(rgb) = u32::from_str_radix(s, 16)
        {
            return RgbColor::new((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
        }
        RgbColor::WHITE
    }
}

wire_enum! {
    /// The embedded controller's light bars, by the id their colour and on/off commands carry.
    pub enum LightBarId: u8 {
        Front = 1,
        Left = 2,
        Right = 4,
        Rear = 8,
    }
}

/// A light bar the firmware reports, with its number of zones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LightBar {
    pub id: LightBarId,
    pub zones: i32,
}

/// The embedded controller HID interface's version, as its two bytes ("first.second").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct EcHidVersion {
    pub first: u8,
    pub second: u8,
}

impl EcHidVersion {
    pub const fn new(first: u8, second: u8) -> Self {
        Self { first, second }
    }

    /// From 0.6, status answers repeat the type and carry the value two bytes later.
    pub fn echoes_status_type(&self) -> bool {
        self.first > 0 || self.second >= 6
    }

    /// From 0.6, the keyboard backlight's timeout is set here rather than through `APGeAction`.
    pub fn has_backlight_timeout(&self) -> bool {
        self.echoes_status_type()
    }
}

with_computed!(EcHidVersion, this {
    echoes_status_type: bool = "EchoesStatusType" => this.echoes_status_type(),
    has_backlight_timeout: bool = "HasBacklightTimeout" => this.has_backlight_timeout(),
});

impl std::fmt::Display for EcHidVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.first, self.second)
    }
}

/// A 3-byte record in the Acer gaming SMBIOS structure (type 0xAC), or a 4-byte one in the hotkey structure (0xAA).
/// `flag` is a hotkey record's byte 1: 2 in Acer's tables, which the BIOS turns to 1 while its setup's Function key
/// behavior is Media Key (some records are 1 anyway). Nothing in the firmware reads it; kept for the diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AcerSmbiosRecord {
    pub id: u8,
    pub value: u16,
    pub flag: u8,
}

impl AcerSmbiosRecord {
    pub const fn new(id: u8, value: u16) -> Self {
        Self { id, value, flag: 0 }
    }
}

wire_enum! {
    /// Records of the gaming structure that describe hardware (ids as Acer's software reads them).
    pub enum GamingRecord: u8 {
        /// 1, 3 or 4: a keyboard driven by the embedded controller (AN515-57: 4).
        KeyboardType = 0x08,
        /// 1 single colour, 2 RGB.
        KeyboardColor = 0x0A,
        /// 1: the firmware shows a custom boot logo from the EFI system partition.
        CustomBootLogo = 0x0D,
        /// 1: operating-mode controls are supported.
        OperatingModes = 0x0F,
        /// 1: light bars on the embedded controller, 2: on USB.
        LightBar = 0x17,
    }
}

/// Acer's OEM SMBIOS structures. Type 0xAC carries the gaming interface version (which selects some firmware
/// encodings); type 0xAA lists hotkey functions (e.g. the keyboard-backlight function 0x84).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct AcerSmbios {
    pub gaming_major: Option<u8>,
    pub gaming_minor: Option<u8>,
    pub gaming_records: Vec<AcerSmbiosRecord>,
    pub hotkey_functions: Vec<AcerSmbiosRecord>,
}

with_computed!(AcerSmbios, this {
    gaming_version: Option<f64> = "GamingVersion" => this.gaming_version(),
    led_array_length: i32 = "LedArrayLength" => this.led_array_length(),
    has_ec_light_bars: bool = "HasEcLightBars" => this.has_ec_light_bars(),
    backlight_hotkey: Option<u8> = "BacklightHotkey" => this.backlight_hotkey(),
});

impl AcerSmbios {
    pub const EMPTY: AcerSmbios = AcerSmbios {
        gaming_major: None,
        gaming_minor: None,
        gaming_records: Vec::new(),
        hotkey_functions: Vec::new(),
    };

    pub fn new(
        gaming_major: Option<u8>,
        gaming_minor: Option<u8>,
        gaming_records: Vec<AcerSmbiosRecord>,
        hotkey_functions: Vec<AcerSmbiosRecord>,
    ) -> Self {
        Self {
            gaming_major,
            gaming_minor,
            gaming_records,
            hotkey_functions,
        }
    }

    /// E.g. 2.83 on AN515-57 (bytes 02 53).
    pub fn gaming_version(&self) -> Option<f64> {
        match (self.gaming_major, self.gaming_minor) {
            (Some(major), Some(minor)) => Some(major as f64 + minor as f64 / 100.0),
            _ => None,
        }
    }

    /// What `SetGamingLED` takes: 8 bytes, a plain integer, before interface 2.86; a 12-byte array up to 2.90; a
    /// 16-byte array from 2.91 (the minor byte is decimal: 2.86 is 0x56). `GetGamingLED(0x10)` answers in the 16-byte
    /// layout from 2.91 too.
    pub fn led_array_length(&self) -> i32 {
        match (self.gaming_major, self.gaming_minor) {
            (Some(major), Some(_)) if major > 2 => 16,
            (Some(2), Some(minor)) if minor >= 0x5B => 16,
            (Some(2), Some(minor)) if minor >= 0x56 => 12,
            _ => 8,
        }
    }

    /// 1: light bars on the embedded controller (2 would be USB ones).
    pub fn has_ec_light_bars(&self) -> bool {
        self.gaming(GamingRecord::LightBar) == Some(1)
    }

    pub fn has_hotkey_function(&self, function: u8) -> bool {
        self.hotkey_functions.iter().any(|r| r.id == function)
    }

    /// The last backlight-function record, matching the firmware's hotkey table selection: a function in 0x81–0x9F
    /// whose value is 8, the firmware's slot 3, which is the auto-off on every BIOS that has it (other values are other
    /// slots: the NL16-71G's 0x84 is 0x1000, slot 12, which nothing handles).
    pub fn backlight_hotkey(&self) -> Option<u8> {
        self.hotkey_functions
            .iter()
            .filter(|r| (0x81..=0x9F).contains(&r.id) && r.value == 0x0008)
            .map(|r| r.id)
            .next_back()
    }

    /// A record's value; `None` when the record is missing or reads 0xFF ("not present").
    pub fn gaming(&self, record: GamingRecord) -> Option<u16> {
        self.gaming_records
            .iter()
            .find(|r| r.id == record as u8)
            .map(|r| r.value)
            .filter(|v| *v != 0xFF)
    }

    /// The structures in an SMBIOS table (without the RawSMBIOSData header).
    pub fn parse(table: &[u8]) -> AcerSmbios {
        let mut major = None;
        let mut minor = None;
        let mut gaming = Vec::new();
        let mut hotkeys = Vec::new();
        let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);

        let mut offset = 0;
        while offset + 4 <= table.len() {
            let kind = table[offset];
            let formatted_length = table[offset + 1] as usize;
            if formatted_length < 4 || offset + formatted_length > table.len() {
                break;
            }
            let formatted = &table[offset..offset + formatted_length];

            if kind == 0xAC && formatted.len() >= 6 {
                major = Some(formatted[4]);
                minor = Some(formatted[5]);
                let mut i = 6;
                while i + 3 <= formatted.len() {
                    gaming.push(AcerSmbiosRecord::new(formatted[i], u16_at(formatted, i + 1)));
                    i += 3;
                }
            } else if kind == 0xAA {
                // After a 14-byte header come 4-byte records: function, flag, u16 value. Every one counts, whatever its
                // flag: the BIOS changes the flags with the setup's Fn key setting (the AN515-45's default drops none).
                let mut i = 14;
                while i + 4 <= formatted.len() {
                    hotkeys.push(AcerSmbiosRecord {
                        id: formatted[i],
                        value: u16_at(formatted, i + 2),
                        flag: formatted[i + 1],
                    });
                    i += 4;
                }
            }

            // Skip the string set, which ends with a double NUL.
            let mut next = offset + formatted_length;
            while next + 1 < table.len() && (table[next] != 0 || table[next + 1] != 0) {
                next += 1;
            }
            offset = next + 2;
            if kind == 127 {
                break; // end-of-table
            }
        }

        AcerSmbios::new(major, minor, gaming, hotkeys)
    }
}

/// The keyboard as detected.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct KeyboardCapabilities {
    /// Zoned RGB backlight with effects.
    pub rgb_backlight: bool,
    pub zones: i32,
    /// The effects offered besides static colours.
    pub effects: Vec<KeyboardEffect>,
    /// What `SetGamingLED` takes on this firmware ([`AcerSmbios::led_array_length`]).
    pub led_array_length: i32,
    /// How effects go out: as the model's own Acer software sends them.
    pub payload_layout: KeyboardPayloadLayout,
    /// Keyboard-backlight hotkey function number, when backlight auto-off is available through `APGeAction`.
    pub backlight_hotkey: Option<u8>,
    /// Backlight auto-off goes through the embedded controller's HID interface (version 0.6 on), as Acer's software does
    /// there.
    pub ec_hid_backlight_timeout: bool,
    /// Backlight auto-off goes to the USB keyboard itself.
    pub usb_backlight_timeout: bool,
    pub windows_key: bool,
    /// The Windows key is locked on the USB keyboard itself rather than through the firmware.
    pub usb_windows_key: bool,
    pub lcd_overdrive: bool,
    /// Fn lock through the firmware (misc 0x0F): where the model's reviewed BIOS has it and it answers.
    pub fn_lock: bool,
    /// No RGB through WMI, but the firmware acts on the brightness in the `SetGamingKBBacklight` record.
    pub wmi_backlight_brightness: bool,
    /// Zones are switched on and off with `SetGamingLED`; where the firmware has no switches, a zone that is off goes out
    /// black.
    pub zone_switches: bool,
    /// The firmware answers which zones are on (`GetGamingLED(0x08)`); without that a static effect can't be read back.
    pub zone_switch_readback: bool,
    /// The firmware puts its default colours back when every static zone is black, so all black (or all off) goes out
    /// as static at brightness 0 instead, with the zone colours left as they are.
    pub resets_black_static_colors: bool,
    /// Per-channel colour correction Acer's software applies for this model (R, G, B).
    pub color_adjust: Vec<f64>,
    pub default_zone_colors: Vec<RgbColor>,
}

with_computed!(KeyboardCapabilities, this {
    backlight_auto_off: bool = "BacklightAutoOff" => this.backlight_auto_off(),
});

impl Default for KeyboardCapabilities {
    fn default() -> Self {
        Self {
            rgb_backlight: false,
            zones: 0,
            effects: Vec::new(),
            led_array_length: 8,
            payload_layout: KeyboardPayloadLayout::NitroSense,
            backlight_hotkey: None,
            ec_hid_backlight_timeout: false,
            usb_backlight_timeout: false,
            windows_key: false,
            usb_windows_key: false,
            lcd_overdrive: false,
            fn_lock: false,
            wmi_backlight_brightness: false,
            zone_switches: true,
            zone_switch_readback: true,
            resets_black_static_colors: false,
            color_adjust: vec![1.0, 1.0, 1.0],
            default_zone_colors: Vec::new(),
        }
    }
}

impl KeyboardCapabilities {
    pub fn backlight_auto_off(&self) -> bool {
        self.ec_hid_backlight_timeout || self.usb_backlight_timeout || self.backlight_hotkey.is_some()
    }
}

/// What the battery offers through `BatteryControl`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BatteryCapabilities {
    /// Charging can stop at 80 % (health mode).
    pub charge_limit: bool,
    pub calibration: bool,
}

/// What the embedded controller's HID interface answers (2024+ Predators).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct EcHidCapabilities {
    pub version: EcHidVersion,
    /// The operating modes it sets, in its own order; empty when it sets none.
    pub modes: Vec<OperatingMode>,
    /// It reports whether the battery can help the adapter.
    pub battery_boost: bool,
    /// It reports the adapter, so a weak USB-C one can hold the modes back ([`crate::control::PowerLimit::Adapter`]).
    pub adapter: bool,
    /// How many GPU overclock profiles the firmware has.
    pub overclock_profiles: i32,
    /// The GPU overclock the firmware gives each operating mode that has one.
    pub gpu_offsets: BTreeMap<OperatingMode, ClockOffsets>,
    /// The keyboard backlight's timeout is set here (from version 0.6) rather than through `APGeAction`.
    pub backlight_timeout: bool,
}

/// What the laptop has, as detected (and, in [`crate::ipc::EngineSnapshot::capabilities`], with the user's overrides).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct DeviceCapabilities {
    pub firmware_present: bool,
    pub sensors: BTreeSet<SensorId>,
    pub fans: Vec<FanChannel>,
    pub cool_boost: bool,
    pub operating_modes: Vec<OperatingMode>,
    pub gpu_mode_switch: bool,
    pub diagnostics: String,
    /// Modes the firmware says it supports, even when they are not enabled by default (e.g. models where Acer's own
    /// software never exposes them).
    pub firmware_operating_modes: Vec<OperatingMode>,
    /// The firmware has CoolBoost, whether or not it is offered (never together with operating modes): it answers,
    /// function 7 doesn't say it is the operating mode instead, and the model's reviewed BIOS has something behind it.
    pub firmware_cool_boost: bool,
    /// The operating modes are `APGeAction` function 7's, where its own answer says it is the operating mode and misc
    /// 0x0A/0x0B list none (the NL16-71G).
    pub action_operating_modes: bool,
    /// The model's reviewed BIOS has no WMI operating modes and no EC HID interface sets them: no override turns them on.
    pub operating_modes_unsupported: bool,
    /// The GPU switch has a third mode, [`GpuMode::Automatic`] (the BIOS lists it in its answer for misc 9).
    pub gpu_mode_automatic: bool,
    pub keyboard: KeyboardCapabilities,
    /// The lights OpenSense can drive: the keyboard backlight, light bars, logos, HID and USB lights.
    pub lights: Vec<LightingDeviceInfo>,
    /// The MagForce keys' light a Sunrex keyboard can have (`None` without one); in `lights` on the models Acer's
    /// software names, or when the user turns it on ([`CapabilityOverrides::mag_key`]).
    pub mag_key_light: Option<LightingDeviceInfo>,
    /// The light bars on the embedded controller, front to rear (one light: effects reach all of them).
    pub light_bars: Vec<LightBar>,
    pub battery: BatteryCapabilities,
    /// Devices can charge from USB while the laptop is off.
    pub usb_charging: bool,
    /// The firmware keeps a boot animation and sound setting (whether the model has either can't be told).
    pub boot_animation: bool,
    /// The BIOS has Acer's settings interface (the 2025 Predators on). Whether it lists any settings is only known when
    /// they are read: its switch for that is set at boot.
    pub bios_settings: bool,
    /// The longest new BIOS password the BIOS keeps whole: 16 characters unless the model's reviewed BIOS takes more.
    pub bios_password_max_length: i32,
    /// The firmware shows a picture from the EFI system partition at power-on (SMBIOS record 0x0D or
    /// `custom_boot_logo_switch`, and an EFI system partition).
    pub custom_boot_logo: bool,
    /// The firmware has the BIOS setup's switch for the custom boot logo (misc 8, "Customize POST animation").
    pub custom_boot_logo_switch: bool,
    /// The firmware can run the fans backwards for a moment to blow dust out (Acer's DustDefender).
    pub dust_defender: bool,
    /// The embedded controller has fan curves to choose from ([`FanTable`]): on the models Acer's software sets them on.
    pub fan_table: bool,
    /// A fan's Custom speed is its own speed, not a boost over Auto: OpenSense then runs a fan at full speed where it
    /// would boost it near its chip's limit.
    pub fixed_fan_speeds: bool,
    /// Where speeds are the fans' own, the lowest one sent.
    pub minimum_fixed_fan_speed: i32,
    /// The firmware answers whether the battery can help the adapter (`GetGamingSysInfo(0x02)`, or the EC HID
    /// interface). With that off the performance modes wait ([`crate::control::PowerLimit::LowBattery`]), once the flag
    /// has been seen on: the NL16-71G answers a constant 0.
    pub battery_boost_flag: bool,
    /// The laptop has a Mode key: nothing tells before it is pressed once, which state.json then remembers.
    pub mode_key: bool,
    /// The embedded controller's HID interface (2024+ Predators); `None` without one.
    pub ec_hid: Option<EcHidCapabilities>,
    pub smbios: AcerSmbios,
}

with_computed!(DeviceCapabilities, this {
    mode_rules: ModeRules = "ModeRules" => this.mode_rules(),
    has_operating_modes: bool = "HasOperatingModes" => this.has_operating_modes(),
    power_plans: bool = "PowerPlans" => this.power_plans(),
});

impl Default for DeviceCapabilities {
    /// No Acer gaming firmware (C#'s `DeviceCapabilities.None`).
    fn default() -> Self {
        Self {
            firmware_present: false,
            sensors: BTreeSet::new(),
            fans: Vec::new(),
            cool_boost: false,
            operating_modes: Vec::new(),
            gpu_mode_switch: false,
            diagnostics: "Acer gaming firmware not found.".to_owned(),
            firmware_operating_modes: Vec::new(),
            firmware_cool_boost: false,
            action_operating_modes: false,
            operating_modes_unsupported: false,
            gpu_mode_automatic: false,
            keyboard: KeyboardCapabilities::default(),
            lights: Vec::new(),
            mag_key_light: None,
            light_bars: Vec::new(),
            battery: BatteryCapabilities::default(),
            usb_charging: false,
            boot_animation: false,
            bios_settings: false,
            bios_password_max_length: 16,
            custom_boot_logo: false,
            custom_boot_logo_switch: false,
            dust_defender: false,
            fan_table: false,
            fixed_fan_speeds: false,
            minimum_fixed_fan_speed: 0,
            battery_boost_flag: false,
            mode_key: false,
            ec_hid: None,
            smbios: AcerSmbios::default(),
        }
    }
}

impl DeviceCapabilities {
    /// No Acer gaming firmware on this machine.
    pub fn none() -> Self {
        Self::default()
    }

    /// Whose rules the operating modes follow: the embedded controller's where its HID interface sets them and has GPU
    /// overclock profiles (the models Acer's software hands to Quick Access), else Acer's gaming software's.
    pub fn mode_rules(&self) -> ModeRules {
        match &self.ec_hid {
            Some(hid) if self.has_operating_modes() && !hid.modes.is_empty() && hid.overclock_profiles > 0 => {
                ModeRules::EmbeddedController
            }
            _ => ModeRules::Gaming,
        }
    }

    /// The fans OpenSense can drive (the others only report their speed).
    pub fn controllable_fans(&self) -> Vec<FanChannel> {
        self.fans.iter().filter(|f| f.controllable()).cloned().collect()
    }

    pub fn has_operating_modes(&self) -> bool {
        !self.operating_modes.is_empty()
    }

    /// Windows power plans are offered where operating modes are not (as NitroSense does).
    pub fn power_plans(&self) -> bool {
        !self.has_operating_modes()
    }

    pub fn has(&self, sensor: SensorId) -> bool {
        self.sensors.contains(&sensor)
    }
}

/// The operating modes offered where the firmware answers a mode but lists none.
pub const DEFAULT_OPERATING_MODES: [OperatingMode; 3] = [
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
];

/// User overrides for detected capabilities, the Settings page's switches (`None` = use detection).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CapabilityOverrides {
    pub operating_modes: Option<bool>,
    /// The MagForce keys' light on a Sunrex keyboard, whatever the model name says.
    pub mag_key: Option<bool>,
}

impl CapabilityOverrides {
    pub fn apply(&self, caps: &DeviceCapabilities) -> DeviceCapabilities {
        let mut lights = caps.lights.clone();
        if let Some(mag) = &caps.mag_key_light {
            let listed = lights.iter().any(|l| l.source == mag.source);
            if self.mag_key == Some(true) && !listed {
                lights.push(mag.clone());
            } else if self.mag_key == Some(false) && listed {
                lights.retain(|l| l.source != mag.source);
            }
        }

        let modes: Vec<OperatingMode> = match self.operating_modes {
            Some(true) if !caps.has_operating_modes() => {
                if !caps.firmware_operating_modes.is_empty() {
                    caps.firmware_operating_modes.clone()
                } else if caps.operating_modes_unsupported {
                    Vec::new()
                } else {
                    DEFAULT_OPERATING_MODES.to_vec()
                }
            }
            Some(false) => Vec::new(),
            _ => caps.operating_modes.clone(),
        };
        DeviceCapabilities {
            // As NitroSense does: CoolBoost where the firmware has it and operating modes are off.
            cool_boost: if self.operating_modes.is_none() {
                caps.cool_boost
            } else {
                modes.is_empty() && caps.firmware_cool_boost
            },
            operating_modes: modes,
            lights,
            ..caps.clone()
        }
    }
}

/// What the firmware is currently set to (e.g. by NitroSense before OpenSense was installed).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct FirmwareState {
    pub fan_behaviors: BTreeMap<FanId, Option<FanBehavior>>,
    pub fan_boosts: BTreeMap<FanId, Option<i32>>,
    pub operating_mode: Option<OperatingMode>,
    pub cool_boost: Option<bool>,
    pub gpu_mode: Option<GpuMode>,
    /// Whether charging stops at 80 %; follows later changes.
    pub charge_limit: Option<bool>,
    /// Power-off USB charging; follows later changes.
    pub usb_charging: Option<UsbChargingState>,
    /// The boot animation and sound; follows later changes.
    pub boot_animation: Option<bool>,
    /// The embedded controller's fan curve; `None` when none has been picked.
    pub fan_table: Option<FanTable>,
}

impl FirmwareState {
    /// Adopts readable firmware settings. Unreadable custom fan boosts retain the configured profile (Auto on a fresh
    /// installation), rather than fabricating a speed.
    pub fn to_profile(&self, defaults: &ControlProfile) -> ControlProfile {
        let behaviors: Vec<FanBehavior> = self.fan_behaviors.values().filter_map(|b| *b).collect();
        // A broken/unsupported custom-speed getter cannot supply a saved boost. Retain the configured fan profile
        // (Auto on a fresh install) instead of presenting a guessed percentage as an adopted firmware setting.
        let can_adopt_fans = !self
            .fan_behaviors
            .iter()
            .any(|(fan, b)| *b == Some(FanBehavior::Custom) && self.fan_boosts.get(fan).copied().flatten().is_none());
        let mode = if behaviors.contains(&FanBehavior::Custom) {
            FanControlMode::Custom
        } else if !behaviors.is_empty() && behaviors.iter().all(|b| *b == FanBehavior::Max) {
            FanControlMode::Max
        } else {
            FanControlMode::Auto
        };
        // A fan left on Auto next to a Custom one is a boost of 0 %, one on Max a boost of 100 %.
        let manual: BTreeMap<FanId, ManualFanSetting> = self
            .fan_behaviors
            .iter()
            .map(|(fan, behavior)| {
                let percent = match behavior {
                    Some(FanBehavior::Custom) => self
                        .fan_boosts
                        .get(fan)
                        .copied()
                        .flatten()
                        .unwrap_or_else(|| defaults.manual_for(*fan).percent),
                    Some(FanBehavior::Max) => 100,
                    _ => 0,
                };
                (*fan, ManualFanSetting::new(percent, false))
            })
            .collect();

        ControlProfile {
            mode: if can_adopt_fans { mode } else { defaults.mode },
            manual: if can_adopt_fans && mode == FanControlMode::Custom {
                manual
            } else {
                defaults.manual.clone()
            },
            operating_mode: self.operating_mode.or(defaults.operating_mode),
            cool_boost: self.cool_boost.or(defaults.cool_boost),
            fan_table: self.fan_table.or(defaults.fan_table),
            ..defaults.clone()
        }
    }
}

/// How worn the battery is, as it reports itself to Windows (the ACPI battery's `_BIX`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct BatteryHealth {
    /// What it held when new: mWh, or the battery's own units when `relative`.
    pub design_capacity: i32,
    /// What it holds when full now, in the same units.
    pub full_charge_capacity: i32,
    /// Charge cycles so far; `None` when the battery doesn't count them.
    pub cycle_count: Option<i32>,
    /// The capacities are in units of the battery's own, not mWh.
    pub relative: bool,
    pub manufacturer: Option<String>,
    /// The battery's model, e.g. "AP18E8M".
    pub name: Option<String>,
}

with_computed!(BatteryHealth, this {
    percent: i32 = "Percent" => this.percent(),
});

impl BatteryHealth {
    /// The full-charge capacity as a share of the design capacity (over 100 is possible on a new battery).
    pub fn percent(&self) -> i32 {
        if self.design_capacity > 0 {
            // Math.Round: halves to even.
            (100.0 * self.full_charge_capacity as f64 / self.design_capacity as f64).round_ties_even() as i32
        } else {
            0
        }
    }
}
