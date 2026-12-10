//! C#'s BatteryTests: the `BatteryControl` encoding, USB charging and the power service (charge limit, calibration).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::DateTime;
use opensense_contract::control::{CalibrationResult, ControlNotice, NoticeKind, PowerSettings, UsbChargingSettings};
use opensense_contract::hardware::{BatteryCapabilities, DeviceCapabilities, UsbChargingState};
use opensense_contract::settings::CalibrationRecord;
use opensense_core::control::dispatcher::ImmediateDispatcher;
use opensense_core::control::power::PowerService;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol;
use opensense_core::hardware::battery_protocol::{self, BatteryFunction, BatteryHealthStatus};
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::wmi::WmiValue;
use opensense_core::time::TimeProvider;

use crate::fakes::{FakeFirmware, FakePower, FakeSystemPower, bytes, int, lock, outputs};
use crate::support::FakeTime;

#[test]
fn status_and_set_calls_name_every_parameter() {
    let names: Vec<_> = battery_protocol::status_arguments()
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(vec!["uBatteryNo", "uFunctionQuery", "uReserved"], names);
    let set = battery_protocol::set_arguments(BatteryFunction::Calibration, true);
    let value = |name: &str| set.iter().find(|a| a.name == name).unwrap().value.clone();
    assert_eq!(WmiValue::Integer(1), value("uBatteryNo"));
    assert_eq!(WmiValue::Integer(2), value("uFunctionMask"));
    assert_eq!(WmiValue::Integer(1), value("uFunctionStatus"));
    assert_eq!(WmiValue::Bytes(vec![0; 5]), value("uReservedIn"));
}

#[test]
fn status_decodes_what_the_an515_57_answers() {
    // Health mode on (measured 2026-09-24).
    let status = battery_protocol::decode_status(&outputs(&[
        ("uFunctionList", int(3)),
        ("uFunctionStatus", bytes(&[1, 0, 0, 0, 0])),
        ("uReturn", bytes(&[0, 0])),
    ]));

    assert_eq!(
        Some(BatteryHealthStatus {
            health_mode_supported: true,
            calibration_supported: true,
            health_mode: true,
            calibrating: false
        }),
        status
    );
    assert_eq!(
        None,
        battery_protocol::decode_status(&outputs(&[
            ("uFunctionList", int(3)),
            ("uFunctionStatus", bytes(&[0; 5])),
            ("uReturn", bytes(&[1, 0])),
        ]))
    );
}

#[test]
fn usb_charging_input_matches_the_firmware() {
    for (on, floor, expected) in [(true, 20, 0x140F04), (true, 30, 0x1E0F04), (false, 30, 0x1E1F04)] {
        assert_eq!(expected, acer_protocol::usb_charging_input(on, floor));
    }
}

#[test]
fn usb_charging_is_on_only_in_state_0f() {
    assert_eq!(
        UsbChargingState { on: false, floor: None },
        acer_protocol::usb_charging_value(0x6400)
    ); // never set
    assert_eq!(
        UsbChargingState {
            on: true,
            floor: Some(20)
        },
        acer_protocol::usb_charging_value(0x140F00)
    );
    assert_eq!(
        UsbChargingState {
            on: false,
            floor: Some(30)
        },
        acer_protocol::usb_charging_value(0x1E1F00)
    );
}

#[test]
fn battery_boost_flag_is_byte_5() {
    assert!(acer_protocol::battery_boost_value(0x10000000000));
}

#[test]
fn probe_finds_the_battery_functions_and_usb_charging() {
    let firmware = FakeFirmware::with(|s| {
        s.supports_battery = true;
        s.supports_usb_charging = true;
    });
    let caps = probe(&AcerDevice::new(firmware.transport()), None, None, None).unwrap();
    let none = probe(&AcerDevice::new(FakeFirmware::new().transport()), None, None, None).unwrap();

    assert_eq!(
        BatteryCapabilities {
            charge_limit: true,
            calibration: true
        },
        caps.battery
    );
    assert!(caps.usb_charging);
    assert_eq!(BatteryCapabilities::default(), none.battery);
    assert!(!none.usb_charging);
}

fn caps() -> DeviceCapabilities {
    DeviceCapabilities {
        battery: BatteryCapabilities {
            charge_limit: true,
            calibration: true,
        },
        usb_charging: true,
        ..DeviceCapabilities::none()
    }
}

struct Setup {
    service: Arc<PowerService>,
    firmware: Arc<FakeFirmware>,
    system: Arc<FakeSystemPower>,
    power: Arc<FakePower>,
    notices: Arc<Mutex<Vec<NoticeKind>>>,
}

