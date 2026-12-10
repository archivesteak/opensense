//! C#'s KeyboardTests (protocol, SMBIOS, service) and FnLockTests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::control::{ControlNotice, KeyboardSettings, KeyboardState, NoticeKind};
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, KeyboardCapabilities, KeyboardEffect, KeyboardPayloadLayout, RgbColor,
};
use opensense_core::Result;
use opensense_core::control::dispatcher::ImmediateDispatcher;
use opensense_core::control::keyboard::KeyboardService;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol::{GAMING_CLASS, MiscSetting};
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_profile::AcerFirmwareProfile;
use opensense_core::hardware::keyboard_protocol::{self as kp, KeyboardDirection};
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport};
use opensense_core::time::TimeProvider;

use crate::fakes::{FakeFirmware, lock};
use crate::simulated::{SimulatedModel, SimulatedTransport};
use crate::support::FakeTime;

const WAIT: Duration = Duration::from_secs(2);

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn payload(
    effect: KeyboardEffect,
    speed: i32,
    brightness: i32,
    direction: KeyboardDirection,
    color: RgbColor,
) -> [u8; 16] {
    kp::backlight_payload(
        effect,
        speed,
        brightness,
        direction,
        color,
        KeyboardPayloadLayout::NitroSense,
    )
}

// ---- KeyboardProtocolTests

#[test]
fn static_payload_matches_acer_service_layout() {
    let payload = payload(
        KeyboardEffect::Static,
        7,
        75,
        KeyboardDirection::Left,
        RgbColor::new(1, 2, 3),
    );
    // Static ignores speed, direction and colour; the record repeats with byte 9 forced to 1.
    assert_eq!([0, 0, 75, 0, 0, 0, 0, 0, 0, 1, 75, 0, 0, 0, 0, 0], payload);
}

#[test]
fn wave_payload_carries_flag_and_direction_but_no_colour() {
    let payload = payload(
        KeyboardEffect::Wave,
        4,
        100,
        KeyboardDirection::Left,
        RgbColor::new(0x10, 0x20, 0x30),
    );
    assert_eq!([3, 4, 100, 0x08, 2, 0, 0, 0, 3, 1, 100, 0x08, 2, 0, 0, 0], payload);
}

#[test]
fn neon_has_no_colour_and_speed_is_clamped() {
    let payload = payload(
        KeyboardEffect::Neon,
        42,
        50,
        KeyboardDirection::Right,
        RgbColor::new(9, 9, 9),
    );
    assert_eq!([2, 9, 50, 0, 0, 0, 0, 0], payload[..8]);
}

#[test]
fn meteor_and_twinkling_use_predatorsense_layout() {
    for effect in [KeyboardEffect::Meteor, KeyboardEffect::Twinkling] {
        // Speed and colour but no direction; bytes 8-15 are 03 01 and zeros, as PredatorSense sends them.
        let payload = payload(effect, 5, 100, KeyboardDirection::Left, RgbColor::new(0x00, 0xA0, 0xFF));
        assert_eq!(
            [
                effect as u8,
                5,
                100,
                0,
                0,
                0x00,
                0xA0,
                0xFF,
                0x03,
                0x01,
                0,
                0,
                0,
                0,
                0,
                0
            ],
            payload
        );
    }
}

#[test]
fn predatorsense_layout_matches_its_keyboard_controller() {
    // AcerECKeyboardController: effect, speed, brightness, 0, direction, R, G, B, 03 01, zeros; static without a
    // direction.
    let predator = KeyboardPayloadLayout::PredatorSense;
    assert_eq!(
        [3, 4, 100, 0, 2, 0, 0, 0, 0x03, 0x01, 0, 0, 0, 0, 0, 0],
        kp::backlight_payload(
            KeyboardEffect::Wave,
            4,
            100,
            KeyboardDirection::Left,
            RgbColor::new(0x10, 0x20, 0x30),
            predator
        )
    );
    assert_eq!(
        [1, 5, 75, 0, 1, 0xFF, 0x00, 0x40, 0x03, 0x01, 0, 0, 0, 0, 0, 0],
        kp::backlight_payload(
            KeyboardEffect::Breathing,
            5,
            75,
            KeyboardDirection::Right,
            RgbColor::new(0xFF, 0x00, 0x40),
            predator
        )
    );
    assert_eq!(
        [0, 0, 50, 0, 0, 0, 0, 0, 0x03, 0x01, 0, 0, 0, 0, 0, 0],
        kp::backlight_payload(
            KeyboardEffect::Static,
            3,
            50,
            KeyboardDirection::Left,
            RgbColor::new(1, 2, 3),
            predator
        )
    );
}

