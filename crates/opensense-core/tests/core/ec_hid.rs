//! C#'s EcHidTests: the embedded controller's HID interface (docs/PROTOCOL.md) byte for byte, the device's retries, the
//! modes, profiles and backlight timeout it brings to the probe and the control loop, Quick Access's rules, and a 2024
//! Predator end to end over JSON-RPC.

use std::collections::BTreeMap;
use std::sync::Arc;

use opensense_contract::control::{
    ControlProfile, GpuClockSettings, ModeKeyAction, ModeRules, NoticeKind, PowerLimit, mode_policy,
};
use opensense_contract::hardware::OperatingMode::{self, *};
use opensense_contract::hardware::{ClockOffsets, DeviceCapabilities, EcHidVersion};
use opensense_contract::ipc::ServiceEvent;
use opensense_contract::monitoring::{SensorStatus, ThermalLimits};
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::control::keyboard::read_state;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::hid::bus::HidDeviceInfo;
use opensense_core::hardware::hid::ec_hid::{self, EcHidDevice, EcHidReply, EcHidStatus};
use opensense_core::monitoring::direct::DirectSensors;

use crate::fake_hid::{FakeEcHid, FakeHidBus, FakeHidDevice, no_sleep};
use crate::fakes::{FakeFirmware, FakeGpuClocks, FakeGpuPowerState, FakeGpuSensor, FakeLoad, FakePower};
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::{Harness, events, wait_for};

const ALL_FIVE: [OperatingMode; 5] = [Eco, Quiet, Balanced, Performance, Turbo];

// ---- EcHidProtocolTests: requests and answers, byte for byte.

fn head(report: &[u8], length: usize) -> String {
    report[..length].iter().map(|b| format!("{b:02X}")).collect()
}

/// An answer report: the id, then `data`.
fn reply(data: &[u8]) -> EcHidReply {
    let mut report = vec![0u8; ec_hid::REPORT_LENGTH];
    report[0] = ec_hid::REPORT_ID;
    report[1..=data.len()].copy_from_slice(data);
    ec_hid::decode(&report).unwrap()
}

#[test]
fn requests_carry_the_header_the_command_the_function_and_the_data() {
    assert_eq!(65, ec_hid::status_request(EcHidStatus::Version).len());
    assert_eq!(
        "A000A0000005",
        head(&ec_hid::status_request(EcHidStatus::ModeCapability), 6)
    );
    assert_eq!("A000A0010002", head(&ec_hid::mode_request(), 6));
    assert_eq!("A000A001000103", head(&ec_hid::set_mode_request(3), 7));
    assert_eq!("A000A002000201", head(&ec_hid::overclock_profile_request(1), 7));
    assert_eq!("A000A00A000202", head(&ec_hid::backlight_timeout_request(), 7));
    assert_eq!(
        "A000A00A000102010064001E00",
        head(&ec_hid::set_backlight_timeout_request(100, 30), 13)
    );
    assert!(ec_hid::set_mode_request(3)[7..].iter().all(|b| *b == 0));
}

#[test]
fn older_firmware_answers_the_version_first_and_newer_after_the_repeated_type() {
    let version = |data: &[u8]| ec_hid::decode_version(&reply(data));
    assert_eq!(
        Some(EcHidVersion::new(0, 3)),
        version(&[0x00, 0xE0, 0x00, 0x00, 0x00, 0x03, 0xFF, 0xFF])
    );
    assert_eq!(
        Some(EcHidVersion::new(0, 7)),
        version(&[0x00, 0xE0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07])
    );
    assert_eq!(None, version(&[0x00, 0xE0, 0x00, 0x00, 0x02, 0x00, 0x00, 0x07])); // not the version's answer
    assert_eq!(None, version(&[0x01, 0xE0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07])); // not supported
    assert_eq!("0.7", EcHidVersion::new(0, 7).to_string());
}

#[test]
fn from_version_0_6_status_answers_repeat_the_type_and_carry_the_value_two_bytes_later() {
    let older = EcHidVersion::new(0, 5);
    let newer = EcHidVersion::new(0, 6);
    assert!(!older.echoes_status_type());
    assert!(newer.echoes_status_type());
    assert!(EcHidVersion::new(1, 0).echoes_status_type());

    let old_answer = reply(&[0x00, 0xE0, 0x00, 0x00, 0x05, 0x00]);
    assert_eq!(
        Some(5),
        ec_hid::decode_status(&old_answer, EcHidStatus::ModeCapability, older)
    );
    let answer = reply(&[0x00, 0xE0, 0x00, 0x00, 0x05, 0x00, 0x04, 0x00]);
    assert_eq!(
        Some(4),
        ec_hid::decode_status(&answer, EcHidStatus::ModeCapability, newer)
    );
    assert_eq!(None, ec_hid::decode_status(&answer, EcHidStatus::BatteryBoost, newer)); // answers another type
}

