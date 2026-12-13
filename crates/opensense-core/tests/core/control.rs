//! Curves, the curve follower and the fan control loop.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opensense_contract::DateTime;
use opensense_contract::control::{
    ControlNotice, ControlProfile, CurveFanSetting, CurvePoint, FanControlMode, FanCurve, FanLock, ManualFanSetting,
    NoticeKind, anti_throttle,
};
use opensense_contract::hardware::{FanBehavior, FanChip, FanId, FanTable, OperatingMode, SensorId};
use opensense_contract::monitoring::{SensorStatus, TemperatureOrigin, ThermalLimits};
use opensense_core::Error;
use opensense_core::control::curve_follower::CurveFollower;
use opensense_core::control::fan_control::{CURVE_INTERVAL, FanControlHandlers, FanControlOptions, FanControlService};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol::{self, GAMING_CLASS};
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_state;
use opensense_core::hardware::wmi::WmiTransport;
use opensense_core::monitoring::direct::DirectSensors;
use opensense_core::time::{self, Clock};

use crate::fakes::{FakeCpuSensor, FakeFirmware, FakeGpuPowerState, FakeGpuSensor, FakeLoad, FakePower, lock};

#[test]
fn anti_throttle_brings_the_cpu_fan_to_full_speed_six_degrees_under_the_limit() {
    for (temperature, expected) in [(60.0, 0), (88.0, 0), (91.0, 50), (94.0, 100), (99.0, 100)] {
        assert_eq!(
            expected,
            anti_throttle::cpu(100).evaluate(temperature),
            "{temperature} °C"
        );
    }
}

#[test]
fn anti_throttle_brings_a_gpu_fan_to_full_speed_at_the_limit() {
    for (temperature, expected) in [(60.0, 0), (81.0, 0), (84.0, 50), (87.0, 100)] {
        assert_eq!(
            expected,
            anti_throttle::gpu(87).evaluate(temperature),
            "{temperature} °C"
        );
    }
}

#[test]
fn anti_throttle_moves_with_the_limits() {
    let limits = ThermalLimits::new(92, 83); // a TCC offset of 8 °C; a GPU held under 83 °C
    assert_eq!(0, anti_throttle::for_chip(FanChip::Cpu, limits).evaluate(80.0));
    assert_eq!(100, anti_throttle::for_chip(FanChip::Cpu, limits).evaluate(86.0));
    assert_eq!(50, anti_throttle::for_chip(FanChip::Gpu, limits).evaluate(80.0));
    assert_eq!(100, anti_throttle::for_chip(FanChip::Gpu, limits).evaluate(83.0));
}

#[test]
fn points_are_sorted_and_clamped() {
    let curve = FanCurve::from_pairs(&[(90, 150), (10, -5), (50, 40)]);
    assert_eq!(
        curve.points(),
        [
            CurvePoint::new(20, 0),
            CurvePoint::new(50, 40),
            CurvePoint::new(90, 100)
        ]
    );
}

#[test]
fn follower_rises_at_once_and_falls_one_reading_later() {
    let curve = FanCurve::from_pairs(&[(40, 0), (80, 80)]); // 2 % per °C
    let mut f = CurveFollower::default();

    assert_eq!(70, f.update(75.0, &curve));
    assert_eq!(70, f.update(69.0, &curve)); // a drop alone holds 75's boost
    assert_eq!(58, f.update(68.0, &curve)); // the next reading confirms it: 69's boost
    assert_eq!(56, f.update(68.0, &curve));
    assert_eq!(70, f.update(75.0, &curve)); // rising: at once
}

#[test]
fn follower_holds_through_a_wobble_and_ignores_tiny_changes() {
    let curve = FanCurve::from_pairs(&[(40, 0), (80, 80)]);
    let mut f = CurveFollower::default();

    for temperature in [60.0, 58.0, 60.0, 58.0, 60.0] {
        assert_eq!(40, f.update(temperature, &curve));
    }
    assert_eq!(40, f.update(60.4, &curve)); // 41 %: under the 2 % step
}

pub fn fixed(percent: i32) -> ManualFanSetting {
    ManualFanSetting::new(percent, false)
}

pub fn on_curve() -> ManualFanSetting {
    ManualFanSetting {
        use_curve: true,
        ..Default::default()
    }
}

