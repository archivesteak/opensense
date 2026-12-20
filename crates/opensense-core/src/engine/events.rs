//! The firmware's events, Acer's HID hotkey inputs, and the diagnostics text.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use opensense_contract::hardware::FanBehavior;
use opensense_contract::ipc::EngineState;
#[cfg(windows)]
use windows::Wdk::System::SystemServices::RtlGetVersion;
#[cfg(windows)]
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use super::{ModeKeySource, OpenSenseEngine, cs_bool, local_time, lock};
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEventKind};
use crate::hardware::firmware_profile::AcerFirmwareProfile;
use crate::hardware::hid::bus::HidDeviceInfo;
use crate::hardware::hid::hotkey_input::{self, HidHotkeyWatcher};
use crate::hardware::wmi::hex;
use crate::task::Task;

/// How many firmware events the diagnostics keep.
const RECENT_EVENT_COUNT: usize = 64;

/// Ignore a duplicate Mode key press from the other channel (WMI vs HID) arriving right after the first.
const MODE_KEY_DEDUP_WINDOW: Duration = Duration::from_millis(250);

/// How many notes on discarded CPU temperature readings the diagnostics keep.
const RECENT_SENSOR_NOTE_COUNT: usize = 16;

/// As .NET's `RuntimeInformation.OSDescription` on Windows: "Microsoft Windows 10.0.22631".
#[cfg(windows)]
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

#[cfg(not(windows))]
fn os_description() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release").ok().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .map(|value| value.trim().trim_matches('"').to_owned())
            .filter(|value| !value.is_empty())
    });
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match (pretty, kernel) {
        (Some(pretty), Some(kernel)) => format!("{pretty} ({kernel})"),
        (Some(pretty), None) => pretty,
        (None, Some(kernel)) => format!("Linux {kernel}"),
        (None, None) => std::env::consts::OS.to_owned(),
    }
}

impl OpenSenseEngine {
    pub(super) fn diagnostics(&self) -> String {
        let (device_name, bios_version, ec_hid, caps, detected, firmware, watched, hid_hotkeys, hid) = {
            let parts = self.parts();
            (
                parts.device_name.clone(),
                parts.bios_version.clone(),
                parts.ec_hid.is_some(),
                parts.capabilities.clone(),
                parts.detected.clone(),
                parts.firmware.clone(),
                parts.firmware_events.is_some(),
                parts.hid_hotkeys.clone(),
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
        let watched_hotkeys = hid_hotkeys.map(|w| w.watched()).unwrap_or_default();
        if watched_hotkeys.is_empty() {
            line("HID hotkey inputs: none");
        } else {
            line("HID hotkey inputs:");
            for device in watched_hotkeys {
                line(&format!("  {device}"));
            }
        }
        {
            let hotkeys = lock(&self.recent_hid_hotkeys);
            if !hotkeys.is_empty() {
                line("Recent HID hotkey reports:");
            }
            for (time, report) in hotkeys.iter() {
                line(&format!("  {time} {report}"));
            }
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
        self.start_hid_hotkeys();
    }

    fn start_hid_hotkeys(&self) {
        let Some(hid) = self.parts().hid.clone() else {
            return;
        };
        let me = self.me.clone();
        let watcher = HidHotkeyWatcher::start(
            hid,
            Arc::new(move |device: &HidDeviceInfo, report: &[u8]| {
                if let Some(engine) = me.upgrade() {
                    engine.on_hid_hotkey_report(device, report);
                }
            }),
        );
        self.parts().hid_hotkeys = Some(watcher);
    }

    pub(super) fn sync_hid_hotkeys(&self) {
        let _session = lock(&self.session);
        let (hid, hotkeys) = {
            let parts = self.parts();
            if parts.state != EngineState::Ready || self.disposed.load(Ordering::SeqCst) {
                return;
            }
            (parts.hid.clone(), parts.hid_hotkeys.clone())
        };
        if let (Some(hid), Some(hotkeys)) = (hid, hotkeys) {
            let devices = hid.enumerate();
            hotkeys.sync(&devices);
        }
    }

    fn on_hid_hotkey_report(&self, device: &HidDeviceInfo, report: &[u8]) {
        if self.disposed.load(Ordering::SeqCst) {
            return;
        }
        let mode_key = hotkey_input::is_mode_key_press(report);
        let summary = format!(
            "{:04X}:{:04X} {}{}",
            device.vendor_id,
            device.product_id,
            hex(report),
            if mode_key { " (ModeKey)" } else { "" }
        );
        {
            let mut recent = lock(&self.recent_hid_hotkeys);
            recent.push_back((local_time(), summary));
            while recent.len() > RECENT_EVENT_COUNT {
                recent.pop_front();
            }
        }
        if mode_key {
            self.dispatch_mode_key(ModeKeySource::Hid);
        }
    }

    fn dispatch_mode_key(&self, source: ModeKeySource) {
        let now = Instant::now();
        {
            let mut last = lock(&self.last_mode_key);
            if let Some((previous, at)) = *last
                && previous != source
                && now.duration_since(at) < MODE_KEY_DEDUP_WINDOW
            {
                return;
            }
            *last = Some((source, now));
        }
        let me = self.me.clone();
        let work = Task::spawn("OpenSense mode key", move || {
            if let Some(engine) = me.upgrade() {
                engine.on_mode_key();
            }
            Ok(())
        });
        Self::observe_work(&work, "mode key");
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
            self.dispatch_mode_key(ModeKeySource::Wmi);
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
        let (events, hotkeys) = {
            let mut parts = self.parts();
            (parts.firmware_events.take(), parts.hid_hotkeys.take())
        };
        if let Some(events) = events {
            events.stop();
        }
        if let Some(hotkeys) = hotkeys {
            hotkeys.stop();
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
