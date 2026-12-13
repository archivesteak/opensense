//! The GPU driver's clock offsets, through the controller and through the control loop.

use std::collections::BTreeMap;
use std::sync::Arc;

use opensense_contract::control::{ControlProfile, GpuClockSettings, GpuClockTelemetry};
use opensense_contract::hardware::{ClockOffsets, GpuClock, GpuClockLimits, OperatingMode};
use opensense_contract::monitoring::{SensorStatus, ThermalLimits};
use opensense_contract::settings::GpuClockRecord;
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::control::gpu_clocks::{GpuClockController, GpuClockEvent};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::capabilities::probe;
use opensense_core::monitoring::GpuClockControl;
use opensense_core::monitoring::direct::DirectSensors;

use crate::fakes::{FakeFirmware, FakeGpuClocks, FakeGpuPowerState, FakeGpuSensor, FakeLoad, FakePower};

const OVERCLOCK: ClockOffsets = ClockOffsets::new(150, 500);
const ACER: GpuClockLimits = FakeGpuClocks::ACER_LIMITS;

/// A controller on a fake driver, with the events it raised.
struct Setup {
    driver: Arc<FakeGpuClocks>,
    controller: GpuClockController,
    events: Vec<GpuClockEvent>,
}

impl Setup {
    fn new(known: Option<GpuClockRecord>) -> Setup {
        let driver = FakeGpuClocks::new();
        let controller = GpuClockController::new(driver.clone(), known.as_ref());
        Setup {
            driver,
            controller,
            events: Vec::new(),
        }
    }

    fn step(&mut self, wanted: ClockOffsets, gpu_on: Option<bool>, reread: bool) -> Option<GpuClockTelemetry> {
        let events = &mut self.events;
        self.controller.step(wanted, gpu_on, reread, &mut |e| events.push(e))
    }

    fn restore(&mut self) {
        let events = &mut self.events;
        self.controller.restore(&mut |e| events.push(e));
    }

    fn writes(&self) -> Vec<(GpuClock, i32)> {
        self.driver.state().writes.clone()
    }

    fn reads(&self) -> i32 {
        self.driver.state().reads
    }

    fn refusals(&self) -> usize {
        self.events
            .iter()
            .filter(|e| matches!(e, GpuClockEvent::Refused))
            .count()
    }

    fn limits_reported(&self) -> Vec<Option<GpuClockLimits>> {
        self.events
            .iter()
            .filter_map(|e| match e {
                GpuClockEvent::LimitsChanged(limits) => Some(*limits),
                _ => None,
            })
            .collect()
    }
}

fn telemetry(limits: GpuClockLimits, applied: Option<ClockOffsets>, target: Option<ClockOffsets>) -> GpuClockTelemetry {
    GpuClockTelemetry {
        limits: Some(limits),
        applied,
        target,
    }
}

fn record(driver: &str, limits: Option<GpuClockLimits>) -> GpuClockRecord {
    GpuClockRecord {
        device: FakeGpuClocks::new().device(),
        driver: Some(driver.to_owned()),
        limits,
    }
}

#[test]
fn offsets_are_read_before_they_are_written_and_kept_within_the_drivers_limits() {
    let mut s = Setup::new(None);

    let telemetry_now = s.step(ClockOffsets::new(1500, 300), Some(true), false);

    assert_eq!(1, s.reads());
    assert_eq!(vec![(GpuClock::Core, 1000), (GpuClock::Memory, 300)], s.writes());
    let applied = ClockOffsets::new(1000, 300);
    assert_eq!(Some(telemetry(ACER, Some(applied), Some(applied))), telemetry_now);
}

#[test]
fn a_gpu_that_may_be_off_is_never_asked() {
    // None: Windows can't tell, so it may be asleep.
    for gpu_on in [Some(false), None] {
        let mut s = Setup::new(Some(record("610.62", Some(ACER))));

        let telemetry_now = s.step(OVERCLOCK, gpu_on, false);

        assert_eq!(0, s.reads());
        assert!(s.writes().is_empty());
        // What it will set, from the limits known from last time.
        assert_eq!(Some(telemetry(ACER, None, Some(OVERCLOCK))), telemetry_now);
    }
}

