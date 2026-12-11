//! What the user wants the fans, modes, keyboard and power to do, what the control loop reports, and the pure rules
//! both the engine and the app follow (curves, Anti-throttle, operating-mode policy, GPU clock settings).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::hardware::{ClockOffsets, FanBehavior, FanChannel, FanId, FanTable, GpuClockLimits, OperatingMode};
use crate::lighting::{LightingLocation, LightingSettings};
use crate::monitoring::{TemperatureOrigin, ThermalLimits};
use crate::wire::{DateTime, wire_enum, with_computed};

wire_enum! {
    /// What a [`ControlNotice`] reports. The engine sends the kind; the app words it in the user's language.
    pub enum NoticeKind {
        /// The firmware interface refused access: the engine is not running with administrator rights.
        FirmwareAccessDenied,
        /// The control loop hit an unexpected error (see [`ControlNotice::detail`]).
        ControlLoopError,
        /// The firmware refused [`ControlNotice::operating_mode`].
        OperatingModeRejected,
        CoolBoostRejected,
        /// The firmware refused the fan curve ([`ControlProfile::fan_table`]).
        FanTableRejected,
        /// The CPU temperature stopped reporting, so the fans were handed back to the firmware.
        FansHandedBack,
        LightingRejected,
        BacklightTimeoutRejected,
        WindowsKeyRejected,
        LcdOverdriveRejected,
        ChargeLimitRejected,
        UsbChargingRejected,
        /// The battery calibration finished.
        CalibrationFinished,
        /// The laptop slept or shut down during the calibration, which ends it.
        CalibrationInterrupted,
        /// The adapter was unplugged, so the calibration was stopped.
        CalibrationStoppedUnplugged,
        /// The graphics driver refused the GPU clock offsets.
        GpuClocksRejected,
        /// The Mode key switched to [`ControlNotice::operating_mode`] (a toast, like Acer's on-screen display).
        OperatingModeSwitchedByKey,
        /// The Mode key is set to Turbo, which needs the adapter and a charged battery.
        TurboUnavailable,
        /// The power supply changed which mode runs (see [`ControlNotice::power_limit`]): now
        /// [`ControlNotice::operating_mode`].
        OperatingModeChangedByPower,
        FnLockRejected,
    }
}

/// Something the user should know about, e.g. the firmware rejected a change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ControlNotice {
    pub kind: NoticeKind,
    /// Technical detail shown as it is, such as an error message.
    #[serde(default)]
    pub detail: Option<String>,
    /// Worth interrupting the user for (failsafe), not just a banner in the window.
    #[serde(default)]
    pub important: bool,
    /// The mode the firmware refused, or the one now running.
    #[serde(default)]
    pub operating_mode: Option<OperatingMode>,
    /// What the power supply allows, for the operating-mode notices.
    #[serde(default)]
    pub power_limit: Option<PowerLimit>,
    /// The light that rejected a change ([`NoticeKind::LightingRejected`]).
    #[serde(default)]
    pub light: Option<LightingLocation>,
}

impl ControlNotice {
    pub fn new(kind: NoticeKind) -> Self {
        Self {
            kind,
            detail: None,
            important: false,
            operating_mode: None,
            power_limit: None,
            light: None,
        }
    }

    pub fn with_detail(kind: NoticeKind, detail: impl Into<String>) -> Self {
        Self {
            detail: Some(detail.into()),
            ..Self::new(kind)
        }
    }
}

wire_enum! {
    /// Fan modes. The firmware's Custom behaviour is not a fixed speed: it adds speed on top of Auto (0 % is Auto,
    /// 100 % is full speed), so every percentage OpenSense sends is such a boost.
    #[derive(Default)]
    pub enum FanControlMode {
        /// Firmware controls the fans; OpenSense boosts them near the chips' limits (Anti-throttle), unless that is
        /// turned off.
        #[default]
        Auto,
        /// All fans at full speed.
        Max,
        /// A boost per fan, fixed or following a curve.
        Custom,
    }
}