pub fn custom(manual: &[(FanId, ManualFanSetting)], curves: &[(FanId, FanCurve)]) -> ControlProfile {
    let mut profile = ControlProfile {
        mode: FanControlMode::Custom,
        manual: manual.iter().copied().collect(),
        ..Default::default()
    };
    if !curves.is_empty() {
        profile.curves = curves
            .iter()
            .map(|(id, c)| (*id, CurveFanSetting::new(c.clone())))
            .collect();
    }
    profile
}

fn max_profile() -> ControlProfile {
    ControlProfile {
        mode: FanControlMode::Max,
        ..Default::default()
    }
}

pub struct ManualClock(Arc<Mutex<DateTime>>);

impl ManualClock {
    pub fn at(text: &str) -> ManualClock {
        ManualClock(Arc::new(Mutex::new(text.parse().unwrap())))
    }

    pub fn clock(&self) -> Clock {
        let now = self.0.clone();
        Arc::new(move || *lock(&now))
    }

    pub fn advance(&self, by: Duration) {
        let mut now = lock(&self.0);
        *now = time::add(*now, by);
    }
}

#[derive(Default)]
struct Setup {
    modes: bool,
    clock: Option<Clock>,
    sensors: Option<DirectSensors>,
    fixed_speeds: bool,
}

fn create(profile: ControlProfile, setup: Setup) -> (Arc<FanControlService>, Arc<FakeFirmware>, Arc<FakePower>) {
    let firmware = FakeFirmware::with(|s| s.supports_modes = setup.modes);
    let device = AcerDevice::new(firmware.transport());
    let mut caps = probe(&device, None, None, None).unwrap();
    caps.fixed_fan_speeds = setup.fixed_speeds;
    let power = FakePower::new();
    let options = FanControlOptions {
        direct: setup.sensors.map(Arc::new),
        clock: setup.clock,
        ..Default::default()
    };
    let service = FanControlService::new(device, caps, Arc::new(FakeLoad), power.clone(), profile, options);
    firmware.state().calls.clear();
    (service, firmware, power)
}

fn create_plain(profile: ControlProfile) -> (Arc<FanControlService>, Arc<FakeFirmware>, Arc<FakePower>) {
    create(profile, Setup::default())
}

pub fn collect_notices(service: &FanControlService) -> Arc<Mutex<Vec<ControlNotice>>> {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    service.set_handlers(FanControlHandlers {
        notice: Some(Arc::new(move |n: ControlNotice| lock(&sink).push(n))),
        ..Default::default()
    });
    notices
}

pub fn spin_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if condition() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn custom_mode_sets_behaviour_then_boosts_and_leaves_a_zero_boost_on_auto() {
    let (service, fw, _) = create_plain(custom(&[(FanId::Cpu, fixed(70)), (FanId::Gpu, fixed(0))], &[]));

    service.tick().unwrap();

    let s = fw.state();
    assert_eq!(FanBehavior::Custom, s.behavior[&0]);
    assert_eq!(FanBehavior::Auto, s.behavior[&3]);
    assert_eq!(70, s.speed[&1]);
    assert!(!s.speed.contains_key(&4));
    let latest = service.latest().unwrap();
    assert_eq!(Some(70), latest.fan(FanId::Cpu).unwrap().boost_percent);
    assert_eq!(None, latest.fan(FanId::Gpu).unwrap().boost_percent);
}

#[test]
fn unchanged_state_is_not_resent() {
    let (service, fw, _) = create_plain(max_profile());
    service.tick().unwrap();
    let writes = fw.state().writes().len();
    service.tick().unwrap();
    assert_eq!(writes, fw.state().writes().len());
}

