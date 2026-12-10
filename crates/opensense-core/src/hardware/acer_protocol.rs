//! Bit-level encoding of the Acer gaming WMI interface. Pure functions.

use opensense_contract::control::fan_speed;
use opensense_contract::hardware::{
    ActionFunction, FanBehavior, FanChannel, FanTable, OperatingMode, SensorId, UsbChargingState,
};

pub const GAMING_CLASS: &str = "AcerGamingFunction";
pub const ACTION_CLASS: &str = "APGeAction";

/// Battery charge limit and calibration; its methods take named parameters (see [`super::battery_protocol`]).
pub const BATTERY_CLASS: &str = "BatteryControl";

/// The firmware's event class (see `FirmwareEvent`).
pub const EVENT_CLASS: &str = "APGeEvent";

/// Bits 0-7 of every output are a status code; 0 is success.
pub fn status(output: u64) -> u8 {
    (output & 0xFF) as u8
}

pub fn is_ok(output: u64) -> bool {
    status(output) == 0
}

/// Misc settings (`Get/SetGamingMiscSetting`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MiscSetting {
    GpuMode = 0x02,
    /// The animation and sound at power-on (0 off, 1 on).
    BootAnimation = 0x06,
    /// The BIOS setup's switch for the custom boot logo ("Customize POST animation"; 0 off, 1 on).
    CustomBootLogo = 0x08,
    /// A bit per GPU mode the switch has: 1 hybrid, 2 discrete only, 4 automatic.
    GpuModeSupport = 0x09,
    SupportedOperatingModes = 0x0A,
    OperatingMode = 0x0B,
    /// Fn lock: 1 locked, 2 unlocked (ANV16-71/ANV16S-71).
    FnLock = 0x0F,
}

// --- sensors ---------------------------------------------------------------------------

pub const SUPPORTED_SENSORS_QUERY: u64 = 0x00;

pub fn sensor_read_input(id: SensorId) -> u64 {
    0x01 | ((id as u64) << 8)
}

pub fn sensor_value(output: u64) -> i32 {
    ((output >> 8) & 0xFFFF) as i32
}

/// Sensors listed in a [`SUPPORTED_SENSORS_QUERY`] answer: bit n of bits 24+ is sensor id n+1.
/// (AN515-57 answers 0x227000000 → CPU temp, CPU fan, system temp, GPU fan, GPU temp.)
pub fn decode_sensor_mask(output: u64) -> Vec<SensorId> {
    let mask = output >> 24;
    SensorId::ALL
        .iter()
        .copied()
        .filter(|&id| mask & (1u64 << (id as u8 - 1)) != 0)
        .collect()
}

// --- fans ------------------------------------------------------------------------------

/// The C# code threw ArgumentException for a fan without these: only controllable fans get here.
fn group_bit(fan: &FanChannel) -> u32 {
    fan.group_bit
        .unwrap_or_else(|| panic!("The {} fan can't be controlled.", fan.name)) as u32
}

fn speed_id(fan: &FanChannel) -> u8 {
    fan.speed_id
        .unwrap_or_else(|| panic!("The {} fan can't be controlled.", fan.name))
}

/// Each fan's behaviour sits at bits `16 + 2 × group bit` (CPU 16–17, GPU 22–23, GPU 2 24–25).
pub fn fan_behavior_input(settings: &[(FanChannel, FanBehavior)]) -> u64 {
    let (mut mask, mut modes) = (0u64, 0u64);
    for (fan, behavior) in settings {
        let bit = group_bit(fan);
        mask |= 1 << bit;
        modes |= (*behavior as u64) << (16 + 2 * bit);
    }
    mask | modes
}

/// `SetGamingFanSpeed` for a fan on Custom. The percentage is not a speed but a boost over Auto: the firmware keeps its
/// own curve and moves the fan that far towards full speed (0 % = Auto, 100 % = Max; measured on the AN515-57, where
/// Custom 40 % turned Auto's 3890 rpm into 4690 of 5880).
pub fn fan_speed_input(fan: &FanChannel, percent: i32) -> u64 {
    speed_id(fan) as u64 | ((percent.clamp(0, 100) as u64) << 8)
}

/// The control/UI step, matching the proven AN515-57 EC resolution (0–9 % boosts nothing, 95 % acts as 90 %). V16 wire
/// setters accept whole percentages; their physical quantization is unproved, so retain this conservative step until a
/// different effective resolution is established for those controllers.
pub const FAN_SPEED_STEP: i32 = fan_speed::STEP;

