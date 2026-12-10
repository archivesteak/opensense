//! C#'s CoolingTests: fans beyond the AN515-57's two, Dust Defender, and a 2024 Predator over the wire.

use std::sync::Arc;
use std::time::Duration;

use opensense_contract::control::{ControlProfile, FanControlMode, FanCurve, FanLock, Telemetry};
use opensense_contract::hardware::{
    DustDefenderStart, FanBehavior, FanChannel, FanChip, FanId, GpuMode, OperatingMode,
};
use opensense_contract::ipc::ServiceEvent;
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol::{self, DUST_DEFENDER_QUERY, DUST_DEFENDER_STATUS_QUERY};
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_events::FirmwareEvent;
use opensense_core::hardware::firmware_state;
use opensense_core::task::Task;
use opensense_core::time::Clock;
use serde_json::json;

use crate::control::{ManualClock, custom, fixed, on_curve};
use crate::fakes::{FakeFirmware, FakeLoad, FakePower};
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::{Harness, events, wait_for};

/// The bitmap of a laptop with a second GPU fan (sensor 9) and a system fan (sensor 4), besides the AN515-57's sensors.
pub const THREE_FAN_SENSORS: u64 = (0x227 | 0x100 | 0x8) << 24;

fn ids(fans: &[FanChannel]) -> Vec<FanId> {
    fans.iter().map(|f| f.id).collect()
}

#[test]
fn a_second_gpu_fan_continues_the_gpu_fans_group_bit_and_speed_id() {
    assert_eq!(
        0x10 | (3 << 24),
        acer_protocol::fan_behavior_input(&[(FanChannel::GPU2, FanBehavior::Custom)])
    );
    assert_eq!(
        0x19 | (1 << 16) | (2 << 22) | (3 << 24),
        acer_protocol::fan_behavior_input(&[
            (FanChannel::CPU, FanBehavior::Auto),
            (FanChannel::GPU, FanBehavior::Max),
            (FanChannel::GPU2, FanBehavior::Custom)
        ])
    );
    assert_eq!(0x3205, acer_protocol::fan_speed_input(&FanChannel::GPU2, 50));
    assert_eq!(0x10, acer_protocol::fan_behavior_query(&FanChannel::GPU2));
    assert_eq!(5, acer_protocol::fan_boost_query(&FanChannel::GPU2));
    assert_eq!(
        Some(FanBehavior::Custom),
        acer_protocol::fan_behavior_value(3 << 16, &FanChannel::GPU2)
    );
}

#[test]
fn system_fans_only_report_their_speed() {
    assert!(FanChannel::GPU2.controllable());
    assert!(!FanChannel::SYSTEM.controllable());
    assert!(!FanChannel::SYSTEM2.controllable());
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let behavior =
        std::panic::catch_unwind(|| acer_protocol::fan_behavior_input(&[(FanChannel::SYSTEM, FanBehavior::Max)]));
    let speed = std::panic::catch_unwind(|| acer_protocol::fan_speed_input(&FanChannel::SYSTEM2, 50));
    std::panic::set_hook(quiet);
    assert!(behavior.is_err());
    assert!(speed.is_err());
}

#[test]
fn fans_are_found_from_the_sensor_bitmap() {
    let device = AcerDevice::new(FakeFirmware::with(|s| s.sensor_mask = THREE_FAN_SENSORS).transport());
    let caps = probe(&device, None, None, None).unwrap();

    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2, FanId::System],
        ids(&caps.fans)
    );
    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2],
        ids(&caps.controllable_fans())
    );
    assert_eq!(
        FanChip::Gpu,
        caps.fans.iter().find(|f| f.id == FanId::Gpu2).unwrap().chip
    );
}

