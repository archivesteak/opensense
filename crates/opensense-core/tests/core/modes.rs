//! C#'s OperatingModeTests and ModePolicyTests: which modes are offered, how they are written, and what the power supply
//! and the Mode key do to them (the policy, the control loop, and the key end to end over JSON-RPC).

use std::sync::Arc;
use std::time::Duration;

use opensense_contract::control::mode_policy;
use opensense_contract::control::{
    ControlNotice, ControlProfile, FanControlMode, FanLock, ModeKeyAction, ModeKeyPress, ModeRules, NoticeKind,
    PowerLimit,
};
use opensense_contract::hardware::OperatingMode::{self, *};
use opensense_contract::hardware::{CapabilityOverrides, DeviceCapabilities, EcHidVersion, FanBehavior};
use opensense_contract::ipc::ServiceEvent;
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acpi::AcpiTable;
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::hid::bus::{HidBus, HidDeviceInfo};
use opensense_core::hardware::hid::ec_hid::EcHidStatus;
use opensense_core::hardware::hid::hotkey_input::{self, HidHotkeyWatcher};

use crate::control::collect_notices;
use crate::fake_hid::{FakeEcHid, FakeHidBus, FakeHidInput, SharedHid};
use crate::fakes::{FakeFirmware, FakeLoad, FakePower, lock};
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::{Harness, events, wait_for};

const LISTED: [OperatingMode; 4] = [Quiet, Balanced, Performance, Turbo];

fn probed(firmware: &Arc<FakeFirmware>) -> DeviceCapabilities {
    probe(&AcerDevice::new(firmware.transport()), None, None, None).unwrap()
}

fn modes_and_cool_boost() -> Arc<FakeFirmware> {
    FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.supports_cool_boost = true;
    })
}

fn modes() -> Arc<FakeFirmware> {
    FakeFirmware::with(|s| s.supports_modes = true)
}

fn overrides(operating_modes: bool) -> CapabilityOverrides {
    CapabilityOverrides {
        operating_modes: Some(operating_modes),
        ..Default::default()
    }
}

// ---- OperatingModeTests: firmware that lists operating modes but also has CoolBoost (the AN515-57 generation) uses
// CoolBoost, as NitroSense does, even when NitroSense is not installed; the user can switch between them either way.

#[test]
fn coolboost_firmware_keeps_listed_modes_off_without_nitrosense() {
    let caps = probed(&modes_and_cool_boost());

    assert!(!caps.has_operating_modes());
    assert_eq!(LISTED.to_vec(), caps.firmware_operating_modes);
    assert!(caps.cool_boost);
    assert!(caps.firmware_cool_boost);
}

#[test]
fn firmware_without_coolboost_offers_its_modes() {
    let caps = probed(&modes());

    assert_eq!(LISTED.to_vec(), caps.operating_modes);
    assert!(!caps.cool_boost);
}

/// The AN515-58's BIOS lists Turbo where only one board's code acts on it (issue: Turbo runs like Quiet or Balanced).
/// The tables (`fixtures/acpi/*.asl`) are written in the shapes of three BIOSes' mode code.
#[test]
fn a_listed_mode_the_acpi_code_does_not_act_on_everywhere_is_not_offered() {
    for (table, turbo) in [
        ("turbo-one-board", false),
        ("turbo-refused", false),
        ("turbo-every-board", true),
    ] {
        let path = format!("{}/tests/fixtures/acpi/{table}.aml", env!("CARGO_MANIFEST_DIR"));
        let aml = std::fs::read(path).unwrap();
        let firmware = modes();

        let tables = [AcpiTable::new("SSDT", aml)];
        let caps = probe(&AcerDevice::new(firmware.transport()), None, None, Some(&tables)).unwrap();

        let expected = if turbo { &LISTED[..] } else { &LISTED[..3] };
        assert_eq!(expected, caps.operating_modes, "{table}");
        let cleared = DeviceCapabilities {
            operating_modes: Vec::new(),
            ..caps.clone()
        };
        assert_eq!(caps.operating_modes, overrides(true).apply(&cleared).operating_modes);
    }
}

