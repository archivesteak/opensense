//! What a model's reviewed BIOS does, and what the catalog and the probe make of a model name.

use std::collections::BTreeMap;
use std::sync::Arc;

use opensense_contract::control::{ControlProfile, FanControlMode, PowerLimit};
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, CapabilityOverrides, DeviceCapabilities, EcHidCapabilities, EcHidVersion,
    FanBehavior, FanChannel, FanId, FirmwareState, KeyboardPayloadLayout, OperatingMode, SensorId,
};
use opensense_contract::lighting::LightingBackendKind;
use opensense_core::Error;
use opensense_core::Result;
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol::{self, ACTION_CLASS, MiscSetting};
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_events::FirmwareEvent;
use opensense_core::hardware::firmware_profile::{AcerFirmwareProfile, EcKeyboardControl};
use opensense_core::hardware::firmware_state;
use opensense_core::hardware::hid::ec_hid::{self, EcHidDevice, EcHidStatus};
use opensense_core::hardware::keyboard_protocol;
use opensense_core::hardware::model_profile::AcerModelProfile;
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport};

use crate::fake_hid::{FakeEcHid, FakeHidBus, no_sleep};
use crate::fakes::{FakeFirmware, FakeLoad, FakePower, bytes, int, outputs};

fn record(id: u8, value: u16, flag: u8) -> AcerSmbiosRecord {
    AcerSmbiosRecord {
        flag,
        ..AcerSmbiosRecord::new(id, value)
    }
}

fn profiled(firmware: &Arc<FakeFirmware>, model: &str, bios: Option<&str>) -> AcerDevice {
    AcerDevice {
        firmware_profile: AcerFirmwareProfile::for_model(Some(model), bios, false),
        ..AcerDevice::new(firmware.transport())
    }
}

fn controller(device: AcerDevice, caps: DeviceCapabilities, profile: ControlProfile) -> Arc<FanControlService> {
    FanControlService::new(
        device,
        caps,
        Arc::new(FakeLoad),
        FakePower::new(),
        profile,
        FanControlOptions::default(),
    )
}

// The PH717-71's BIOS answers keyboard settings it has nothing behind: its auto-off function keeps a flag nothing
// reads (and ignores the brightness), overdrive reads 0 unhandled, and its EC's Windows key lock only reaches a PS/2
// keyboard, while the laptop's is a USB one. Issue #8: the brightness light that came from them refused every change.

#[test]
fn its_bios_offers_no_keyboard_setting_it_has_nothing_behind() {
    const MODEL: &str = "Predator PH717-71";
    let firmware = FakeFirmware::with(|s| {
        s.supports_backlight_hotkey = true;
        s.profile = Some(0x1_0100_0000);
    });
    let smbios = AcerSmbios::new(
        Some(2),
        Some(0x44),
        vec![AcerSmbiosRecord::new(0x08, 0), AcerSmbiosRecord::new(0x0A, 2)],
        vec![record(0x84, 8, 2)],
    );
    let generic = probe(&AcerDevice::new(firmware.transport()), Some(&smbios), Some(MODEL), None).unwrap();
    let device = profiled(&firmware, MODEL, Some("V1.10"));

    let caps = probe(&device, Some(&smbios), Some(MODEL), None).unwrap();

    assert!(generic.keyboard.backlight_auto_off() && generic.keyboard.windows_key && generic.keyboard.lcd_overdrive);
    assert_eq!(1, generic.lights.len());
    assert!(caps.lights.is_empty());
    assert!(!caps.keyboard.backlight_auto_off());
    assert!(!caps.keyboard.windows_key);
    assert!(!caps.keyboard.lcd_overdrive);
    assert!(caps.fixed_fan_speeds);
}

// The NL16-71G's APGeAction function 7 is the operating mode, as its own answer says, and its battery-boost flag a
// constant 0. The Aspire A14-51GM is built from the same BIOS: what holds for one holds for the other, without a
// profile.

#[test]
fn modes_go_through_function_7_and_are_not_held_back_on_ac() {
    for model in ["Nitro NL16-71G", "Aspire A14-51GM"] {
        let firmware = FakeFirmware::with(|s| {
            s.sensor_mask = 0x205 << 24;
            s.supports_action_modes = true;
            s.battery_boost = false;
        });
        let device = profiled(&firmware, model, Some("V1.19"));

        let caps = probe(&device, None, Some(model), None).unwrap();

        assert!(caps.fans.is_empty(), "{model}");
        assert_eq!(
            vec![
                OperatingMode::Quiet,
                OperatingMode::Balanced,
                OperatingMode::Performance
            ],
            caps.operating_modes
        );
        assert_eq!(
            Some(OperatingMode::Performance),
            firmware_state::read(&device, &caps).unwrap().operating_mode
        );
        // A CoolBoost write would switch the mode: none, not even with the modes turned off.
        assert!(!caps.cool_boost);
        assert!(
            !CapabilityOverrides {
                operating_modes: Some(false),
                ..Default::default()
            }
            .apply(&caps)
            .cool_boost
        );

        let profile = ControlProfile {
            operating_mode: Some(OperatingMode::Performance),
            ..Default::default()
        };
        let service = controller(device, caps, profile);
        firmware.state().calls.clear();
        service.tick().unwrap();

        assert_eq!(
            vec![("SetFunction".to_owned(), 0x030007)],
            firmware.state().writes(),
            "{model}"
        );
        assert_eq!(PowerLimit::None, service.latest().unwrap().power_limit);
    }
}

