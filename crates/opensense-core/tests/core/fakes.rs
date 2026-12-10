//! Scriptable firmware and the other fakes the engine's parts are tested with (C#'s FakeFirmware.cs).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use opensense_contract::Guid;
use opensense_contract::hardware::{
    ClockOffsets, FanBehavior, GpuClock, GpuClockLimits, GpuClockReading, OperatingMode,
};
use opensense_contract::monitoring::{ChipSensor, SensorStatus};
use opensense_contract::settings::{SavedPowerScheme, SavedPowerValue};
use opensense_core::hardware::acer_protocol::*;
use opensense_core::hardware::firmware_events::{FirmwareEvent, FirmwareEventHandler, FirmwareEvents};
use opensense_core::hardware::keyboard_protocol;
use opensense_core::hardware::system_info::{PowerSource, PowerStatus};
use opensense_core::hardware::system_power::{PowerOverride, SystemPower};
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport, WmiValue};
use opensense_core::monitoring::{GpuClockControl, GpuPowerState, LoadMonitor, TemperatureSensor};
use opensense_core::{Error, Result};

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// Outputs of a named call.
pub fn outputs(values: &[(&str, WmiValue)]) -> WmiOutputs {
    WmiOutputs::new(values.iter().map(|(n, v)| ((*n).to_owned(), v.clone())))
}

pub fn int(value: u64) -> WmiValue {
    WmiValue::Integer(value)
}

pub fn bytes(value: &[u8]) -> WmiValue {
    WmiValue::Bytes(value.to_vec())
}

/// What the scriptable firmware answers and what it was asked; tests set and read it through [`FakeFirmware::state`].
pub struct FirmwareState {
    pub cpu_temp: Option<i32>,
    pub gpu_temp: i32,
    pub fail_cpu_temp: bool,
    pub supports_modes: bool,
    /// The supported operating modes by mode value: Quiet, Balanced, Performance and Turbo by default.
    pub mode_mask: u64,
    /// The battery-boost flag (`GetGamingSysInfo(0x02)` byte 5): off when the battery is too low to help the adapter.
    pub battery_boost: bool,
    /// Answers the CoolBoost query (APGeAction), as 2021-and-earlier Nitro firmware does.
    pub supports_cool_boost: bool,
    pub reject_everything: bool,
    /// Returned by every integer call while set, as the transport fails when WMI fails.
    pub fault: Option<Error>,
    /// The supported-sensor bitmap (bits 24+), the AN515-57's by default: CPU and GPU fans only.
    pub sensor_mask: u64,
    /// Behaviour by group bit.
    pub behavior: BTreeMap<i32, FanBehavior>,
    pub speed: BTreeMap<i32, i32>,
    /// Answers APGeAction function 7 as the NL16-71G's ACPI does: the operating mode (0, 2 or 3) whatever the
    /// sub-function, in Performance (3) as after a boot; other values are taken with success and change nothing.
    pub supports_action_modes: bool,
    pub action_mode: u8,
    /// Has Dust Defender (APGeAction function 7, sub-functions 1 and 3).
    pub supports_dust_defender: bool,
    pub dust_defender_running: bool,
    /// Turns a Dust Defender start down with status 0xE5, as a busy embedded controller does.
    pub dust_defender_busy: bool,
    pub mode: OperatingMode,
    pub cool_boost: bool,
    pub calls: Vec<(String, u64)>,
    pub array_calls: Vec<(String, Vec<u8>)>,
    /// Has `BatteryControl` with the 80 % limit and calibration, like the AN515-57.
    pub supports_battery: bool,
    pub health_mode: bool,
    pub calibrating: bool,
    /// Has power-off USB charging (APGeAction function 4); starts as the AN515-57's factory answer.
    pub supports_usb_charging: bool,
    pub usb_charging: u64,
    /// Has `Get/SetGamingFanTable`; the table starts as the AN515-57's (0, none picked).
    pub supports_fan_table: bool,
    pub fan_table: u8,
    /// The `GetGamingProfile(0)` answer, or none (an error).
    pub profile: Option<u64>,
    /// The backlight auto-off function `0x84` answers (brightness and timeout 0).
    pub supports_backlight_hotkey: bool,
    /// What misc 9 answers (the GPU modes, a bit per mode); with it, misc 2 answers `gpu_mode`. Neither by default.
    pub gpu_modes: Option<u8>,
    pub gpu_mode: u8,
    pub named_calls: Vec<(String, BTreeMap<String, WmiValue>)>,
}