fn create(time: Option<Arc<dyn TimeProvider>>) -> Setup {
    let firmware = FakeFirmware::with(|s| {
        s.supports_battery = true;
        s.supports_usb_charging = true;
    });
    let system = FakeSystemPower::new();
    let power = FakePower::new();
    let dispatcher = Arc::new(ImmediateDispatcher {
        device: AcerDevice::new(firmware.transport()),
    });
    let service = PowerService::new(
        dispatcher,
        &caps(),
        power.clone(),
        system.clone(),
        None,
        Arc::new(|_| {}),
        time,
    );
    let notices = listen(&service);
    Setup {
        service,
        firmware,
        system,
        power,
        notices,
    }
}

fn listen(service: &PowerService) -> Arc<Mutex<Vec<NoticeKind>>> {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    service.set_notice_handler(Some(Arc::new(move |n: ControlNotice| lock(&sink).push(n.kind))));
    notices
}

fn named_set_calls(firmware: &FakeFirmware) -> usize {
    firmware
        .state()
        .named_calls
        .iter()
        .filter(|c| c.0 == "SetBatteryHealthControl")
        .count()
}

#[test]
fn settings_already_in_the_firmware_are_not_written_again() {
    let s = create(None);
    s.firmware.state().health_mode = true;
    s.firmware.state().usb_charging = 0x140F00;

    let settings = PowerSettings {
        charge_limit: Some(true),
        usb_charging: Some(UsbChargingSettings::new(true, 20)),
    };
    s.service.apply(settings).join().unwrap();

    assert_eq!(0, named_set_calls(&s.firmware));
    assert!(!s.firmware.state().writes().iter().any(|w| w.0 == "SetFunction"));
}

#[test]
fn changed_settings_are_written_and_none_leaves_the_firmware_alone() {
    let s = create(None);

    let settings = PowerSettings {
        charge_limit: Some(true),
        usb_charging: Some(UsbChargingSettings::new(false, 10)),
    };
    s.service.apply(settings).join().unwrap();
    assert!(s.firmware.state().health_mode);
    assert_eq!(0x0A1F00, s.firmware.state().usb_charging);

    s.firmware.state().named_calls.clear();
    s.service.apply(PowerSettings::default()).join().unwrap();
    assert!(s.firmware.state().named_calls.is_empty());
}

#[test]
fn after_a_sleep_the_settings_go_out_again_once_acers_software_has_written_its_own() {
    let time = FakeTime::new();
    let s = create(Some(time.provider()));
    let settings = PowerSettings {
        charge_limit: Some(true),
        usb_charging: Some(UsbChargingSettings::new(true, 20)),
    };
    s.service.apply(settings).join().unwrap();

    let resumed = s.service.on_resume();
    s.firmware.state().health_mode = false; // Acer's software writes its own choice on wake-up
    s.firmware.state().usb_charging = 0x6400;
    time.advance(Duration::from_secs(5));
    assert!(!resumed.wait_done(Duration::from_millis(100))); // not while it may still overwrite them

    time.advance(Duration::from_secs(1));
    resumed.join().unwrap();
    assert!(s.firmware.state().health_mode);
    assert_eq!(0x140F00, s.firmware.state().usb_charging);
}

#[test]
fn a_refused_charge_limit_is_reported() {
    let s = create(None);
    s.firmware.state().reject_everything = true;

    s.service
        .apply(PowerSettings {
            charge_limit: Some(true),
            ..Default::default()
        })
        .join()
        .unwrap();

    assert_eq!(vec![NoticeKind::ChargeLimitRejected], *lock(&s.notices));
}

#[test]
fn calibration_needs_the_adapter() {
    let s = create(None);
    s.power.set_on_ac(false);

    assert_eq!(
        CalibrationResult::NeedsAc,
        s.service.start_calibration().wait().unwrap()
    );
    assert!(!s.firmware.state().calibrating);
}

#[test]
fn calibration_turns_the_limit_off_keeps_windows_awake_and_puts_everything_back_when_done() {
    let s = create(None);
    s.firmware.state().health_mode = true;
    s.service
        .apply(PowerSettings {
            charge_limit: Some(true),
            ..Default::default()
        })
        .join()
        .unwrap();

    assert_eq!(
        CalibrationResult::Started,
        s.service.start_calibration().wait().unwrap()
    );
    let saved = s.service.calibration();

    assert!(s.firmware.state().calibrating);
    assert!(!s.firmware.state().health_mode);
    assert!(s.system.awake());
    assert!(lock(&s.system.values).values().all(|v| *v == 0)); // lid and low-battery actions: do nothing
    assert!(saved.unwrap().charge_limit_before);
    assert_eq!(
        CalibrationResult::AlreadyRunning,
        s.service.start_calibration().wait().unwrap()
    );

    // The firmware finishes.
    s.firmware.state().calibrating = false;
    s.service.check_calibration().join().unwrap();

    assert_eq!(None, s.service.calibration());
    assert!(s.firmware.state().health_mode);
    assert!(!s.system.awake());
    assert!(lock(&s.system.values).values().all(|v| *v == 1));
    assert_eq!(vec![NoticeKind::CalibrationFinished], *lock(&s.notices));
}