#[test]
fn after_a_sleep_the_fans_are_set_again_once_acers_agent_has_had_its_turn() {
    let now = ManualClock::at("2026-09-26T12:00:00Z");
    let (service, fw, _) = create(
        max_profile(),
        Setup {
            clock: Some(now.clock()),
            ..Default::default()
        },
    );
    service.tick().unwrap();

    service.on_resume();
    {
        let mut s = fw.state(); // Acer's agent restores its own state on wake-up
        s.behavior.insert(0, FanBehavior::Auto);
        s.behavior.insert(3, FanBehavior::Auto);
    }
    service.tick().unwrap();
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]); // not while the agent may still overwrite it

    now.advance(Duration::from_secs(4));
    service.tick().unwrap();
    assert_eq!(FanBehavior::Max, fw.state().behavior[&0]);
    assert_eq!(FanBehavior::Max, fw.state().behavior[&3]);

    fw.state().behavior.insert(0, FanBehavior::Auto); // an agent that came late
    now.advance(Duration::from_secs(8));
    service.tick().unwrap();
    assert_eq!(FanBehavior::Max, fw.state().behavior[&0]);
}

#[test]
fn losing_access_to_the_firmware_is_reported_and_the_loop_carries_on() {
    assert_the_loop_outlives(
        Error::AccessDenied("denied".to_owned()),
        NoticeKind::FirmwareAccessDenied,
    );
}

#[test]
fn an_unexpected_error_is_reported_and_the_loop_carries_on() {
    assert_the_loop_outlives(
        Error::Other("an answer the loop can't use".to_owned()),
        NoticeKind::ControlLoopError,
    );
}

/// The running loop meets `failure` at every step, then the firmware answers again.
fn assert_the_loop_outlives(failure: Error, reported: NoticeKind) {
    let (service, fw, _) = create_plain(max_profile());
    let notices = collect_notices(&service);
    fw.state().fault = Some(failure);

    service.start().unwrap();
    assert!(spin_until(Duration::from_secs(10), || !lock(&notices).is_empty()));
    assert_eq!(reported, lock(&notices)[0].kind);

    fw.state().fault = None;
    service.reapply_after(&[Duration::ZERO]); // wakes the loop now instead of at its next step
    assert!(spin_until(Duration::from_secs(10), || fw.state().behavior[&0] == FanBehavior::Max));
    service.dispose().unwrap();
}

#[test]
fn missing_cpu_temperature_hands_fans_back_to_auto() {
    let (service, fw, _) = create_plain(ControlProfile {
        mode: FanControlMode::Custom,
        ..Default::default()
    });
    service.tick().unwrap();
    assert_eq!(FanBehavior::Custom, fw.state().behavior[&0]);

    fw.state().fail_cpu_temp = true;
    for _ in 0..3 {
        skip_sample_throttle(&service);
        service.tick().unwrap();
    }
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]);
    assert!(service.latest().unwrap().failsafe);
}

#[test]
fn quiet_mode_locks_fans_to_auto() {
    let profile = ControlProfile {
        mode: FanControlMode::Max,
        operating_mode: Some(OperatingMode::Quiet),
        ..Default::default()
    };
    let (service, fw, _) = create(
        profile,
        Setup {
            modes: true,
            ..Default::default()
        },
    );
    service.tick().unwrap();
    assert_eq!(OperatingMode::Quiet, fw.state().mode);
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]);
    assert_eq!(Some(FanLock::QuietMode), service.latest().unwrap().fan_lock);
}

#[test]
fn performance_mode_falls_back_to_balanced_on_battery() {
    let profile = ControlProfile {
        operating_mode: Some(OperatingMode::Performance),
        ..Default::default()
    };
    let (service, fw, power) = create(
        profile,
        Setup {
            modes: true,
            ..Default::default()
        },
    );
    power.set_on_ac(false);
    service.tick().unwrap();
    assert_eq!(OperatingMode::Balanced, fw.state().mode);

    power.set_on_ac(true);
    service.tick().unwrap();
    assert_eq!(OperatingMode::Performance, fw.state().mode);
}

#[test]
fn custom_curves_follow_temperature() {
    let curve = FanCurve::from_pairs(&[(40, 0), (80, 80)]);
    let profile = custom(
        &[(FanId::Cpu, on_curve()), (FanId::Gpu, on_curve())],
        &[(FanId::Cpu, curve.clone()), (FanId::Gpu, curve)],
    );
    let (service, fw, _) = create_plain(profile);
    fw.state().cpu_temp = Some(60);
    fw.state().gpu_temp = 50;
    service.tick().unwrap();
    assert_eq!(40, fw.state().speed[&1]);
    assert_eq!(20, fw.state().speed[&4]);
}