/// One fan in Custom mode: a fixed boost, or the boost its curve gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ManualFanSetting {
    pub percent: i32,
    pub use_curve: bool,
}

impl ManualFanSetting {
    pub const fn new(percent: i32, use_curve: bool) -> Self {
        Self { percent, use_curve }
    }
}

impl Default for ManualFanSetting {
    fn default() -> Self {
        Self {
            percent: 30,
            use_curve: false,
        }
    }
}

/// A fan's curve in Custom mode. It follows the fan's own chip: the CPU fan the CPU, GPU fans the GPU.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CurveFanSetting {
    pub curve: FanCurve,
}

impl CurveFanSetting {
    pub fn new(curve: FanCurve) -> Self {
        Self { curve }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SafetySettings {
    pub restore_auto_on_exit: bool,
}

impl Default for SafetySettings {
    fn default() -> Self {
        Self {
            restore_auto_on_exit: true,
        }
    }
}

wire_enum! {
    /// What the laptop's Mode key does (a choice Acer's software offers on laptops with the key).
    #[derive(Default)]
    pub enum ModeKeyAction {
        /// Steps through the modes: Balanced, Performance, Turbo, Quiet on AC; Balanced and Eco on battery.
        #[default]
        Cycle,
        /// Turns Turbo on, and off again back to the mode before.
        TurboToggle,
    }
}

/// Everything the control loop needs to know about what the user wants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ControlProfile {
    pub mode: FanControlMode,
    /// Auto adds speed near the chips' limits ([`anti_throttle`]).
    pub auto_boost: bool,
    pub manual: BTreeMap<FanId, ManualFanSetting>,
    /// Custom mode's curves, used by fans set to [`ManualFanSetting::use_curve`].
    pub curves: BTreeMap<FanId, CurveFanSetting>,
    /// Desired CoolBoost state; `None` leaves the firmware setting alone.
    pub cool_boost: Option<bool>,
    /// The embedded controller's fan curve, which Auto follows and boosts add to; `None` leaves the firmware setting
    /// alone.
    pub fan_table: Option<FanTable>,
    /// Desired operating mode on AC power; `None` leaves the firmware setting alone.
    pub operating_mode: Option<OperatingMode>,
    /// Desired operating mode on battery (Eco, Quiet or Balanced); `None` keeps the AC mode where the battery allows it,
    /// else Balanced (see [`mode_policy`]).
    pub battery_operating_mode: Option<OperatingMode>,
    /// What the laptop's Mode key does.
    pub mode_key: ModeKeyAction,
    /// The mode the Mode key goes back to when it turns Turbo off (the one before Turbo).
    pub turbo_return_mode: Option<OperatingMode>,
    /// The discrete GPU's clock offsets, by operating mode; none by default.
    pub gpu_clocks: GpuClockSettings,
    pub safety: SafetySettings,
}

impl Default for ControlProfile {
    fn default() -> Self {
        Self {
            mode: FanControlMode::Auto,
            auto_boost: true,
            manual: BTreeMap::from([
                (FanId::Cpu, ManualFanSetting::default()),
                (FanId::Gpu, ManualFanSetting::default()),
            ]),
            curves: BTreeMap::from([
                (FanId::Cpu, Self::default_curve(FanId::Cpu)),
                (FanId::Gpu, Self::default_curve(FanId::Gpu)),
            ]),
            cool_boost: None,
            fan_table: None,
            operating_mode: None,
            battery_operating_mode: None,
            mode_key: ModeKeyAction::Cycle,
            turbo_return_mode: None,
            gpu_clocks: GpuClockSettings::default(),
            safety: SafetySettings::default(),
        }
    }
}

impl ControlProfile {
    pub fn manual_for(&self, fan: FanId) -> ManualFanSetting {
        self.manual.get(&fan).copied().unwrap_or_default()
    }

    pub fn curve_for(&self, fan: FanId) -> CurveFanSetting {
        self.curves
            .get(&fan)
            .cloned()
            .unwrap_or_else(|| Self::default_curve(fan))
    }

