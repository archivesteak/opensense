//! Battery and USB power ([`PowerService`]).

use std::sync::Arc;

use opensense_contract::control::PowerSettings;
use opensense_contract::ipc::ServiceResult;
use opensense_contract::settings::MachineSettings;

use super::{OpenSenseEngine, service_error};
use crate::control::dispatcher::DeviceDispatcher;
use crate::control::power::PowerService;
use crate::error::Result;

impl OpenSenseEngine {
    pub(super) fn set_power_settings(&self, power: PowerSettings) -> ServiceResult<()> {
        self.update_settings(|s| s.power = power);
        let service = self.parts().power_service.clone();
        match service {
            Some(service) => service.apply(power).join().map_err(service_error),
            None => Ok(()),
        }
    }

    pub(super) fn start_power(&self, settings: &MachineSettings) {
        let (dispatcher, caps, power, system) = {
            let mut parts = self.parts();
            let Some(controller) = parts.controller.clone() else {
                return;
            };
            let Some(power) = parts.power.clone() else { return };
            let system = parts
                .system_power
                .get_or_insert_with(|| self.machine.open_system_power())
                .clone();
            (
                controller as Arc<dyn DeviceDispatcher>,
                parts.capabilities.clone(),
                power,
                system,
            )
        };
        let me = self.me.clone();
        let service = PowerService::new(
            dispatcher,
            &caps,
            power,
            system,
            self.runtime().calibration,
            Arc::new(move |calibration| {
                if let Some(engine) = me.upgrade() {
                    engine.update_runtime(|r| r.calibration = calibration);
                }
            }),
            None,
        );
        service.set_notice_handler(Some(self.notice_handler()));
        self.parts().power_service = Some(service.clone());
        Self::observe_work(&service.start(settings.power), "start power settings");
    }

    pub(super) fn stop_power(&self) -> Result<()> {
        let Some(service) = self.parts().power_service.take() else {
            return Ok(());
        };
        service.set_notice_handler(None);
        service.dispose()
    }
}
