//! The battery's charge limit, calibration and wear, and power-off USB charging (C#'s `BatteryViewModel`).

use opensense_contract::control::fan_speed::{DEFAULT_USB_CHARGING_FLOOR, USB_CHARGING_FLOORS};
use opensense_contract::control::{BatteryTelemetry, CalibrationResult, PowerSettings, UsbChargingSettings};
use opensense_contract::hardware::BatteryHealth;

use crate::app::{Model, post};
use crate::dialogs::DialogKind;
use crate::format;
use crate::localization as l10n;
use crate::notices::Severity;
use crate::session::Session;

#[derive(Default)]
pub struct BatteryViewModel {
    pub charge_limit_available: bool,
    pub charge_limit: bool,
    pub usb_charging_available: bool,
    pub usb_charging: bool,
    pub usb_floor_index: usize,
    pub calibration_available: bool,
    pub calibrating: bool,
    pub calibration_status: String,
    /// The battery reports its wear (every laptop battery Windows knows does).
    pub health_available: bool,
    /// E.g. "64% of its original capacity (37.9 of 58.8 Wh)".
    pub health_summary: String,
    /// E.g. "Charge cycles: 74"; empty when the battery doesn't count them.
    pub health_cycles: String,
    /// The battery's maker and model, e.g. "SMP AP18E7M".
    pub health_battery: String,
    firmware_features: bool,
    health_request: u64,
}

impl BatteryViewModel {
    /// The battery levels USB charging can stop at, as the firmware takes them.
    pub fn usb_floors() -> Vec<String> {
        USB_CHARGING_FLOORS
            .iter()
            .map(|floor| l10n::format("UsbCharging_Floor", &[floor]))
            .collect()
    }

    pub fn available(&self) -> bool {
        self.firmware_features || self.health_available
    }

    /// Once the device session is ready, and whenever it changes; the wear is asked for after (see [`Model::attach_battery`]).
    fn attach(&mut self, session: &Session) -> u64 {
        let caps = session.capabilities();
        let power = &session.settings().power;
        let firmware = session.firmware();

        self.charge_limit_available = caps.battery.charge_limit;
        self.charge_limit = power
            .charge_limit
            .or(firmware.and_then(|f| f.charge_limit))
            .unwrap_or(false);

        self.usb_charging_available = caps.usb_charging;
        let usb = power.usb_charging.or_else(|| {
            firmware
                .and_then(|f| f.usb_charging)
                .map(|state| UsbChargingSettings::new(state.on, state.floor.unwrap_or(DEFAULT_USB_CHARGING_FLOOR)))
        });
        self.usb_charging = usb.is_some_and(|u| u.on);
        self.usb_floor_index = floor_index(usb.map_or(DEFAULT_USB_CHARGING_FLOOR, |u| u.floor));

        self.calibration_available = caps.battery.calibration;
        self.firmware_features =
            self.charge_limit_available || self.usb_charging_available || self.calibration_available;
        self.show_calibration(session.latest.as_ref().and_then(|t| t.battery.as_ref()));
        self.health_request += 1;
        self.health_request
    }

    fn show_health(&mut self, request: u64, health: Option<BatteryHealth>) {
        if request != self.health_request {
            return;
        }
        let health = health.filter(|h| h.design_capacity > 0);
        self.health_available = health.is_some();
        let Some(health) = health else { return };
        self.health_summary = if health.relative {
            l10n::format("BatteryHealth_CapacityRelative", &[&health.percent()])
        } else {
            l10n::format(
                "BatteryHealth_Capacity",
                &[
                    &health.percent(),
                    &watt_hours(health.full_charge_capacity),
                    &watt_hours(health.design_capacity),
                ],
            )
        };
        self.health_cycles = health
            .cycle_count
            .map(|cycles| l10n::format("BatteryHealth_Cycles", &[&cycles]))
            .unwrap_or_default();
        self.health_battery = [health.manufacturer.as_deref(), health.name.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }

    /// The running calibration, from the latest telemetry.
    pub fn show_calibration(&mut self, battery: Option<&BatteryTelemetry>) {
        let started = battery.and_then(|b| b.calibration_started);
        self.calibrating = started.is_some();
        let (Some(battery), Some(started)) = (battery, started) else {
            self.calibration_status.clear();
            return;
        };
        let since = format::short_time(started);
        self.calibration_status = match (battery.charging, battery.percent) {
            (Some(true), Some(percent)) => l10n::format("Calibration_Charging", &[&since, &percent]),
            (Some(false), Some(percent)) => l10n::format("Calibration_Discharging", &[&since, &percent]),
            _ => l10n::format("Calibration_Running", &[&since]),
        };
    }

    /// The USB charging settings as shown.
    fn usb_settings(&self) -> Option<UsbChargingSettings> {
        USB_CHARGING_FLOORS
            .get(self.usb_floor_index)
            .map(|floor| UsbChargingSettings::new(self.usb_charging, *floor))
    }
}

fn floor_index(floor: i32) -> usize {
    USB_CHARGING_FLOORS.iter().position(|f| *f == floor).unwrap_or(0)
}

/// mWh as Wh with one decimal, in the user's number format.
fn watt_hours(milliwatt_hours: i32) -> String {
    format::decimal(f64::from(milliwatt_hours) / 1000.0, 1)
}

impl Model {
    pub(crate) fn attach_battery(&mut self) {
        let request = self.battery.attach(&self.session);
        self.session
            .read_battery_health(move |health| post(move |model| model.battery.show_health(request, health)));
    }

    fn change_power(&mut self, change: impl FnOnce(&mut PowerSettings)) {
        let mut power = self.session.settings().power;
        change(&mut power);
        self.session.set_power(power);
    }

    pub(crate) fn set_charge_limit(&mut self, on: bool) {
        if on == self.battery.charge_limit {
            return;
        }
        self.battery.charge_limit = on;
        self.change_power(|p| p.charge_limit = Some(on));
    }

    pub(crate) fn set_usb_charging(&mut self, on: Option<bool>, floor_index: Option<usize>) {
        let vm = &mut self.battery;
        let before = (vm.usb_charging, vm.usb_floor_index);
        if let Some(on) = on {
            vm.usb_charging = on;
        }
        // Selection controls briefly report nothing while (re)initialising.
        if let Some(index) = floor_index.filter(|i| *i < USB_CHARGING_FLOORS.len()) {
            vm.usb_floor_index = index;
        }
        if (vm.usb_charging, vm.usb_floor_index) == before {
            return;
        }
        if let Some(usb) = vm.usb_settings() {
            self.change_power(|p| p.usb_charging = Some(usb));
        }
    }

    pub(crate) fn start_calibration(&mut self) {
        self.dialogs.ask(DialogKind::Calibration, |model, answer| {
            if !answer.confirmed() {
                return;
            }
            model.session.start_battery_calibration(|result| {
                post(move |model| {
                    let problem = match result {
                        CalibrationResult::Started => return,
                        CalibrationResult::NeedsAc => l10n::get("Calibration_NeedsAc"),
                        CalibrationResult::AlreadyRunning => l10n::get("Calibration_AlreadyRunning"),
                        _ => l10n::get("Calibration_Rejected"),
                    };
                    model.show_notice(l10n::get("Notice_Battery_Title"), problem, Severity::Warning, false);
                });
            });
        });
    }

    pub(crate) fn stop_calibration(&mut self) {
        self.session.stop_battery_calibration();
    }
}