#[test]
fn a_fixed_boost_goes_out_in_tens_and_one_that_rounds_to_nothing_stays_on_auto() {
    let (service, fw, _) = create_plain(custom(&[(FanId::Cpu, fixed(25)), (FanId::Gpu, fixed(4))], &[]));

    service.tick().unwrap();

    let s = fw.state();
    assert_eq!(30, s.speed[&1]);
    assert_eq!(
        Some(30),
        service.latest().unwrap().fan(FanId::Cpu).unwrap().boost_percent
    );
    assert_eq!(FanBehavior::Auto, s.behavior[&3]);
    assert!(!s.speed.contains_key(&4));
}

#[test]
fn a_curve_between_tens_sends_the_nearest_one() {
    let profile = custom(
        &[(FanId::Cpu, on_curve()), (FanId::Gpu, fixed(0))],
        &[(FanId::Cpu, FanCurve::from_pairs(&[(40, 0), (80, 80)]))],
    );
    let (service, fw, _) = create_plain(profile);
    fw.state().cpu_temp = Some(52); // 24 % on the curve

    service.tick().unwrap();

    assert_eq!(20, fw.state().speed[&1]);
}

#[test]
fn auto_boosts_only_when_hot() {
    let now = ManualClock::at("2026-09-24T12:00:00Z");
    let (service, fw, _) = create(
        ControlProfile::default(),
        Setup {
            clock: Some(now.clock()),
            ..Default::default()
        },
    );

    fw.state().cpu_temp = Some(60);
    fw.state().gpu_temp = 50;
    service.tick().unwrap();
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]);
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&3]);
    assert!(fw.state().speed.is_empty());

    fw.state().cpu_temp = Some(91); // half way from 88 to 94 °C, for TjMax 100 °C
    now.advance(CURVE_INTERVAL);
    service.tick().unwrap();
    assert_eq!(FanBehavior::Custom, fw.state().behavior[&0]);
    assert_eq!(50, fw.state().speed[&1]);
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&3]); // the GPU fan follows the GPU, still cool
}

#[test]
fn where_speeds_are_the_fans_own_none_goes_out_slower_than_auto_near_the_limit() {
    // PH717-71: a Custom speed is the fan's duty and Custom writes the last speed set, so 50 % at 91 °C could be slower
    // than Auto, and Custom before its speed would stop the fan for a moment.
    let now = ManualClock::at("2026-10-03T12:00:00Z");
    let setup = Setup {
        clock: Some(now.clock()),
        fixed_speeds: true,
        ..Default::default()
    };
    let (service, fw, _) = create(ControlProfile::default(), setup);
    fw.state().cpu_temp = Some(91);
    fw.state().gpu_temp = 50;
    service.tick().unwrap();
    assert_eq!(FanBehavior::Max, fw.state().behavior[&0]);
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&3]);

    service.update(custom(&[(FanId::Cpu, fixed(30)), (FanId::Gpu, fixed(30))], &[]));
    fw.state().calls.clear();
    now.advance(CURVE_INTERVAL);
    service.tick().unwrap();
    let s = fw.state();
    assert_eq!(FanBehavior::Max, s.behavior[&0]); // the CPU is as hot as Anti-throttle boosts at
    assert_eq!(FanBehavior::Custom, s.behavior[&3]);
    assert_eq!(30, s.speed[&4]);
    let speed = s.calls.iter().position(|c| c.0 == "SetGamingFanSpeed").unwrap();
    let behavior = s.calls.iter().position(|c| c.0 == "SetGamingFanBehavior").unwrap();
    assert!(speed < behavior);
}

#[test]
fn auto_boosts_by_the_limits_the_chips_report() {
    let cpu = FakeCpuSensor::new(Some(89.0), Some(92)); // a TCC offset of 8 °C: full speed from 86 °C
    let gpu = FakeGpuSensor::new(Some(80.0), Some(83));
    let sensors = DirectSensors::new(
        Some(cpu),
        Some(gpu),
        Some(Arc::new(FakeGpuPowerState(Some(true)))),
        FakeCpuSensor::status(),
        FakeGpuSensor::status(),
        None,
        ThermalLimits::INTEL_CPU_DEFAULT,
    );
    let (service, fw, _) = create(
        ControlProfile::default(),
        Setup {
            sensors: Some(sensors),
            ..Default::default()
        },
    );

    service.tick().unwrap();

    assert_eq!(100, fw.state().speed[&1]);
    assert_eq!(50, fw.state().speed[&4]); // 3 °C under the GPU's limit
    assert_eq!(ThermalLimits::new(92, 83), service.latest().unwrap().limits);
}