#[test]
fn modes_can_be_turned_on_and_off_and_coolboost_follows() {
    let detected = probed(&modes_and_cool_boost());

    let on = overrides(true).apply(&detected);
    assert_eq!(LISTED.to_vec(), on.operating_modes);
    assert!(!on.cool_boost);

    let off = overrides(false).apply(&on);
    assert!(!off.has_operating_modes());
    assert!(off.cool_boost);

    // Forcing modes off on firmware that offers them by default (and has no CoolBoost).
    let forced_off = overrides(false).apply(&probed(&modes()));
    assert!(!forced_off.has_operating_modes());
    assert!(!forced_off.cool_boost);
}

#[test]
fn turning_modes_off_returns_the_firmware_to_its_default_mode() {
    let firmware = modes_and_cool_boost();
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    device.set_operating_mode(Turbo).unwrap(); // chosen while the modes were on

    let profile = ControlProfile {
        operating_mode: Some(Turbo),
        ..Default::default()
    };
    let service = FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        FakePower::new(),
        profile,
        FanControlOptions::default(),
    );
    service.tick().unwrap();

    assert_eq!(Balanced, firmware.state().mode);
    assert_eq!(None, service.latest().unwrap().fan_lock); // no Quiet-style fan lock either
}

fn misc(mode: OperatingMode) -> (String, u64) {
    ("SetGamingMiscSetting".to_owned(), 0x0B | ((mode as u64) << 8))
}

#[test]
fn a_mode_is_set_from_balanced() {
    for mode in [Quiet, Performance, Turbo] {
        // The BIOS steps its power table from the one in force (Quiet one down, Performance one up, Turbo two up), so
        // mode after mode would drift; from Balanced, each lands where it should.
        let firmware = modes();
        let device = AcerDevice::new(firmware.transport());

        assert!(device.set_operating_mode(mode).unwrap());

        assert_eq!(vec![misc(Balanced), misc(mode)], firmware.state().writes());
        assert_eq!(mode, firmware.state().mode);
    }
}

#[test]
fn balanced_is_set_alone() {
    let firmware = modes();

    assert!(
        AcerDevice::new(firmware.transport())
            .set_operating_mode(Balanced)
            .unwrap()
    );

    assert_eq!(vec![misc(Balanced)], firmware.state().writes());
}

// ---- OperatingModePolicyTests

const PREDATOR: [OperatingMode; 5] = [Eco, Quiet, Balanced, Performance, Turbo];
const NITRO: [OperatingMode; 3] = [Quiet, Balanced, Performance];
const GAMING: ModeRules = ModeRules::Gaming;

fn profile(ac: Option<OperatingMode>, battery: Option<OperatingMode>) -> ControlProfile {
    ControlProfile {
        operating_mode: ac,
        battery_operating_mode: battery,
        ..Default::default()
    }
}

fn next(
    profile: &ControlProfile,
    current: OperatingMode,
    supported: &[OperatingMode],
    limit: PowerLimit,
) -> Option<OperatingMode> {
    mode_policy::next_for_key(profile, Some(current), supported, limit, GAMING)
}

#[test]
fn the_power_supply_limits_the_modes() {
    assert_eq!(PowerLimit::None, mode_policy::limit(true, Some(true), None));
    assert_eq!(PowerLimit::None, mode_policy::limit(true, None, None));
    assert_eq!(PowerLimit::LowBattery, mode_policy::limit(true, Some(false), None));
    assert_eq!(PowerLimit::Battery, mode_policy::limit(false, Some(false), None));

    assert_eq!(
        PREDATOR.to_vec(),
        mode_policy::allowed(&PREDATOR, PowerLimit::None, GAMING)
    );
    assert_eq!(
        vec![Eco, Quiet, Balanced],
        mode_policy::allowed(&PREDATOR, PowerLimit::Battery, GAMING)
    );
    assert_eq!(
        vec![Quiet, Balanced],
        mode_policy::allowed(&PREDATOR, PowerLimit::LowBattery, GAMING)
    );
}