// The ANV15-51 and ANV15-52 share the same BIOS package, which holds two boards. ZYP: misc 0x0B modes, fan speeds
// that are duties, keyboard methods and function 7 that are stubs. ZYQ: the EC HID interface's modes and brightness,
// fan speeds that are boosts, a misc 9 that can list GPU modes misc 2 can't set, and cached EC HID power-status bytes
// whose ModeLimit stays stuck at 1 after unplugging and replugging the adapter. Generic detection gave ZYP a dead
// CoolBoost and brightness slider instead of its modes, and treated its duties as boosts (a fan slowed down near the
// limit).

const NITRO_V15_MODELS: [&str; 2] = ["Nitro ANV15-51", "Nitro ANV15-52"];

#[test]
fn zyp_offers_its_modes_runs_its_fans_as_duties_and_drops_the_dead_switches() {
    for model in NITRO_V15_MODELS {
        let firmware = FakeFirmware::with(|s| {
            s.supports_modes = true;
            s.mode_mask = 0x53;
            s.supports_cool_boost = true;
            s.supports_backlight_hotkey = true;
        });
        let smbios = AcerSmbios::new(
            Some(2),
            Some(0x5D),
            vec![AcerSmbiosRecord::new(0x08, 1), AcerSmbiosRecord::new(0x0A, 1)],
            vec![record(0x84, 8, 2)],
        );
        let generic = probe(&AcerDevice::new(firmware.transport()), Some(&smbios), Some(model), None).unwrap();
        let device = profiled(&firmware, model, Some("V1.53"));

        let caps = probe(&device, Some(&smbios), Some(model), None).unwrap();

        assert!(generic.cool_boost, "{model}");
        assert!(!generic.has_operating_modes(), "{model}");
        assert_eq!(1, generic.lights.len(), "{model}");
        assert_eq!(
            vec![
                OperatingMode::Quiet,
                OperatingMode::Balanced,
                OperatingMode::Performance,
                OperatingMode::Eco
            ],
            caps.operating_modes,
            "{model}"
        );
        assert!(!caps.cool_boost, "{model}");
        assert!(caps.lights.is_empty(), "{model}");
        assert!(caps.keyboard.backlight_auto_off(), "{model}");
        assert!(caps.fixed_fan_speeds, "{model}");

        // A Custom duty under the floor would leave the fan nearly stopped, with nothing in the EC to speed it up.
        let profile = ControlProfile {
            mode: FanControlMode::Custom,
            manual: BTreeMap::from([
                (FanId::Cpu, crate::control::fixed(10)),
                (FanId::Gpu, crate::control::fixed(60)),
            ]),
            ..Default::default()
        };
        {
            let mut s = firmware.state();
            s.cpu_temp = Some(50);
            s.gpu_temp = 50;
        }
        controller(device, caps, profile).tick().unwrap();
        assert_eq!(Some(&30), firmware.state().speed.get(&1), "{model}");
        assert_eq!(Some(&60), firmware.state().speed.get(&4), "{model}");
    }
}

#[test]
fn zyq_keeps_its_boosts_and_brightness_and_offers_no_gpu_switch_it_cannot_set() {
    for model in NITRO_V15_MODELS {
        let firmware = FakeFirmware::with(|s| {
            s.supports_cool_boost = true;
            s.supports_backlight_hotkey = true;
            s.gpu_modes = Some(7);
            s.gpu_mode = 0xFF;
        });
        let smbios = AcerSmbios::new(
            Some(2),
            Some(0x5E),
            vec![AcerSmbiosRecord::new(0x08, 1), AcerSmbiosRecord::new(0x0A, 1)],
            vec![record(0x84, 8, 2)],
        );
        let bus = FakeHidBus::new();
        let controller = FakeEcHid::with(|s| s.reports_levels = true);
        bus.put(controller.clone());
        let hid = EcHidDevice::open(bus, no_sleep(), false).unwrap();
        let device = AcerDevice {
            ec_hid: Some(Arc::new(hid)),
            firmware_profile: AcerFirmwareProfile::for_model(Some(model), Some("V1.53"), true),
            ..AcerDevice::new(firmware.transport())
        };

        let caps = probe(&device, Some(&smbios), Some(model), None).unwrap();

        assert!(!caps.fixed_fan_speeds, "{model}");
        assert!(caps.operating_modes.contains(&OperatingMode::Turbo), "{model}");
        assert!(!caps.cool_boost, "{model}");
        assert!(!caps.gpu_mode_switch, "{model}");
        assert_eq!(1, caps.lights.len(), "{model}");
        assert_eq!(
            LightingBackendKind::EcKeyboardBrightness,
            caps.lights[0].backend,
            "{model}"
        );
        assert!(caps.battery_boost_flag, "{model}");
        assert!(!caps.ec_hid.as_ref().unwrap().battery_boost, "{model}");

        // The controller reports 25 % as 50 %: switching auto-off must not raise the brightness with it.
        assert!(device.set_backlight_timeout(&caps.keyboard, 25, 0).unwrap(), "{model}");
        assert_eq!(
            Some((25, 0)),
            device.get_backlight_timeout(&caps.keyboard).unwrap(),
            "{model}"
        );
        controller.state().backlight = (100, 0); // the Fn keys
        assert_eq!(
            Some((100, 0)),
            device.get_backlight_timeout(&caps.keyboard).unwrap(),
            "{model}"
        );
    }
}