#[test]
fn nothing_set_leaves_another_programs_offsets_alone() {
    let mut s = Setup::new(None);
    s.driver.state().offsets = ClockOffsets::new(100, 800); // e.g. MSI Afterburner's

    let telemetry_now = s.step(ClockOffsets::NONE, Some(true), false);
    s.restore();

    assert!(s.writes().is_empty());
    assert_eq!(
        Some(telemetry(ACER, Some(ClockOffsets::new(100, 800)), None)),
        telemetry_now
    );
}

#[test]
fn after_its_own_offsets_it_writes_zero_once_then_leaves_the_clocks_alone() {
    let mut s = Setup::new(None);
    s.step(OVERCLOCK, Some(true), false);
    s.driver.state().writes.clear();

    s.step(ClockOffsets::NONE, Some(true), false); // e.g. a mode without offsets
    assert_eq!(vec![(GpuClock::Core, 0), (GpuClock::Memory, 0)], s.writes());

    s.driver.state().offsets = ClockOffsets::new(60, 0); // another program's, from now on
    s.step(ClockOffsets::NONE, Some(true), true);
    s.restore();
    assert_eq!(2, s.writes().len());
}

#[test]
fn coming_back_on_it_reads_again_and_writes_only_what_the_driver_lost() {
    let mut s = Setup::new(None);
    s.step(OVERCLOCK, Some(true), false);
    s.step(OVERCLOCK, Some(false), false);
    s.driver.state().writes.clear();

    s.step(OVERCLOCK, Some(true), false); // the driver kept them
    assert_eq!(2, s.reads());
    assert!(s.writes().is_empty());

    s.step(OVERCLOCK, Some(false), false);
    s.driver.state().offsets = ClockOffsets::NONE; // lost this time
    s.step(OVERCLOCK, Some(true), false);
    assert_eq!(vec![(GpuClock::Core, 150), (GpuClock::Memory, 500)], s.writes());
}

#[test]
fn while_on_the_driver_is_read_once_until_asked_to_read_again() {
    let mut s = Setup::new(None);
    for _ in 0..5 {
        s.step(OVERCLOCK, Some(true), false);
    }
    assert_eq!(1, s.reads());

    s.driver.state().offsets = ClockOffsets::new(0, 500); // e.g. Acer's agent after a resume
    s.step(OVERCLOCK, Some(true), true);
    assert_eq!(2, s.reads());
    assert_eq!(ClockOffsets::new(150, 500), s.driver.state().offsets);
}

#[test]
fn stopping_puts_its_own_offsets_back_to_zero_even_with_the_gpu_off() {
    let mut s = Setup::new(None);
    s.step(OVERCLOCK, Some(true), false);
    s.step(OVERCLOCK, Some(false), false);
    s.driver.state().writes.clear();

    s.restore();

    assert_eq!(vec![(GpuClock::Core, 0), (GpuClock::Memory, 0)], s.writes());
}

#[test]
fn a_refusal_is_reported_once_and_not_retried_until_the_offsets_change() {
    let mut s = Setup::new(None);
    s.driver.state().refuse = true;

    for _ in 0..3 {
        s.step(OVERCLOCK, Some(true), false);
    }
    assert_eq!(1, s.refusals());
    assert_eq!(2, s.writes().len());

    s.step(ClockOffsets::new(90, 500), Some(true), false);
    assert_eq!(2, s.refusals());
}

#[test]
fn gpu_overclock_applied_is_recorded_before_driver_writes_and_reverted_if_all_refused() {
    let driver = FakeGpuClocks::new();
    let mut controller = GpuClockController::new(driver.clone(), None);
    let mut owned_before_writes = None;

    controller.step(OVERCLOCK, Some(true), false, &mut |event| {
        if event == GpuClockEvent::OwnedChanged(true) {
            owned_before_writes = Some(driver.state().writes.is_empty());
        }
    });
    assert_eq!(Some(true), owned_before_writes);
    assert_eq!(2, driver.state().writes.len());

    // When every write is refused and nothing is in the driver, ownership reverts back to false.
    let refused_driver = FakeGpuClocks::new();
    refused_driver.state().refuse = true;
    let mut refused_controller = GpuClockController::new(refused_driver.clone(), None);
    let mut events = Vec::new();
    refused_controller.step(OVERCLOCK, Some(true), false, &mut |event| {
        if event == GpuClockEvent::OwnedChanged(true) {
            assert!(refused_driver.state().writes.is_empty());
        }
        events.push(event);
    });
    assert!(events.contains(&GpuClockEvent::OwnedChanged(true)));
    assert!(events.contains(&GpuClockEvent::OwnedChanged(false)));
    assert!(events.contains(&GpuClockEvent::Refused));
}