/// The nearest boost in the current control/UI steps.
pub fn nearest_fan_speed(percent: i32) -> i32 {
    fan_speed::nearest(percent)
}

/// `GetGamingFanBehavior` takes the same fan mask as the setter.
pub fn fan_behavior_query(fan: &FanChannel) -> u64 {
    1 << group_bit(fan)
}

/// Behaviour of `fan` in a `GetGamingFanBehavior` answer (same layout as the setter, shifted down 8).
pub fn fan_behavior_value(output: u64, fan: &FanChannel) -> Option<FanBehavior> {
    FanBehavior::from_number(((output >> (8 + 2 * group_bit(fan))) & 0x3) as i64)
}

/// `GetGamingFanSpeed` takes the speed id.
pub fn fan_boost_query(fan: &FanChannel) -> u64 {
    speed_id(fan) as u64
}

/// `GetGamingFanSpeed` takes the speed id and answers, in bits 8-15, the last percentage written with
/// `SetGamingFanSpeed`. It is not what the fan is doing: on Auto it still reads the old Custom value.
pub fn fan_boost_value(output: u64) -> i32 {
    ((output >> 8) & 0xFF) as i32
}

// --- fan table ---------------------------------------------------------------------------

/// `SetGamingFanTable`: the table in byte 0 (the AN515-57 V1.17 keeps only that byte, in the embedded controller).
pub fn fan_table_input(table: FanTable) -> u64 {
    table as u64
}

/// The table in a `GetGamingFanTable` answer, byte 1; None for 0 (none picked yet) or a value OpenSense doesn't know.
pub fn fan_table_value(output: u64) -> Option<FanTable> {
    FanTable::from_number(((output >> 8) & 0xFF) as i64)
}

/// The models NitroSense (3.01) sets a fan table on. It sends one only with its GPU overclock level, which runs where
/// the model's configuration lists its GPUs: these six, and a catch-all "ANX" configuration that no model name matches.
/// Other firmware answers the calls too, but the AN515-57's never reads the value back.
const FAN_TABLE_MODELS: [&str; 6] = ["AN515-46", "AN515-47", "AN515-58", "AN517-42", "AN517-43", "AN517-55"];

/// `model`: the laptop's model name, e.g. "Acer Nitro AN515-58".
pub fn uses_fan_table(model: Option<&str>) -> bool {
    model.is_some_and(|model| {
        let model = model.to_ascii_uppercase();
        FAN_TABLE_MODELS.iter().any(|m| model.contains(m))
    })
}

// --- CoolBoost (APGeAction) ------------------------------------------------------------

pub const COOL_BOOST_GET_INPUT: u64 = 0x0207;

pub fn cool_boost_set_input(on: bool) -> u64 {
    0x07 | ((on as u64) << 16)
}

pub fn cool_boost_value(output: u64) -> bool {
    ((output >> 8) & 0xFF) == 1
}

// --- APGeAction function 7: CoolBoost, or the operating mode ---------------------------

/// Sub-function 0 says what function 7 is, in byte 2 of its answer: 1 where it is CoolBoost (AN515-45/57), 6 where it is
/// the operating mode (PHN16-73, NL16-71G); a constant in their code. Stubs answer zeros.
pub const ACTION_FUNCTION_QUERY: u64 = 0x0007;

pub fn action_function_kind(output: u64) -> ActionFunction {
    match (output >> 16) as u8 {
        1 => ActionFunction::CoolBoost,
        6 => ActionFunction::OperatingMode,
        _ => ActionFunction::Unknown,
    }
}

/// Where function 7 is the operating mode, sub-function 2 answers it in byte 1 (the PHN16-73 the last one set; the
/// NL16-71G's ACPI ignores the sub-function), and a set takes it in byte 2.
pub const ACTION_MODE_QUERY: u64 = 0x0207;

/// The values there: Silent 2, Normal 0, Performance 3 in Acer's names, and Turbo 4 on the PHN16-73.
const ACTION_MODE_VALUES: [(OperatingMode, u8); 4] = [
    (OperatingMode::Quiet, 2),
    (OperatingMode::Balanced, 0),
    (OperatingMode::Performance, 3),
    (OperatingMode::Turbo, 4),
];

/// The modes all such firmware has. Nothing there tells whether Turbo is one (the NL16-71G answers a write of it with
/// success and does nothing), so it comes only from another source, such as the EC HID interface's list.
pub const ACTION_MODES: [OperatingMode; 3] = [
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
];

/// None for a mode function 7 has no value for.
pub fn action_mode_input(mode: OperatingMode) -> Option<u64> {
    ACTION_MODE_VALUES
        .iter()
        .find(|m| m.0 == mode)
        .map(|m| 0x07 | ((m.1 as u64) << 16))
}