#[test]
fn effects_go_out_as_the_models_own_software_sends_them() {
    for (model, expected) in [
        (Some("Nitro AN515-57"), KeyboardPayloadLayout::NitroSense),
        (Some("Nitro AN515-45"), KeyboardPayloadLayout::NitroSense),
        (Some("Predator PHN16-73"), KeyboardPayloadLayout::PredatorSense),
        (Some("Nitro AN16-41"), KeyboardPayloadLayout::PredatorSense),
        (None, KeyboardPayloadLayout::NitroSense),
    ] {
        assert_eq!(expected, kp::payload_layout(model), "{model:?}");
    }
}

#[test]
fn zone_encodings() {
    assert_eq!(0x30201004, kp::zone_color_input(3, RgbColor::new(0x10, 0x20, 0x30)));
    assert_eq!(
        0x08 | (1 << 40) | (1 << 43),
        kp::zone_enable_input(&[true, false, false, true])
    );

    // PredatorSense's array forms: the integer's bytes, then zeros (not NitroSense's repeat, which lands on light bars).
    let input = kp::zone_enable_input(&[true, false, false, true]);
    assert_eq!(unhex("080000000009000000000000"), kp::zone_enable_array(input, 12));
    assert_eq!(
        unhex("08000000000900000000000000000000"),
        kp::zone_enable_array(input, 16)
    );
}

#[test]
fn backlight_timeout_and_profile_encodings() {
    assert_eq!(0x88401, kp::backlight_timeout_query(0x84));
    assert_eq!(
        0x1E_64_00_00_00_00 | 0x88402,
        kp::backlight_timeout_input(0x84, 100, 30)
    );
    assert_eq!(0x0100_0002, kp::windows_key_input(true));
    assert_eq!(0x0001_0000_0000_0010, kp::lcd_overdrive_input(true));

    const AN515_PROFILE: u64 = 0xFFFF000103FF00; // real AN515-57 answer
    assert_eq!(Some(true), kp::windows_key_value(AN515_PROFILE));
    assert!(!kp::lcd_overdrive_value(AN515_PROFILE));
    assert!(!kp::lcd_overdrive_supported(AN515_PROFILE)); // 0xFF: its panel has none
    assert!(kp::lcd_overdrive_supported(0x0001_0000_0103_FF00));
}

#[test]
fn backlight_timeout_brightness_goes_out_as_a_level_the_firmware_keeps() {
    for (percent, level) in [(100, 100), (90, 100), (62, 50), (63, 75), (10, 0)] {
        assert_eq!(
            level,
            (kp::backlight_timeout_input(0x84, percent, 30) >> 32) & 0xFF,
            "{percent}"
        );
    }
}

#[test]
fn zone_read_back_encodings() {
    assert_eq!(0x1, kp::zone_color_query(1));
    assert_eq!(0x8, kp::zone_color_query(4));
    assert_eq!(RgbColor::new(0xFF, 0x2D, 0x55), kp::zone_color_value(0x552DFF00)); // AN515-57
    assert_eq!(vec![true, true, true, true], kp::zone_enable_value(0xF00_0000_0000, 4)); // AN515-57
    assert_eq!(
        vec![true, false, false, true],
        kp::zone_enable_value(kp::zone_enable_input(&[true, false, false, true]), 4)
    );
    assert_eq!(vec![true, false], kp::zone_enable_value(0x100_0000_0000, 2));
}

// ---- SmbiosTests

/// Acer structures captured from an AN515-57 (BIOS V1.17), plus the end-of-table marker.
fn an515_tables() -> Vec<u8> {
    unhex(concat!(
        "AA561A0001080000EF000F000E1003020108410204004202200043024000440208004502100048020100490202006102080062020100",
        "630202006402040081020400830202008402080087020002880200048A020010",
        "0000",
        "AC391C00025301FF0002030003FF0004FF00050F0006FF0007FF00080400090200",
        "0A02000B02000CFF000D00000E01000F010010FF0011FF00",
        "0000",
        "7F040000",
        "0000"
    ))
}