#[test]
fn without_reported_limits_auto_goes_by_the_usual_ones() {
    let gpu = FakeGpuSensor::new(Some(84.0), None);
    let sensors = DirectSensors::new(
        Some(FakeCpuSensor::new(Some(89.0), None)),
        Some(gpu),
        Some(Arc::new(FakeGpuPowerState(Some(true)))),
        SensorStatus::NOT_USED,
        FakeGpuSensor::status(),
        None,
        ThermalLimits::AMD_CPU_DEFAULT,
    );
    let (service, fw, _) = create(
        ControlProfile::default(),
        Setup {
            sensors: Some(sensors),
            ..Default::default()
        },
    );

    service.tick().unwrap();

    assert_eq!(100, fw.state().speed[&1]); // AMD's lowest limit, 95 °C: full speed from 89 °C
    assert_eq!(50, fw.state().speed[&4]); // NVIDIA's 87 °C
    assert_eq!(
        ThermalLimits::new(ThermalLimits::AMD_CPU_DEFAULT, ThermalLimits::GPU_DEFAULT),
        service.latest().unwrap().limits
    );
}

#[test]
fn a_sleeping_gpu_gets_no_boost() {
    let profile = custom(
        &[(FanId::Cpu, fixed(0)), (FanId::Gpu, on_curve())],
        &[(FanId::Gpu, FanCurve::from_pairs(&[(20, 60), (100, 60)]))],
    );
    let (service, fw, _) = create_plain(profile);
    fw.state().gpu_temp = 0; // the firmware's answer while the discrete GPU is powered down
    service.tick().unwrap();
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&3]);
    assert!(service.latest().unwrap().gpu_asleep);
}

fn gpu_sensors(gpu: Arc<FakeGpuSensor>, on: Option<bool>) -> DirectSensors {
    DirectSensors::new(
        None,
        Some(gpu),
        Some(Arc::new(FakeGpuPowerState(on))),
        SensorStatus::NOT_USED,
        FakeGpuSensor::status(),
        None,
        ThermalLimits::INTEL_CPU_DEFAULT,
    )
}

#[test]
fn a_gpu_windows_reports_on_is_read_from_the_driver_though_the_firmware_reads_zero() {
    // After a resume from sleep the firmware can go on reading 0 with the GPU back on.
    let sensors = gpu_sensors(FakeGpuSensor::new(Some(62.0), None), Some(true));
    let (service, fw, _) = create(
        ControlProfile::default(),
        Setup {
            sensors: Some(sensors),
            ..Default::default()
        },
    );
    fw.state().gpu_temp = 0;

    service.tick().unwrap();

    let latest = service.latest().unwrap();
    assert!(!latest.gpu_asleep);
    assert_eq!(Some(62.0), latest.gpu_temperature);
    assert_eq!(TemperatureOrigin::GpuDriver, latest.gpu_temperature_origin);
}

#[test]
fn a_gpu_that_is_off_is_not_woken_by_asking_the_driver() {
    // Windows says off: the driver isn't asked, even with a temperature from the firmware; Windows can't tell: the
    // firmware's 0 says off.
    for (windows_says_on, firmware_temp) in [(Some(false), 55), (Some(false), 0), (None, 0)] {
        let gpu = FakeGpuSensor::new(Some(62.0), None);
        let sensors = gpu_sensors(gpu.clone(), windows_says_on);
        let (service, fw, _) = create(
            ControlProfile::default(),
            Setup {
                sensors: Some(sensors),
                ..Default::default()
            },
        );
        fw.state().gpu_temp = firmware_temp;

        service.tick().unwrap();

        let latest = service.latest().unwrap();
        assert_eq!(0, gpu.reads());
        assert_eq!(firmware_temp == 0, latest.gpu_asleep);
        assert_eq!(
            (firmware_temp > 0).then_some(firmware_temp as f64),
            latest.gpu_temperature
        );
    }
}

