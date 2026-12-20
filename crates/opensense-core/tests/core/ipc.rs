//! The engine behind the real JSON-RPC stack, over an in-memory stream instead of the pipe.

use std::sync::Arc;

use opensense_contract::boot::{BootLogoFormat, BootLogoResult, PixelSize};
use opensense_contract::control::{
    CalibrationResult, ControlProfile, FanControlMode, GpuClockSettings, GpuClockTelemetry, KeyboardSettings,
    PowerSettings, Telemetry, UsbChargingSettings,
};
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, BatteryHealth, CapabilityOverrides, ClockOffsets, FanBehavior, FanId, FanTable,
    GamingRecord, GpuMode, OperatingMode, SensorId, UsbChargingState,
};
use opensense_contract::ipc::{EngineState, PROTOCOL_VERSION, ServiceEvent};
use opensense_contract::lighting::{
    LightingConfig, LightingDirection, LightingEffect, LightingLocation, LightingSettings,
};
use opensense_contract::monitoring::ThermalLimits;
use opensense_contract::settings::{MachineSettings, RuntimeState, SettingsStore};
use opensense_core::engine::OpenSenseEngine;

use crate::fakes::FakeGpuClocks;
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::{Harness, TIMEOUT, TempDir, events, pictures, spin_until, wait_for};

fn start() -> Harness {
    let dir = TempDir::new();
    let mut machine = SimulatedMachine::new(SimulatedModel::Nitro2022);
    machine.smbios = AcerSmbios::new(
        Some(2),
        Some(0x56),
        vec![AcerSmbiosRecord::new(GamingRecord::CustomBootLogo as u8, 1)],
        Vec::new(),
    );
    machine.system_partition = Some(dir.join("esp"));
    machine.gpu_clocks = Some(FakeGpuClocks::new());
    machine.gpu_limit = Some(83);
    Harness::start_in(machine, dir)
}

fn telemetry(event: &ServiceEvent) -> Option<&Telemetry> {
    match event {
        ServiceEvent::TelemetryUpdated(t) => Some(t),
        _ => None,
    }
}

#[test]
fn snapshot_crosses_the_wire_intact() {
    let h = start();
    let snapshot = h.service().get_snapshot().unwrap();

    assert_eq!(EngineState::Ready, snapshot.state);
    assert_eq!(PROTOCOL_VERSION, snapshot.protocol_version);
    assert_eq!(Some("Nitro AN515-58 (simulated)"), snapshot.device_name.as_deref());
    assert_eq!(Some("NHQ7PEU00A1230ABCD7600"), snapshot.serial_number.as_deref());
    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu],
        snapshot.capabilities.fans.iter().map(|f| f.id).collect::<Vec<_>>()
    );
    assert!(snapshot.detected.sensors.contains(&SensorId::CpuTemperature));
    assert!(snapshot.capabilities.has_operating_modes());
    assert_eq!(4, snapshot.capabilities.keyboard.zones);
    assert!(snapshot.firmware.is_some());
    assert_eq!(FanControlMode::Auto, snapshot.settings.profile.mode);

    // This BIOS answers 3 for the GPU switch: two modes, so a third is not sent.
    assert!(snapshot.capabilities.gpu_mode_switch);
    assert!(!snapshot.capabilities.gpu_mode_automatic);
    assert!(!h.service().set_gpu_mode(GpuMode::Automatic).unwrap());
}

#[test]
fn profile_changes_reach_the_control_loop_and_come_back_as_telemetry() {
    let h = start();
    let (_subscription, events) = events(h.service());

    h.service()
        .set_profile(&ControlProfile {
            mode: FanControlMode::Max,
            ..Default::default()
        })
        .unwrap();
    let telemetry = wait_for(&events, |e| {
        telemetry(e)
            .filter(|t| t.effective_mode == FanControlMode::Max)
            .cloned()
    })
    .unwrap();

    assert!(telemetry.fans.iter().all(|f| f.behavior == FanBehavior::Max));
    assert!(telemetry.cpu_temperature.is_some());
    // The GPU's limit is its driver's; the CPU reports none here, so Intel's usual TjMax stands.
    assert_eq!(
        ThermalLimits::new(ThermalLimits::INTEL_CPU_DEFAULT, 83),
        telemetry.limits
    );
    assert_eq!(
        FanControlMode::Max,
        h.service().get_snapshot().unwrap().settings.profile.mode
    );
}