#[test]
fn parses_gaming_interface_version_and_hotkeys() {
    let smbios = AcerSmbios::parse(&an515_tables());

    assert_eq!(Some(2), smbios.gaming_major);
    assert_eq!(Some(0x53), smbios.gaming_minor);
    assert!((smbios.gaming_version().unwrap() - 2.83).abs() < 0.005);
    assert_eq!(8, smbios.led_array_length());
    assert!(!smbios.has_ec_light_bars());
    assert_eq!(17, smbios.gaming_records.len());
    assert!(smbios.gaming_records.contains(&AcerSmbiosRecord::new(0x05, 0x0F)));
    assert!(smbios.has_hotkey_function(0x84));
}

#[test]
fn hotkey_records_count_whatever_their_flag() {
    // The BIOS turns every hotkey record's flag to 1 while its setup's Fn keys are media keys (the AN515-45's
    // default); nothing in the firmware reads the flag, and the backlight auto-off is still there.
    let mut media_keys = an515_tables();
    let length = media_keys[1] as usize;
    let mut i = 14;
    while i + 4 <= length {
        media_keys[i + 1] = 1;
        i += 4;
    }

    let smbios = AcerSmbios::parse(&media_keys);

    assert!(smbios.hotkey_functions.contains(&AcerSmbiosRecord {
        flag: 1,
        ..AcerSmbiosRecord::new(0x84, 8)
    }));
    assert_eq!(Some(0x84), smbios.backlight_hotkey());
}

#[test]
fn interface_version_picks_the_led_array_length() {
    for (major, minor, length) in [
        (2, 0x55, 8),
        (2, 0x56, 12),
        (2, 0x5A, 12),
        (2, 0x5B, 16),
        (3, 0x00, 16),
        (1, 0x63, 8),
    ] {
        assert_eq!(
            length,
            AcerSmbios::new(Some(major), Some(minor), Vec::new(), Vec::new()).led_array_length()
        );
    }
}

#[test]
fn record_0x17_of_1_means_light_bars_on_the_embedded_controller() {
    let with = |value| {
        AcerSmbios::new(
            Some(2),
            Some(0x5B),
            vec![AcerSmbiosRecord::new(0x17, value)],
            Vec::new(),
        )
    };
    assert!(with(1).has_ec_light_bars());
    assert!(!with(2).has_ec_light_bars()); // USB light bars
}

// ---- KeyboardServiceTests

fn create(time: Option<Arc<dyn TimeProvider>>) -> (Arc<KeyboardService>, Arc<SimulatedTransport>) {
    let laptop = SimulatedTransport::new(SimulatedModel::Nitro2021, 1, None);
    let device = AcerDevice::new(laptop.clone());
    let caps = KeyboardCapabilities {
        rgb_backlight: true,
        zones: 4,
        backlight_hotkey: Some(0x84),
        windows_key: true,
        lcd_overdrive: true,
        ..Default::default()
    };
    (
        KeyboardService::new(Arc::new(ImmediateDispatcher { device }), caps, None, time),
        laptop,
    )
}

fn read(service: &Arc<KeyboardService>) -> KeyboardState {
    service.read_state().wait_timeout(WAIT).expect("read").unwrap()
}

fn apply(service: &Arc<KeyboardService>, settings: KeyboardSettings) {
    service.apply(settings).wait_timeout(WAIT).expect("applied").unwrap();
}

#[test]
fn after_a_sleep_the_settings_go_out_again_once_acers_agent_has_restored_its_own() {
    let time = FakeTime::new();
    let (service, laptop) = create(Some(time.provider()));
    apply(
        &service,
        KeyboardSettings {
            windows_key: Some(false),
            lcd_overdrive: Some(true),
            ..Default::default()
        },
    );

    let resumed = service.on_resume();
    let acers_agent = AcerDevice::new(laptop.clone());
    acers_agent.set_windows_key_enabled(true).unwrap();
    acers_agent.set_lcd_overdrive(false).unwrap();
    time.advance(Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(20));
    assert!(!resumed.is_completed()); // not while the agent may still overwrite them

    time.advance(Duration::from_secs(1));
    resumed.wait_timeout(WAIT).expect("resumed").unwrap();
    let state = read(&service);
    assert_eq!(Some(false), state.windows_key);
    assert_eq!(Some(true), state.lcd_overdrive);
}