#[test]
fn mode_values_count_down_along_quick_access_order() {
    for (capability, expected) in [
        (3, "Quiet=2 Balanced=1 Performance=0"),
        (4, "Quiet=3 Balanced=2 Performance=1 Turbo=0"),
        (5, "Eco=4 Quiet=3 Balanced=2 Performance=1 Turbo=0"),
        (1, "Balanced=0"),
        (2, "Balanced=0"),
        (0, ""),
        (6, ""),
    ] {
        let modes = ec_hid::modes(capability);

        let listed: Vec<String> = modes
            .iter()
            .map(|m| format!("{m:?}={}", ec_hid::mode_value(&modes, *m).unwrap()))
            .collect();
        assert_eq!(expected, listed.join(" "), "capability {capability}");
        for mode in &modes {
            assert_eq!(
                Some(*mode),
                ec_hid::mode_from_value(&modes, ec_hid::mode_value(&modes, *mode).unwrap())
            );
        }
        assert_eq!(None, ec_hid::mode_from_value(&modes, modes.len() as u8));
    }
}

#[test]
fn each_mode_uses_the_overclock_profile_of_its_value_when_there_are_that_many() {
    let modes = ec_hid::modes(5);

    assert_eq!(Some(0), ec_hid::overclock_profile_for(&modes, Turbo, 3));
    assert_eq!(Some(1), ec_hid::overclock_profile_for(&modes, Performance, 3));
    assert_eq!(Some(2), ec_hid::overclock_profile_for(&modes, Balanced, 3));
    assert_eq!(None, ec_hid::overclock_profile_for(&modes, Quiet, 3));
    assert_eq!(None, ec_hid::overclock_profile_for(&modes, Eco, 3));
    assert_eq!(None, ec_hid::overclock_profile_for(&modes, Turbo, 0));
}

#[test]
fn profiles_and_the_backlight_timeout_decode_from_their_offsets() {
    let mut profile = [0u8; 24];
    profile[1] = 0xE0;
    profile[2] = 0x02;
    profile[19] = 150;
    profile[21] = 0xC8;
    assert_eq!(
        Some(ClockOffsets::new(150, 200)),
        ec_hid::decode_overclock_profile(&reply(&profile))
    );

    let backlight = reply(&[0x00, 0xE0, 0x0A, 0x00, 0x02, 0x02, 0x01, 0x00, 0x32, 0x00, 0x1E, 0x00]);
    assert_eq!(Some((50, 30)), ec_hid::decode_backlight_timeout(&backlight));
    // Another device.
    assert_eq!(
        None,
        ec_hid::decode_backlight_timeout(&reply(&[0x00, 0xE0, 0x0A, 0x00, 0x02, 0x03]))
    );
}

#[test]
fn the_controller_holds_the_modes_back_for_a_weak_adapter_or_its_own_limit() {
    for (adapter, limit, usb_c, weak) in [
        (0, 0, 0, false), // no adapter bit set (e.g. stale battery reading), not a weak USB-C adapter
        (1, 0, 0, false), // the barrel adapter
        (4, 0, 1, false), // a USB-C adapter strong enough
        (4, 0, 0, true),  // a weak USB-C adapter
        (1, 1, 1, true),  // the controller's own limit
    ] {
        assert_eq!(
            weak,
            mode_policy::weak_adapter(Some(adapter), Some(limit), Some(usb_c)),
            "{adapter} {limit} {usb_c}"
        );
    }
}

#[test]
fn values_that_did_not_come_hold_nothing_back() {
    assert!(!mode_policy::weak_adapter(Some(4), None, None));
}

// ---- EcHidDeviceTests

fn bus_with(ec: &Arc<FakeEcHid>) -> Arc<FakeHidBus> {
    let bus = FakeHidBus::new();
    bus.put(ec.clone());
    bus
}

fn open(bus: &Arc<FakeHidBus>) -> Option<EcHidDevice> {
    EcHidDevice::open(bus.clone(), no_sleep(), false)
}

