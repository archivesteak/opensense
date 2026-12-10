//! The lights: one [`LightingBackend`] per light the probe found, the embedded controller's on the firmware's thread,
//! HID and USB lights on the [`worker::LightingWorker`].

pub mod animation;
pub mod ec;
pub mod hid;
pub mod worker;

use std::sync::Arc;

use opensense_contract::hardware::DeviceCapabilities;
use opensense_contract::lighting::{LightingBackendKind, LightingDeviceInfo, LightingEffect, LightingSettings};

use crate::control::dispatcher::DeviceDispatcher;
use crate::error::Result;
use crate::hardware::acer_device::AcerDevice;
use crate::task::Task;
use ec::{EcKeyboard, EcKeyboardBrightness, EcLightBars, EcLogo};
use hid::HidLights;
use worker::LightingWorker;

/// Drives one light. Each backend runs its calls on the thread that owns its device.
pub trait LightingBackend: Send + Sync {
    fn device(&self) -> &LightingDeviceInfo;

    /// Sends `settings` to the light; false when it refused.
    fn apply(&self, settings: &LightingSettings) -> Task<bool>;

    /// What the light shows now, as far as it can be read; None when it can't.
    fn read(&self) -> Task<Option<LightingSettings>>;
}

/// The nearest of the device's brightness steps.
pub fn nearest_brightness(device: &LightingDeviceInfo, value: i32) -> i32 {
    device.nearest_brightness(value)
}

/// Speed within what `effect` takes on this device.
pub fn clamp_speed(device: &LightingDeviceInfo, effect: LightingEffect, speed: i32) -> i32 {
    match device.traits(effect) {
        Some(t) => speed.max(t.min_speed).min(t.max_speed.max(t.min_speed)),
        None => speed,
    }
}

/// Random colours where the settings ask for them and the effect takes them here.
pub fn random(device: &LightingDeviceInfo, settings: &LightingSettings) -> bool {
    settings.random_color && device.traits(settings.effect).is_some_and(|t| t.random_color)
}

/// A light on the embedded controller: its calls go through the firmware's thread.
pub trait EcLight: Send + Sync + 'static {
    fn device(&self) -> &LightingDeviceInfo;
    fn apply(&self, device: &AcerDevice, lighting: &LightingSettings) -> Result<bool>;
    fn read(&self, device: &AcerDevice) -> Result<Option<LightingSettings>>;
}

/// Runs an [`EcLight`] on the firmware's thread.
pub struct EcBackend<L: EcLight> {
    dispatcher: Arc<dyn DeviceDispatcher>,
    light: Arc<L>,
}

impl<L: EcLight> EcBackend<L> {
    pub fn new(dispatcher: Arc<dyn DeviceDispatcher>, light: L) -> Self {
        EcBackend {
            dispatcher,
            light: Arc::new(light),
        }
    }
}

impl<L: EcLight> LightingBackend for EcBackend<L> {
    fn device(&self) -> &LightingDeviceInfo {
        self.light.device()
    }

    fn apply(&self, settings: &LightingSettings) -> Task<bool> {
        let light = self.light.clone();
        let settings = settings.clone();
        self.dispatcher.invoke(move |device| light.apply(device, &settings))
    }

    fn read(&self) -> Task<Option<LightingSettings>> {
        let light = self.light.clone();
        self.dispatcher.invoke(move |device| light.read(device))
    }
}

/// A HID or USB light: its calls go through the lighting thread. None of them can be read back.
pub trait WorkerLight: Send + Sync + 'static {
    fn device(&self) -> &LightingDeviceInfo;

    /// Sends `lighting`, whose effect the device offers.
    fn apply(&self, lighting: &LightingSettings) -> Result<bool>;
}

/// Runs a [`WorkerLight`] on the lighting thread.
pub struct WorkerBackend<L: WorkerLight> {
    worker: Arc<LightingWorker>,
    light: Arc<L>,
}

impl<L: WorkerLight> WorkerBackend<L> {
    pub fn new(worker: Arc<LightingWorker>, light: L) -> Self {
        WorkerBackend {
            worker,
            light: Arc::new(light),
        }
    }
}

impl<L: WorkerLight> LightingBackend for WorkerBackend<L> {
    fn device(&self) -> &LightingDeviceInfo {
        self.light.device()
    }

    fn apply(&self, settings: &LightingSettings) -> Task<bool> {
        let light = self.light.clone();
        let settings = settings.clone();
        self.worker
            .invoke(move || Ok(light.device().offers(settings.effect) && light.apply(&settings)?))
    }

    fn read(&self) -> Task<Option<LightingSettings>> {
        Task::completed(None)
    }
}

/// A backend for each light detection found: the embedded controller's on its thread, HID and USB lights on the lighting
/// thread.
pub fn create_backends(
    dispatcher: &Arc<dyn DeviceDispatcher>,
    caps: &DeviceCapabilities,
    hid: Option<&HidLights>,
    worker: Option<&Arc<LightingWorker>>,
) -> Vec<Arc<dyn LightingBackend>> {
    let mut backends: Vec<Arc<dyn LightingBackend>> = Vec::new();
    for light in &caps.lights {
        match light.backend {
            LightingBackendKind::EcKeyboard => backends.push(Arc::new(EcBackend::new(
                dispatcher.clone(),
                EcKeyboard::new(caps.keyboard.clone()),
            ))),
            LightingBackendKind::EcKeyboardBrightness => backends.push(Arc::new(EcBackend::new(
                dispatcher.clone(),
                EcKeyboardBrightness::new(caps.keyboard.clone()),
            ))),
            LightingBackendKind::EcLightBar => backends.push(Arc::new(EcBackend::new(
                dispatcher.clone(),
                EcLightBars::new(caps.light_bars.clone(), caps.smbios.led_array_length()),
            ))),
            LightingBackendKind::EcLogo => {
                backends.push(Arc::new(EcBackend::new(dispatcher.clone(), EcLogo::default())))
            }
            _ => {
                if let (Some(hid), Some(worker)) = (hid, worker) {
                    backends.extend(hid.create_backends(worker, std::slice::from_ref(light)));
                }
            }
        }
    }
    backends
}