#[test]
fn settings_round_trip_through_firmware_state() {
    let (service, _) = create(None);

    apply(
        &service,
        KeyboardSettings {
            windows_key: Some(false),
            lcd_overdrive: Some(true),
            backlight_auto_off: Some(false),
            ..Default::default()
        },
    );
    let state = read(&service);

    assert_eq!(Some(false), state.windows_key);
    assert_eq!(Some(true), state.lcd_overdrive);
    assert_eq!(Some(false), state.backlight_auto_off);
}

#[test]
fn null_settings_leave_firmware_untouched() {
    let (service, laptop) = create(None);
    let before = read(&service);

    apply(&service, KeyboardSettings::default());

    assert_eq!(before, read(&service));
    assert_eq!(KeyboardEffect::Static as u8, laptop.backlight()[0]);
}

// ---- FnLockTests

/// Misc setting 0x0F (Fn lock) as a test sets it; anything else as the fake firmware answers it.
struct FnLockFirmware {
    other: Arc<FakeFirmware>,
    state: Mutex<FnLockState>,
}

struct FnLockState {
    value: u8,
    getter_status: u8,
    reject_writes: bool,
    reads: usize,
    writes: Vec<u64>,
}

impl FnLockFirmware {
    fn new(setup: impl FnOnce(&mut FnLockState)) -> Arc<FnLockFirmware> {
        let mut state = FnLockState {
            value: 1,
            getter_status: 0,
            reject_writes: false,
            reads: 0,
            writes: Vec::new(),
        };
        setup(&mut state);
        Arc::new(FnLockFirmware {
            other: FakeFirmware::new(),
            state: Mutex::new(state),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FnLockState> {
        lock(&self.state)
    }

    fn device(self: &Arc<Self>) -> AcerDevice {
        AcerDevice::new(self.clone())
    }
}

impl WmiTransport for FnLockFirmware {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        self.other.is_class_available(class)
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        if class == GAMING_CLASS && input as u8 == MiscSetting::FnLock as u8 {
            let mut s = self.state();
            if method == "GetGamingMiscSetting" {
                s.reads += 1;
                return Ok(((s.value as u64) << 8) | s.getter_status as u64);
            }
            if method == "SetGamingMiscSetting" {
                s.writes.push(input);
                if s.reject_writes {
                    return Ok(1);
                }
                s.value = (input >> 8) as u8;
                return Ok(0);
            }
        }
        self.other.invoke(class, method, input)
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        self.other.invoke_array(class, method, input)
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        self.other.invoke_named(class, method, inputs)
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        self.other.read_strings(class, property)
    }

    fn has_array_input(&self, class: &str, method: &str) -> Result<bool> {
        self.other.has_array_input(class, method)
    }
}

#[test]
fn only_defined_misc_values_are_states() {
    for (value, expected) in [(1, Some(true)), (2, Some(false)), (0, None), (255, None)] {
        let firmware = FnLockFirmware::new(|s| s.value = value);
        assert_eq!(expected, firmware.device().get_fn_lock().unwrap(), "{value}");
        firmware.state().getter_status = 1;
        assert_eq!(None, firmware.device().get_fn_lock().unwrap());
    }
}

#[test]
fn the_control_is_exposed_only_for_a_profile_with_a_valid_runtime_state() {
    for (model, bios_version, value, expected, queried) in [
        ("Nitro ANV16-71", "V1.11", 1, true, true),
        ("Nitro ANV16S-71", "V1.06", 2, true, true),
        ("Nitro ANV16-71", "V1.11", 0, false, true),
        ("Nitro ANV16S-71", "V1.06", 255, false, true),
        ("Nitro ANV16-42", "V1.15", 1, false, false),
        ("Unknown laptop", "V1.00", 1, false, false),
    ] {
        let firmware = FnLockFirmware::new(|s| s.value = value);
        let device = AcerDevice {
            firmware_profile: AcerFirmwareProfile::for_model(Some(model), Some(bios_version), false),
            ..firmware.device()
        };
        let caps = probe(&device, None, Some(model), None).unwrap();

        assert_eq!(expected, caps.keyboard.fn_lock, "{model} {value}");
        assert_eq!(queried, firmware.state().reads > 0, "{model} {value}");
        assert!(firmware.state().writes.is_empty());
    }
}

#[test]
fn setters_use_the_two_defined_values_and_keep_the_firmware_status() {
    let firmware = FnLockFirmware::new(|s| s.value = 2);
    let device = firmware.device();
    assert!(device.set_fn_lock(true).unwrap());
    assert_eq!(Some(true), device.get_fn_lock().unwrap());
    assert!(device.set_fn_lock(false).unwrap());
    assert_eq!(Some(false), device.get_fn_lock().unwrap());
    firmware.state().reject_writes = true;
    assert!(!device.set_fn_lock(true).unwrap());
    assert_eq!(Some(false), device.get_fn_lock().unwrap());
    assert_eq!(vec![0x010F, 0x020F, 0x010F], firmware.state().writes);
}

fn fn_lock_service(
    firmware: &Arc<FnLockFirmware>,
    fn_lock: bool,
    time: Option<Arc<dyn TimeProvider>>,
) -> Arc<KeyboardService> {
    let caps = KeyboardCapabilities {
        fn_lock,
        ..Default::default()
    };
    KeyboardService::new(
        Arc::new(ImmediateDispatcher {
            device: firmware.device(),
        }),
        caps,
        None,
        time,
    )
}

#[test]
fn configured_changes_are_serialized_deduplicated_and_restored_after_resume() {
    let firmware = FnLockFirmware::new(|_| {});
    let time = FakeTime::new();
    let service = fn_lock_service(&firmware, true, Some(time.provider()));
    let settings = KeyboardSettings {
        fn_lock: Some(false),
        ..Default::default()
    };
    apply(&service, settings.clone());
    assert_eq!(Some(false), read(&service).fn_lock);
    assert_eq!(vec![0x020F], firmware.state().writes);

    apply(&service, settings);
    assert_eq!(1, firmware.state().writes.len());
    let resumed = service.on_resume();
    firmware.state().value = 1; // Acer's agent restores its own state first.
    time.advance(Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(20));
    assert!(!resumed.is_completed());
    time.advance(Duration::from_secs(1));
    resumed.wait_timeout(WAIT).expect("resumed").unwrap();
    assert_eq!(Some(false), read(&service).fn_lock);
    assert_eq!(vec![0x020F, 0x020F], firmware.state().writes);
    assert!(service.stop().wait_done(WAIT));
}

#[test]
fn unsupported_or_unconfigured_controls_make_no_writes_and_rejections_can_be_retried() {
    let firmware = FnLockFirmware::new(|s| s.reject_writes = true);
    let unsupported = fn_lock_service(&firmware, false, None);
    apply(
        &unsupported,
        KeyboardSettings {
            fn_lock: Some(false),
            ..Default::default()
        },
    );
    assert!(firmware.state().writes.is_empty());
    assert_eq!(None, read(&unsupported).fn_lock);
    assert!(unsupported.stop().wait_done(WAIT));

    let service = fn_lock_service(&firmware, true, None);
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    service.set_notice_handler(Some(Arc::new(move |n: ControlNotice| lock(&sink).push(n.kind))));
    apply(&service, KeyboardSettings::default());
    assert!(firmware.state().writes.is_empty());
    apply(
        &service,
        KeyboardSettings {
            fn_lock: Some(false),
            ..Default::default()
        },
    );
    assert_eq!(vec![NoticeKind::FnLockRejected], *lock(&notices));
    assert_eq!(Some(true), read(&service).fn_lock);
    firmware.state().reject_writes = false;
    apply(
        &service,
        KeyboardSettings {
            fn_lock: Some(false),
            ..Default::default()
        },
    );
    assert_eq!(Some(false), read(&service).fn_lock);
    assert_eq!(vec![0x020F, 0x020F], firmware.state().writes);
    assert!(service.stop().wait_done(WAIT));
}

#[test]
fn the_additive_setting_and_state_round_trip_without_claiming_a_value_when_absent() {
    assert_eq!(None, serde_json::from_str::<KeyboardSettings>("{}").unwrap().fn_lock);
    let settings = KeyboardSettings {
        fn_lock: Some(false),
        ..Default::default()
    };
    assert_eq!(
        settings,
        serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap()
    );
    let state = KeyboardState {
        fn_lock: Some(true),
        ..Default::default()
    };
    assert_eq!(
        state,
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap()
    );
}