#[test]
fn the_target_is_the_mode_chosen_for_the_supply_or_balanced() {
    for (ac, battery, limit, expected) in [
        (Turbo, None, PowerLimit::None, Turbo),
        (Turbo, None, PowerLimit::Battery, Balanced), // performance modes need the adapter
        (Quiet, None, PowerLimit::Battery, Quiet),    // as NitroSense: Quiet stays
        (Turbo, Some(Eco), PowerLimit::Battery, Eco), // the battery mode, where one is chosen
        (Turbo, Some(Eco), PowerLimit::None, Turbo),
        (Performance, None, PowerLimit::LowBattery, Balanced),
        (Quiet, None, PowerLimit::LowBattery, Quiet),
        (Eco, None, PowerLimit::LowBattery, Balanced),
    ] {
        let target = mode_policy::target(&profile(Some(ac), battery), &PREDATOR, limit, GAMING);
        assert_eq!(Some(expected), target, "{ac:?} {battery:?} {limit:?}");
    }
}

#[test]
fn without_a_chosen_mode_the_firmware_is_left_alone() {
    assert_eq!(
        None,
        mode_policy::target(&ControlProfile::default(), &PREDATOR, PowerLimit::Battery, GAMING)
    );
}

#[test]
fn on_ac_the_key_cycles_like_acers() {
    // Eco is outside the cycle: back to its start.
    for (current, expected) in [
        (Balanced, Performance),
        (Performance, Turbo),
        (Turbo, Quiet),
        (Quiet, Balanced),
        (Eco, Balanced),
    ] {
        assert_eq!(
            Some(expected),
            next(&ControlProfile::default(), current, &PREDATOR, PowerLimit::None),
            "{current:?}"
        );
    }
}

#[test]
fn the_cycle_skips_modes_the_laptop_lacks() {
    assert_eq!(
        Some(Quiet),
        next(&ControlProfile::default(), Performance, &NITRO, PowerLimit::None)
    );
}

#[test]
fn on_battery_the_key_goes_between_balanced_and_eco() {
    for (current, expected) in [(Balanced, Eco), (Eco, Balanced), (Quiet, Balanced)] {
        assert_eq!(
            Some(expected),
            next(&ControlProfile::default(), current, &PREDATOR, PowerLimit::Battery),
            "{current:?}"
        );
    }
}

#[test]
fn on_battery_without_eco_the_key_goes_between_balanced_and_quiet() {
    assert_eq!(
        Some(Quiet),
        next(&ControlProfile::default(), Balanced, &NITRO, PowerLimit::Battery)
    );
    assert_eq!(
        Some(Balanced),
        next(&ControlProfile::default(), Quiet, &NITRO, PowerLimit::Battery)
    );
}

#[test]
fn with_the_battery_low_the_key_goes_between_balanced_and_quiet() {
    assert_eq!(
        Some(Quiet),
        next(&ControlProfile::default(), Balanced, &PREDATOR, PowerLimit::LowBattery)
    );
    assert_eq!(
        Some(Balanced),
        next(&ControlProfile::default(), Quiet, &PREDATOR, PowerLimit::LowBattery)
    );
}

#[test]
fn turbo_toggle_goes_to_turbo_and_back_to_the_mode_before() {
    let profile = ControlProfile {
        mode_key: ModeKeyAction::TurboToggle,
        operating_mode: Some(Quiet),
        ..Default::default()
    };

    assert_eq!(Some(Turbo), next(&profile, Quiet, &PREDATOR, PowerLimit::None));
    let in_turbo = mode_policy::with_key_choice(&profile, Some(Quiet), Turbo, PowerLimit::None);
    assert_eq!(Some(Turbo), in_turbo.operating_mode);
    assert_eq!(Some(Quiet), in_turbo.turbo_return_mode);

    assert_eq!(Some(Quiet), next(&in_turbo, Turbo, &PREDATOR, PowerLimit::None));
    let without_return = ControlProfile {
        turbo_return_mode: None,
        ..in_turbo
    };
    assert_eq!(
        Some(Balanced),
        next(&without_return, Turbo, &PREDATOR, PowerLimit::None)
    );
}

#[test]
fn turbo_toggle_is_blocked_without_the_adapter_or_a_charged_battery() {
    for limit in [PowerLimit::Battery, PowerLimit::LowBattery] {
        let profile = ControlProfile {
            mode_key: ModeKeyAction::TurboToggle,
            ..Default::default()
        };

        assert!(mode_policy::turbo_blocked(&profile, limit));
        assert_eq!(None, next(&profile, Balanced, &PREDATOR, limit));
    }
}