#[test]
fn only_the_embedded_controllers_interface_opens() {
    let other = FakeHidBus::new();
    other.put(FakeHidDevice::new(HidDeviceInfo::new(
        r"\\?\hid#kb",
        0x1025,
        0x174B,
        1,
        0x000C,
        1,
        0,
        0,
        65,
    )));
    assert!(open(&other).is_none());
    assert!(open(&FakeHidBus::new()).is_none());
    assert!(open(&bus_with(&FakeEcHid::new())).is_some());
}

#[test]
fn answers_neither_done_nor_refused_are_asked_again_five_times_at_most() {
    let ec = FakeEcHid::new();
    let hid = open(&bus_with(&ec)).unwrap();
    ec.state().busy = 2;
    assert_eq!(Some(EcHidVersion::new(0, 7)), hid.read_version());
    assert_eq!(3, ec.state().requests);

    ec.state().busy = 5;
    assert_eq!(None, hid.read_mode());
    assert_eq!(8, ec.state().requests);
    assert_eq!(Some(2), hid.read_mode());
}

#[test]
fn not_supported_is_an_answer() {
    let ec = FakeEcHid::new();
    let hid = open(&bus_with(&ec)).unwrap();
    hid.read_version();
    ec.state().status.remove(&EcHidStatus::ModeLimit);
    let before = ec.state().requests;

    assert_eq!(None, hid.read_status(EcHidStatus::ModeLimit));
    assert_eq!(before + 1, ec.state().requests);
}

#[test]
fn a_stale_handle_is_opened_again() {
    let ec = FakeEcHid::new();
    let hid = open(&bus_with(&ec)).unwrap();
    ec.state().broken = 1;
    assert_eq!(Some(2), hid.read_mode());
}

#[test]
fn without_the_version_no_status_is_read_and_the_version_is_tried_five_times() {
    let ec = FakeEcHid::new();
    let hid = open(&bus_with(&ec)).unwrap();
    assert_eq!(None, hid.read_status(EcHidStatus::ModeCapability));

    ec.state().busy = i32::MAX;
    assert_eq!(None, hid.read_version());
    assert_eq!(25, ec.state().requests);
}

#[test]
fn older_firmware_is_read_in_its_own_layout() {
    let ec = FakeEcHid::with(|s| s.version = EcHidVersion::new(0, 3));
    let hid = open(&bus_with(&ec)).unwrap();

    assert_eq!(Some(EcHidVersion::new(0, 3)), hid.read_version());
    assert_eq!(Some(5), hid.read_status(EcHidStatus::ModeCapability));
    assert_eq!(None, hid.read_backlight_timeout()); // not before 0.6
}

#[test]
fn modes_profiles_and_the_backlight_timeout_are_read_and_set() {
    let ec = FakeEcHid::new();
    let hid = open(&bus_with(&ec)).unwrap();
    hid.read_version();

    assert!(hid.write_mode(0));
    assert_eq!(Some(0), hid.read_mode());
    assert_eq!(Some(ClockOffsets::new(100, 100)), hid.read_overclock_profile(1));
    assert_eq!(None, hid.read_overclock_profile(3));
    assert!(hid.write_backlight_timeout(70, 0));
    assert_eq!(Some((70, 0)), hid.read_backlight_timeout());
}

// ---- EcHidControlTests: a 2024 Predator whose embedded controller takes the modes over HID, as Quick Access drives it.

struct Predator {
    ec: Arc<FakeEcHid>,
    bus: Arc<FakeHidBus>,
    firmware: Arc<FakeFirmware>,
    power: Arc<FakePower>,
}

impl Predator {
    fn new() -> Predator {
        let ec = FakeEcHid::new();
        Predator {
            bus: bus_with(&ec),
            ec,
            firmware: FakeFirmware::with(|s| s.supports_modes = true),
            power: FakePower::new(),
        }
    }

    fn device(&self) -> AcerDevice {
        AcerDevice {
            ec_hid: open(&self.bus).map(Arc::new),
            ..AcerDevice::new(self.firmware.transport())
        }
    }

    fn probe(&self) -> DeviceCapabilities {
        probe(&self.device(), None, None, None).unwrap()
    }

    fn service(&self, profile: ControlProfile, direct: Option<Arc<DirectSensors>>) -> Arc<FanControlService> {
        let device = self.device();
        let caps = probe(&device, None, None, None).unwrap();
        let options = FanControlOptions {
            direct,
            ..Default::default()
        };
        FanControlService::new(device, caps, Arc::new(FakeLoad), self.power.clone(), profile, options)
    }
}