#[test]
fn the_an515_57_has_two_fans_and_no_dust_defender() {
    let caps = probe(&AcerDevice::new(FakeFirmware::new().transport()), None, None, None).unwrap();

    assert_eq!(vec![FanId::Cpu, FanId::Gpu], ids(&caps.fans));
    assert!(!caps.dust_defender);
    assert!(
        caps.diagnostics.contains("Dust Defender raw=0x10000"),
        "{}",
        caps.diagnostics
    );
}

#[test]
fn the_firmware_state_is_read_only_for_fans_it_can_drive() {
    let fw = FakeFirmware::with(|s| s.sensor_mask = THREE_FAN_SENSORS);
    let device = AcerDevice::new(fw.transport());

    let state = firmware_state::read(&device, &probe(&device, None, None, None).unwrap()).unwrap();

    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2],
        state.fan_behaviors.keys().copied().collect::<Vec<_>>()
    );
}

fn create(
    profile: ControlProfile,
    clock: Option<Clock>,
    dust_defender: bool,
) -> (Arc<FanControlService>, Arc<FakeFirmware>) {
    let firmware = FakeFirmware::with(|s| {
        s.sensor_mask = THREE_FAN_SENSORS;
        s.supports_dust_defender = dust_defender;
    });
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let options = FanControlOptions {
        clock,
        ..Default::default()
    };
    let service = FanControlService::new(device, caps, Arc::new(FakeLoad), FakePower::new(), profile, options);
    firmware.state().calls.clear();
    (service, firmware)
}

fn custom3(cpu: i32, gpu: i32, gpu2: i32) -> ControlProfile {
    custom(
        &[
            (FanId::Cpu, fixed(cpu)),
            (FanId::Gpu, fixed(gpu)),
            (FanId::Gpu2, fixed(gpu2)),
        ],
        &[],
    )
}

/// Firmware work runs on the next tick (the control thread isn't started in these tests).
fn run_now<T: Clone + Send + 'static>(service: &FanControlService, work: Task<T>) -> T {
    service.tick().unwrap();
    work.wait().unwrap()
}

fn writes_to_fans(fw: &FakeFirmware) -> bool {
    fw.state().writes().iter().any(|w| w.0.contains("Fan"))
}

#[test]
fn every_gpu_fan_is_driven_and_the_system_fan_is_only_read() {
    let (service, fw) = create(custom3(40, 50, 60), None, false);

    service.tick().unwrap();

    let s = fw.state();
    assert_eq!(FanBehavior::Custom, s.behavior[&4]);
    assert_eq!(60, s.speed[&5]);
    let behaviours: Vec<_> = s
        .writes()
        .into_iter()
        .filter(|w| w.0 == "SetGamingFanBehavior")
        .collect();
    assert_eq!(1, behaviours.len());
    assert_eq!(0x19, behaviours[0].1 & 0xFFFF); // CPU, GPU and GPU 2; no bit for the system fan
    let latest = service.latest().unwrap();
    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2, FanId::System],
        latest.fans.iter().map(|f| f.id).collect::<Vec<_>>()
    );
    let system = latest.fan(FanId::System).unwrap();
    assert_eq!(Some(2000), system.rpm);
    assert_eq!(FanBehavior::Auto, system.behavior);
    assert_eq!(None, system.boost_percent);
}

#[test]
fn a_second_gpu_fan_follows_the_gpu() {
    let profile = custom(
        &[
            (FanId::Cpu, fixed(0)),
            (FanId::Gpu, fixed(0)),
            (FanId::Gpu2, on_curve()),
        ],
        &[(FanId::Gpu2, FanCurve::from_pairs(&[(40, 0), (80, 80)]))], // 2 % per °C
    );
    let (service, fw) = create(profile, None, false);
    fw.state().cpu_temp = Some(80);
    fw.state().gpu_temp = 60;

    service.tick().unwrap();

    assert_eq!(40, fw.state().speed[&5]);
}