fn both_fans_on_curves() -> ControlProfile {
    let curve = FanCurve::from_pairs(&[(40, 0), (80, 80)]); // 2 % per °C
    custom(
        &[(FanId::Cpu, on_curve()), (FanId::Gpu, on_curve())],
        &[(FanId::Cpu, curve.clone()), (FanId::Gpu, curve)],
    )
}

fn create_without_firmware_gpu_temperature(
    profile: ControlProfile,
    sensors: DirectSensors,
) -> (Arc<FanControlService>, Arc<FakeFirmware>) {
    let firmware = FakeFirmware::new();
    let device = AcerDevice::new(firmware.transport());
    let mut caps = probe(&device, None, None, None).unwrap();
    caps.sensors.remove(&SensorId::GpuTemperature);
    let options = FanControlOptions {
        direct: Some(Arc::new(sensors)),
        ..Default::default()
    };
    (
        FanControlService::new(device, caps, Arc::new(FakeLoad), FakePower::new(), profile, options),
        firmware,
    )
}

#[test]
fn without_a_firmware_gpu_sensor_the_gpu_fan_follows_the_drivers_reading() {
    let sensors = gpu_sensors(FakeGpuSensor::new(Some(50.0), None), Some(true));
    let (service, fw) = create_without_firmware_gpu_temperature(both_fans_on_curves(), sensors);
    fw.state().cpu_temp = Some(60);

    service.tick().unwrap();

    let latest = service.latest().unwrap();
    assert_eq!(Some(50.0), latest.gpu_temperature);
    assert_eq!(TemperatureOrigin::GpuDriver, latest.gpu_temperature_origin);
    assert_eq!(40, fw.state().speed[&1]);
    assert_eq!(20, fw.state().speed[&4]);
}

#[test]
fn without_a_firmware_gpu_sensor_or_a_known_gpu_power_state_the_gpu_fan_follows_the_cpu() {
    let gpu = FakeGpuSensor::new(Some(50.0), None);
    let sensors = gpu_sensors(gpu.clone(), None);
    let (service, fw) = create_without_firmware_gpu_temperature(both_fans_on_curves(), sensors);
    fw.state().cpu_temp = Some(60);

    service.tick().unwrap();

    let latest = service.latest().unwrap();
    assert_eq!(0, gpu.reads()); // it may be asleep: asking could wake it
    assert_eq!(None, latest.gpu_temperature);
    assert!(!latest.gpu_asleep);
    assert_eq!(40, fw.state().speed[&4]);
}

#[test]
fn auto_without_its_boost_leaves_the_fans_to_the_firmware_even_when_hot() {
    let (service, fw, _) = create_plain(ControlProfile {
        auto_boost: false,
        ..Default::default()
    });
    fw.state().cpu_temp = Some(97);
    for _ in 0..3 {
        skip_sample_throttle(&service);
        service.tick().unwrap();
    }
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]);
    assert!(fw.state().speed.is_empty());
}

#[test]
fn curves_step_every_three_seconds_on_the_average_temperature() {
    let now = ManualClock::at("2026-09-24T12:00:00Z");
    let curve = FanCurve::from_pairs(&[(40, 0), (80, 80)]); // 2 % per °C
    let profile = custom(
        &[(FanId::Cpu, on_curve()), (FanId::Gpu, fixed(0))],
        &[(FanId::Cpu, curve)],
    );
    let (service, fw, _) = create(
        profile,
        Setup {
            clock: Some(now.clock()),
            ..Default::default()
        },
    );

    fw.state().cpu_temp = Some(60);
    service.tick().unwrap();
    assert_eq!(40, fw.state().speed[&1]);

    for temperature in [70, 74, 78] {
        now.advance(Duration::from_secs(1));
        fw.state().cpu_temp = Some(temperature);
        service.tick().unwrap();
        if temperature != 78 {
            assert_eq!(40, fw.state().speed[&1]); // held between steps
        }
    }
    assert_eq!(70, fw.state().speed[&1]); // (70 + 74 + 78) / 3 = 74 °C: 68 %, sent as 70 (78 °C alone would be 80)
}