    /// OpenSense adds speed on top of the firmware's in `mode` (as opposed to leaving Auto alone).
    pub fn boosts(&self, mode: FanControlMode) -> bool {
        mode == FanControlMode::Custom || (mode == FanControlMode::Auto && self.auto_boost)
    }

    /// A curve nobody has set yet: Auto's, for the usual limits (the app offers the laptop's own as a preset).
    fn default_curve(fan: FanId) -> CurveFanSetting {
        CurveFanSetting::new(anti_throttle::for_chip(
            FanChannel::get(fan).chip,
            ThermalLimits::DEFAULT,
        ))
    }
}

/// A point of a [`FanCurve`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CurvePoint {
    pub temperature: i32,
    pub percent: i32,
}

impl CurvePoint {
    pub const fn new(temperature: i32, percent: i32) -> Self {
        Self { temperature, percent }
    }
}

/// Temperature (°C) → boost (%) mapping, linear between points, flat beyond the ends. A boost is how far the fan goes
/// from the firmware's Auto speed towards full speed: 0 % leaves Auto alone, 100 % is full speed. The points are kept
/// within range and in temperature order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", from = "RawFanCurve")]
pub struct FanCurve {
    points: Vec<CurvePoint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", default)]
#[derive(Default)]
struct RawFanCurve {
    points: Vec<CurvePoint>,
}

impl From<RawFanCurve> for FanCurve {
    fn from(raw: RawFanCurve) -> Self {
        FanCurve::new(raw.points)
    }
}

impl FanCurve {
    pub const MIN_TEMPERATURE: i32 = 20;
    pub const MAX_TEMPERATURE: i32 = 100;
    pub const MAX_POINTS: usize = 12;

    pub fn new(points: impl IntoIterator<Item = CurvePoint>) -> Self {
        let mut points: Vec<CurvePoint> = points
            .into_iter()
            .map(|p| {
                CurvePoint::new(
                    p.temperature.clamp(Self::MIN_TEMPERATURE, Self::MAX_TEMPERATURE),
                    p.percent.clamp(0, 100),
                )
            })
            .collect();
        points.sort_by_key(|p| p.temperature); // stable, as OrderBy
        Self { points }
    }

    pub fn from_pairs(points: &[(i32, i32)]) -> Self {
        Self::new(points.iter().map(|&(t, p)| CurvePoint::new(t, p)))
    }

    pub fn points(&self) -> &[CurvePoint] {
        &self.points
    }

    pub fn evaluate(&self, temperature: f64) -> i32 {
        let pts = &self.points;
        let Some(first) = pts.first() else {
            return 100;
        };
        if temperature <= first.temperature as f64 {
            return first.percent;
        }
        for pair in pts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if temperature > b.temperature as f64 {
                continue;
            }
            if b.temperature == a.temperature {
                return a.percent.max(b.percent);
            }
            let t = (temperature - a.temperature as f64) / (b.temperature - a.temperature) as f64;
            // Math.Round: halves to even.
            return (a.percent as f64 + (b.percent - a.percent) as f64 * t).round_ties_even() as i32;
        }
        pts[pts.len() - 1].percent
    }
}

/// Auto's boost (Anti-throttle), and Custom's Default preset: each fan is left to the firmware until its chip nears the
/// temperature where it would slow itself down ([`ThermalLimits`]), and reaches full speed by then. Below that the
/// chips don't slow down, so a boost there would only add noise.
pub mod anti_throttle {
    use super::FanCurve;
    use crate::hardware::FanChip;
    use crate::monitoring::ThermalLimits;

    /// The CPU fan's curve: from 12 °C under the CPU's limit to full speed 6 °C under it. Intel's Dynamic Tuning, as
    /// Acer sets it up on the AN515-57, starts cutting the CPU's power at 94 °C (TjMax 100 °C), and the package
    /// temperature peaks a few degrees over the average the curve steps on.
    pub fn cpu(limit: i32) -> FanCurve {
        FanCurve::from_pairs(&[(limit - 12, 0), (limit - 6, 100)])
    }