fn overclocked() -> ControlProfile {
    ControlProfile {
        operating_mode: Some(OperatingMode::Performance),
        gpu_clocks: GpuClockSettings {
            enabled: true,
            modes: [(OperatingMode::Performance, ClockOffsets::new(150, 500))].into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn applied_150(event: &ServiceEvent) -> Option<Telemetry> {
    telemetry(event)
        .filter(|t| t.gpu_clocks.and_then(|c| c.applied).is_some_and(|a| a.core_mhz == 150))
        .cloned()
}

#[test]
fn gpu_clock_offsets_by_mode_cross_the_wire_and_come_back_as_telemetry() {
    let h = start();
    let (_subscription, events) = events(h.service());

    h.service().set_profile(&overclocked()).unwrap();
    let telemetry = wait_for(&events, applied_150).unwrap();

    let offsets = ClockOffsets::new(150, 500);
    assert_eq!(
        Some(GpuClockTelemetry {
            limits: Some(FakeGpuClocks::ACER_LIMITS),
            applied: Some(offsets),
            target: Some(offsets)
        }),
        telemetry.gpu_clocks
    );
    let snapshot = h.service().get_snapshot().unwrap();
    assert_eq!(
        offsets,
        snapshot.settings.profile.gpu_clocks.modes[&OperatingMode::Performance]
    );
    // The limits are remembered for next time, when the GPU may be asleep.
    assert!(h.service().get_diagnostics().unwrap().contains("610.62"));
    let state = std::fs::read_to_string(h.dir.join("state.json")).unwrap();
    assert!(state.contains("\"CoreMax\": 1000"), "{state}");
}

/// Issue #17: an overclock that crashes Windows was applied again at every start, so the laptop never stayed up. Found
/// still applied when the engine starts, it is switched off instead.
#[test]
fn an_overclock_a_crash_left_applied_is_switched_off_at_the_next_start() {
    let h = start();
    let profile = overclocked();
    let (_subscription, events) = events(h.service());
    h.service().set_profile(&profile).unwrap();
    wait_for(&events, applied_150).unwrap();
    let state = SettingsStore::<RuntimeState>::new(h.dir.join("state.json"));
    assert!(state.load().gpu_overclock_applied); // on disk at once, for a crash to leave behind

    // Windows crashes with these files on disk and starts again, the driver's offsets back to 0.
    let restarted = h.dir.join("restarted");
    std::fs::create_dir_all(&restarted).unwrap();
    SettingsStore::<MachineSettings>::new(restarted.join("settings.json"))
        .save(&MachineSettings {
            profile: profile.clone(),
            ..Default::default()
        })
        .unwrap();
    SettingsStore::<RuntimeState>::new(restarted.join("state.json"))
        .save(&state.load())
        .unwrap();
    let driver = FakeGpuClocks::new();
    let mut machine = SimulatedMachine::new(SimulatedModel::Nitro2022);
    machine.gpu_clocks = Some(driver.clone());
    let engine = OpenSenseEngine::new(machine.share().boxed(), restarted.join("settings.json"));
    let (_engine_subscription, engine_events) = crate::support::events(&*engine);
    engine.start();
    let telemetry = wait_for(&engine_events, |e| {
        telemetry(e).filter(|t| t.gpu_clocks.is_some()).cloned()
    })
    .unwrap();

    assert_eq!(None, telemetry.gpu_clocks.unwrap().target);
    assert!(driver.state().writes.is_empty());
    let clocks = engine.get_snapshot_now().settings.profile.gpu_clocks;
    assert!(!clocks.enabled);
    assert!(clocks.turned_off_after_crash);
    assert_eq!(ClockOffsets::new(150, 500), clocks.modes[&OperatingMode::Performance]); // kept, to be lowered
    assert!(
        !SettingsStore::<RuntimeState>::new(restarted.join("state.json"))
            .load()
            .gpu_overclock_applied
    );
    engine.shutdown();

    // A normal stop puts the offsets back to 0 and leaves nothing to find.
    h.engine.shutdown();
    assert!(!state.load().gpu_overclock_applied);
}

#[test]
fn overrides_rebuild_the_session_and_notify_clients() {
    let h = start();
    let (_subscription, events) = events(h.service());

    h.service()
        .set_overrides(&CapabilityOverrides {
            operating_modes: Some(false),
            ..Default::default()
        })
        .unwrap();
    let snapshot = wait_for(&events, |e| match e {
        ServiceEvent::Rebuilt(s) => Some(s.clone()),
        _ => None,
    })
    .unwrap();

    assert!(!snapshot.capabilities.has_operating_modes());
    assert!(snapshot.detected.has_operating_modes());
    assert_eq!(Some(false), snapshot.settings.overrides.operating_modes);
}

#[test]
fn keyboard_settings_are_applied_and_read_back() {
    let h = start();
    h.service()
        .set_keyboard(&KeyboardSettings {
            windows_key: Some(false),
            ..Default::default()
        })
        .unwrap();

    let state = h.service().read_keyboard().unwrap();

    assert_eq!(Some(false), state.unwrap().windows_key);
}

#[test]
fn lighting_is_applied_and_read_back() {
    let h = start();
    let snapshot = h.service().get_snapshot().unwrap();
    let keyboards: Vec<_> = snapshot
        .capabilities
        .lights
        .iter()
        .filter(|l| l.location == LightingLocation::Keyboard)
        .collect();
    assert_eq!(1, keyboards.len());
    let keyboard = keyboards[0];
    assert!(
        keyboard
            .effects
            .iter()
            .any(|e| e.effect == LightingEffect::Wave && e.direction())
    );
    assert!(snapshot.lighting.as_ref().and_then(|l| l.get(&keyboard.id)).is_some());

    let lighting = LightingSettings {
        effect: LightingEffect::Wave,
        speed: 7,
        brightness: 50,
        direction: LightingDirection::Left,
        ..Default::default()
    };
    h.service()
        .set_lighting(&LightingConfig::default().with(&keyboard.id, lighting))
        .unwrap();

    let state = h.service().read_lighting().unwrap();
    let shown = state
        .as_ref()
        .and_then(|s| s.get(&keyboard.id))
        .expect("the keyboard's lighting");
    assert_eq!(LightingEffect::Wave, shown.effect);
    assert_eq!(7, shown.speed);
    assert_eq!(50, shown.brightness);
    assert_eq!(LightingDirection::Left, shown.direction);
    let settings = h.service().get_snapshot().unwrap();
    assert_eq!(
        Some(LightingEffect::Wave),
        settings.settings.lighting.get(&keyboard.id).map(|l| l.effect)
    );
}

#[test]
fn power_settings_and_calibration_cross_the_wire() {
    let h = start();
    let (_subscription, events) = events(h.service());
    let before = h.service().get_snapshot().unwrap();

    h.service()
        .set_power(&PowerSettings {
            charge_limit: Some(true),
            usb_charging: Some(UsbChargingSettings::new(true, 20)),
        })
        .unwrap();
    let started = h.service().start_battery_calibration().unwrap();
    let telemetry = wait_for(&events, |e| {
        telemetry(e)
            .filter(|t| t.battery.as_ref().is_some_and(|b| b.calibration_started.is_some()))
            .cloned()
    })
    .unwrap();
    h.service().stop_battery_calibration().unwrap();
    let after = h.service().get_snapshot().unwrap();

    assert!(before.capabilities.battery.calibration);
    assert!(before.capabilities.usb_charging);
    assert_eq!(
        Some(UsbChargingState { on: false, floor: None }),
        before.firmware.unwrap().usb_charging
    );
    assert_eq!(CalibrationResult::Started, started);
    assert_eq!(Some(80), telemetry.battery.unwrap().percent);
    assert_eq!(
        Some(UsbChargingSettings::new(true, 20)),
        after.settings.power.usb_charging
    );
    assert_eq!(Some(true), after.settings.power.charge_limit);
}

#[test]
fn diagnostics_cross_the_wire() {
    let h = start();
    let diagnostics = h.service().get_diagnostics().unwrap();

    assert!(diagnostics.contains("capability probe"));
    assert!(diagnostics.contains("Recent firmware events:"));
}

#[test]
fn startup_settings_and_the_boot_logo_cross_the_wire() {
    let h = start();
    let snapshot = h.service().get_snapshot().unwrap();
    assert!(snapshot.capabilities.boot_animation);
    assert!(snapshot.capabilities.custom_boot_logo);
    assert!(h.service().set_boot_animation(false).unwrap());

    let gif = pictures::gif(300, 200);
    assert_eq!(BootLogoResult::Done, h.service().set_boot_logo(&gif).unwrap());
    let state = h.service().get_boot_logo().unwrap();
    assert!(state.custom);
    assert_eq!(Some(BootLogoFormat::Gif), state.format);
    assert_eq!(Some(gif), state.image);
    assert_eq!(Some(PixelSize::new(1920, 1080)), state.screen);

    assert_eq!(
        BootLogoResult::TooManyPixels,
        h.service().set_boot_logo(&pictures::gif(1000, 200)).unwrap()
    );
    let progressive = pictures::jpeg_with(
        300,
        200,
        pictures::Jpeg {
            frame: 0xC2,
            ..Default::default()
        },
    );
    assert_eq!(
        BootLogoResult::NotBaseline,
        h.service().set_boot_logo(&progressive).unwrap()
    );
    assert!(h.service().restore_boot_logo().unwrap());
}

#[test]
fn battery_health_crosses_the_wire() {
    let h = start();
    let health = h.service().read_battery_health().unwrap();

    let expected = BatteryHealth {
        design_capacity: 58751,
        full_charge_capacity: 37853,
        cycle_count: Some(74),
        relative: false,
        manufacturer: Some("SMP".to_owned()),
        name: Some("AP18E7M".to_owned()),
    };
    assert_eq!(Some(expected), health);
    assert_eq!(64, health.unwrap().percent());
}

#[test]
fn the_fan_table_and_the_setup_logo_switch_cross_the_wire() {
    let h = start();
    let snapshot = h.service().get_snapshot().unwrap();
    assert!(snapshot.capabilities.fan_table);
    assert!(snapshot.capabilities.custom_boot_logo_switch);
    assert_eq!(None, snapshot.firmware.unwrap().fan_table); // none picked yet
    assert_eq!(None, snapshot.settings.profile.fan_table);

    h.service()
        .set_profile(&ControlProfile {
            fan_table: Some(FanTable::Fastest),
            ..Default::default()
        })
        .unwrap();

    let laptop = h.machine.laptop();
    assert!(spin_until(TIMEOUT, || laptop.fan_table() == FanTable::Fastest as u8));
    assert_eq!(
        Some(FanTable::Fastest),
        h.service().get_snapshot().unwrap().settings.profile.fan_table
    );
}

/// The engine's own snapshot, as a portable app reads it.
trait SnapshotNow {
    fn get_snapshot_now(&self) -> opensense_contract::ipc::EngineSnapshot;
}

impl SnapshotNow for Arc<OpenSenseEngine> {
    fn get_snapshot_now(&self) -> opensense_contract::ipc::EngineSnapshot {
        opensense_contract::ipc::OpenSenseService::get_snapshot(&**self).unwrap()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn simulated_linux_machine_crosses_unix_socket_ipc() {
    use std::time::Duration;

    use opensense_contract::ipc::OpenSenseService;
    use opensense_contract::ipc::unix::{UnixServer, connect_at};
    use opensense_core::engine::SimulatedLinuxMachine;

    let dir = TempDir::new();
    let sock_path = std::env::temp_dir().join(format!("os-core-ipc-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock_path);

    let engine = OpenSenseEngine::new(Box::new(SimulatedLinuxMachine::new()), dir.join("settings.json"));
    engine.start();

    let server = UnixServer::at(&sock_path).unwrap();
    let run_server = server.clone();
    let service: Arc<dyn OpenSenseService> = engine.clone();
    let thread = std::thread::spawn(move || run_server.run(service));

    let client = connect_at(&sock_path, Duration::from_secs(2)).unwrap();
    let (_sub, events) = events(&client);
    let snapshot = client.get_snapshot().unwrap();
    assert_eq!(EngineState::Ready, snapshot.state);
    assert_eq!(
        Some("Acer Predator Helios Neo 16 (Simulated)"),
        snapshot.device_name.as_deref()
    );
    assert!(snapshot.capabilities.operating_modes.contains(&OperatingMode::Eco));
    assert!(snapshot.capabilities.operating_modes.contains(&OperatingMode::Turbo));
    assert!(snapshot.capabilities.dust_defender);
    assert!(snapshot.capabilities.gpu_mode_automatic);

    client
        .set_profile(&ControlProfile {
            mode: FanControlMode::Max,
            operating_mode: Some(OperatingMode::Turbo),
            ..Default::default()
        })
        .unwrap();
    let sample = wait_for(&events, |e| {
        telemetry(e)
            .filter(|t| t.effective_mode == FanControlMode::Max)
            .cloned()
    })
    .unwrap();
    assert!(sample.cpu_temperature.is_some());

    client.close();
    client.wait_closed();
    server.stop();
    thread.join().unwrap().unwrap();
    let _ = std::fs::remove_file(&sock_path);
    engine.shutdown();
}