/// Issue #35: on the ANV15-51 and ANV15-52's ZYQ board, EC HID status queries 2, 3 and 6 return cached bytes without
/// refreshing them, and unplugging then replugging the barrel adapter leaves ModeLimit latched at 1 (and all three
/// stale if the I2C-HID device slept on battery) while WMI `GetGamingSysInfo(0x02)` still reads live battery boost.
#[test]
fn zyq_recovers_performance_and_turbo_after_unplugging_and_replugging_the_adapter() {
    for model in NITRO_V15_MODELS {
        let firmware = FakeFirmware::with(|s| s.battery_boost = true);
        let bus = FakeHidBus::new();
        let ec = FakeEcHid::with(|s| {
            s.version = EcHidVersion::new(0, 6);
            s.status.insert(EcHidStatus::Adapter, 1);
            s.status.insert(EcHidStatus::ModeLimit, 0);
            s.status.insert(EcHidStatus::BatteryBoost, 1);
            s.status.insert(EcHidStatus::UsbCAdapter, 0);
        });
        bus.put(ec.clone());
        let hid = EcHidDevice::open(bus, no_sleep(), false).unwrap();
        let device = AcerDevice {
            ec_hid: Some(Arc::new(hid)),
            firmware_profile: AcerFirmwareProfile::for_model(Some(model), Some("V1.53"), true),
            ..AcerDevice::new(firmware.transport())
        };
        let caps = probe(&device, None, Some(model), None).unwrap();
        let power = FakePower::new();
        let service = FanControlService::new(
            device,
            caps,
            Arc::new(FakeLoad),
            power.clone(),
            ControlProfile {
                operating_mode: Some(OperatingMode::Turbo),
                ..Default::default()
            },
            FanControlOptions::default(),
        );

        // Boot on barrel AC: Turbo runs.
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::None, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Turbo), latest.operating_mode, "{model}");

        // Unplug: EC clears battery boost, sets Adapter=0 and latches ModeLimit=1.
        power.set_on_ac(false);
        firmware.state().battery_boost = false;
        {
            let mut s = ec.state();
            s.status.insert(EcHidStatus::Adapter, 0);
            s.status.insert(EcHidStatus::BatteryBoost, 0);
            s.status.insert(EcHidStatus::ModeLimit, 1);
        }
        service.on_power_source_changed();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::Battery, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Balanced), latest.operating_mode, "{model}");

        // Replug barrel adapter (I2C-HID awake): Adapter and BatteryBoost return, but ModeLimit stays stuck at 1.
        power.set_on_ac(true);
        firmware.state().battery_boost = true;
        {
            let mut s = ec.state();
            s.status.insert(EcHidStatus::Adapter, 1);
            s.status.insert(EcHidStatus::BatteryBoost, 1);
            s.status.insert(EcHidStatus::ModeLimit, 1);
        }
        service.on_power_source_changed();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::None, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Turbo), latest.operating_mode, "{model}");

        // Unplug and replug while I2C-HID slept on battery: Adapter=0, BatteryBoost=0, ModeLimit=1 stay stale, while
        // live WMI battery boost returns true.
        power.set_on_ac(false);
        firmware.state().battery_boost = false;
        {
            let mut s = ec.state();
            s.status.insert(EcHidStatus::Adapter, 0);
            s.status.insert(EcHidStatus::BatteryBoost, 0);
            s.status.insert(EcHidStatus::ModeLimit, 1);
        }
        service.on_power_source_changed();
        service.tick().unwrap();
        assert_eq!(PowerLimit::Battery, service.latest().unwrap().power_limit, "{model}");

        power.set_on_ac(true);
        firmware.state().battery_boost = true;
        service.on_power_source_changed();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::None, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Turbo), latest.operating_mode, "{model}");

        // Real low battery on barrel AC still holds the modes back through live WMI, and recovers on event 9.
        firmware.state().battery_boost = false;
        service.on_battery_boost_event();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::LowBattery, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Balanced), latest.operating_mode, "{model}");

        firmware.state().battery_boost = true;
        service.on_battery_boost_event();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::None, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Turbo), latest.operating_mode, "{model}");

        // A genuinely weak USB-C adapter still limits modes until a strong USB-C or barrel adapter is connected.
        {
            let mut s = ec.state();
            s.status.insert(EcHidStatus::Adapter, 4);
            s.status.insert(EcHidStatus::UsbCAdapter, 0);
        }
        service.on_power_source_changed();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::Adapter, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Balanced), latest.operating_mode, "{model}");

        ec.state().status.insert(EcHidStatus::UsbCAdapter, 1);
        service.on_power_source_changed();
        service.tick().unwrap();
        let latest = service.latest().unwrap();
        assert_eq!(PowerLimit::None, latest.power_limit, "{model}");
        assert_eq!(Some(OperatingMode::Turbo), latest.operating_mode, "{model}");
    }
}

#[test]
fn absolute_profiles_write_only_the_requested_mode() {
    for model in [
        "Nitro ANV16-41",
        "Nitro ANV16-42",
        "Nitro ANV16-71",
        "Nitro ANV16S-71",
        "Nitro ANV16-A31",
        "Nitro ANV16S-41",
    ] {
        let firmware = FakeFirmware::with(|s| s.supports_modes = true);
        let device = profiled(&firmware, model, None);
        assert!(device.set_operating_mode(OperatingMode::Performance).unwrap());
        let writes = firmware.state().writes();
        assert_eq!(1, writes.len(), "{model}");
        assert_eq!(
            acer_protocol::misc_set_input(MiscSetting::OperatingMode, OperatingMode::Performance as u8),
            writes[0].1
        );
    }
}