fn in_mode(mode: OperatingMode) -> ControlProfile {
    ControlProfile {
        operating_mode: Some(mode),
        ..Default::default()
    }
}

#[test]
fn the_probe_takes_modes_profiles_and_the_backlight_timeout_from_the_controller() {
    let caps = Predator::new().probe();

    assert_eq!(ALL_FIVE.to_vec(), caps.operating_modes);
    assert_eq!(ModeRules::EmbeddedController, caps.mode_rules());
    let ec_hid = caps.ec_hid.as_ref().unwrap();
    assert_eq!(EcHidVersion::new(0, 7), ec_hid.version);
    assert_eq!(3, ec_hid.overclock_profiles);
    assert_eq!(ClockOffsets::new(150, 200), ec_hid.gpu_offsets[&Turbo]);
    assert_eq!(ClockOffsets::new(100, 100), ec_hid.gpu_offsets[&Performance]);
    assert_eq!(ClockOffsets::new(50, 0), ec_hid.gpu_offsets[&Balanced]);
    assert!(!ec_hid.gpu_offsets.contains_key(&Quiet));
    assert!(caps.battery_boost_flag);
    assert!(caps.keyboard.ec_hid_backlight_timeout);
    assert!(caps.keyboard.backlight_auto_off());
    assert!(caps.diagnostics.contains("EC HID version: 0.7"), "{}", caps.diagnostics);
    assert!(
        caps.diagnostics
            .contains("EC HID overclock profile 0 (Turbo) = core +150 MHz, memory +200 MHz"),
        "{}",
        caps.diagnostics
    );
}

#[test]
fn a_controller_offering_one_mode_leaves_the_modes_to_wmi() {
    let predator = Predator::new();
    predator.ec.state().status.insert(EcHidStatus::ModeCapability, 2);
    let caps = predator.probe();

    assert!(caps.ec_hid.as_ref().unwrap().modes.is_empty());
    assert_eq!(vec![Quiet, Balanced, Performance, Turbo], caps.operating_modes);
    assert_eq!(ModeRules::Gaming, caps.mode_rules());
}

#[test]
fn without_overclock_profiles_acers_gaming_rules_apply() {
    let predator = Predator::new();
    predator.ec.state().status.remove(&EcHidStatus::OverclockProfiles);
    let caps = predator.probe();

    assert_eq!(ALL_FIVE.to_vec(), caps.operating_modes);
    assert_eq!(ModeRules::Gaming, caps.mode_rules());
    assert!(caps.ec_hid.as_ref().unwrap().gpu_offsets.is_empty());
}

#[test]
fn modes_are_set_on_the_controller_and_then_through_wmi() {
    let predator = Predator::new();
    let service = predator.service(in_mode(Turbo), None);
    service.tick().unwrap();

    assert_eq!(vec![0], predator.ec.state().modes_set);
    assert_eq!(Turbo, predator.firmware.state().mode);
    assert_eq!(Some(Turbo), service.latest().unwrap().operating_mode);
}

#[test]
fn a_weak_usb_c_adapter_holds_the_modes_back_until_a_stronger_one_is_in() {
    let predator = Predator::new();
    predator.ec.state().status.insert(EcHidStatus::Adapter, 4);
    predator.ec.state().status.insert(EcHidStatus::UsbCAdapter, 0);
    let service = predator.service(in_mode(Turbo), None);

    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(PowerLimit::Adapter, latest.power_limit);
    assert_eq!(Some(Balanced), latest.operating_mode);
    assert_eq!(2, predator.ec.state().mode);

    predator.ec.state().status.insert(EcHidStatus::Adapter, 1); // the laptop's own adapter
    service.on_power_source_changed();
    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(PowerLimit::None, latest.power_limit);
    assert_eq!(Some(Turbo), latest.operating_mode);
}

#[test]
fn on_battery_only_quiet_and_balanced_run() {
    let predator = Predator::new();
    predator.power.set_on_ac(false);
    let service = predator.service(
        ControlProfile {
            battery_operating_mode: Some(Eco),
            ..in_mode(Turbo)
        },
        None,
    );

    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(PowerLimit::Battery, latest.power_limit);
    assert_eq!(Some(Balanced), latest.operating_mode);
}