#[test]
fn the_key_changes_the_battery_mode_on_battery_and_the_ac_mode_otherwise() {
    let profile = profile(Some(Turbo), None);

    let on_battery = mode_policy::with_key_choice(&profile, Some(Balanced), Eco, PowerLimit::Battery);
    assert_eq!(Some(Eco), on_battery.battery_operating_mode);
    assert_eq!(Some(Turbo), on_battery.operating_mode);

    let on_ac = mode_policy::with_key_choice(&profile, Some(Turbo), Quiet, PowerLimit::None);
    assert_eq!(Some(Quiet), on_ac.operating_mode);
    assert_eq!(None, on_ac.battery_operating_mode);
}

// ---- PowerLimitControlTests

struct Loop {
    service: Arc<FanControlService>,
    firmware: Arc<FakeFirmware>,
    power: Arc<FakePower>,
    notices: Arc<std::sync::Mutex<Vec<ControlNotice>>>,
}

fn create(profile: ControlProfile, mode_mask: u64) -> Loop {
    let firmware = FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.mode_mask = mode_mask;
    });
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let power = FakePower::new();
    let service = FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        power.clone(),
        profile,
        FanControlOptions::default(),
    );
    service.set_interval(Duration::ZERO);
    let notices = collect_notices(&service);
    Loop {
        service,
        firmware,
        power,
        notices,
    }
}

#[test]
fn a_low_battery_on_ac_holds_performance_modes_back_until_it_charges() {
    let l = create(profile(Some(Turbo), None), 0x33);
    l.service.tick().unwrap();
    assert_eq!(Turbo, l.firmware.state().mode); // the flag is on: a real one, whose 0 counts from now on

    l.firmware.state().battery_boost = false;
    l.service.on_battery_boost_event();
    l.service.tick().unwrap();
    assert_eq!(Balanced, l.firmware.state().mode);
    assert_eq!(PowerLimit::LowBattery, l.service.latest().unwrap().power_limit);

    // The firmware says the battery can help again (its event 9, whose own byte reads 0 on the AN515-57).
    l.firmware.state().battery_boost = true;
    l.service.on_battery_boost_event();
    l.service.tick().unwrap();
    assert_eq!(Turbo, l.firmware.state().mode);
    assert_eq!(PowerLimit::None, l.service.latest().unwrap().power_limit);
}

#[test]
fn after_a_restart_a_flag_seen_on_before_counts_at_once() {
    let firmware = FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.battery_boost = false;
    });
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let options = FanControlOptions {
        battery_boost_seen: true,
        ..Default::default()
    };
    let service = FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        FakePower::new(),
        profile(Some(Turbo), None),
        options,
    );

    service.tick().unwrap();

    assert_eq!(Balanced, firmware.state().mode);
    assert_eq!(PowerLimit::LowBattery, service.latest().unwrap().power_limit);
}

#[test]
fn on_battery_the_battery_mode_runs_and_unplugging_says_so() {
    let l = create(profile(Some(Turbo), Some(Quiet)), 0x33);
    l.service.tick().unwrap();
    assert_eq!(Turbo, l.firmware.state().mode);

    l.power.set_on_ac(false);
    l.service.tick().unwrap();

    assert_eq!(Quiet, l.firmware.state().mode);
    let notices = lock(&l.notices);
    let by_power: Vec<_> = notices
        .iter()
        .filter(|n| n.kind == NoticeKind::OperatingModeChangedByPower)
        .collect();
    assert_eq!(1, by_power.len());
    assert_eq!(Some(Quiet), by_power[0].operating_mode);
    assert_eq!(Some(PowerLimit::Battery), by_power[0].power_limit);
}

#[test]
fn a_change_the_user_makes_is_not_reported_as_one_by_the_power_supply() {
    let l = create(profile(Some(Turbo), None), 0x33);
    l.service.tick().unwrap();

    l.service.update(profile(Some(Quiet), None));
    l.service.tick().unwrap();

    assert!(
        !lock(&l.notices)
            .iter()
            .any(|n| n.kind == NoticeKind::OperatingModeChangedByPower)
    );
}

