//! Fan mode, Auto's boost, Custom boosts and curves, CoolBoost, the fan table and operating modes (C#'s
//! `FanControlViewModel`). Nothing here talks to the engine: the app sends [`FanControlViewModel::profile`] once a change
//! has settled ([`PUSH_DELAY`]).

use std::time::Duration;

use opensense_contract::control::{
    ControlProfile, CurveFanSetting, FanControlMode, FanCurve, ManualFanSetting, ModeKeyAction, PowerLimit,
    anti_throttle, mode_policy,
};
use opensense_contract::hardware::{DustDefenderStart, FanBehavior, FanChip, FanId, FanTable, OperatingMode};
use opensense_contract::monitoring::ThermalLimits;

use crate::format;
use crate::localization::{self as l10n, names};
use crate::session::Session;

pub const PUSH_DELAY: Duration = Duration::from_millis(120);

/// A fan's curve; it follows the fan's own chip (CPU fan: CPU, GPU fans: GPU).
#[derive(Clone, Debug, PartialEq)]
pub struct CurveFan {
    pub id: FanId,
    pub chip: FanChip,
    pub name: String,
    pub curve: FanCurve,
    /// Where the chips start slowing down, as the engine last said: the Default preset goes by them.
    pub limits: ThermalLimits,
    /// Current source temperature (°C) for the editor's live marker; NaN when unknown.
    pub live_temperature: f64,
    /// Boost the fan is getting (%); NaN when unknown.
    pub live_percent: f64,
}

impl CurveFan {
    /// Auto's curve for this fan's chip.
    pub fn default_curve(&self) -> FanCurve {
        anti_throttle::for_chip(self.chip, self.limits)
    }
}

/// One fan in Custom mode: a fixed boost, or a boost that follows its curve.
#[derive(Clone, Debug, PartialEq)]
pub struct ManualFan {
    pub id: FanId,
    pub name: String,
    pub curve: CurveFan,
    /// The fixed speed's label: added speed, or the fan's own where Custom speeds are.
    pub percent_header: String,
    pub use_curve: bool,
    pub percent: f64,
}

impl ManualFan {
    pub fn percent_text(&self) -> String {
        format::percent(Some(self.percent))
    }

    fn setting(&self) -> ManualFanSetting {
        ManualFanSetting::new(self.percent.round() as i32, self.use_curve)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OperatingModeOption {
    pub mode: OperatingMode,
    pub name: String,
    pub description: String,
}

/// Every operating mode, in the order they are listed.
pub const ALL_MODES: [OperatingMode; 5] = [
    OperatingMode::Eco,
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
    OperatingMode::Turbo,
];

pub fn option(mode: OperatingMode) -> OperatingModeOption {
    OperatingModeOption {
        mode,
        name: names::operating_mode(mode).to_owned(),
        description: names::operating_mode_description(mode).to_owned(),
    }
}

/// In [`FanControlMode`] order.
pub const FAN_MODES: [FanControlMode; 3] = [FanControlMode::Auto, FanControlMode::Max, FanControlMode::Custom];

#[derive(Default)]
pub struct FanControlViewModel {
    pub manual_fans: Vec<ManualFan>,
    pub operating_modes: Vec<OperatingModeOption>,
    pub mode: FanControlMode,
    /// Custom speeds are the fans' own, not added to Auto: the engine runs a fan at full speed where Anti-throttle would
    /// boost it, and CoolBoost only changes Auto.
    pub fixed_speeds: bool,
    /// Auto boosts the fans near the chips' limits.
    pub auto_boost_enabled: bool,
    pub has_fans: bool,
    /// Something for the Fans page and the dashboard's cooling card: fans OpenSense drives, or the firmware's
    /// CoolBoost, fan curve or Dust Defender.
    pub cooling_available: bool,
    pub lock_reason: Option<String>,
    pub failsafe: bool,
    pub cool_boost_available: bool,
    pub cool_boost: bool,
    pub fan_table_available: bool,
    /// The embedded controller's fan curve: 0 Standard, 1 Faster, 2 Fastest.
    pub fan_table_index: usize,
    pub operating_modes_available: bool,
    pub operating_mode_index: Option<usize>,
    pub operating_mode_note: Option<String>,
    pub restore_auto_on_exit: bool,
    /// The laptop can run its fans backwards to blow dust out (Dust Defender).
    pub dust_defender_available: bool,
    pub dust_defender_running: bool,
    /// Why the last start didn't happen; cleared when a run starts.
    pub dust_defender_refusal: Option<String>,
    /// The laptop has a Mode key (seen once) and Turbo, so the key can be set to Turbo on and off.
    pub mode_key_available: bool,
    /// In [`ModeKeyAction`] order.
    pub mode_key_index: usize,
    limit: PowerLimit,
    /// The user picked an operating mode since the last push.
    mode_chosen: bool,
    /// The user picked a fan curve since the last push.
    fan_table_chosen: bool,
    /// Counts changes, so only the last one's delayed push sends.
    pub push_generation: u64,
}

impl FanControlViewModel {
    pub fn is_auto(&self) -> bool {
        self.mode == FanControlMode::Auto
    }

    pub fn is_custom(&self) -> bool {
        self.mode == FanControlMode::Custom
    }

    pub fn mode_index(&self) -> usize {
        FAN_MODES.iter().position(|m| *m == self.mode).unwrap_or(0)
    }

    pub fn mode_description(&self) -> &'static str {
        names::fan_mode_description(self.mode, self.fixed_speeds)
    }

    pub fn auto_boost_description(&self) -> &'static str {
        l10n::get(if self.fixed_speeds {
            "Fans_AutoBoostFixed"
        } else {
            "Fans_AutoBoost/Description"
        })
    }