#[test]
fn a_failed_relative_reset_does_not_apply_a_relative_target() {
    let firmware = FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.reject_everything = true;
    });
    assert!(
        !AcerDevice::new(firmware.transport())
            .set_operating_mode(OperatingMode::Turbo)
            .unwrap()
    );
    let writes = firmware.state().writes();
    assert_eq!(1, writes.len());
    assert_eq!(
        acer_protocol::misc_set_input(MiscSetting::OperatingMode, OperatingMode::Balanced as u8),
        writes[0].1
    );
}

#[test]
fn unsupported_wmi_modes_do_not_write_but_hid_synchronization_writes_once() {
    let firmware = FakeFirmware::with(|s| s.supports_modes = true);
    let device = profiled(&firmware, "ANV16-I31", Some("V1.08"));
    assert_eq!(None, device.get_operating_mode().unwrap());
    assert!(!device.set_operating_mode(OperatingMode::Turbo).unwrap());
    assert!(firmware.state().calls.is_empty());
    device.synchronize_hid_operating_mode(OperatingMode::Turbo).unwrap();
    assert_eq!(1, firmware.state().writes().len());
}

#[test]
fn broken_s61_boost_readback_is_not_adopted_but_valid_writes_remain() {
    let firmware = FakeFirmware::with(|s| {
        s.speed.insert(1, 70);
        s.speed.insert(4, 30);
    });
    let device = profiled(&firmware, "Nitro ANV16S-61", Some("V1.14"));
    assert_eq!(None, device.get_fan_boost(&FanChannel::CPU).unwrap());
    assert_eq!(None, device.get_fan_boost(&FanChannel::GPU).unwrap());
    assert!(firmware.state().calls.is_empty());
    assert!(device.set_fan_speed(&FanChannel::GPU, 40).unwrap());
    assert_eq!(
        vec![acer_protocol::fan_speed_input(&FanChannel::GPU, 40)],
        inputs(&firmware.state().writes())
    );
}

fn inputs(calls: &[(String, u64)]) -> Vec<u64> {
    calls.iter().map(|c| c.1).collect()
}

#[test]
fn missing_custom_boost_does_not_turn_a_default_percentage_into_adopted_state() {
    let state = FirmwareState {
        fan_behaviors: BTreeMap::from([(FanId::Cpu, Some(FanBehavior::Custom))]),
        fan_boosts: BTreeMap::from([(FanId::Cpu, None)]),
        ..Default::default()
    };
    let configured = ControlProfile {
        mode: FanControlMode::Auto,
        ..Default::default()
    };
    assert_eq!(FanControlMode::Auto, state.to_profile(&configured).mode);
}

#[test]
fn initial_mode_comes_from_the_active_hid_interface() {
    let bus = FakeHidBus::new();
    bus.put(FakeEcHid::with(|s| s.mode = 0));
    let hid = EcHidDevice::open(bus, no_sleep(), false).unwrap();
    let firmware = FakeFirmware::with(|s| s.supports_modes = true);
    let device = AcerDevice {
        ec_hid: Some(Arc::new(hid)),
        firmware_profile: AcerFirmwareProfile::for_model(Some("ANV16-I31"), Some("1.08"), false),
        ..AcerDevice::new(firmware.transport())
    };
    let modes = ec_hid::modes(5);
    let capabilities = DeviceCapabilities {
        operating_modes: modes.clone(),
        ec_hid: Some(EcHidCapabilities {
            version: EcHidVersion::new(0, 7),
            modes,
            ..Default::default()
        }),
        ..DeviceCapabilities::none()
    };
    assert_eq!(
        Some(OperatingMode::Turbo),
        firmware_state::read(&device, &capabilities).unwrap().operating_mode
    );
    assert!(!firmware.state().calls.iter().any(|c| c.0 == "GetGamingMiscSetting"));
}

/// Answers every named call with the same outputs.
struct OutputsTransport(WmiOutputs);

impl WmiTransport for OutputsTransport {
    fn is_class_available(&self, _class: &str) -> Result<bool> {
        Ok(true)
    }

    fn invoke(&self, _class: &str, _method: &str, _input: u64) -> Result<u64> {
        Err(Error::other("Not supported."))
    }

    fn invoke_array(&self, _class: &str, _method: &str, _input: Option<&[u8]>) -> Result<WmiArrayResult> {
        Err(Error::other("Not supported."))
    }

    fn invoke_named(&self, _class: &str, _method: &str, _inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        Ok(self.0.clone())
    }

