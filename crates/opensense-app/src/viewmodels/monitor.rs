//! Live sensor readings for the dashboard, tray and graphs (C#'s `MonitorViewModel`).

use opensense_contract::control::Telemetry;
use opensense_contract::hardware::{FanBehavior, FanChip, FanId, SensorId};

use crate::format::{self, HistoryBuffer};
use crate::localization::{self as l10n, names};
use crate::session::Session;

/// Five minutes at one sample per second.
pub const HISTORY_LENGTH: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct FanReading {
    pub id: FanId,
    pub name: String,
    /// For tight spaces such as the tray's tooltip.
    pub short_name: String,
    pub rpm: Option<i32>,
    /// Boost on top of the firmware's speed (%): 100 on full speed, `None` while the firmware alone drives the fan.
    pub boost: Option<i32>,
    pub behavior_text: String,
    pub rpm_history: HistoryBuffer,
}

impl FanReading {
    pub fn rpm_text(&self) -> String {
        format::rpm(self.rpm)
    }
}

pub struct MonitorViewModel {
    pub fans: Vec<FanReading>,
    pub cpu_history: HistoryBuffer,
    pub gpu_history: HistoryBuffer,
    pub cpu_load_history: HistoryBuffer,
    pub gpu_load_history: HistoryBuffer,
    /// Changes on every sample so graphs know to redraw.
    pub revision: u64,
    pub use_fahrenheit: bool,
    pub latest: Option<Telemetry>,
    pub has_gpu: bool,
    pub has_system_temperature: bool,
    pub cpu_name: String,
    pub gpu_name: String,
}

impl MonitorViewModel {
    pub fn new(use_fahrenheit: bool) -> Self {
        Self {
            fans: Vec::new(),
            cpu_history: HistoryBuffer::new(HISTORY_LENGTH),
            gpu_history: HistoryBuffer::new(HISTORY_LENGTH),
            cpu_load_history: HistoryBuffer::new(HISTORY_LENGTH),
            gpu_load_history: HistoryBuffer::new(HISTORY_LENGTH),
            revision: 0,
            use_fahrenheit,
            latest: None,
            has_gpu: false,
            has_system_temperature: false,
            cpu_name: names::chip(FanChip::Cpu).to_owned(),
            gpu_name: names::chip(FanChip::Gpu).to_owned(),
        }
    }

    pub fn cpu_temperature(&self) -> Option<f64> {
        self.latest.as_ref().and_then(|t| t.cpu_temperature)
    }

    pub fn gpu_temperature(&self) -> Option<f64> {
        self.latest.as_ref().and_then(|t| t.gpu_temperature)
    }

    pub fn gpu_asleep(&self) -> bool {
        self.latest.as_ref().is_some_and(|t| t.gpu_asleep)
    }

    pub fn on_ac_power(&self) -> bool {
        self.latest.as_ref().is_none_or(|t| t.on_ac_power)
    }

    pub fn cpu_temperature_text(&self) -> String {
        format::temperature(self.cpu_temperature(), self.use_fahrenheit)
    }

    pub fn gpu_temperature_text(&self) -> String {
        if self.gpu_asleep() {
            l10n::get("Gpu_Idle").to_owned()
        } else {
            format::temperature(self.gpu_temperature(), self.use_fahrenheit)
        }
    }

    pub fn system_temperature_text(&self) -> String {
        format::temperature(
            self.latest.as_ref().and_then(|t| t.system_temperature),
            self.use_fahrenheit,
        )
    }

    pub fn cpu_load_text(&self) -> String {
        format::percent(self.latest.as_ref().and_then(|t| t.cpu_load))
    }

    pub fn gpu_load_text(&self) -> String {
        format::percent(self.latest.as_ref().and_then(|t| t.gpu_load))
    }

    /// Once the device session is ready, and whenever it changes.
    pub fn attach(&mut self, session: &Session) {
        let caps = session.capabilities();
        self.fans = caps
            .fans
            .iter()
            .map(|fan| FanReading {
                id: fan.id,
                name: names::fan(fan.id, &caps.fans).to_owned(),
                short_name: names::fan_short(fan.id, &caps.fans).to_owned(),
                rpm: None,
                boost: None,
                behavior_text: l10n::get("FanBehavior_Auto").to_owned(),
                rpm_history: HistoryBuffer::new(HISTORY_LENGTH),
            })
            .collect();
        self.has_gpu = caps.has(SensorId::GpuTemperature)
            || caps.has(SensorId::GpuFanSpeed)
            || session.temperature_sources().gpu.sensor.is_some();
        self.has_system_temperature = caps.has(SensorId::SystemTemperature);
        self.cpu_name = session
            .cpu_name()
            .map(str::to_owned)
            .unwrap_or_else(|| names::chip(FanChip::Cpu).to_owned());
        self.gpu_name = session
            .gpu_name()
            .map(str::to_owned)
            .unwrap_or_else(|| names::chip(FanChip::Gpu).to_owned());
        if let Some(latest) = session.latest.clone() {
            self.apply(latest, caps.fixed_fan_speeds);
        }
    }

    pub fn apply(&mut self, t: Telemetry, fixed_speeds: bool) {
        self.cpu_history.add(t.cpu_temperature);
        self.gpu_history.add(t.gpu_temperature);
        self.cpu_load_history.add(t.cpu_load);
        self.gpu_load_history.add(t.gpu_load);
        for fan in &mut self.fans {
            let reading = t.fan(fan.id);
            fan.rpm = reading.and_then(|r| r.rpm);
            fan.boost = reading.and_then(|r| {
                if r.behavior == FanBehavior::Max {
                    Some(100)
                } else {
                    r.boost_percent
                }
            });
            fan.behavior_text = match reading {
                Some(r) if r.behavior == FanBehavior::Max => l10n::get("FanBehavior_Max").to_owned(),
                // Where Custom speeds are the fans' own, nothing is added to Auto.
                Some(r) if r.behavior == FanBehavior::Custom && r.boost_percent.is_some() => {
                    let value = format::percent(r.boost_percent.map(f64::from));
                    if fixed_speeds {
                        value
                    } else {
                        l10n::format("FanBehavior_Boost", &[&value])
                    }
                }
                _ => l10n::get("FanBehavior_Auto").to_owned(),
            };
            fan.rpm_history.add(fan.rpm.map(f64::from));
        }
        self.latest = Some(t);
        self.revision += 1;
    }
}