#[test]
fn eco_keeps_the_fans_on_auto_as_acers_software_does() {
    let l = create(
        ControlProfile {
            operating_mode: Some(Eco),
            mode: FanControlMode::Max,
            ..Default::default()
        },
        0x73,
    );

    l.service.tick().unwrap();

    assert_eq!(Eco, l.firmware.state().mode);
    assert_eq!(Some(&FanBehavior::Auto), l.firmware.state().behavior.get(&0));
    assert_eq!(Some(FanLock::EcoMode), l.service.latest().unwrap().fan_lock);
}

#[test]
fn the_key_press_is_worked_out_on_the_control_thread_from_the_mode_in_force() {
    let l = create(profile(Some(Balanced), None), 0x33);
    l.service.tick().unwrap();

    let on_ac = l.service.press_mode_key((*l.service.profile()).clone());
    l.service.tick().unwrap();
    let press = |current, next, limit| ModeKeyPress {
        current: Some(current),
        next: Some(next),
        limit,
    };
    assert_eq!(Ok(press(Balanced, Performance, PowerLimit::None)), on_ac.wait());

    l.power.set_on_ac(false);
    l.service.tick().unwrap();
    let on_battery = l.service.press_mode_key((*l.service.profile()).clone());
    l.service.tick().unwrap();
    // No Eco on this laptop.
    assert_eq!(Ok(press(Balanced, Quiet, PowerLimit::Battery)), on_battery.wait());
}

// ---- ModeKeyIpcTests: the Mode key end to end: firmware event, engine, settings, notice, capability, over the real
// JSON-RPC stack.

#[test]
fn the_mode_key_switches_the_mode_says_so_and_shows_it_has_a_key() {
    let h = Harness::start(SimulatedMachine::new(SimulatedModel::Predator2024));
    let service = h.service();
    let before = service.get_snapshot().unwrap();
    assert!(!before.capabilities.mode_key);
    let (_subscription, received) = events(service);
    service
        .set_profile(&ControlProfile {
            operating_mode: Some(Balanced),
            ..before.settings.profile.clone()
        })
        .unwrap();
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Balanced) => Some(()),
        _ => None,
    })
    .expect("balanced");

    h.machine.events.raise(&[7, 4, 0, 0]);

    let mut switched = None;
    let mut rebuilt = None;
    wait_for(&received, |e| {
        match e {
            ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => {
                switched = Some(n.clone())
            }
            ServiceEvent::Rebuilt(s) => rebuilt = Some(s.clone()),
            _ => {}
        }
        (switched.is_some() && rebuilt.is_some()).then_some(())
    })
    .expect("switched and rebuilt");
    assert_eq!(Some(Performance), switched.unwrap().operating_mode);
    assert!(rebuilt.unwrap().capabilities.mode_key);
    let after = service.get_snapshot().unwrap();
    assert_eq!(Some(Performance), after.settings.profile.operating_mode);
    assert!(after.capabilities.mode_key);
    let state = std::fs::read_to_string(h.dir.join("state.json")).unwrap();
    assert!(state.contains("\"ModeKeySeen\": true"), "{state}");
}

// ---- HidModeKeyTests: Acer's 0x0088/0x0001 OEM HID hotkey collection (Predator PHN16-I71 1025:1825, PHN16-73
// 1025:174B; issue #31).