impl FirmwareState {
    /// The calls that set something.
    pub fn writes(&self) -> Vec<(String, u64)> {
        self.calls.iter().filter(|c| c.0.starts_with("Set")).cloned().collect()
    }
}

/// Scriptable firmware: tests set temperatures directly and inspect every call made.
pub struct FakeFirmware {
    state: Mutex<FirmwareState>,
}

impl FakeFirmware {
    pub fn new() -> Arc<FakeFirmware> {
        FakeFirmware::with(|_| {})
    }

    pub fn with(setup: impl FnOnce(&mut FirmwareState)) -> Arc<FakeFirmware> {
        let mut state = FirmwareState {
            cpu_temp: Some(60),
            gpu_temp: 55,
            fail_cpu_temp: false,
            supports_modes: false,
            mode_mask: 0x33,
            battery_boost: true,
            supports_cool_boost: false,
            reject_everything: false,
            fault: None,
            sensor_mask: 0x227 << 24,
            behavior: [(0, FanBehavior::Auto), (3, FanBehavior::Auto), (4, FanBehavior::Auto)].into(),
            speed: BTreeMap::new(),
            supports_action_modes: false,
            action_mode: 3,
            supports_dust_defender: false,
            dust_defender_running: false,
            dust_defender_busy: false,
            mode: OperatingMode::Balanced,
            cool_boost: false,
            calls: Vec::new(),
            array_calls: Vec::new(),
            supports_battery: false,
            health_mode: false,
            calibrating: false,
            supports_usb_charging: false,
            usb_charging: 0x6400,
            supports_fan_table: false,
            fan_table: 0,
            profile: None,
            supports_backlight_hotkey: false,
            gpu_modes: None,
            gpu_mode: 1,
            named_calls: Vec::new(),
        };
        setup(&mut state);
        Arc::new(FakeFirmware {
            state: Mutex::new(state),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, FirmwareState> {
        lock(&self.state)
    }

    pub fn transport(self: &Arc<Self>) -> Arc<dyn WmiTransport> {
        self.clone()
    }
}

fn flag(on: bool) -> u8 {
    on as u8
}

impl WmiTransport for FakeFirmware {
    fn is_class_available(&self, _class: &str) -> Result<bool> {
        Ok(true)
    }

    fn invoke(&self, _class: &str, method: &str, input: u64) -> Result<u64> {
        let mut s = self.state();
        if let Some(fault) = &s.fault {
            return Err(fault.clone());
        }
        s.calls.push((method.to_owned(), input));
        if s.reject_everything && method.starts_with("Set") {
            return Ok(1);
        }
        Ok(match method {
            "GetGamingSysInfo" if input == 0 => s.sensor_mask,
            "GetGamingSysInfo" if input == BATTERY_STATUS_QUERY => {
                if s.battery_boost {
                    1 << 40
                } else {
                    0
                }
            }
            "GetGamingSysInfo" => match (input >> 8) & 0xFF {
                1 if s.fail_cpu_temp => 1,
                1 => (s.cpu_temp.unwrap_or(0) as u64) << 8,
                10 => (s.gpu_temp as u64) << 8,
                2 | 6 | 9 => 3000 << 8,
                4 | 8 => 2000 << 8,
                _ => 0,
            },
            "SetGamingFanBehavior" => {
                let bits: Vec<i32> = s.behavior.keys().copied().collect();
                for bit in bits {
                    if input & (1 << bit) != 0 {
                        let value = (input >> (16 + 2 * bit)) & 3;
                        s.behavior.insert(bit, FanBehavior::from_number(value as i64).unwrap());
                    }
                }
                0
            }
            "SetGamingFanSpeed" => {
                s.speed.insert((input & 0xFF) as i32, ((input >> 8) & 0xFF) as i32);
                0
            }
            "GetGamingFanBehavior" => {
                s.behavior
                    .iter()
                    .filter(|(bit, _)| input & (1 << **bit) != 0)
                    .fold(0u64, |value, (bit, b)| value | ((*b as u64) << (2 * bit)))
                    << 8
            }
            "GetFunction" if s.supports_action_modes && input & 0xFF == 0x07 => {
                ((s.action_mode as u64) << 8) | (6 << 16)
            }
            "SetFunction" if s.supports_action_modes && input & 0xFF == 0x07 => {
                let value = (input >> 16) as u8;
                if matches!(value, 0 | 2 | 3) {
                    s.action_mode = value;
                }
                0
            }
            "GetFunction" if input == DUST_DEFENDER_QUERY => {
                (if s.supports_dust_defender { 1 << 24 } else { 0 }) | (1 << 16)
            }
            "GetFunction" if input == DUST_DEFENDER_STATUS_QUERY => {
                (if s.dust_defender_running { 1 << 24 } else { 0 }) | (1 << 16)
            }
            "SetFunction" if s.supports_dust_defender && input == DUST_DEFENDER_START_INPUT => {
                if s.dust_defender_busy {
                    DUST_DEFENDER_BUSY as u64
                } else {
                    s.dust_defender_running = true;
                    0
                }
            }
            "GetGamingFanSpeed" => (s.speed.get(&(input as i32)).copied().unwrap_or(0) as u64) << 8,
            "GetGamingMiscSetting" if s.supports_modes && input == 0x0A => s.mode_mask << 8,
            "GetGamingMiscSetting" if s.supports_modes && input == 0x0B => (s.mode as u64) << 8,
            "SetGamingMiscSetting" if s.supports_modes && input & 0xFF == 0x0B => {
                s.mode = OperatingMode::from_number((input >> 8) as i64).unwrap();
                0
            }
            "GetGamingMiscSetting" if s.gpu_modes.is_some() && input == 0x09 => (s.gpu_modes.unwrap() as u64) << 8,
            "GetGamingMiscSetting" if s.gpu_modes.is_some() && input == 0x02 => (s.gpu_mode as u64) << 8,
            "GetFunction"
                if s.supports_cool_boost && (input == COOL_BOOST_GET_INPUT || input == ACTION_FUNCTION_QUERY) =>
            {
                // Byte 2 = 1: the AN515-45/57's mark for CoolBoost.
                ((s.cool_boost as u64) << 8) | (1 << 16)
            }
            "SetFunction" if input & 0xFFFF == 0x07 => {
                s.cool_boost = (input >> 16) & 1 == 1;
                0
            }
            "GetFunction" if s.supports_usb_charging && input == USB_CHARGING_QUERY => s.usb_charging,
            "SetFunction" if s.supports_usb_charging && input & 0xFF == 0x04 => {
                s.usb_charging = input & !0xFF;
                0
            }
            "SetGamingFanTable" if s.supports_fan_table => {
                s.fan_table = input as u8;
                0
            }
            "GetGamingProfile" if s.profile.is_some() => s.profile.unwrap(),
            "GetFunction"
                if s.supports_backlight_hotkey && input == keyboard_protocol::backlight_timeout_query(0x84) =>
            {
                0x80000
            }
            _ => 1,
        })
    }

    fn invoke_array(&self, _class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        let mut s = self.state();
        s.array_calls
            .push((method.to_owned(), input.unwrap_or_default().to_vec()));
        Ok(if method.starts_with("Set") && !s.reject_everything {
            WmiArrayResult::new(0, None)
        } else {
            WmiArrayResult::new(1, None)
        })
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        let mut s = self.state();
        let args: BTreeMap<String, WmiValue> = inputs.iter().map(|a| (a.name.clone(), a.value.clone())).collect();
        s.named_calls.push((method.to_owned(), args.clone()));
        if s.supports_fan_table && class == GAMING_CLASS && method == "GetGamingFanTable" {
            return Ok(outputs(&[("gmOutput", int((s.fan_table as u64) << 8))]));
        }
        let unscripted = || Err(Error::Wmi(format!("{class}.{method} is not scripted.")));
        if !s.supports_battery || class != BATTERY_CLASS {
            return unscripted();
        }
        match method {
            "GetBatteryHealthControlStatus" => Ok(outputs(&[
                ("uFunctionList", int(3)),
                (
                    "uFunctionStatus",
                    bytes(&[flag(s.health_mode), flag(s.calibrating), 0, 0, 0]),
                ),
                ("uReturn", bytes(&[0, 0])),
            ])),
            "SetBatteryHealthControl" if s.reject_everything => {
                Ok(outputs(&[("uReturn", int(1)), ("uReservedOut", int(0))]))
            }
            "SetBatteryHealthControl" => {
                let on = integer(&args, "uFunctionStatus") == 1;
                match integer(&args, "uFunctionMask") {
                    1 => s.health_mode = on,
                    2 => s.calibrating = on,
                    _ => {}
                }
                Ok(outputs(&[("uReturn", int(0)), ("uReservedOut", int(0))]))
            }
            _ => unscripted(),
        }
    }

    fn read_strings(&self, _class: &str, _property: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn has_array_input(&self, _class: &str, method: &str) -> Result<bool> {
        Ok(method == "SetGamingKBBacklight")
    }
}

/// An integer argument of a named call.
pub fn integer(args: &BTreeMap<String, WmiValue>, name: &str) -> u64 {
    match args.get(name) {
        Some(WmiValue::Integer(value)) => *value,
        other => panic!("{name} is {other:?}"),
    }
}

/// A text argument of a named call.
pub fn text<'a>(args: &'a BTreeMap<String, WmiValue>, name: &str) -> &'a str {
    match args.get(name) {
        Some(WmiValue::Text(value)) => value,
        other => panic!("{name} is {other:?}"),
    }
}

pub struct FakeLoad;

impl LoadMonitor for FakeLoad {
    fn cpu_name(&self) -> Option<String> {
        Some("cpu".to_owned())
    }

    fn gpu_name(&self) -> Option<String> {
        Some("gpu".to_owned())
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        (Some(10.0), Some(5.0))
    }
}

pub struct FakePower {
    pub status: Mutex<PowerStatus>,
}

impl FakePower {
    pub fn new() -> Arc<FakePower> {
        Arc::new(FakePower {
            status: Mutex::new(PowerStatus {
                on_ac: true,
                battery_percent: Some(80),
                charging: None,
            }),
        })
    }

    pub fn set_on_ac(&self, on_ac: bool) {
        lock(&self.status).on_ac = on_ac;
    }
}

impl PowerSource for FakePower {
    fn read(&self) -> PowerStatus {
        *lock(&self.status)
    }
}

/// Windows' power management: records what was held and changed.
#[derive(Default)]
pub struct FakeSystemPower {
    pub awake: Mutex<bool>,
    /// The power plan's settings: (subgroup, setting) → value, the same on AC and battery.
    pub values: Mutex<BTreeMap<(Guid, Guid), u32>>,
}

pub const SCHEME: Guid = Guid(0x381b4222_f694_41f0_9685_ff5bb260df2e);

impl FakeSystemPower {
    pub fn new() -> Arc<FakeSystemPower> {
        Arc::new(FakeSystemPower::default())
    }

    pub fn awake(&self) -> bool {
        *lock(&self.awake)
    }
}

impl SystemPower for FakeSystemPower {
    fn hold_awake(&self) {
        *lock(&self.awake) = true;
    }

    fn release_awake(&self) {
        *lock(&self.awake) = false;
    }

    fn override_settings(&self, changes: &[PowerOverride]) -> Option<SavedPowerScheme> {
        let mut values = lock(&self.values);
        let saved = changes
            .iter()
            .map(|o| {
                let old = values.get(&(o.subgroup, o.setting)).copied().unwrap_or(1);
                SavedPowerValue {
                    subgroup: o.subgroup,
                    setting: o.setting,
                    ac: old,
                    dc: old,
                }
            })
            .collect();
        for o in changes {
            values.insert((o.subgroup, o.setting), o.value);
        }
        Some(SavedPowerScheme {
            scheme: SCHEME,
            values: saved,
        })
    }

    fn restore(&self, saved: &SavedPowerScheme) -> bool {
        let mut values = lock(&self.values);
        for value in &saved.values {
            values.insert((value.subgroup, value.setting), value.ac);
        }
        true
    }
}

/// Firmware events raised by the test.
pub struct FakeFirmwareEvents {
    pub available: Mutex<bool>,
    handler: Mutex<Option<FirmwareEventHandler>>,
}

impl FakeFirmwareEvents {
    pub fn new() -> Arc<FakeFirmwareEvents> {
        Arc::new(FakeFirmwareEvents {
            available: Mutex::new(true),
            handler: Mutex::new(None),
        })
    }

    pub fn started(&self) -> bool {
        lock(&self.handler).is_some()
    }

    pub fn raise(&self, detail: &[u8]) {
        let handler = lock(&self.handler).clone();
        if let Some(handler) = handler {
            handler(&FirmwareEvent::decode(Some(detail)).unwrap());
        }
    }
}

impl FirmwareEvents for FakeFirmwareEvents {
    fn start(&self, handler: FirmwareEventHandler) -> bool {
        if !*lock(&self.available) {
            return false;
        }
        *lock(&self.handler) = Some(handler);
        true
    }

    fn stop(&self) {
        *lock(&self.handler) = None;
    }
}

/// The GPU driver's sensor: counts reads, since reading a sleeping GPU could wake it.
pub struct FakeGpuSensor {
    pub temperature: Mutex<Option<f64>>,
    pub limit: Mutex<Option<i32>>,
    pub reads: Mutex<i32>,
}

impl FakeGpuSensor {
    pub fn new(temperature: Option<f64>, limit: Option<i32>) -> Arc<FakeGpuSensor> {
        Arc::new(FakeGpuSensor {
            temperature: Mutex::new(temperature),
            limit: Mutex::new(limit),
            reads: Mutex::new(0),
        })
    }

    pub fn reads(&self) -> i32 {
        *lock(&self.reads)
    }

    pub fn status() -> SensorStatus {
        SensorStatus::new(ChipSensor::NvidiaDriver, None)
    }
}

impl TemperatureSensor for FakeGpuSensor {
    fn status(&self) -> SensorStatus {
        FakeGpuSensor::status()
    }

    fn read(&self) -> Result<Option<f64>> {
        *lock(&self.reads) += 1;
        Ok(*lock(&self.temperature))
    }

    fn limit(&self) -> Option<i32> {
        *lock(&self.limit)
    }
}

/// The CPU's own sensor, with the limit it reports (TjMax less any TCC offset).
pub struct FakeCpuSensor {
    pub temperature: Mutex<Option<f64>>,
    pub limit: Mutex<Option<i32>>,
}

impl FakeCpuSensor {
    pub fn new(temperature: Option<f64>, limit: Option<i32>) -> Arc<FakeCpuSensor> {
        Arc::new(FakeCpuSensor {
            temperature: Mutex::new(temperature),
            limit: Mutex::new(limit),
        })
    }

    pub fn status() -> SensorStatus {
        SensorStatus::new(ChipSensor::IntelPackage, Some(100))
    }
}

impl TemperatureSensor for FakeCpuSensor {
    fn status(&self) -> SensorStatus {
        FakeCpuSensor::status()
    }

    fn read(&self) -> Result<Option<f64>> {
        Ok(*lock(&self.temperature))
    }

    fn limit(&self) -> Option<i32> {
        *lock(&self.limit)
    }
}

pub struct FakeGpuPowerState(pub Option<bool>);

impl GpuPowerState for FakeGpuPowerState {
    fn is_on(&self) -> Option<bool> {
        self.0
    }
}

/// What [`FakeGpuClocks`] holds and was asked.
pub struct GpuClocksState {
    pub offsets: ClockOffsets,
    pub limits: GpuClockLimits,
    pub no_offsets: bool,
    pub refuse: bool,
    pub reads: i32,
    pub writes: Vec<(GpuClock, i32)>,
    pub unsupported: bool,
}

/// An NVIDIA driver's clock offsets.
pub struct FakeGpuClocks {
    state: Mutex<GpuClocksState>,
}

impl FakeGpuClocks {
    /// AN515-57, RTX 3070.
    pub const ACER_LIMITS: GpuClockLimits = GpuClockLimits::new(-1000, 1000, -2000, 6000);

    pub fn new() -> Arc<FakeGpuClocks> {
        Arc::new(FakeGpuClocks {
            state: Mutex::new(GpuClocksState {
                offsets: ClockOffsets::NONE,
                limits: FakeGpuClocks::ACER_LIMITS,
                no_offsets: false,
                refuse: false,
                reads: 0,
                writes: Vec::new(),
                unsupported: false,
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, GpuClocksState> {
        lock(&self.state)
    }
}

impl GpuClockControl for FakeGpuClocks {
    fn device(&self) -> String {
        r"PCI\VEN_10DE&DEV_249D&SUBSYS_153A1025&REV_A1".to_owned()
    }

    fn driver_version(&self) -> Option<String> {
        Some("610.62".to_owned())
    }

    fn unsupported(&self) -> bool {
        self.state().unsupported
    }

    fn read(&self) -> Option<GpuClockReading> {
        let mut s = self.state();
        s.reads += 1;
        s.unsupported = s.no_offsets;
        (!s.no_offsets).then(|| GpuClockReading {
            offsets: s.offsets,
            limits: s.limits,
        })
    }

    fn write(&self, clock: GpuClock, offset_mhz: i32) -> bool {
        let mut s = self.state();
        s.writes.push((clock, offset_mhz));
        if s.refuse {
            return false;
        }
        match clock {
            GpuClock::Core => s.offsets.core_mhz = offset_mhz,
            GpuClock::Memory => s.offsets.memory_mhz = offset_mhz,
        }
        true
    }
}