#[test]
fn dust_defender_is_left_alone_while_it_runs_and_the_fans_are_set_again_after() {
    let now = ManualClock::at("2026-09-25T12:00:00Z");
    let (service, fw) = create(custom3(40, 50, 60), Some(now.clock()), true);
    service.tick().unwrap();
    assert_eq!(Some(false), service.latest().unwrap().dust_defender_running);

    assert_eq!(
        DustDefenderStart::Started,
        run_now(&service, service.start_dust_defender())
    );
    assert_eq!(Some(FanLock::DustDefender), service.latest().unwrap().fan_lock);
    assert_eq!(Some(true), service.latest().unwrap().dust_defender_running);

    // While it runs, nothing is written to the fans, even when OpenSense would re-assert them.
    fw.state().calls.clear();
    service.reapply_after(&[Duration::ZERO]);
    now.advance(Duration::from_secs(31));
    service.tick().unwrap();
    assert!(!writes_to_fans(&fw));
    assert_eq!(
        DustDefenderStart::Running,
        run_now(&service, service.start_dust_defender())
    );

    // The firmware says it is done: the fans get OpenSense's settings back.
    fw.state().dust_defender_running = false;
    now.advance(Duration::from_secs(5));
    service.tick().unwrap();
    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(None, latest.fan_lock);
    assert_eq!(Some(false), latest.dust_defender_running);
    let writes = fw.state().writes();
    assert!(writes.iter().any(|w| w.0 == "SetGamingFanBehavior"));
    assert!(writes.iter().any(|w| w.0 == "SetGamingFanSpeed" && w.1 == 0x3C05));
}

#[test]
fn a_busy_embedded_controller_turns_dust_defender_down() {
    let (service, fw) = create(ControlProfile::default(), None, true);
    fw.state().dust_defender_busy = true;

    assert_eq!(
        DustDefenderStart::Busy,
        run_now(&service, service.start_dust_defender())
    );
    let latest = service.latest().unwrap();
    assert_eq!(Some(false), latest.dust_defender_running);
    assert_eq!(None, latest.fan_lock);
}

#[test]
fn a_run_the_firmware_starts_itself_is_followed_from_its_events() {
    let (service, _fw) = create(custom3(40, 50, 60), None, true);
    service.tick().unwrap();

    service.on_dust_defender_event(true);
    service.tick().unwrap();
    assert_eq!(Some(FanLock::DustDefender), service.latest().unwrap().fan_lock);

    service.on_dust_defender_event(false);
    service.tick().unwrap();
    service.tick().unwrap();
    assert_eq!(None, service.latest().unwrap().fan_lock);
}

#[test]
fn a_run_going_when_the_engine_starts_is_waited_for() {
    let (service, fw) = create(custom3(40, 50, 60), None, true);
    fw.state().dust_defender_running = true;

    service.tick().unwrap();

    assert_eq!(Some(FanLock::DustDefender), service.latest().unwrap().fan_lock);
    assert!(!writes_to_fans(&fw));
}

#[test]
fn without_dust_defender_nothing_is_asked_or_started() {
    let (service, fw) = create(ControlProfile::default(), None, false);

    assert_eq!(
        DustDefenderStart::Failed,
        run_now(&service, service.start_dust_defender())
    );
    assert_eq!(None, service.latest().unwrap().dust_defender_running);
    assert!(
        !fw.state()
            .calls
            .iter()
            .any(|c| c.1 == DUST_DEFENDER_QUERY || c.1 == DUST_DEFENDER_STATUS_QUERY)
    );
}

#[test]
fn thermal_events_with_value_1_report_dust_defender() {
    let cases: [(&[u8], Option<bool>); 5] = [
        (&[6, 1, 1, 0], Some(true)),
        (&[6, 1, 0, 0], Some(false)),
        (&[6, 2, 1, 0], None),
        (&[7, 1, 1, 0], None),
        (&[6, 1], None),
    ];
    for (detail, running) in cases {
        assert_eq!(
            running,
            FirmwareEvent::decode(Some(detail)).unwrap().dust_defender_running(),
            "{detail:?}"
        );
    }
}