    fn read_strings(&self, _class: &str, _property: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

fn answering(outputs: WmiOutputs) -> AcerDevice {
    AcerDevice::new(Arc::new(OutputsTransport(outputs)))
}

#[test]
fn zone_arrays_decode_the_mask_after_accounting_for_the_status_field() {
    for separate_status in [true, false] {
        let mut record = [0u8; 16];
        record[if separate_status { 4 } else { 5 }] = 0b1001;
        let answer = if separate_status {
            outputs(&[("gmReturn", int(0)), ("gmOutput", bytes(&record))])
        } else {
            outputs(&[("gmOutput", bytes(&record))])
        };
        assert_eq!(
            Some(vec![true, false, false, true]),
            answering(answer).get_zones_enabled(4).unwrap()
        );
    }
}

#[test]
fn failed_or_short_zone_reads_remain_unknown() {
    let failed = answering(outputs(&[("gmReturn", int(1)), ("gmOutput", bytes(&[0; 16]))]));
    let short_record = answering(outputs(&[("gmReturn", int(0)), ("gmOutput", bytes(&[0; 4]))]));
    assert_eq!(None, failed.get_zones_enabled(4).unwrap());
    assert_eq!(None, short_record.get_zones_enabled(4).unwrap());
}

#[test]
fn ac_source_four_is_preserved_without_turning_it_into_adapter_one() {
    let change = FirmwareEvent::decode(Some(&[8, 4, 0])).unwrap();
    assert_eq!(4, change.value);
    assert_eq!("AcAdapter 080400", change.to_string());
}

#[test]
fn full_dmi_names_match_their_owned_model_defaults() {
    for (model, code, modes) in [
        ("Nitro AN515-57-R86A", "AN515-57", false),
        ("Acer Nitro AN515-58", "AN515-58", true),
        ("Nitro AN517-43-R6SH", "AN517-43", true),
        ("Nitro AN515-51s", "AN515-51S", false),
    ] {
        let profile = AcerModelProfile::for_model(Some(model));

        assert_eq!(Some(code), profile.model_code.as_deref());
        assert_eq!(Some(modes), profile.operating_modes, "{model}");
        assert_eq!(Some(true), profile.cpu_fan());
        assert_eq!(Some(true), profile.gpu_fan());
        assert_eq!(Some(false), profile.system_fan());
        assert_eq!(Some(KeyboardPayloadLayout::NitroSense), profile.keyboard_layout);
        assert_eq!(vec![1.0, 1.0, 1.0], profile.keyboard_color_scale);
    }
}

#[test]
fn unreviewed_or_partial_model_names_do_not_inherit_defaults() {
    for model in [
        None,
        Some(""),
        Some("Nitro AN515-580"),
        Some("XAN515-58"),
        Some("Nitro AN515-58X"),
        Some("Nitro AN515-51"),
        Some("Unreviewed ANV16-41"),
    ] {
        let profile = AcerModelProfile::for_model(model);

        assert_eq!(None, profile.model_code, "{model:?}");
        assert_eq!(None, profile.operating_modes);
        assert_eq!(None, profile.cpu_fan());
        assert_eq!(None, profile.keyboard_layout);
    }
}

#[test]
fn feature_only_older_models_keep_missing_fan_and_setting_metadata_unknown() {
    let profile = AcerModelProfile::for_model(Some("AN515-52"));

    assert_eq!(Some(false), profile.operating_modes);
    assert_eq!(None, profile.cpu_fan());
    assert_eq!(None, profile.gpu_fan());
    assert_eq!(None, profile.system_fan());
    assert_eq!(None, profile.windows_key_lock);
    assert_eq!(None, profile.lcd_overdrive);
    assert_eq!(Some(KeyboardPayloadLayout::NitroSense), profile.keyboard_layout);
}

#[test]
fn per_unit_keyboard_properties_are_not_fabricated_from_generic_settings() {
    for model in ["AN515-58", "AN517-55"] {
        let profile = AcerModelProfile::for_model(Some(model));

        assert_eq!(None, profile.rgb_keyboard, "{model}");
        assert_eq!(None, profile.keyboard_zones);
        assert_eq!(None, profile.keyboard_timeout_hotkey);
        assert_eq!(Some(true), profile.windows_key_lock);
        assert_eq!(Some(true), profile.lcd_overdrive);
    }
}

#[test]
fn measured_legacy_timeout_candidate_and_two_gpu_fan_model_are_preserved() {
    assert_eq!(
        Some(0x84),
        AcerModelProfile::for_model(Some("AN515-57")).keyboard_timeout_hotkey
    );
    assert_eq!(
        None,
        AcerModelProfile::for_model(Some("AN515-55")).keyboard_timeout_hotkey
    );
    assert_eq!(None, AcerModelProfile::for_model(Some("AN515-57")).rgb_keyboard);
    assert_eq!(None, AcerModelProfile::for_model(Some("AN515-57")).keyboard_zones);
    let dual_gpu = AcerModelProfile::for_model(Some("Predator PTX17-71"));
    assert_eq!(Some(1), dual_gpu.cpu_fan_count);
    assert_eq!(Some(2), dual_gpu.gpu_fan_count);
    assert_eq!(Some(0), dual_gpu.system_fan_count);
    assert_eq!(None, dual_gpu.keyboard_layout);
}

/// Locale-sensitive matching (such as Turkish culture's dotless `i`) broke case-insensitive matching; Rust's has no
/// culture, which this keeps checked.
#[test]
fn matching_is_independent_of_current_culture() {
    assert_eq!(
        Some("AN515-51S"),
        AcerModelProfile::for_model(Some("nitro anv16-41; an515-51s"))
            .model_code
            .as_deref()
    );
}

fn smbios(records: Vec<AcerSmbiosRecord>, functions: Vec<AcerSmbiosRecord>) -> AcerSmbios {
    AcerSmbios::new(None, None, records, functions)
}

#[test]
fn built_in_defaults_preserve_legacy_mode_choices_without_installer_data() {
    for (model, modes) in [("AN515-57", false), ("AN515-58", true), ("AN517-43", true)] {
        let firmware = FakeFirmware::with(|s| {
            s.supports_modes = true;
            s.supports_cool_boost = true;
        });
        let smbios = smbios(vec![AcerSmbiosRecord::new(0x0F, 1)], Vec::new());
        let caps = probe(&AcerDevice::new(firmware.transport()), Some(&smbios), Some(model), None).unwrap();

        assert_eq!(modes, caps.has_operating_modes(), "{model}");
        assert_eq!(!modes, caps.cool_boost);
        assert!(!caps.firmware_operating_modes.is_empty());
        assert!(firmware.state().writes().is_empty());
    }
}

#[test]
fn catalog_does_not_invent_modes_when_the_firmware_does_not_answer() {
    let firmware = FakeFirmware::new();
    let caps = probe(&AcerDevice::new(firmware.transport()), None, Some("AN515-58"), None).unwrap();

    assert!(caps.operating_modes.is_empty());
    assert!(caps.firmware_operating_modes.is_empty());
}

#[test]
fn unknown_model_uses_smbios_mode_support_instead_of_a_successful_coolboost_stub() {
    let firmware = FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.supports_cool_boost = true;
    });
    let smbios = smbios(vec![AcerSmbiosRecord::new(0x0F, 1)], Vec::new());
    let caps = probe(
        &AcerDevice::new(firmware.transport()),
        Some(&smbios),
        Some("New model"),
        None,
    )
    .unwrap();