#[test]
fn a_driver_without_offsets_is_reported_and_still_asked_after_each_power_up() {
    let mut s = Setup::new(None);
    s.driver.state().no_offsets = true;

    assert_eq!(None, s.step(OVERCLOCK, Some(true), false));
    assert_eq!(vec![None], s.limits_reported());

    // A new driver may have them.
    s.driver.state().no_offsets = false;
    s.step(OVERCLOCK, Some(false), false);
    assert!(s.step(OVERCLOCK, Some(true), false).is_some());
    assert_eq!(vec![None, Some(ACER)], s.limits_reported());
}

#[test]
fn a_driver_remembered_without_offsets_shows_none_until_it_says_otherwise() {
    let mut s = Setup::new(Some(record("560.00", None)));

    assert_eq!(None, s.step(OVERCLOCK, Some(false), false));
    assert!(s.step(OVERCLOCK, Some(true), false).is_some());
}

fn sensors(driver: &Arc<FakeGpuClocks>, on: bool) -> Arc<DirectSensors> {
    Arc::new(DirectSensors::new(
        None,
        Some(FakeGpuSensor::new(Some(62.0), None)),
        Some(Arc::new(FakeGpuPowerState(Some(on)))),
        SensorStatus::NOT_USED,
        FakeGpuSensor::status(),
        Some(driver.clone()),
        ThermalLimits::INTEL_CPU_DEFAULT,
    ))
}

fn service(
    firmware: &Arc<FakeFirmware>,
    power: Arc<FakePower>,
    profile: ControlProfile,
    sensors: Arc<DirectSensors>,
) -> Arc<FanControlService> {
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let options = FanControlOptions {
        direct: Some(sensors),
        ..Default::default()
    };
    FanControlService::new(device, caps, Arc::new(FakeLoad), power, profile, options)
}

#[test]
fn the_offsets_follow_the_operating_mode_in_force_and_balanceds_on_battery() {
    let driver = FakeGpuClocks::new();
    let firmware = FakeFirmware::with(|s| s.supports_modes = true);
    let power = FakePower::new();
    let profile = ControlProfile {
        operating_mode: Some(OperatingMode::Turbo),
        gpu_clocks: GpuClockSettings {
            enabled: true,
            modes: BTreeMap::from([(OperatingMode::Turbo, OVERCLOCK)]),
            fixed: ClockOffsets::new(45, 0), // for laptops without modes: not used here
            ..Default::default()
        },
        ..Default::default()
    };
    let service = service(&firmware, power.clone(), profile, sensors(&driver, true));

    service.tick().unwrap();
    assert_eq!(OVERCLOCK, driver.state().offsets);
    assert_eq!(Some(OVERCLOCK), service.latest().unwrap().gpu_clocks.unwrap().applied);

    power.set_on_ac(false); // Turbo falls back to Balanced, which has none: OpenSense's own go back to 0
    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(Some(OperatingMode::Balanced), latest.operating_mode);
    assert_eq!(ClockOffsets::NONE, driver.state().offsets);
    assert_eq!(None, latest.gpu_clocks.unwrap().target);
}

fn fixed(offsets: ClockOffsets) -> ControlProfile {
    ControlProfile {
        gpu_clocks: GpuClockSettings {
            enabled: true,
            fixed: offsets,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn without_operating_modes_the_fixed_offsets_apply() {
    let driver = FakeGpuClocks::new();
    let service = service(
        &FakeFirmware::new(),
        FakePower::new(),
        fixed(ClockOffsets::new(45, 200)),
        sensors(&driver, true),
    );

    service.tick().unwrap();

    assert_eq!(ClockOffsets::new(45, 200), driver.state().offsets);
}

#[test]
fn a_gpu_asleep_is_not_woken_for_its_clocks() {
    let driver = FakeGpuClocks::new();
    let service = service(
        &FakeFirmware::new(),
        FakePower::new(),
        fixed(ClockOffsets::new(45, 200)),
        sensors(&driver, false),
    );

    service.tick().unwrap();

    assert_eq!(0, driver.state().reads);
    assert_eq!(None, service.latest().unwrap().gpu_clocks.unwrap().applied);
}