#[test]
fn unplugging_stops_the_calibration() {
    let s = create(None);
    s.service.start_calibration().wait().unwrap();

    s.power.set_on_ac(false);
    s.service.check_calibration().join().unwrap();

    assert!(!s.firmware.state().calibrating);
    assert!(!s.system.awake());
    assert_eq!(vec![NoticeKind::CalibrationStoppedUnplugged], *lock(&s.notices));
}

#[test]
fn a_sleep_that_ended_the_calibration_is_reported_as_an_interruption() {
    let s = create(None);
    s.service.start_calibration().wait().unwrap();

    s.service.on_suspend();
    s.firmware.state().calibrating = false; // the sleep ended it
    s.service.check_calibration().join().unwrap(); // the first look after waking, whatever triggers it

    assert_eq!(vec![NoticeKind::CalibrationInterrupted], *lock(&s.notices));
}

#[test]
fn a_calibration_that_goes_on_after_a_sleep_is_still_followed() {
    let s = create(None);
    s.service.start_calibration().wait().unwrap();

    s.service.on_suspend();
    s.service.check_calibration().join().unwrap(); // still calibrating after waking
    s.firmware.state().calibrating = false;
    s.service.check_calibration().join().unwrap();

    assert_eq!(vec![NoticeKind::CalibrationFinished], *lock(&s.notices));
}

#[test]
fn a_sleep_without_a_calibration_does_not_mark_the_next_one() {
    let s = create(None);

    s.service.on_suspend();
    s.service.start_calibration().wait().unwrap();
    s.firmware.state().calibrating = false;
    s.service.check_calibration().join().unwrap();

    assert_eq!(vec![NoticeKind::CalibrationFinished], *lock(&s.notices));
}

#[test]
fn the_user_can_stop_a_calibration() {
    let s = create(None);
    s.service.start_calibration().wait().unwrap();

    s.service.stop_calibration().join().unwrap();

    assert!(!s.firmware.state().calibrating);
    assert!(!s.system.awake());
    assert_eq!(None, s.service.calibration());
}

type Stored = Arc<Mutex<Option<CalibrationRecord>>>;

fn restarted(firmware: &Arc<FakeFirmware>, stored: &Stored, system: &Arc<FakeSystemPower>) -> Arc<PowerService> {
    let dispatcher = Arc::new(ImmediateDispatcher {
        device: AcerDevice::new(firmware.transport()),
    });
    let sink = stored.clone();
    let record = lock(stored).clone();
    PowerService::new(
        dispatcher,
        &caps(),
        FakePower::new(),
        system.clone(),
        record,
        Arc::new(move |r| *lock(&sink) = r),
        None,
    )
}

#[test]
fn a_calibration_still_running_after_a_restart_is_picked_up() {
    let firmware = FakeFirmware::with(|s| {
        s.supports_battery = true;
        s.calibrating = true;
    });
    let system = FakeSystemPower::new();
    let stored: Stored = Arc::new(Mutex::new(Some(CalibrationRecord {
        started_utc: DateTime::now(),
        charge_limit_before: false,
        power_scheme: None,
    })));
    let service = restarted(&firmware, &stored, &system);

    service.start(PowerSettings::default()).join().unwrap();

    assert!(system.awake());
    assert!(lock(&stored).as_ref().unwrap().power_scheme.is_some());
    assert!(service.calibration().is_some());
    service.dispose().unwrap();
}

#[test]
fn a_calibration_that_ended_while_opensense_was_stopped_is_cleaned_up() {
    let firmware = FakeFirmware::with(|s| s.supports_battery = true);
    let system = FakeSystemPower::new();
    let stored: Stored = Arc::new(Mutex::new(Some(CalibrationRecord {
        started_utc: DateTime::now(),
        charge_limit_before: true,
        power_scheme: None,
    })));
    let service = restarted(&firmware, &stored, &system);
    let notices = listen(&service);

    service.start(PowerSettings::default()).join().unwrap();

    assert_eq!(None, *lock(&stored));
    assert!(firmware.state().health_mode);
    assert_eq!(vec![NoticeKind::CalibrationInterrupted], *lock(&notices));
    service.dispose().unwrap();
}

#[test]
fn stopping_the_engine_mid_calibration_puts_windows_back_but_keeps_the_record() {
    let firmware = FakeFirmware::with(|s| s.supports_battery = true);
    let system = FakeSystemPower::new();
    let stored: Stored = Arc::new(Mutex::new(None));
    let service = restarted(&firmware, &stored, &system);
    service.start_calibration().wait().unwrap();

    service.dispose().unwrap();

    assert!(!system.awake());
    assert!(lock(&system.values).values().all(|v| *v == 1));
    let record = lock(&stored).clone();
    assert!(record.is_some());
    assert!(record.unwrap().power_scheme.is_none());
}