    /// A GPU fan's curve: from 6 °C under the GPU's limit to full speed at it. The driver holds the GPU there by
    /// lowering its clocks bit by bit, and the GPU's temperature moves slowly.
    pub fn gpu(limit: i32) -> FanCurve {
        FanCurve::from_pairs(&[(limit - 6, 0), (limit, 100)])
    }

    /// The curve of a fan that cools `chip`.
    pub fn for_chip(chip: FanChip, limits: ThermalLimits) -> FanCurve {
        if chip == FanChip::Gpu {
            gpu(limits.gpu)
        } else {
            cpu(limits.cpu)
        }
    }
}

/// Fan boosts in the steps the embedded controller counts.
pub mod fan_speed {
    /// The control/UI step, matching the proven AN515-57 EC resolution (0–9 % boosts nothing, 95 % acts as 90 %). V16
    /// wire setters accept whole percentages; their physical quantization is unproved, so retain this conservative step
    /// until a different effective resolution is established for those controllers.
    pub const STEP: i32 = 10;

    /// The nearest boost in the current control/UI steps.
    pub fn nearest(percent: i32) -> i32 {
        // MidpointRounding.AwayFromZero, on a non-negative value: f64::round.
        (percent.clamp(0, 100) as f64 / STEP as f64).round() as i32 * STEP
    }

    /// Battery levels at which charging over USB stops while the laptop is off.
    pub const USB_CHARGING_FLOORS: [i32; 3] = [10, 20, 30];

    /// The floor Acer's software starts from.
    pub const DEFAULT_USB_CHARGING_FLOOR: i32 = 30;
}

/// Overclocking the discrete (NVIDIA) GPU: offsets for each operating mode, as in Acer's software, or one set on
/// laptops without operating modes. None set leaves the clocks to the driver, and to tools such as Afterburner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GpuClockSettings {
    /// Overclocking is switched on (after a warning): the offsets below apply only while it is. Settings version 2
    /// applied any offsets set (see [`crate::settings::MachineSettings::upgrade`]).
    pub enabled: bool,
    /// The engine switched overclocking off at start because the last run never stopped while its offsets were in the
    /// driver (Windows crashed, froze or lost power); cleared when the user switches it on again.
    pub turned_off_after_crash: bool,
    /// Offsets per operating mode; a mode without an entry runs at the driver's clocks.
    pub modes: BTreeMap<OperatingMode, ClockOffsets>,
    /// The offsets on laptops without operating modes (or with them turned off).
    pub fixed: ClockOffsets,
    /// Add the overclock the firmware gives each operating mode (2024+ Predators), as Acer's software applies it, to the
    /// offsets above.
    pub follow_firmware: bool,
}

impl Default for GpuClockSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            turned_off_after_crash: false,
            modes: BTreeMap::new(),
            fixed: ClockOffsets::NONE,
            follow_firmware: true,
        }
    }
}

impl GpuClockSettings {
    /// What applies in `mode`: its own offsets with operating modes (plus the firmware's for it, when followed), else
    /// `fixed`; the offsets set here only while `enabled`. `firmware`: the firmware's offsets per mode, where it has them.
    pub fn offsets_for(
        &self,
        operating_modes: bool,
        mode: Option<OperatingMode>,
        firmware: Option<&BTreeMap<OperatingMode, ClockOffsets>>,
    ) -> ClockOffsets {
        if !operating_modes {
            return if self.enabled { self.fixed } else { ClockOffsets::NONE };
        }
        let Some(m) = mode else {
            return ClockOffsets::NONE;
        };
        let own = if self.enabled {
            self.modes.get(&m).copied().unwrap_or_default()
        } else {
            ClockOffsets::NONE
        };
        match firmware.and_then(|f| f.get(&m)) {
            Some(acer) if self.follow_firmware => own.add(*acer),
            _ => own,
        }
    }
}

