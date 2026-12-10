//! Encoding of the `BatteryControl` WMI class, whose methods take named parameters. Every function is a bit: the status
//! lists supported functions as bits of `uFunctionList` and whether each is on in `uFunctionStatus[bit index]` (1 = on).
//! Measured on the AN515-57: both functions listed, health mode takes effect at once. Pure functions.

use super::wmi::{WmiArgument, WmiOutputs};

/// Battery functions of `BatteryControl`, by their bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BatteryFunction {
    /// Charging stops at 80 % to slow the battery's wear.
    HealthMode = 1,
    /// The firmware charges the battery full, runs it down and charges it again, to measure it anew.
    Calibration = 2,
}

/// What the battery supports and what is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryHealthStatus {
    pub health_mode_supported: bool,
    pub calibration_supported: bool,
    pub health_mode: bool,
    pub calibrating: bool,
}

/// The laptop's battery (0 is refused).
pub const BATTERY_NUMBER: u8 = 1;

/// The query Acer's software asks the status with.
pub const STATUS_QUERY: u8 = 1;

pub fn status_arguments() -> Vec<WmiArgument> {
    vec![
        WmiArgument::integer("uBatteryNo", BATTERY_NUMBER as u64),
        WmiArgument::integer("uFunctionQuery", STATUS_QUERY as u64),
        WmiArgument::bytes("uReserved", vec![0; 2]),
    ]
}

pub fn set_arguments(function: BatteryFunction, on: bool) -> Vec<WmiArgument> {
    vec![
        WmiArgument::integer("uBatteryNo", BATTERY_NUMBER as u64),
        WmiArgument::integer("uFunctionMask", function as u64),
        WmiArgument::integer("uFunctionStatus", on as u64),
        WmiArgument::bytes("uReservedIn", vec![0; 5]),
    ]
}

/// The status, or None when the firmware answered with an error.
pub fn decode_status(outputs: &WmiOutputs) -> Option<BatteryHealthStatus> {
    let result = outputs.bytes("uReturn")?;
    if result.iter().any(|&b| b != 0) {
        return None;
    }
    let list = outputs.value("uFunctionList")?;
    let status = outputs.bytes("uFunctionStatus")?;
    let supported = |f: BatteryFunction| list & (f as u64) != 0;
    let on = |f: BatteryFunction| {
        let index = (f as u8).trailing_zeros() as usize;
        index < status.len() && status[index] == 1
    };
    Some(BatteryHealthStatus {
        health_mode_supported: supported(BatteryFunction::HealthMode),
        calibration_supported: supported(BatteryFunction::Calibration),
        health_mode: on(BatteryFunction::HealthMode),
        calibrating: on(BatteryFunction::Calibration),
    })
}

pub fn set_succeeded(outputs: &WmiOutputs) -> bool {
    outputs.value("uReturn") == Some(0)
}