    assert!(!caps.operating_modes.is_empty());
    assert!(!caps.cool_boost);
}

/// Answers the backlight timeout function `function` (value 0x1E64: 100 %, 30 s), and anything else as the fake does.
struct TimeoutFirmware {
    base: Arc<FakeFirmware>,
    function: u8,
}

impl TimeoutFirmware {
    fn new(function: u8) -> Arc<TimeoutFirmware> {
        Arc::new(TimeoutFirmware {
            base: FakeFirmware::new(),
            function,
        })
    }

    fn query(&self) -> u64 {
        0x80001 | (self.function as u64) << 8
    }

    fn device(self: &Arc<Self>) -> AcerDevice {
        AcerDevice::new(self.clone())
    }
}

impl WmiTransport for TimeoutFirmware {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        self.base.is_class_available(class)
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        let result = self.base.invoke(class, method, input);
        if class == ACTION_CLASS && method == "GetFunction" && input == self.query() {
            return Ok(0x1E64_0000_0000);
        }
        result
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        self.base.invoke_array(class, method, input)
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        self.base.invoke_named(class, method, inputs)
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        self.base.read_strings(class, property)
    }
}

#[test]
fn timeout_uses_the_units_advertised_function_and_verifies_it() {
    for function in [0x81, 0x8A, 0x9F] {
        let firmware = TimeoutFirmware::new(function);
        let smbios = smbios(Vec::new(), vec![AcerSmbiosRecord::new(function, 8)]);
        let caps = probe(&firmware.device(), Some(&smbios), Some("New model"), None).unwrap();

        assert_eq!(Some(function), caps.keyboard.backlight_hotkey);
        assert!(caps.keyboard.backlight_auto_off());
        assert!(
            caps.lights
                .iter()
                .any(|l| l.backend == LightingBackendKind::EcKeyboardBrightness)
        );
        assert!(
            firmware
                .base
                .state()
                .calls
                .contains(&("GetFunction".to_owned(), firmware.query()))
        );
        assert!(firmware.base.state().writes().is_empty());
    }
}

#[test]
fn hotkey_selection_ignores_other_functions_and_preserves_table_order() {
    let functions = [(0x80, 8), (0x81, 8), (0x84, 8), (0x8A, 8), (0x8B, 4), (0xA0, 8)];
    let smbios = smbios(
        Vec::new(),
        functions
            .iter()
            .map(|&(id, value)| AcerSmbiosRecord::new(id, value))
            .collect(),
    );

    assert_eq!(Some(0x8A), smbios.backlight_hotkey());
    assert_eq!(
        None,
        self::smbios(Vec::new(), vec![AcerSmbiosRecord::new(0x84, 4)]).backlight_hotkey()
    );
}

#[test]
fn advertised_timeout_that_does_not_answer_is_not_exposed() {
    let firmware = FakeFirmware::new();
    let smbios = smbios(Vec::new(), vec![AcerSmbiosRecord::new(0x8A, 8)]);
    let caps = probe(
        &AcerDevice::new(firmware.transport()),
        Some(&smbios),
        Some("AN515-57"),
        None,
    )
    .unwrap();

    assert_eq!(None, caps.keyboard.backlight_hotkey);
    assert!(!caps.keyboard.backlight_auto_off());
}

#[test]
fn measured_timeout_fallback_works_without_smbios_but_does_not_override_it() {
    let firmware = TimeoutFirmware::new(0x84);
    let unlisted = probe(&firmware.device(), None, Some("AN515-57"), None).unwrap();
    assert_eq!(Some(0x84), unlisted.keyboard.backlight_hotkey);
    let smbios = smbios(Vec::new(), vec![AcerSmbiosRecord::new(0x8A, 8)]);
    let listed = probe(&firmware.device(), Some(&smbios), Some("AN515-57"), None).unwrap();
    assert_eq!(None, listed.keyboard.backlight_hotkey);
}

#[test]
fn keyboard_lock_and_overdrive_follow_live_replies_even_without_model_flags() {
    for model in ["AN515-52", "New model"] {
        let firmware = FakeFirmware::with(|s| s.profile = Some(0x0000_0001_0103_FF00));
        let caps = probe(&AcerDevice::new(firmware.transport()), None, Some(model), None).unwrap();

        assert!(caps.keyboard.windows_key, "{model}");
        assert!(caps.keyboard.lcd_overdrive);
        firmware.state().profile = Some(0x00FF_0000_FFFF_FF00);
        let unsupported = probe(&AcerDevice::new(firmware.transport()), None, Some(model), None).unwrap();
        assert!(!unsupported.keyboard.windows_key);
        assert!(!unsupported.keyboard.lcd_overdrive);
    }
}