    pub fn cool_boost_description(&self) -> &'static str {
        l10n::get(if self.fixed_speeds {
            "Fans_CoolBoostFixed"
        } else {
            "Fans_CoolBoost/Description"
        })
    }

    /// CoolBoost raises the firmware's own speed, which Auto uses and Custom adds to; Max is full speed anyway.
    pub fn show_cool_boost(&self) -> bool {
        self.cool_boost_available && self.mode != FanControlMode::Max
    }

    /// The fan curve is the firmware's own speed, like CoolBoost's: Auto follows it and Custom adds to it.
    pub fn show_fan_table(&self) -> bool {
        self.fan_table_available && self.mode != FanControlMode::Max
    }

    pub fn operating_mode_description(&self) -> &str {
        self.operating_mode_index
            .and_then(|i| self.operating_modes.get(i))
            .map(|o| o.description.as_str())
            .unwrap_or("")
    }

    pub fn dust_defender_status(&self) -> String {
        if self.dust_defender_running {
            l10n::get("DustDefender_Running").to_owned()
        } else {
            self.dust_defender_refusal
                .clone()
                .unwrap_or_else(|| l10n::get("DustDefender_Description").to_owned())
        }
    }

    /// Once the device session is ready, and whenever it changes.
    pub fn attach(&mut self, session: &Session, limits: ThermalLimits) {
        let caps = session.capabilities();
        let profile = &session.settings().profile;
        let controllable = caps.controllable_fans();
        self.has_fans = !controllable.is_empty();
        self.fixed_speeds = caps.fixed_fan_speeds;
        self.mode = profile.mode;
        self.auto_boost_enabled = profile.auto_boost;

        let percent_header = l10n::get(if caps.fixed_fan_speeds {
            "Fans_SpeedFixed"
        } else {
            "Fans_Boost/Header"
        });
        self.manual_fans = controllable
            .iter()
            .map(|fan| {
                let manual = profile.manual_for(fan.id);
                let name = names::fan(fan.id, &caps.fans).to_owned();
                ManualFan {
                    id: fan.id,
                    curve: CurveFan {
                        id: fan.id,
                        chip: fan.chip,
                        name: name.clone(),
                        curve: profile.curve_for(fan.id).curve,
                        limits,
                        live_temperature: f64::NAN,
                        live_percent: f64::NAN,
                    },
                    name,
                    percent_header: percent_header.to_owned(),
                    use_curve: manual.use_curve,
                    percent: manual.percent as f64,
                }
            })
            .collect();

        self.cool_boost_available = caps.cool_boost;
        self.cool_boost = profile
            .cool_boost
            .or_else(|| session.firmware().and_then(|f| f.cool_boost))
            .unwrap_or(false);

        // A controller where nothing has picked a curve yet runs the standard one.
        self.fan_table_available = caps.fan_table;
        let table = profile
            .fan_table
            .or_else(|| session.firmware().and_then(|f| f.fan_table))
            .unwrap_or(FanTable::Standard);
        self.fan_table_index = (table as usize).saturating_sub(1);

        self.limit = session.latest.as_ref().map(|t| t.power_limit).unwrap_or_default();
        self.list_operating_modes(session);

        self.restore_auto_on_exit = profile.safety.restore_auto_on_exit;
        self.dust_defender_available = caps.dust_defender;
        self.cooling_available =
            self.has_fans || self.cool_boost_available || self.fan_table_available || self.dust_defender_available;
        self.dust_defender_running = session.latest.as_ref().and_then(|t| t.dust_defender_running) == Some(true);
        self.dust_defender_refusal = None;
        self.mode_key_available = caps.mode_key && caps.operating_modes.contains(&OperatingMode::Turbo);
        self.mode_key_index = match profile.mode_key {
            ModeKeyAction::Cycle => 0,
            ModeKeyAction::TurboToggle => 1,
        };
        self.mode_chosen = false;
        self.fan_table_chosen = false;
    }

    /// The modes the power supply allows now, with the one chosen for it selected: on battery the battery mode, else the
    /// AC mode (or, where the supply rules that out, the mode that runs instead).
    fn list_operating_modes(&mut self, session: &Session) {
        let caps = session.capabilities();
        let profile = &session.settings().profile;
        let rules = caps.mode_rules();
        let allowed = mode_policy::allowed(&caps.operating_modes, self.limit, rules);
        self.operating_modes = ALL_MODES
            .iter()
            .filter(|m| allowed.contains(m))
            .map(|m| option(*m))
            .collect();
        self.operating_modes_available = !self.operating_modes.is_empty();
        let shown = mode_policy::target(profile, &caps.operating_modes, self.limit, rules)
            .or_else(|| session.firmware().and_then(|f| f.operating_mode));
        self.operating_mode_index = shown.and_then(|mode| self.operating_modes.iter().position(|o| o.mode == mode));
        self.operating_mode_note = match self.limit {
            PowerLimit::Battery => Some(l10n::get("OperatingMode_BatteryModeNote").to_owned()),
            PowerLimit::LowBattery => Some(l10n::get("OperatingMode_LowBatteryNote").to_owned()),
            PowerLimit::Adapter => Some(l10n::get("OperatingMode_AdapterNote").to_owned()),
            PowerLimit::None => None,
        };
    }

    /// A new sample; true when the operating mode list changed with the power supply.
    pub fn on_telemetry(&mut self, session: &Session) -> bool {
        let Some(t) = session.latest.as_ref() else { return false };
        self.lock_reason = t.fan_lock.map(|reason| names::fan_lock(reason).to_owned());
        self.failsafe = t.failsafe;
        self.dust_defender_running = t.dust_defender_running == Some(true);
        let mut listed = false;
        if t.power_limit != self.limit {
            self.limit = t.power_limit;
            self.list_operating_modes(session);
            listed = true;
        }
        for manual in &mut self.manual_fans {
            let curve = &mut manual.curve;
            // As the engine does: a sleeping GPU has no temperature; one without a sensor follows the CPU.
            let temperature = if curve.chip == FanChip::Gpu {
                t.gpu_temperature
                    .or(if t.gpu_asleep { None } else { t.cpu_temperature })
            } else {
                t.cpu_temperature
            };
            curve.live_temperature = temperature.unwrap_or(f64::NAN);
            curve.limits = t.limits;
            curve.live_percent = match t.fan(curve.id) {
                Some(fan) if fan.behavior == FanBehavior::Max => 100.0,
                Some(fan) => fan.boost_percent.unwrap_or(0) as f64,
                None => f64::NAN,
            };
        }
        listed
    }

    // ----- What the user changes; each returns the push to schedule -----

    fn changed(&mut self) -> u64 {
        self.push_generation += 1;
        self.push_generation
    }

    pub fn set_mode(&mut self, mode: FanControlMode) -> Option<u64> {
        if self.mode == mode {
            return None;
        }
        self.mode = mode;
        Some(self.changed())
    }

    pub fn set_auto_boost(&mut self, on: bool) -> Option<u64> {
        (self.auto_boost_enabled != on).then(|| {
            self.auto_boost_enabled = on;
            self.changed()
        })
    }

    pub fn set_cool_boost(&mut self, on: bool) -> Option<u64> {
        (self.cool_boost != on).then(|| {
            self.cool_boost = on;
            self.changed()
        })
    }

    pub fn set_fan_table(&mut self, index: usize) -> Option<u64> {
        (self.fan_table_index != index).then(|| {
            self.fan_table_index = index;
            self.fan_table_chosen = true;
            self.changed()
        })
    }

    pub fn set_operating_mode(&mut self, index: usize) -> Option<u64> {
        (self.operating_mode_index != Some(index) && index < self.operating_modes.len()).then(|| {
            self.operating_mode_index = Some(index);
            self.mode_chosen = true;
            self.changed()
        })
    }

    pub fn set_mode_key(&mut self, index: usize) -> Option<u64> {
        (self.mode_key_index != index).then(|| {
            self.mode_key_index = index;
            self.changed()
        })
    }

    pub fn set_restore_auto_on_exit(&mut self, on: bool) -> Option<u64> {
        (self.restore_auto_on_exit != on).then(|| {
            self.restore_auto_on_exit = on;
            self.changed()
        })
    }

    pub fn set_fan_kind(&mut self, fan: usize, use_curve: bool) -> Option<u64> {
        let manual = self.manual_fans.get_mut(fan)?;
        if manual.use_curve == use_curve {
            return None;
        }
        manual.use_curve = use_curve;
        Some(self.changed())
    }

    pub fn set_fan_percent(&mut self, fan: usize, percent: f64) -> Option<u64> {
        let manual = self.manual_fans.get_mut(fan)?;
        if manual.percent == percent {
            return None;
        }
        manual.percent = percent;
        Some(self.changed())
    }

    pub fn set_curve(&mut self, fan: usize, curve: FanCurve) -> Option<u64> {
        let manual = self.manual_fans.get_mut(fan)?;
        if manual.curve.curve == curve {
            return None;
        }
        manual.curve.curve = curve;
        Some(self.changed())
    }

    /// The Default preset: Auto's curve for the fan's chip.
    pub fn apply_default_curve(&mut self, fan: usize) -> Option<u64> {
        let curve = self.manual_fans.get(fan)?.curve.default_curve();
        self.set_curve(fan, curve)
    }

    /// How a Dust Defender start went.
    pub fn dust_defender_started(&mut self, result: DustDefenderStart) {
        self.dust_defender_refusal = match result {
            DustDefenderStart::Busy => Some(l10n::get("DustDefender_Busy").to_owned()),
            DustDefenderStart::Failed => Some(l10n::get("DustDefender_Failed").to_owned()),
            _ => None,
        };
        if matches!(result, DustDefenderStart::Started | DustDefenderStart::Running) {
            self.dust_defender_running = true;
        }
    }

    /// The profile to send for change `generation`; `None` when a later change will send its own.
    pub fn profile(&mut self, generation: u64, current: &ControlProfile) -> Option<ControlProfile> {
        if generation != self.push_generation {
            return None;
        }
        let mut profile = current.clone();
        profile.mode = self.mode;
        profile.auto_boost = self.auto_boost_enabled;
        profile.manual = self.manual_fans.iter().map(|f| (f.id, f.setting())).collect();
        profile.curves = self
            .manual_fans
            .iter()
            .map(|f| (f.id, CurveFanSetting::new(f.curve.curve.clone())))
            .collect();
        if self.cool_boost_available {
            profile.cool_boost = Some(self.cool_boost);
        }
        // Only a curve the user picked is written: until then the firmware keeps its own.
        if self.fan_table_chosen && self.fan_table_available {
            profile.fan_table = FanTable::from_number(self.fan_table_index as i64 + 1).or(current.fan_table);
        }
        if self.mode_key_available {
            profile.mode_key = if self.mode_key_index == 1 {
                ModeKeyAction::TurboToggle
            } else {
                ModeKeyAction::Cycle
            };
        }
        profile.safety.restore_auto_on_exit = self.restore_auto_on_exit;
        // Only a mode the user picked is stored: the list shows what runs, which the supply may have chosen instead.
        if self.mode_chosen
            && let Some(chosen) = self
                .operating_mode_index
                .and_then(|i| self.operating_modes.get(i))
                .map(|o| o.mode)
        {
            if self.limit == PowerLimit::Battery {
                profile.battery_operating_mode = Some(chosen);
            } else {
                profile.operating_mode = Some(chosen);
            }
        }
        self.mode_chosen = false;
        self.fan_table_chosen = false;
        Some(profile)
    }
}