/// Keyboard and display settings OpenSense owns (the backlight's colours are in
/// [`crate::lighting::LightingConfig`]). A `None` member means "leave the firmware as it is", so a first launch never
/// overwrites what NitroSense configured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct KeyboardSettings {
    /// Settings version 1 kept the keyboard's lighting here; read once to move it to the lighting settings.
    #[serde(rename = "Lighting")]
    pub legacy_lighting: Option<LightingSettings>,
    pub backlight_auto_off: Option<bool>,
    pub windows_key: Option<bool>,
    pub lcd_overdrive: Option<bool>,
    pub fn_lock: Option<bool>,
}

/// What the firmware (or the USB keyboard) reports for the keyboard's settings right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct KeyboardState {
    pub backlight_auto_off: Option<bool>,
    pub windows_key: Option<bool>,
    pub lcd_overdrive: Option<bool>,
    pub fn_lock: Option<bool>,
}

/// Battery and USB power. The firmware keeps these itself; `None` leaves what it has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PowerSettings {
    /// Charging stops at 80 %.
    pub charge_limit: Option<bool>,
    pub usb_charging: Option<UsbChargingSettings>,
}

/// Power-off USB charging: on or off, and the battery level (10, 20 or 30 %) it stops at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UsbChargingSettings {
    pub on: bool,
    pub floor: i32,
}

impl UsbChargingSettings {
    pub const fn new(on: bool, floor: i32) -> Self {
        Self { on, floor }
    }
}

wire_enum! {
    /// How a request to calibrate the battery went.
    pub enum CalibrationResult {
        Started,
        /// The adapter has to be plugged in.
        NeedsAc,
        AlreadyRunning,
        Unsupported,
        /// The firmware refused it.
        Rejected,
    }
}

/// The battery, for the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BatteryTelemetry {
    /// Charge left; `None` when Windows does not know.
    pub percent: Option<i32>,
    pub charging: Option<bool>,
    /// When the running calibration started (UTC); `None` while none runs.
    pub calibration_started: Option<DateTime>,
}

wire_enum! {
    /// Why manual fan control is unavailable.
    pub enum FanLock {
        /// The Quiet operating mode keeps the fans on Auto.
        QuietMode,
        /// The Eco operating mode keeps the fans on Auto (as Acer's software has it).
        EcoMode,
        /// The firmware is running the fans backwards to clear dust.
        DustDefender,
    }
}

/// A fan in a telemetry sample. The firmware reports no duty: its speed read-back only echoes the last boost written,
/// so RPM is the measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FanTelemetry {
    pub id: FanId,
    #[serde(default)]
    pub rpm: Option<i32>,
    pub behavior: FanBehavior,
    /// Boost OpenSense is adding on top of Auto; `None` while the fan is left to the firmware.
    #[serde(default)]
    pub boost_percent: Option<i32>,
}

/// The discrete GPU's clock offsets, as OpenSense controls them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GpuClockTelemetry {
    /// What the driver accepts; `None` until the GPU has been on once (then remembered across restarts).
    pub limits: Option<GpuClockLimits>,
    /// The offsets in the driver, as last read or written; `None` while the GPU is off.
    pub applied: Option<ClockOffsets>,
    /// What OpenSense sets in the operating mode in force, within the limits; `None` while it leaves the clocks alone.
    pub target: Option<ClockOffsets>,
}

wire_enum! {
    /// How the power supply limits the operating modes.
    #[derive(Default)]
    pub enum PowerLimit {
        /// On AC: every mode.
        #[default]
        None,
        /// On battery: Eco, Quiet and Balanced (Quiet and Balanced under [`ModeRules::EmbeddedController`]).
        Battery,
        /// On AC, but the battery is too low to help the adapter (the firmware's battery-boost flag is off): Quiet and
        /// Balanced.
        LowBattery,
        /// On AC, but the adapter can't power every mode: a USB-C adapter the embedded controller calls too weak, or
        /// the controller's own limit. Quiet and Balanced.
        Adapter,
    }
}