pub fn action_mode_value(output: u64) -> Option<OperatingMode> {
    ACTION_MODE_VALUES
        .iter()
        .find(|m| m.1 == (output >> 8) as u8)
        .map(|m| m.0)
}

// --- Dust Defender (APGeAction function 7, sub-functions 1 and 3) ------------------------

/// Answers, in byte 3, whether the model has Dust Defender (AN515-57: 0x10000, no).
pub const DUST_DEFENDER_QUERY: u64 = 0x0107;

/// Answers, in byte 3, whether a cleaning run is going.
pub const DUST_DEFENDER_STATUS_QUERY: u64 = 0x0307;

/// Starts a cleaning run; there is no command to stop one.
pub const DUST_DEFENDER_START_INPUT: u64 = 0x0107;

/// The status of a start the embedded controller turned down for now (Acer: "EC bypass request").
pub const DUST_DEFENDER_BUSY: u8 = 0xE5;

/// Byte 3 of a [`DUST_DEFENDER_QUERY`] or [`DUST_DEFENDER_STATUS_QUERY`] answer.
pub fn dust_defender_value(output: u64) -> bool {
    ((output >> 24) & 0xFF) == 1
}

// --- power-off USB charging (APGeAction function 4) ------------------------------------

pub const USB_CHARGING_QUERY: u64 = 0x04;

/// Battery levels at which charging over USB stops while the laptop is off.
pub const USB_CHARGING_FLOORS: [i32; 3] = fan_speed::USB_CHARGING_FLOORS;

/// The floor Acer's software starts from.
pub const DEFAULT_USB_CHARGING_FLOOR: i32 = fan_speed::DEFAULT_USB_CHARGING_FLOOR;

const USB_CHARGING_ON: u8 = 0x0F;
const USB_CHARGING_OFF: u8 = 0x1F;

pub fn usb_charging_input(on: bool, floor: i32) -> u64 {
    USB_CHARGING_QUERY | ((if on { USB_CHARGING_ON } else { USB_CHARGING_OFF } as u64) << 8) | ((floor as u64) << 16)
}

/// Only state 0x0F is on. The floor is None when the firmware has none (the AN515-57 answers 0x6400 until it is first
/// set: state 0x64, no floor).
pub fn usb_charging_value(output: u64) -> UsbChargingState {
    let floor = ((output >> 16) & 0xFF) as i32;
    UsbChargingState {
        on: ((output >> 8) & 0xFF) as u8 == USB_CHARGING_ON,
        floor: USB_CHARGING_FLOORS.contains(&floor).then_some(floor),
    }
}

// --- battery status (GetGamingSysInfo 0x02) ---------------------------------------------

pub const BATTERY_STATUS_QUERY: u64 = 0x02;

/// The battery-boost flag, byte 5: 1 while the battery can add to the adapter's power (AN515-57 on AC at 100 %). Acer's
/// software allows the performance modes only on AC with the flag set.
pub fn battery_boost_value(output: u64) -> bool {
    ((output >> 40) & 0xFF) == 1
}

// --- misc settings (operating mode, GPU mode) ------------------------------------------

pub fn misc_get_input(setting: MiscSetting) -> u64 {
    setting as u64
}

pub fn misc_set_input(setting: MiscSetting, value: u8) -> u64 {
    setting as u64 | ((value as u64) << 8)
}

pub fn misc_value(output: u64) -> u8 {
    ((output >> 8) & 0xFF) as u8
}

/// Operating modes whose bit is set in a supported-modes mask (bit n = mode value n).
pub fn decode_operating_mode_mask(output: u64) -> Vec<OperatingMode> {
    let mask = (output >> 8) & 0xFFFF;
    OperatingMode::ALL
        .iter()
        .copied()
        .filter(|&m| mask & (1u64 << (m as u8)) != 0)
        .collect()
}

/// Whether `model` names `code` on its own: not inside a longer code (C#'s `(?<![A-Za-z0-9])code(?![A-Za-z0-9])`, any case).
pub fn names_model(model: &str, code: &str) -> bool {
    let (model, code) = (model.to_ascii_uppercase(), code.to_ascii_uppercase());
    let bytes = model.as_bytes();
    let mut start = 0;
    while let Some(found) = model[start..].find(&code) {
        let at = start + found;
        let end = at + code.len();
        let before = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        let after = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before && after {
            return true;
        }
        start = at + 1;
        while !model.is_char_boundary(start) {
            start += 1;
        }
    }
    false
}