#[test]
fn hid_hotkey_matcher_and_decoder_recognize_acer_mode_key_presses_only() {
    assert!(hotkey_input::matches(&FakeHidInput::for_phn16_i71().info()));
    assert!(hotkey_input::matches(&FakeHidInput::for_phn16_73().info()));
    assert!(!hotkey_input::matches(&FakeEcHid::descriptor()));
    assert!(!hotkey_input::matches(&HidDeviceInfo::new(
        r"\\?\hid#vid_1025&pid_1825&col01",
        0x1025,
        0x1825,
        0x0100,
        0x0001,
        0x0006,
        9,
        0,
        0,
    )));
    assert!(!hotkey_input::matches(&HidDeviceInfo::new(
        r"\\?\hid#short",
        0x1025,
        0x1825,
        0x0100,
        hotkey_input::USAGE_PAGE,
        hotkey_input::USAGE,
        2,
        0,
        0,
    )));

    // Press on any report id counts; release (0x7F), short reports, and other OEM hotkeys do not.
    assert!(hotkey_input::is_mode_key_press(&[0x04, 0x85, 0xFF]));
    assert!(hotkey_input::is_mode_key_press(&[0x00, 0x85, 0xFF]));
    assert!(!hotkey_input::is_mode_key_press(&[0x04, 0x85, 0x7F]));
    assert!(!hotkey_input::is_mode_key_press(&[0x04, 0x81, 0xFF])); // PredatorSense key
    assert!(!hotkey_input::is_mode_key_press(&[0x04, 0x7C, 0xFF])); // Backlight brightness up
    assert!(!hotkey_input::is_mode_key_press(&[0x04, 0x85]));
    assert!(!hotkey_input::is_mode_key_press(&[]));
}

#[test]
fn hid_hotkey_watcher_tracks_hotplug_and_reopens_after_disconnect() {
    let bus = FakeHidBus::new();
    let reports: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::default();
    let seen = reports.clone();
    let watcher = HidHotkeyWatcher::start(
        bus.clone(),
        Arc::new(move |_device, report| {
            lock(&seen).push(report.to_vec());
        }),
    );
    assert!(watcher.watched().is_empty());

    // Hotplug arrival.
    let hotkey = FakeHidInput::for_phn16_i71();
    bus.put(hotkey.clone());
    watcher.sync(&bus.enumerate());
    assert_eq!(1, watcher.watched().len());
    assert_eq!(1, hotkey.open_count());

    hotkey.push(&[0x04, 0x85, 0xFF]);
    assert!(wait_for_condition(|| !lock(&reports).is_empty()));
    assert_eq!(vec![vec![0x04, 0x85, 0xFF]], *lock(&reports));

    // Disconnect (e.g. I2C-HID sleep reset): reader exits, sync re-opens cleanly.
    hotkey.disconnect();
    assert!(wait_for_condition(|| watcher.watched().is_empty()));
    watcher.sync(&bus.enumerate());
    assert_eq!(1, watcher.watched().len());
    assert_eq!(2, hotkey.open_count());

    hotkey.push(&[0x04, 0x85, 0xFF]);
    assert!(wait_for_condition(|| lock(&reports).len() == 2));

    // Removal closes the reader cleanly.
    bus.remove(&hotkey.info().path);
    watcher.sync(&bus.enumerate());
    assert!(watcher.watched().is_empty());
    watcher.stop();
}

