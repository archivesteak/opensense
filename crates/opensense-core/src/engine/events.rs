//! The firmware's events, and the diagnostics text.

use std::sync::Arc;

use opensense_contract::hardware::FanBehavior;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use super::{OpenSenseEngine, cs_bool, local_time, lock};
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEventKind};
use crate::hardware::firmware_profile::AcerFirmwareProfile;
use crate::task::Task;

/// How many firmware events the diagnostics keep.
const RECENT_EVENT_COUNT: usize = 64;

/// How many notes on discarded CPU temperature readings the diagnostics keep.
const RECENT_SENSOR_NOTE_COUNT: usize = 16;

/// As .NET's `RuntimeInformation.OSDescription` on Windows: "Microsoft Windows 10.0.22631".
fn os_description() -> String {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: a version structure of the size it says.
    if unsafe { RtlGetVersion(&mut info) }.is_ok() {
        format!(
            "Microsoft Windows {}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        )
    } else {
        "Microsoft Windows".to_owned()
    }
}

impl OpenSenseEngine {
    pub(super) fn diagnostics(&self) -> String {
        let (device_name, bios_version, ec_hid, caps, detected, firmware, watched, hid) = {
            let parts = self.parts();
            (
                parts.device_name.clone(),
                parts.bios_version.clone(),
                parts.ec_hid.is_some(),
                parts.capabilities.clone(),
                parts.detected.clone(),
                parts.firmware.clone(),
                parts.firmware_events.is_some(),
                parts.hid.clone(),
            )
        };
        let mut text = String::new();
        let mut line = |s: &str| {
            text.push_str(s);
            text.push_str("\r\n");
        };
        line(&format!("OpenSense engine: {}", super::version()));
        line(&format!("OS: {}", os_description()));
        line(&format!("Model: {}", device_name.as_deref().unwrap_or("unknown")));
        line(&format!("BIOS: {}", bios_version.as_deref().unwrap_or("unknown")));
        let profile = AcerFirmwareProfile::for_model(device_name.as_deref(), bios_version.as_deref(), ec_hid);
        line(&format!(
            "Firmware profile: {}{}; mode reset={}; reliable fan boost readback={}; fixed fan speeds={}",
            profile.model_code.as_deref().unwrap_or("generic"),
            profile
                .board
                .as_ref()
                .map(|b| format!(" ({b} board)"))
                .unwrap_or_default(),
            cs_bool(profile.requires_balanced_mode_reset),
            cs_bool(profile.fan_boost_readback_reliable),
            cs_bool(profile.fixed_fan_speeds),
        ));
        if caps.battery_boost_flag {
            line(&format!(
                "Battery-boost flag seen on: {}",
                cs_bool(self.runtime().battery_boost_seen)
            ));
        }
        if let Some(firmware) = &firmware
            && firmware.fan_behaviors.iter().any(|(fan, behavior)| {
                *behavior == Some(FanBehavior::Custom) && firmware.fan_boosts.get(fan).copied().flatten().is_none()
            })
        {
            line(
                "Startup custom fan boost was unreadable; using the configured fan profile (Auto on a fresh installation).",
            );
        }
        line(&format!(
            "Keyboard: {}; route={:?}",
            caps.keyboard.payload_layout, profile.keyboard_control
        ));
        for light in &caps.lights {
            let effects: Vec<String> = light.effects.iter().map(|e| e.effect.to_string()).collect();
            line(&format!(
                "Light {}: {}; zones={}; effects={}",
                light.id,
                light.backend,
                light.zones,
                effects.join(",")
            ));
        }
        line(&detected.diagnostics);
        line(if watched {
            "Recent firmware events:"
        } else {
            "Firmware events: not watched"
        });
        for (time, event) in lock(&self.recent_events).iter() {
            line(&format!("  {time} {event}"));
        }
        {
            let notes = lock(&self.recent_sensor_notes);
            if !notes.is_empty() {
                line("CPU temperature sensor, recent readings discarded:");
            }
            for (time, note) in notes.iter() {
                line(&format!("  {time} {note}"));
            }
        }
        line(&self.gpu_clock_diagnostics());
        line("HID devices:");
        {
            let _session = lock(&self.session);
            let mut devices = hid.map(|h| h.enumerate()).unwrap_or_default();
            devices.sort_by_key(|d| (d.vendor_id, d.product_id, d.usage_page));
            for device in devices {
                line(&format!("  {device}"));
            }
        }
        text
    }

    pub(super) fn start_firmware_events(&self) {
        let events = self.machine.open_firmware_events();
        let me = self.me.clone();
        let started = events.start(Arc::new(move |event: &FirmwareEvent| {
            if let Some(engine) = me.upgrade() {
                engine.on_firmware_event(event);
            }
        }));
        if started {
            self.parts().firmware_events = Some(events);
        } else {
            events.stop();
            log::info!("The firmware's events (APGeEvent) cannot be watched");
        }
    }

    fn on_firmware_event(&self, event: &FirmwareEvent) {
        {
            let mut recent = lock(&self.recent_events);
            recent.push_back((local_time(), event.clone()));
            while recent.len() > RECENT_EVENT_COUNT {
                recent.pop_front();
            }
        }
        let (controller, power) = {
            let parts = self.parts();
            (parts.controller.clone(), parts.power_service.clone())
        };
        if event.kind == FirmwareEventKind::AC_ADAPTER {
            self.notify_power_source_changed();
        }
        if let Some(running) = event.dust_defender_running()
            && let Some(controller) = &controller
        {
            controller.on_dust_defender_event(running);
        }
        if event.mode_key_pressed() {
            let me = self.me.clone();
            let work = Task::spawn("OpenSense mode key", move || {
                if let Some(engine) = me.upgrade() {
                    engine.on_mode_key();
                }
                Ok(())
            });
            Self::observe_work(&work, "mode key");
        }
        if event.kind == FirmwareEventKind::BATTERY_BOOST
            && let Some(controller) = &controller
        {
            controller.on_battery_boost_event();
        }
        if let Some(power) = power {
            power.on_firmware_event(event);
        }
    }

    pub(super) fn stop_firmware_events(&self) {
        let events = self.parts().firmware_events.take();
        if let Some(events) = events {
            events.stop();
        }
    }

    /// Tells the log, and keeps for the diagnostics, what the CPU's sensor says about a reading it had to discard. Runs on
    /// the control thread right after a sample, which is where the sensor is read.
    pub(super) fn note_sensor_glitch(&self) {
        let sensors = self.parts().sensors.clone();
        let Some(note) = sensors.take_cpu_glitch_note() else {
            return;
        };
        log::warn!("CPU temperature sensor: {note}");
        let mut notes = lock(&self.recent_sensor_notes);
        notes.push_back((local_time(), note));
        while notes.len() > RECENT_SENSOR_NOTE_COUNT {
            notes.pop_front();
        }
    }
}