wire_enum! {
    /// Whose rules the operating modes follow.
    #[derive(Default)]
    pub enum ModeRules {
        /// Acer's gaming software's (NitroSense, PredatorSense).
        #[default]
        Gaming,
        /// The embedded controller's, on 2024+ Predators whose HID interface sets the mode (as Acer Quick Access applies
        /// them): Quiet and Balanced only whenever power is short, and the Mode key steps through every allowed mode.
        EmbeddedController,
    }
}

/// One sample of sensors plus what the controller is doing about them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default, remote = "Self")]
pub struct Telemetry {
    pub timestamp: DateTime,
    pub cpu_temperature: Option<f64>,
    pub cpu_temperature_origin: TemperatureOrigin,
    /// `None` while the discrete GPU is powered down (see `gpu_asleep`).
    pub gpu_temperature: Option<f64>,
    pub gpu_temperature_origin: TemperatureOrigin,
    pub gpu_asleep: bool,
    /// Where the chips start slowing down, which Auto's boost goes by ([`anti_throttle`]).
    pub limits: ThermalLimits,
    pub system_temperature: Option<f64>,
    pub cpu_load: Option<f64>,
    pub gpu_load: Option<f64>,
    pub fans: Vec<FanTelemetry>,
    pub requested_mode: FanControlMode,
    pub effective_mode: FanControlMode,
    /// Why manual fan control is currently unavailable, if it is.
    pub fan_lock: Option<FanLock>,
    pub operating_mode: Option<OperatingMode>,
    pub cool_boost: Option<bool>,
    pub on_ac_power: bool,
    /// Which operating modes the power supply allows now (see [`mode_policy::allowed`]).
    pub power_limit: PowerLimit,
    /// Sensors stopped answering; fans handed back to firmware.
    pub failsafe: bool,
    /// `None` on machines without a battery.
    pub battery: Option<BatteryTelemetry>,
    /// `None` without an NVIDIA GPU whose driver takes clock offsets.
    pub gpu_clocks: Option<GpuClockTelemetry>,
    /// A Dust Defender run is going; `None` on laptops without it.
    pub dust_defender_running: Option<bool>,
}

with_computed!(Telemetry, this {
    hottest: Option<f64> = "Hottest" => this.hottest(),
});

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            timestamp: DateTime(jiff::Timestamp::UNIX_EPOCH),
            cpu_temperature: None,
            cpu_temperature_origin: TemperatureOrigin::Firmware,
            gpu_temperature: None,
            gpu_temperature_origin: TemperatureOrigin::Firmware,
            gpu_asleep: false,
            limits: ThermalLimits::DEFAULT,
            system_temperature: None,
            cpu_load: None,
            gpu_load: None,
            fans: Vec::new(),
            requested_mode: FanControlMode::Auto,
            effective_mode: FanControlMode::Auto,
            fan_lock: None,
            operating_mode: None,
            cool_boost: None,
            on_ac_power: true,
            power_limit: PowerLimit::None,
            failsafe: false,
            battery: None,
            gpu_clocks: None,
            dust_defender_running: None,
        }
    }
}

impl Telemetry {
    pub fn hottest(&self) -> Option<f64> {
        match (self.cpu_temperature, self.gpu_temperature) {
            (Some(c), Some(g)) => Some(c.max(g)),
            (Some(c), None) => Some(c),
            (None, Some(g)) => Some(g),
            _ => None,
        }
    }

    pub fn fan(&self, id: FanId) -> Option<&FanTelemetry> {
        self.fans.iter().find(|f| f.id == id)
    }
}

/// A press of the Mode key: from `current` to `next` (`None`: nowhere to go).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModeKeyPress {
    pub current: Option<OperatingMode>,
    pub next: Option<OperatingMode>,
    pub limit: PowerLimit,
}

/// Which operating modes the power supply allows, which one runs, and where the Mode key goes (Acer's rules). Pure.
pub mod mode_policy {
    use super::{ControlProfile, ModeKeyAction, ModeRules, PowerLimit};
    use crate::hardware::OperatingMode::{self, *};

