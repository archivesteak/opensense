//! HID and USB devices: the lights on them, a USB keyboard's settings, and finding them again when they come or go.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use opensense_contract::control::{ControlNotice, KeyboardSettings, NoticeKind};
use opensense_contract::hardware::DeviceCapabilities;
use opensense_contract::ipc::{EngineSnapshot, EngineState, ServiceEvent};

use super::{OpenSenseEngine, STOP_WAIT, cs_bool, drain_hid_services, lock, optional_failed};
use crate::control::dispatcher::DeviceDispatcher;
use crate::control::keyboard::KeyboardService;
use crate::error::{Error, Result, catch_panic};
use crate::lighting::hid::{self, HidLights};
use crate::task::{Task, Timer};

/// A resume or a plugged-in device brings a burst of arrivals and removals: wait for them to settle.
const HID_SETTLE_DELAY: Duration = Duration::from_secs(2);

impl OpenSenseEngine {
    /// Opens the HID lights and merges them into what the firmware probe found (their probe goes into the diagnostics).
    /// They are optional: when opening them fails (a device's handling panicked; what was opened is closed as it
    /// unwinds), the firmware's lights stay, and a later HID change tries again.
    pub(super) fn detect_hid_lights(&self, probed: &DeviceCapabilities) -> DeviceCapabilities {
        match catch_panic(|| Ok(self.open_hid_lights(probed))) {
            Ok((lights, capabilities)) => {
                self.parts().hid_lights = Arc::new(lights);
                capabilities
            }
            Err(error) => {
                optional_failed("the HID lights", &error);
                let diagnostics = format!("{}HID lights: could not open them: {error}\r\n", probed.diagnostics);
                DeviceCapabilities {
                    diagnostics,
                    ..probed.clone()
                }
            }
        }
    }

    fn open_hid_lights(&self, probed: &DeviceCapabilities) -> (HidLights, DeviceCapabilities) {
        let (bus, model) = {
            let parts = self.parts();
            (parts.hid.clone(), parts.device_name.clone())
        };
        let Some(bus) = bus else {
            return (HidLights::none(), probed.clone());
        };
        let mut log = String::new();
        let lights = HidLights::open(
            bus,
            model.as_deref(),
            &mut |line| {
                log.push_str(line);
                log.push_str("\r\n");
            },
            None,
        );
        let merged = lights.merge(probed);
        let summary = if merged.lights.is_empty() {
            "none".to_owned()
        } else {
            merged
                .lights
                .iter()
                .map(|l| format!("{} ({}, {} zones)", l.id, l.backend, l.zones))
                .collect::<Vec<_>>()
                .join(", ")
        };
        log.push_str(&format!(
            "=> lights with HID and USB devices: {summary}; USB keyboard settings: {}\r\n",
            cs_bool(lights.keyboard_settings())
        ));
        let diagnostics = probed.diagnostics.clone() + &log;
        (lights, DeviceCapabilities { diagnostics, ..merged })
    }

    pub(super) fn watch_hid(&self) {
        let me = self.me.clone();
        let timer = Timer::new("OpenSense HID rescan", move || {
            if let Some(engine) = me.upgrade() {
                engine.observe_hid_rescan();
            }
        });
        lock(&self.hid_changes).timer = Some(timer);
        let hid = self.parts().hid.clone();
        if let Some(hid) = hid {
            let me = self.me.clone();
            hid.watch(Some(Arc::new(move |path: &str| {
                if let Some(engine) = me.upgrade() {
                    engine.on_hid_changed(path);
                }
            })));
        }
    }

    fn on_hid_changed(&self, path: &str) {
        let mut changes = lock(&self.hid_changes);
        if self.disposed.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Some(timer) = changes.timer.as_ref() else { return };
        timer.change(Some(HID_SETTLE_DELAY));
        changes.paths.insert(path.to_lowercase());
    }

    fn observe_hid_rescan(&self) {
        let Err(error) = self.rescan_hid() else { return };
        log::warn!(
            "Could not rebuild HID lights and keyboard settings; the old work is drained before retrying: {error}"
        );
        {
            let changes = lock(&self.hid_changes);
            let pending = self.parts().hid_drain.is_some() || !changes.paths.is_empty();
            if pending
                && !self.disposed.load(std::sync::atomic::Ordering::SeqCst)
                && let Some(timer) = changes.timer.as_ref()
            {
                timer.change(Some(HID_SETTLE_DELAY));
            }
        }
        self.on_notice(ControlNotice::with_detail(
            NoticeKind::LightingRejected,
            format!("HID lighting or keyboard settings are unavailable while discovery retries: {error}"),
        ));
    }

