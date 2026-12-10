//! The lights: keyboard backlight, light bars, logos, and the HID and USB lights ([`crate::lighting::hid::HidLights`]).

use std::sync::Arc;

use opensense_contract::ipc::ServiceResult;
use opensense_contract::lighting::LightingConfig;

use super::{OpenSenseEngine, service_error};
use crate::control::dispatcher::DeviceDispatcher;
use crate::control::lighting::LightingService;
use crate::error::Result;
use crate::lighting::{self, worker::LightingWorker};
use crate::task::Task;

impl OpenSenseEngine {
    pub(super) fn set_lighting_config(&self, config: &LightingConfig) -> ServiceResult<()> {
        self.update_settings(|s| s.lighting = config.clone());
        let service = self.parts().lighting.clone();
        match service {
            Some(service) => service.apply(config.clone()).join().map_err(service_error),
            None => Ok(()),
        }
    }

    /// Reads what the lights show (for lights the user hasn't set yet), then applies the ones they have.
    pub(super) fn start_lighting(&self, dispatcher: Arc<dyn DeviceDispatcher>, config: LightingConfig) -> Result<()> {
        let (caps, hid_lights, worker) = {
            let mut parts = self.parts();
            if parts.capabilities.lights.iter().any(|l| l.source.is_some()) && parts.lighting_worker.is_none() {
                parts.lighting_worker = Some(LightingWorker::new());
            }
            (
                parts.capabilities.clone(),
                parts.hid_lights.clone(),
                parts.lighting_worker.clone(),
            )
        };
        let backends = lighting::create_backends(&dispatcher, &caps, Some(&hid_lights), worker.as_ref());
        let service = LightingService::new(backends, None);
        service.set_notice_handler(Some(self.notice_handler()));
        self.parts().lighting = Some(service.clone());
        let at_start = service.read().wait()?;
        self.parts().lighting_at_start = Some(at_start);
        Self::observe_work(&service.apply(config), "apply lighting");
        Ok(())
    }

    pub(super) fn stop_lighting(&self) -> Task<()> {
        let Some(service) = self.parts().lighting.take() else {
            return Task::completed(());
        };
        service.set_notice_handler(None);
        service.stop()
    }
}