    const BATTERY_MODES: [OperatingMode; 3] = [Eco, Quiet, Balanced];
    const SHORT_POWER_MODES: [OperatingMode; 2] = [Quiet, Balanced];

    /// The Mode key's order on AC.
    const KEY_CYCLE: [OperatingMode; 4] = [Balanced, Performance, Turbo, Quiet];

    /// The embedded controller's order, which its Mode key follows round.
    const CONTROLLER_ORDER: [OperatingMode; 5] = [Eco, Quiet, Balanced, Performance, Turbo];

    /// `battery_boost`: the firmware's battery-boost flag (`None` where it has none). `weak_adapter`: the embedded
    /// controller holds the modes back for the adapter (`None` where it doesn't say).
    pub fn limit(on_ac: bool, battery_boost: Option<bool>, weak_adapter: Option<bool>) -> PowerLimit {
        if !on_ac {
            PowerLimit::Battery
        } else if weak_adapter == Some(true) {
            PowerLimit::Adapter
        } else if battery_boost == Some(false) {
            PowerLimit::LowBattery
        } else {
            PowerLimit::None
        }
    }

    /// Whether the embedded controller holds the modes back on AC: its own limit, or a USB-C adapter (no barrel adapter)
    /// it doesn't call strong enough. Values that didn't come count as no limit.
    pub fn weak_adapter(adapter: Option<u16>, mode_limit: Option<u16>, usb_c_adapter: Option<u16>) -> bool {
        // Bit 0 of the adapter status: the barrel adapter is connected; other bits report USB-C adapters.
        // A 0 means no adapter is reported (e.g. a stale battery reading), not a weak USB-C adapter.
        let usb_c_only = |a: u16| a != 0 && a & 1 == 0;
        mode_limit.is_some_and(|l| l > 0)
            || (adapter.is_some_and(usb_c_only) && usb_c_adapter.is_some_and(|usb_c| usb_c != 1))
    }

    /// The supported modes the power supply allows now, in the order given.
    pub fn allowed(supported: &[OperatingMode], limit: PowerLimit, rules: ModeRules) -> Vec<OperatingMode> {
        match limit {
            PowerLimit::None => supported.to_vec(),
            PowerLimit::Battery if rules == ModeRules::Gaming => supported
                .iter()
                .copied()
                .filter(|m| BATTERY_MODES.contains(m))
                .collect(),
            _ => supported
                .iter()
                .copied()
                .filter(|m| SHORT_POWER_MODES.contains(m))
                .collect(),
        }
    }

    /// The mode chosen for this power supply: the battery mode on battery (the AC mode where none is chosen), else the
    /// AC mode. `None` when the user has chosen none (the firmware is left alone).
    pub fn wanted(profile: &ControlProfile, limit: PowerLimit) -> Option<OperatingMode> {
        if limit == PowerLimit::Battery {
            profile.battery_operating_mode.or(profile.operating_mode)
        } else {
            profile.operating_mode
        }
    }

    /// The mode to run: [`wanted`] when allowed, else Balanced (a mode the power supply rules out gives way to it, as
    /// Acer's software does; Quiet stays Quiet).
    pub fn target(
        profile: &ControlProfile,
        supported: &[OperatingMode],
        limit: PowerLimit,
        rules: ModeRules,
    ) -> Option<OperatingMode> {
        let wanted = wanted(profile, limit)?;
        let allowed = allowed(supported, limit, rules);
        if allowed.contains(&wanted) {
            Some(wanted)
        } else if allowed.contains(&Balanced) {
            Some(Balanced)
        } else {
            allowed.first().copied()
        }
    }