// A 2024 Predator (three fans, Dust Defender) behind the real JSON-RPC stack.

fn predator() -> Harness {
    Harness::start(SimulatedMachine::new(SimulatedModel::Predator2024))
}

fn telemetry(event: &ServiceEvent) -> Option<&Telemetry> {
    match event {
        ServiceEvent::TelemetryUpdated(t) => Some(t),
        _ => None,
    }
}

#[test]
fn three_fans_and_a_speed_only_system_fan_cross_the_wire() {
    let h = predator();
    let snapshot = h.service().get_snapshot().unwrap();

    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2, FanId::System],
        ids(&snapshot.capabilities.fans)
    );
    assert_eq!(
        vec![FanId::Cpu, FanId::Gpu, FanId::Gpu2],
        ids(&snapshot.capabilities.controllable_fans())
    );
    assert!(snapshot.capabilities.dust_defender);
    assert!(snapshot.capabilities.operating_modes.contains(&OperatingMode::Turbo));

    let (_subscription, events) = events(h.service());
    h.service()
        .set_profile(&ControlProfile {
            mode: FanControlMode::Max,
            ..Default::default()
        })
        .unwrap();
    let telemetry = wait_for(&events, |e| {
        telemetry(e)
            .filter(|t| t.effective_mode == FanControlMode::Max && t.fans.len() == 4)
            .cloned()
    })
    .expect("telemetry in Max");

    assert_eq!(FanBehavior::Max, telemetry.fan(FanId::Gpu2).unwrap().behavior);
    assert_eq!(FanBehavior::Auto, telemetry.fan(FanId::System).unwrap().behavior);
    assert_eq!(Some(false), telemetry.dust_defender_running);
}

#[test]
fn the_gpu_switch_stays_when_the_bios_lists_automatic_selection_too() {
    let h = predator();
    // This BIOS answers 7, not 3: hybrid, discrete only and automatic selection. Reading only a 3 hid the whole switch.
    let snapshot = h.service().get_snapshot().unwrap();
    assert!(snapshot.capabilities.gpu_mode_switch);
    assert!(snapshot.capabilities.gpu_mode_automatic);
    assert_eq!(Some(GpuMode::Hybrid), snapshot.firmware.unwrap().gpu_mode);

    assert!(h.service().set_gpu_mode(GpuMode::Automatic).unwrap());
    assert_eq!(
        Some(GpuMode::Automatic),
        h.service().get_snapshot().unwrap().firmware.unwrap().gpu_mode
    );
    // A value with no name: C#'s engine took it as a GpuMode and refused it; here it isn't a GpuMode at all.
    assert!(!matches!(
        h.client.call::<bool>("SetGpuModeAsync", vec![json!(9)]),
        Ok(true)
    ));
}

#[test]
fn dust_defender_starts_over_the_wire_and_shows_in_telemetry() {
    let h = predator();
    let (_subscription, events) = events(h.service());

    assert_eq!(DustDefenderStart::Started, h.service().start_dust_defender().unwrap());
    let telemetry = wait_for(&events, |e| {
        telemetry(e).filter(|t| t.dust_defender_running == Some(true)).cloned()
    })
    .expect("running");

    assert_eq!(Some(FanLock::DustDefender), telemetry.fan_lock);
    assert_eq!(DustDefenderStart::Running, h.service().start_dust_defender().unwrap());
}

#[test]
fn the_firmwares_dust_defender_events_reach_the_control_loop() {
    let h = predator();
    let (_subscription, events) = events(h.service());
    h.service().get_snapshot().unwrap();

    h.machine.events.raise(&[6, 1, 1, 0]);

    assert!(
        wait_for(&events, |e| telemetry(e)
            .filter(|t| t.fan_lock == Some(FanLock::DustDefender))
            .map(|_| ()))
        .is_some()
    );
}