#[test]
fn the_battery_boost_flag_comes_from_the_controller() {
    let predator = Predator::new();
    let service = predator.service(in_mode(Performance), None);
    service.tick().unwrap();
    assert_eq!(PowerLimit::None, service.latest().unwrap().power_limit); // on: a real flag

    predator.ec.state().status.insert(EcHidStatus::BatteryBoost, 0); // the WMI flag stays on
    service.on_battery_boost_event();
    service.tick().unwrap();
    assert_eq!(PowerLimit::LowBattery, service.latest().unwrap().power_limit);

    predator.ec.state().status.insert(EcHidStatus::BatteryBoost, 1);
    service.on_battery_boost_event(); // the controller is read again
    service.tick().unwrap();
    let latest = service.latest().unwrap();
    assert_eq!(PowerLimit::None, latest.power_limit);
    assert_eq!(Some(Performance), latest.operating_mode);
}

#[test]
fn the_firmwares_overclock_for_the_mode_is_added_to_the_users() {
    let predator = Predator::new();
    let driver = FakeGpuClocks::new();
    let sensors = Arc::new(DirectSensors::new(
        None,
        Some(FakeGpuSensor::new(Some(62.0), None)),
        Some(Arc::new(FakeGpuPowerState(Some(true)))),
        SensorStatus::NOT_USED,
        FakeGpuSensor::status(),
        Some(driver.clone()),
        ThermalLimits::INTEL_CPU_DEFAULT,
    ));
    let profile = ControlProfile {
        gpu_clocks: GpuClockSettings {
            enabled: true,
            modes: BTreeMap::from([(Turbo, ClockOffsets::new(15, 100))]),
            ..Default::default()
        },
        ..in_mode(Turbo)
    };
    let service = predator.service(profile.clone(), Some(sensors));

    service.tick().unwrap();
    assert_eq!(ClockOffsets::new(165, 300), driver.state().offsets);

    let own_only = GpuClockSettings {
        follow_firmware: false,
        ..profile.gpu_clocks.clone()
    };
    service.update(ControlProfile {
        gpu_clocks: own_only,
        ..profile.clone()
    });
    service.tick().unwrap();
    assert_eq!(ClockOffsets::new(15, 100), driver.state().offsets);

    service.update(ControlProfile {
        operating_mode: Some(Quiet),
        ..profile
    });
    service.tick().unwrap();
    assert_eq!(ClockOffsets::NONE, driver.state().offsets); // Quiet has neither
}

#[test]
fn backlight_auto_off_goes_through_the_controller_and_keeps_the_brightness() {
    let predator = Predator::new();
    predator.ec.state().backlight = (60, 30);
    let device = predator.device();
    let caps = probe(&device, None, None, None).unwrap();

    assert_eq!(
        Some(true),
        read_state(&device, &caps.keyboard, None).unwrap().backlight_auto_off
    );
    assert!(device.set_backlight_timeout(&caps.keyboard, 60, 0).unwrap());
    assert_eq!((60, 0), predator.ec.state().backlight);
    assert_eq!(
        Some(false),
        read_state(&device, &caps.keyboard, None).unwrap().backlight_auto_off
    );
}

// ---- EcHidModePolicyTests: the rules the embedded controller's models follow (Acer Quick Access's).

#[test]
fn short_power_allows_quiet_and_balanced() {
    for limit in [PowerLimit::Battery, PowerLimit::LowBattery, PowerLimit::Adapter] {
        assert_eq!(
            vec![Quiet, Balanced],
            mode_policy::allowed(&ALL_FIVE, limit, ModeRules::EmbeddedController),
            "{limit:?}"
        );
    }
}

#[test]
fn acers_gaming_rules_keep_eco_on_battery_and_hold_back_for_a_weak_adapter_too() {
    assert_eq!(
        vec![Eco, Quiet, Balanced],
        mode_policy::allowed(&ALL_FIVE, PowerLimit::Battery, ModeRules::Gaming)
    );
    assert_eq!(
        vec![Quiet, Balanced],
        mode_policy::allowed(&ALL_FIVE, PowerLimit::Adapter, ModeRules::Gaming)
    );
}

#[test]
fn a_weak_adapter_comes_before_a_low_battery() {
    assert_eq!(PowerLimit::Adapter, mode_policy::limit(true, Some(false), Some(true)));
}

#[test]
fn the_mode_key_goes_round_the_controllers_order() {
    let cycle = ControlProfile::default();
    for (from, to) in [
        (Balanced, Performance),
        (Performance, Turbo),
        (Turbo, Eco),
        (Eco, Quiet),
        (Quiet, Balanced),
    ] {
        let next = mode_policy::next_for_key(
            &cycle,
            Some(from),
            &ALL_FIVE,
            PowerLimit::None,
            ModeRules::EmbeddedController,
        );
        assert_eq!(Some(to), next, "{from:?}");
    }
}