#[test]
fn exiting_restores_auto() {
    let (service, fw, _) = create_plain(max_profile());
    service.start().unwrap();
    spin_until(Duration::from_secs(5), || service.latest().is_some());
    assert_eq!(FanBehavior::Max, fw.state().behavior[&0]);

    service.dispose().unwrap();
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&0]);
    assert_eq!(FanBehavior::Auto, fw.state().behavior[&3]);
}

#[test]
fn first_run_profile_keeps_the_current_firmware_state() {
    let fw = FakeFirmware::new();
    fw.invoke(GAMING_CLASS, "SetGamingFanBehavior", 0x1 | (3 << 16))
        .unwrap(); // CPU custom, GPU untouched
    fw.invoke(GAMING_CLASS, "SetGamingFanSpeed", 0x6401).unwrap(); // CPU 100 %
    let device = AcerDevice::new(fw.transport());
    let caps = probe(&device, None, None, None).unwrap();

    let profile = firmware_state::read(&device, &caps)
        .unwrap()
        .to_profile(&ControlProfile::default());

    assert_eq!(FanControlMode::Custom, profile.mode);
    assert_eq!(fixed(100), profile.manual_for(FanId::Cpu));
    assert_eq!(fixed(0), profile.manual_for(FanId::Gpu)); // left on Auto = no boost
}

/// A model NitroSense sets the fan table on.
const FAN_TABLE_MODEL: &str = "Acer Nitro AN515-58";

fn create_with_fan_table(profile: ControlProfile, table: u8) -> (Arc<FanControlService>, Arc<FakeFirmware>) {
    let firmware = FakeFirmware::with(|s| {
        s.supports_fan_table = true;
        s.fan_table = table;
    });
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, Some(FAN_TABLE_MODEL), None).unwrap();
    assert!(caps.fan_table);
    let service = FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        FakePower::new(),
        profile,
        FanControlOptions::default(),
    );
    (service, firmware)
}

#[test]
fn fan_table_is_set_once_and_again_when_reapplied() {
    let (service, fw) = create_with_fan_table(
        ControlProfile {
            fan_table: Some(FanTable::Faster),
            ..Default::default()
        },
        0,
    );

    service.tick().unwrap();
    assert_eq!(FanTable::Faster as u8, fw.state().fan_table);

    fw.state().calls.clear();
    service.tick().unwrap();
    assert!(!fw.state().writes().iter().any(|c| c.0 == "SetGamingFanTable"));

    fw.state().fan_table = 0; // e.g. Acer's agent after resume
    service.reapply_after(&[Duration::ZERO]);
    service.tick().unwrap();
    assert_eq!(FanTable::Faster as u8, fw.state().fan_table);
}

#[test]
fn without_a_fan_table_setting_the_firmware_keeps_its_own() {
    let (service, fw) = create_with_fan_table(ControlProfile::default(), 3);

    service.tick().unwrap();

    assert!(!fw.state().writes().iter().any(|c| c.0 == "SetGamingFanTable"));
    assert_eq!(3, fw.state().fan_table);
}

#[test]
fn a_refused_fan_table_raises_a_notice() {
    let (service, fw) = create_with_fan_table(
        ControlProfile {
            fan_table: Some(FanTable::Fastest),
            ..Default::default()
        },
        0,
    );
    let notices = collect_notices(&service);
    fw.state().reject_everything = true;

    service.tick().unwrap();

    assert!(lock(&notices).iter().any(|n| n.kind == NoticeKind::FanTableRejected));
}

#[test]
fn rejected_mode_is_not_retried_every_tick_until_target_changes_or_reapplied() {
    let fw = FakeFirmware::with(|s| s.supports_modes = true);
    let device = AcerDevice::new(fw.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let profile = ControlProfile {
        operating_mode: Some(OperatingMode::Performance),
        ..Default::default()
    };
    let service = FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        FakePower::new(),
        profile.clone(),
        FanControlOptions::default(),
    );
    let notices = collect_notices(&service);
    fw.state().reject_everything = true;

    for _ in 0..4 {
        skip_sample_throttle(&service);
        service.tick().unwrap();
    }
    let rejected_count = lock(&notices)
        .iter()
        .filter(|n| n.kind == NoticeKind::OperatingModeRejected)
        .count();
    assert_eq!(1, rejected_count);

    // Changing the target tries the new mode.
    service.update(ControlProfile {
        operating_mode: Some(OperatingMode::Turbo),
        ..profile
    });
    service.tick().unwrap();
    let rejected_count = lock(&notices)
        .iter()
        .filter(|n| n.kind == NoticeKind::OperatingModeRejected)
        .count();
    assert_eq!(2, rejected_count);

    // Reapply clears the refusal and retries once.
    service.reapply_after(&[Duration::ZERO]);
    service.tick().unwrap();
    let rejected_count = lock(&notices)
        .iter()
        .filter(|n| n.kind == NoticeKind::OperatingModeRejected)
        .count();
    assert_eq!(3, rejected_count);
}