#[test]
fn valid_sensor_bitmap_wins_over_model_fan_counts() {
    let firmware = FakeFirmware::new();
    let caps = probe(
        &AcerDevice::new(firmware.transport()),
        None,
        Some("Predator PTX17-71"),
        None,
    )
    .unwrap();

    assert!(!caps.fans.contains(&FanChannel::GPU2));
    let gpu2 = acer_protocol::sensor_read_input(SensorId::Gpu2FanSpeed);
    assert!(
        !firmware
            .state()
            .calls
            .iter()
            .any(|c| c.0 == "GetGamingSysInfo" && c.1 == gpu2)
    );
}

#[test]
fn known_fan_counts_remain_available_when_sensor_discovery_fails() {
    let firmware = FakeFirmware::with(|s| s.fault = Some(Error::wmi("Sensor discovery unavailable")));
    let caps = probe(
        &AcerDevice::new(firmware.transport()),
        None,
        Some("Predator PTX17-71"),
        None,
    )
    .unwrap();

    assert_eq!(vec![FanChannel::CPU, FanChannel::GPU, FanChannel::GPU2], caps.fans);
    assert!(caps.sensors.contains(&SensorId::GpuTemperature));
}

#[test]
fn an_an515_45_offers_only_the_effects_its_controller_has() {
    // Its EC has no handler for Meteor or Twinkling: the keyboard would go dark.
    let firmware = FakeFirmware::new();
    let rgb = smbios(vec![AcerSmbiosRecord::new(0x0A, 2)], Vec::new());
    let device = AcerDevice::new(firmware.transport());

    let an515_45 = probe(&device, Some(&rgb), Some("Nitro AN515-45"), None).unwrap();
    assert_eq!(
        keyboard_protocol::FIVE_ZONED_EFFECTS.to_vec(),
        an515_45.keyboard.effects
    );
    let an515_57 = probe(&device, Some(&rgb), Some("Nitro AN515-57"), None).unwrap();
    assert_eq!(keyboard_protocol::ZONED_EFFECTS.to_vec(), an515_57.keyboard.effects);
}

// Reviewed 2025/2026 Predators (PHN16-73 V1.28, PHN16-I71 V1.02).

#[test]
fn phn16_i71_and_phn16_73_profiles_match_their_reviewed_bios() {
    for (model, bios) in [("Predator PHN16-I71", "V1.02"), ("Predator PHN16-73", "V1.28")] {
        let profile = AcerFirmwareProfile::for_model(Some(model), Some(bios), true);
        assert!(!profile.requires_balanced_mode_reset, "{model}");
        assert!(profile.ec_hid_power_status_live, "{model}");
        assert_eq!(EcKeyboardControl::BrightnessOnly, profile.keyboard_control, "{model}");
        assert_eq!(Some(false), profile.keyboard_zone_switches, "{model}");
        assert_eq!(128, profile.bios_password_max_length, "{model}");
        assert_eq!(
            16,
            AcerFirmwareProfile::for_model(Some(model), Some("V1.99"), true).bios_password_max_length,
            "{model}"
        );

        let firmware = FakeFirmware::with(|s| {
            s.supports_modes = true;
            s.mode_mask = 0x73;
            s.supports_action_modes = true;
            s.battery_boost = true;
        });
        let bus = FakeHidBus::new();
        let ec = FakeEcHid::with(|s| {
            s.version = EcHidVersion::new(0, 6);
            s.status.insert(EcHidStatus::OverclockProfiles, 5);
        });
        bus.put(ec.clone());
        let hid = EcHidDevice::open(bus, no_sleep(), false).unwrap();
        let device = AcerDevice {
            ec_hid: Some(Arc::new(hid)),
            firmware_profile: profile,
            ..AcerDevice::new(firmware.transport())
        };
        let smbios = smbios(vec![AcerSmbiosRecord::new(0x0A, 2)], Vec::new());
        let caps = probe(&device, Some(&smbios), Some(model), None).unwrap();

        assert_eq!(
            vec![
                OperatingMode::Eco,
                OperatingMode::Quiet,
                OperatingMode::Balanced,
                OperatingMode::Performance,
                OperatingMode::Turbo,
            ],
            caps.operating_modes,
            "{model}"
        );
        assert!(!caps.cool_boost, "{model}");
        assert_eq!(1, caps.lights.len(), "{model}");
        assert_eq!(
            LightingBackendKind::EcKeyboardBrightness,
            caps.lights[0].backend,
            "{model}"
        );

        // Both SMM handlers store the mode directly (and update the Mode LED) without relative stepping, so syncing
        // after EC HID SetMode writes misc 0x0B once without resetting through Balanced first.
        firmware.state().calls.clear();
        device.synchronize_hid_operating_mode(OperatingMode::Turbo).unwrap();
        assert_eq!(
            vec![(
                "SetGamingMiscSetting".to_owned(),
                acer_protocol::misc_set_input(MiscSetting::OperatingMode, OperatingMode::Turbo as u8)
            )],
            firmware.state().writes(),
            "{model}"
        );
    }
}

// Reviewed PH18-71 (BIOS V1.16; V1.18 is a Windows-Update-only Secure Boot update, issue #11).