#[test]
fn with_power_short_the_key_toggles_quiet_and_balanced_and_starts_from_balanced() {
    let cycle = ControlProfile::default();
    let next =
        |from, limit| mode_policy::next_for_key(&cycle, Some(from), &ALL_FIVE, limit, ModeRules::EmbeddedController);
    assert_eq!(Some(Quiet), next(Balanced, PowerLimit::Battery));
    assert_eq!(Some(Balanced), next(Quiet, PowerLimit::Adapter));
    assert_eq!(Some(Balanced), next(Turbo, PowerLimit::Battery));
}

#[test]
fn turbo_on_the_key_is_refused_with_a_weak_adapter() {
    let turbo = ControlProfile {
        mode_key: ModeKeyAction::TurboToggle,
        ..Default::default()
    };
    assert!(mode_policy::turbo_blocked(&turbo, PowerLimit::Adapter));
    let next = mode_policy::next_for_key(
        &turbo,
        Some(Balanced),
        &ALL_FIVE,
        PowerLimit::Adapter,
        ModeRules::EmbeddedController,
    );
    assert_eq!(None, next);
}

#[test]
fn the_firmwares_offsets_add_to_the_users_while_followed() {
    let firmware = BTreeMap::from([(Turbo, ClockOffsets::new(150, 200))]);
    let clocks = GpuClockSettings {
        enabled: true,
        modes: BTreeMap::from([(Turbo, ClockOffsets::new(-30, 0))]),
        ..Default::default()
    };

    assert_eq!(
        ClockOffsets::new(120, 200),
        clocks.offsets_for(true, Some(Turbo), Some(&firmware))
    );
    let own_only = GpuClockSettings {
        follow_firmware: false,
        ..clocks.clone()
    };
    assert_eq!(
        ClockOffsets::new(-30, 0),
        own_only.offsets_for(true, Some(Turbo), Some(&firmware))
    );
    // The user's switched off.
    let firmware_only = GpuClockSettings {
        enabled: false,
        ..clocks.clone()
    };
    assert_eq!(
        ClockOffsets::new(150, 200),
        firmware_only.offsets_for(true, Some(Turbo), Some(&firmware))
    );
    assert_eq!(
        ClockOffsets::NONE,
        clocks.offsets_for(true, Some(Quiet), Some(&firmware))
    );
    // Without modes: the fixed ones.
    assert_eq!(
        ClockOffsets::NONE,
        clocks.offsets_for(false, Some(Turbo), Some(&firmware))
    );
}

// ---- EcHidIpcTests: a 2024 Predator with the embedded controller's HID interface, end to end over JSON-RPC.

#[test]
fn the_controllers_capabilities_cross_the_wire_and_its_mode_key_order_applies() {
    let machine = SimulatedMachine::new(SimulatedModel::Predator2024);
    let ec = FakeEcHid::new();
    machine.hid.put(ec.clone());
    let h = Harness::start(machine);
    let service = h.service();

    let snapshot = service.get_snapshot().unwrap();
    let ec_hid = snapshot.capabilities.ec_hid.as_ref().unwrap();
    assert_eq!(EcHidVersion::new(0, 7), ec_hid.version);
    assert_eq!(ALL_FIVE.to_vec(), ec_hid.modes);
    assert_eq!(ClockOffsets::new(150, 200), ec_hid.gpu_offsets[&Turbo]);
    assert_eq!(ModeRules::EmbeddedController, snapshot.capabilities.mode_rules());
    assert!(snapshot.settings.profile.gpu_clocks.follow_firmware);

    let (_subscription, received) = events(service);
    service
        .set_profile(&ControlProfile {
            operating_mode: Some(Turbo),
            ..snapshot.settings.profile.clone()
        })
        .unwrap();
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Turbo) => Some(()),
        _ => None,
    })
    .expect("turbo");

    h.machine.events.raise(&[7, 4, 0, 0]);

    // Round the controller's order: after Turbo comes Eco (Acer's gaming rules would go to Quiet).
    let switched = wait_for(&received, |e| match e {
        ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => Some(n.operating_mode),
        _ => None,
    });
    assert_eq!(Some(Some(Eco)), switched);
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Eco) => Some(()),
        _ => None,
    })
    .expect("eco");
    assert_eq!(4, ec.state().mode);
}