#[test]
fn non_sampled_ticks_do_not_increment_cpu_misses_toward_failsafe() {
    let now = ManualClock::at("2026-09-24T12:00:00Z");
    let (service, fw, _) = create(
        ControlProfile {
            auto_boost: true,
            ..Default::default()
        },
        Setup {
            clock: Some(now.clock()),
            ..Default::default()
        },
    );
    let notices = collect_notices(&service);
    fw.state().cpu_temp = None;

    // First tick samples (cpu_misses = 1).
    service.tick().unwrap();
    assert!(!service.latest().unwrap().failsafe);

    // Rapid ticks without advancing the clock don't sample and must not trip failsafe.
    for _ in 0..5 {
        service.tick().unwrap();
        assert!(!service.latest().unwrap().failsafe);
    }
    assert!(!lock(&notices).iter().any(|n| n.kind == NoticeKind::FansHandedBack));

    // Two more sampled ticks reach 3 misses and trigger failsafe.
    now.advance(Duration::from_secs(1));
    service.tick().unwrap();
    assert!(!service.latest().unwrap().failsafe);

    now.advance(Duration::from_secs(1));
    service.tick().unwrap();
    assert!(service.latest().unwrap().failsafe);
    assert!(lock(&notices).iter().any(|n| n.kind == NoticeKind::FansHandedBack));
}

#[test]
fn first_run_profile_keeps_the_firmwares_fan_table() {
    // None picked, as on the AN515-57: left alone.
    for (table, expected) in [(2u8, Some(FanTable::Faster)), (0, None)] {
        let fw = FakeFirmware::with(|s| {
            s.supports_fan_table = true;
            s.fan_table = table;
        });
        let device = AcerDevice::new(fw.transport());

        let caps = probe(&device, None, Some(FAN_TABLE_MODEL), None).unwrap();
        let profile = firmware_state::read(&device, &caps)
            .unwrap()
            .to_profile(&ControlProfile::default());

        assert_eq!(expected, profile.fan_table);
    }
}

#[test]
fn firmware_without_the_fan_table_methods_has_none() {
    let device = AcerDevice::new(FakeFirmware::new().transport());
    assert!(!probe(&device, None, Some(FAN_TABLE_MODEL), None).unwrap().fan_table);
}

#[test]
fn models_acers_software_sets_no_fan_table_on_have_none() {
    // The AN515-57 answers the calls, but its controller never reads the table.
    for model in [Some("Acer Nitro AN515-57"), Some("Acer Predator PHN16-72"), None] {
        let device = AcerDevice::new(FakeFirmware::with(|s| s.supports_fan_table = true).transport());

        assert!(!probe(&device, None, model, None).unwrap().fan_table, "{model:?}");
    }
}

#[test]
fn the_fan_table_follows_nitrosenses_models() {
    for (model, expected) in [
        ("Acer Nitro AN515-46", true),
        ("Acer Nitro AN515-47", true),
        ("Acer Nitro AN515-58", true),
        ("Acer Nitro AN517-42", true),
        ("Acer Nitro AN517-43", true),
        ("acer nitro an517-55", true),
        ("Acer Nitro AN515-57", false),
        ("Acer Nitro AN515-45", false),
    ] {
        assert_eq!(expected, acer_protocol::uses_fan_table(Some(model)), "{model}");
    }
}

/// `tick()` only re-reads sensors once per interval; tests move faster than that.
fn skip_sample_throttle(service: &FanControlService) {
    service.set_interval(Duration::ZERO);
}