    /// Where the Mode key goes from `current`: on AC through the key's cycle (skipping modes the laptop lacks) or Turbo
    /// and back; on battery between Balanced and Eco (Quiet on laptops without Eco); with the battery low or a weak
    /// adapter, between Balanced and Quiet. Under [`ModeRules::EmbeddedController`], the next allowed mode in the
    /// controller's order, round again after the last. `None` when it has nowhere to go (then [`turbo_blocked`] may say
    /// why).
    pub fn next_for_key(
        profile: &ControlProfile,
        current: Option<OperatingMode>,
        supported: &[OperatingMode],
        limit: PowerLimit,
        rules: ModeRules,
    ) -> Option<OperatingMode> {
        if turbo_blocked(profile, limit) {
            return None;
        }
        if rules == ModeRules::EmbeddedController && profile.mode_key == ModeKeyAction::Cycle {
            return next_in_controller_order(current, &allowed(supported, limit, rules));
        }
        match limit {
            PowerLimit::LowBattery | PowerLimit::Adapter => return toggle(current, Balanced, Quiet, supported),
            PowerLimit::Battery => {
                let second = if supported.contains(&Eco) { Eco } else { Quiet };
                return toggle(current, Balanced, second, supported);
            }
            PowerLimit::None => {}
        }

        if profile.mode_key == ModeKeyAction::TurboToggle && supported.contains(&Turbo) {
            if current != Some(Turbo) {
                return Some(Turbo);
            }
            let back = match profile.turbo_return_mode {
                Some(mode) if mode != Turbo && supported.contains(&mode) => mode,
                _ => Balanced,
            };
            return supported.contains(&back).then_some(back);
        }

        let cycle: Vec<OperatingMode> = KEY_CYCLE.iter().copied().filter(|m| supported.contains(m)).collect();
        if cycle.is_empty() {
            return None;
        }
        // From a mode outside the cycle (Eco on AC), back to its start.
        let next = match current.and_then(|now| cycle.iter().position(|m| *m == now)) {
            Some(index) => cycle[(index + 1) % cycle.len()],
            None => cycle[0],
        };
        if Some(next) == current { None } else { Some(next) }
    }

    /// The Mode key is set to Turbo, which the power supply doesn't allow now.
    pub fn turbo_blocked(profile: &ControlProfile, limit: PowerLimit) -> bool {
        profile.mode_key == ModeKeyAction::TurboToggle && limit != PowerLimit::None
    }

    /// The profile after the Mode key chose `next`: the battery mode on battery, else the AC mode (and, going into Turbo
    /// with the key, the mode to go back to).
    pub fn with_key_choice(
        profile: &ControlProfile,
        current: Option<OperatingMode>,
        next: OperatingMode,
        limit: PowerLimit,
    ) -> ControlProfile {
        if limit == PowerLimit::Battery {
            ControlProfile {
                battery_operating_mode: Some(next),
                ..profile.clone()
            }
        } else {
            let turbo_return_mode = match current {
                Some(from) if next == Turbo && from != Turbo => Some(from),
                _ => profile.turbo_return_mode,
            };
            ControlProfile {
                operating_mode: Some(next),
                turbo_return_mode,
                ..profile.clone()
            }
        }
    }

    /// The next of `allowed` after `current`; from a mode outside them, Balanced.
    fn next_in_controller_order(current: Option<OperatingMode>, allowed: &[OperatingMode]) -> Option<OperatingMode> {
        let order: Vec<OperatingMode> = CONTROLLER_ORDER
            .iter()
            .copied()
            .filter(|m| allowed.contains(m))
            .collect();
        if order.is_empty() {
            return None;
        }
        let next = match current.and_then(|now| order.iter().position(|m| *m == now)) {
            Some(index) => order[(index + 1) % order.len()],
            None if order.contains(&Balanced) => Balanced,
            None => order[0],
        };
        if Some(next) == current { None } else { Some(next) }
    }

    fn toggle(
        current: Option<OperatingMode>,
        first: OperatingMode,
        second: OperatingMode,
        supported: &[OperatingMode],
    ) -> Option<OperatingMode> {
        let mut next = if current == Some(first) { second } else { first };
        if !supported.contains(&next) {
            next = first;
        }
        (supported.contains(&next) && Some(next) != current).then_some(next)
    }
}