    /// After HID interfaces came or went: when one of them is (or would be) a light's or the USB keyboard's, open them
    /// all again, rebuild the lights and the keyboard settings, and re-apply them (a device that comes back has lost its
    /// state).
    fn rescan_hid(&self) -> Result<()> {
        let changed: BTreeSet<String> = std::mem::take(&mut lock(&self.hid_changes).paths);
        match catch_panic(|| self.rebuild_hid(&changed)) {
            Ok(Some(rebuilt)) => {
                let names: Vec<&str> = rebuilt.capabilities.lights.iter().map(|l| l.id.as_str()).collect();
                log::info!("HID devices came or went: lights now {}", names.join(", "));
                self.events.raise(&ServiceEvent::Rebuilt(Box::new(rebuilt)));
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(error) => {
                lock(&self.hid_changes).paths.extend(changed);
                Err(error)
            }
        }
    }

    fn rebuild_hid(&self, changed: &BTreeSet<String>) -> Result<Option<EngineSnapshot>> {
        let _session = lock(&self.session);
        let (hid, hotkeys, controller, old_paths, drain) = {
            let parts = self.parts();
            if parts.state != EngineState::Ready || self.disposed.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(None);
            }
            let Some(hid) = parts.hid.clone() else { return Ok(None) };
            (
                hid,
                parts.hid_hotkeys.clone(),
                parts.controller.clone(),
                parts.hid_lights.paths.clone(),
                parts.hid_drain.clone(),
            )
        };
        let devices = hid.enumerate();
        if let Some(hotkeys) = hotkeys {
            hotkeys.sync(&devices);
        }
        let present: BTreeSet<String> = devices
            .iter()
            .filter(|d| hid::relevant(d))
            .map(|d| d.path.to_lowercase())
            .collect();
        if drain.is_none() && !changed.iter().any(|p| old_paths.contains(p) || present.contains(p)) {
            return Ok(None);
        }
        // Retain this drain across a timeout: a later arrival must wait for the same old owners.
        let drain = match drain {
            Some(drain) => drain,
            None => {
                let drain = drain_hid_services(self.stop_lighting(), self.stop_keyboard());
                self.parts().hid_drain = Some(drain.clone());
                drain
            }
        };
        if !drain.wait_done(STOP_WAIT) {
            return Err(Error::Timeout(
                "The old lights and keyboard settings did not stop in time.".to_owned(),
            ));
        }
        let probed = {
            let parts = self.parts();
            DeviceCapabilities {
                mode_key: parts.detected.mode_key,
                ..parts.probed.clone()
            }
        };
        let (lights, detected) = self.open_hid_lights(&probed);
        let overrides = self.current().overrides;
        let old = {
            let mut parts = self.parts();
            let old = std::mem::replace(&mut parts.hid_lights, Arc::new(lights));
            parts.capabilities = overrides.apply(&detected);
            parts.detected = detected;
            old
        };
        old.close();
        let Some(controller) = controller else { return Ok(None) };
        let dispatcher: Arc<dyn DeviceDispatcher> = controller;
        let settings = self.current();
        self.start_keyboard(dispatcher.clone(), settings.keyboard.clone());
        if let Err(error) = self.start_lighting(dispatcher, settings.lighting.clone()) {
            // A partially created replacement is an owner too: drain it before the next retry.
            let drain = drain_hid_services(self.stop_lighting(), self.stop_keyboard());
            self.parts().hid_drain = Some(drain);
            return Err(error);
        }
        self.parts().hid_drain = None;
        Ok(Some(self.snapshot()))
    }

    pub(super) fn start_keyboard(&self, dispatcher: Arc<dyn DeviceDispatcher>, settings: KeyboardSettings) {
        let (caps, hid_lights) = {
            let parts = self.parts();
            (parts.capabilities.keyboard.clone(), parts.hid_lights.clone())
        };
        let usb = if hid_lights.keyboard_settings() {
            hid_lights.keyboard.clone()
        } else {
            None
        };
        let keyboard = KeyboardService::new(dispatcher, caps, usb, None);
        keyboard.set_notice_handler(Some(self.notice_handler()));
        self.parts().keyboard = Some(keyboard.clone());
        Self::observe_work(&keyboard.apply(settings), "keyboard settings");
    }

    pub(super) fn stop_keyboard(&self) -> Task<()> {
        let Some(keyboard) = self.parts().keyboard.take() else {
            return Task::completed(());
        };
        keyboard.set_notice_handler(None);
        keyboard.stop()
    }

    pub(super) fn stop_hid(&self) -> Result<()> {
        let hid = self.parts().hid.clone();
        if let Some(hid) = &hid {
            hid.watch(None);
        }
        {
            let mut changes = lock(&self.hid_changes);
            if let Some(timer) = changes.timer.take() {
                timer.dispose();
            }
            changes.paths.clear();
        }
        let (drain, worker) = {
            let mut parts = self.parts();
            (parts.hid_drain.take(), parts.lighting_worker.take())
        };
        if let Some(drain) = drain
            && !drain.wait_done(STOP_WAIT)
        {
            return Err(Error::Timeout("The HID devices did not close in time.".to_owned()));
        }
        if let Some(worker) = worker {
            worker.dispose()?;
        }
        let lights = std::mem::replace(&mut self.parts().hid_lights, Arc::new(HidLights::none()));
        lights.close();
        self.parts().hid = None;
        Ok(())
    }
}