fn wait_for_condition(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

#[test]
fn the_hid_mode_key_switches_modes_on_phn16_i71_and_survives_resume() {
    let mut machine = SimulatedMachine::new(SimulatedModel::Predator2024);
    machine.model_name = Some("Predator PHN16-I71".to_owned());
    let ec = FakeEcHid::with(|s| {
        s.version = EcHidVersion::new(0, 6);
        s.status.insert(EcHidStatus::OverclockProfiles, 5);
    });
    let hotkey = FakeHidInput::for_phn16_i71();
    machine.hid.put(ec.clone());
    machine.hid.put(hotkey.clone());
    let h = Harness::start(machine);
    let service = h.service();

    let before = service.get_snapshot().unwrap();
    assert!(!before.capabilities.mode_key);
    assert_eq!(1, hotkey.open_count());

    let (_subscription, received) = events(service);
    service
        .set_profile(&ControlProfile {
            operating_mode: Some(Balanced),
            ..before.settings.profile.clone()
        })
        .unwrap();
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Balanced) => Some(()),
        _ => None,
    })
    .expect("balanced");

    // Non-mode OEM keys and a Mode-key release are logged but must not switch modes.
    hotkey.push(&[0x04, 0x81, 0xFF]);
    hotkey.push(&[0x04, 0x85, 0x7F]);
    // Physical Mode button press on PHN16-I71 (1025:1825, 0x0088/0x0001).
    hotkey.push(&[0x04, 0x85, 0xFF]);

    let mut switched = None;
    let mut rebuilt = None;
    wait_for(&received, |e| {
        match e {
            ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => {
                switched = Some(n.clone());
            }
            ServiceEvent::Rebuilt(s) => rebuilt = Some(s.clone()),
            _ => {}
        }
        (switched.is_some() && rebuilt.is_some()).then_some(())
    })
    .expect("switched to performance and rebuilt");
    assert_eq!(Some(Performance), switched.unwrap().operating_mode);
    assert!(rebuilt.unwrap().capabilities.mode_key);
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Performance) => Some(()),
        _ => None,
    })
    .expect("performance telemetry");
    assert_eq!(1, ec.state().mode);

    // Diagnostics report the watched HID hotkey interface and recent reports.
    let diagnostics = service.get_diagnostics().unwrap();
    assert!(diagnostics.contains("HID hotkey inputs:"), "{diagnostics}");
    assert!(diagnostics.contains("1025:1825"), "{diagnostics}");
    assert!(diagnostics.contains("1025:1825 0485FF (ModeKey)"), "{diagnostics}");

    // A duplicate WMI event 7 arriving right after the HID press is ignored rather than double-stepping.
    h.machine.events.raise(&[7, 4, 0, 0]);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        Some(Performance),
        service.get_snapshot().unwrap().settings.profile.operating_mode
    );

    // Another HID press (same source) advances Performance -> Turbo along EC HID order.
    hotkey.push(&[0x04, 0x85, 0xFF]);
    let to_turbo = wait_for(&received, |e| match e {
        ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => Some(n.operating_mode),
        _ => None,
    });
    assert_eq!(Some(Some(Turbo)), to_turbo);
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Turbo) => Some(()),
        _ => None,
    })
    .expect("turbo telemetry");
    assert_eq!(0, ec.state().mode);

    // After an I2C-HID reset across sleep, resume re-opens the handle and the next Mode press advances Turbo -> Eco.
    hotkey.disconnect();
    assert!(wait_for_condition(|| {
        service.get_diagnostics().unwrap().contains("HID hotkey inputs: none")
    }));
    h.engine.notify_resume();
    assert!(wait_for_condition(|| hotkey.open_count() >= 2));

    hotkey.push(&[0x04, 0x85, 0xFF]);
    let to_eco = wait_for(&received, |e| match e {
        ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => Some(n.operating_mode),
        _ => None,
    });
    assert_eq!(Some(Some(Eco)), to_eco);
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Eco) => Some(()),
        _ => None,
    })
    .expect("eco telemetry");
    assert_eq!(4, ec.state().mode);

    let state = std::fs::read_to_string(h.dir.join("state.json")).unwrap();
    assert!(state.contains("\"ModeKeySeen\": true"), "{state}");
}

#[test]
fn hotplugged_hid_hotkey_interface_attaches_without_rebuilding_lights() {
    let mut machine = SimulatedMachine::new(SimulatedModel::Predator2024);
    machine.model_name = Some("Predator PHN16-I71".to_owned());
    let h = Harness::start(machine);
    let service = h.service();
    let before = service.get_snapshot().unwrap();
    let (_subscription, received) = events(service);
    service
        .set_profile(&ControlProfile {
            operating_mode: Some(Balanced),
            ..before.settings.profile.clone()
        })
        .unwrap();
    wait_for(&received, |e| match e {
        ServiceEvent::TelemetryUpdated(t) if t.operating_mode == Some(Balanced) => Some(()),
        _ => None,
    })
    .expect("balanced");

    // Hotplugging a 0x0088/0x0001 hotkey interface attaches the watcher after the 2 s settle delay.
    let hotkey = FakeHidInput::for_phn16_73();
    h.machine.hid.arrive(hotkey.clone());
    assert!(wait_for_condition(|| hotkey.open_count() == 1));
    assert!(service.get_diagnostics().unwrap().contains("1025:174B"));

    hotkey.push(&[0x04, 0x85, 0xFF]);
    let switched = wait_for(&received, |e| match e {
        ServiceEvent::NoticeRaised(n) if n.kind == NoticeKind::OperatingModeSwitchedByKey => Some(n.operating_mode),
        _ => None,
    });
    assert_eq!(Some(Some(Performance)), switched);
}