#[test]
fn ph18_71_profile_and_probe_match_reviewed_bios() {
    const MODEL: &str = "Predator PH18-71";
    for bios in ["V1.16", "V1.18"] {
        let profile = AcerFirmwareProfile::for_model(Some(MODEL), Some(bios), false);
        assert_eq!(Some("PH18-71"), profile.model_code.as_deref());
        assert_eq!(Some(false), profile.wmi_cool_boost_supported);
        assert_eq!(Some(true), profile.wmi_operating_modes_supported);
        assert!(!profile.requires_balanced_mode_reset);
        assert!(profile.fan_boost_readback_reliable);
        assert!(profile.fixed_fan_speeds);
        assert_eq!(30, profile.minimum_fixed_fan_speed);
        assert!(!profile.supports_fn_lock_probe);
        assert_eq!(EcKeyboardControl::Default, profile.keyboard_control);
        assert_eq!(Some(true), profile.keyboard_zone_switches);
        assert_eq!(Some(false), profile.wmi_windows_key_supported);
        assert_eq!(None, profile.wmi_lcd_overdrive_supported);
        assert_eq!(None, profile.wmi_backlight_timeout_supported);
        assert_eq!(16, profile.bios_password_max_length);
    }

    let firmware = FakeFirmware::with(|s| {
        s.supports_modes = true;
        s.mode_mask = 0x73;
        // Function 7 sub-function 2 answers status 0 / value 0 (a dead stub in SMM).
        s.supports_cool_boost = true;
        s.supports_backlight_hotkey = true;
        s.profile = Some(0x1_0000_0100_0000);
        s.gpu_modes = Some(7);
        s.gpu_mode = 2;
    });
    let per_key_smbios = AcerSmbios::new(
        Some(2),
        Some(0x59),
        vec![
            AcerSmbiosRecord::new(0x08, 0),
            AcerSmbiosRecord::new(0x0A, 2),
            AcerSmbiosRecord::new(0x0D, 1),
            AcerSmbiosRecord::new(0x0F, 1),
            AcerSmbiosRecord::new(0x17, 1),
        ],
        vec![record(0x84, 8, 2)],
    );
    let device = profiled(&firmware, MODEL, Some("V1.18"));
    let caps = probe(&device, Some(&per_key_smbios), Some(MODEL), None).unwrap();

    assert_eq!(
        vec![
            OperatingMode::Quiet,
            OperatingMode::Balanced,
            OperatingMode::Performance,
            OperatingMode::Turbo,
            OperatingMode::Eco,
        ],
        caps.operating_modes
    );
    assert!(!caps.cool_boost);
    assert!(
        !CapabilityOverrides {
            operating_modes: Some(false),
            ..Default::default()
        }
        .apply(&caps)
        .cool_boost
    );
    assert!(caps.fixed_fan_speeds);
    assert_eq!(30, caps.minimum_fixed_fan_speed);
    assert!(caps.gpu_mode_switch && caps.gpu_mode_automatic);
    assert!(!caps.keyboard.rgb_backlight);
    assert!(!caps.keyboard.windows_key);
    assert!(caps.keyboard.lcd_overdrive);
    assert!(caps.keyboard.backlight_auto_off());

    // Direct mode write: switching to Turbo does not reset through Balanced first.
    firmware.state().calls.clear();
    assert!(device.set_operating_mode(OperatingMode::Turbo).unwrap());
    assert_eq!(
        vec![(
            "SetGamingMiscSetting".to_owned(),
            acer_protocol::misc_set_input(MiscSetting::OperatingMode, OperatingMode::Turbo as u8)
        )],
        firmware.state().writes()
    );

    // Fixed fan speeds with a 30 % floor: a 10 % manual target goes out as 30 %, speed before behaviour.
    {
        let mut s = firmware.state();
        s.cpu_temp = Some(50);
        s.gpu_temp = 50;
        s.calls.clear();
    }
    let fan_profile = ControlProfile {
        mode: FanControlMode::Custom,
        manual: BTreeMap::from([
            (FanId::Cpu, crate::control::fixed(10)),
            (FanId::Gpu, crate::control::fixed(10)),
        ]),
        ..Default::default()
    };
    controller(device.clone(), caps.clone(), fan_profile).tick().unwrap();
    let writes = firmware.state().writes();
    let speed_pos = writes.iter().position(|(m, _)| m == "SetGamingFanSpeed").unwrap();
    let behavior_pos = writes.iter().position(|(m, _)| m == "SetGamingFanBehavior").unwrap();
    assert!(speed_pos < behavior_pos, "expected speeds before behaviour: {writes:?}");
    assert_eq!(Some(&30), firmware.state().speed.get(&1));
    assert_eq!(Some(&30), firmware.state().speed.get(&4));

    // A 4-zone EC RGB SKU (SMBIOS 0x08 = 4) keeps EC RGB and zone switches (EC 0x0F4C).
    let four_zone_smbios = AcerSmbios::new(
        Some(2),
        Some(0x59),
        vec![AcerSmbiosRecord::new(0x08, 4), AcerSmbiosRecord::new(0x0A, 2)],
        vec![record(0x84, 8, 2)],
    );
    let four_zone = probe(&device, Some(&four_zone_smbios), Some(MODEL), None).unwrap();
    assert!(four_zone.keyboard.rgb_backlight);
    assert_eq!(4, four_zone.keyboard.zones);
    assert!(four_zone.keyboard.zone_switches);
}
