//! Legacy Darfon RGB keyboard tests for Predator Helios 700 PH717-71 (`0D62:9A1A` ANSI and `0D62:9A1B` ISO):
//! hardware-verified static, four-zone upload, six animated effects, FF01 collection matching, pacing, failure handling,
//! and full engine IPC round-trip.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::control::KeyboardSettings;
use opensense_contract::hardware::{DeviceCapabilities, KeyboardCapabilities, RgbColor};
use opensense_contract::lighting::{
    KeyboardLayout, LightingBackendKind, LightingConfig, LightingDirection, LightingEffect, LightingSettings,
    ZoneSetting,
};
use opensense_core::hardware::hid::bus::HidDeviceInfo;
use opensense_core::hardware::hid::darfon_keyboard;
use opensense_core::hardware::hid::usb_keyboard_protocol as usb;
use opensense_core::lighting::ec::EcKeyboardBrightness;
use opensense_core::lighting::hid::HidLights;
use opensense_core::lighting::worker::LightingWorker;

use crate::fake_hid::{FakeHidBus, SharedHid, no_sleep};
use crate::fakes::lock;
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::Harness;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn hex_list(reports: &[Vec<u8>]) -> Vec<String> {
    reports.iter().map(|r| hex(r)).collect()
}

fn descriptor(product_id: u16) -> HidDeviceInfo {
    HidDeviceInfo::new(
        &format!("darfon-{product_id:04x}-ff01"),
        usb::DARFON_VENDOR,
        product_id,
        0x3318,
        darfon_keyboard::USAGE_PAGE,
        darfon_keyboard::USAGE,
        65,
        65,
        usb::COMMAND_LENGTH as i32,
    )
}

#[derive(Default)]
struct DarfonState {
    features: Vec<Vec<u8>>,
    writes: Vec<Vec<u8>>,
    answer_settings: bool,
    reject_writes: bool,
    windows_key_locked: bool,
    auto_off: bool,
}

struct FakeDarfonKeyboard {
    info: HidDeviceInfo,
    state: Mutex<DarfonState>,
}

impl FakeDarfonKeyboard {
    fn new(product_id: u16) -> Arc<Self> {
        Arc::new(Self {
            info: descriptor(product_id),
            state: Mutex::new(DarfonState::default()),
        })
    }

    fn with_settings(product_id: u16) -> Arc<Self> {
        Arc::new(Self {
            info: descriptor(product_id),
            state: Mutex::new(DarfonState {
                answer_settings: true,
                ..Default::default()
            }),
        })
    }

    fn rejecting_writes(product_id: u16) -> Arc<Self> {
        Arc::new(Self {
            info: descriptor(product_id),
            state: Mutex::new(DarfonState {
                reject_writes: true,
                ..Default::default()
            }),
        })
    }
}

impl SharedHid for FakeDarfonKeyboard {
    fn info(&self) -> HidDeviceInfo {
        self.info.clone()
    }

    fn get_feature(&self, report: &mut [u8]) -> bool {
        let s = lock(&self.state);
        if !s.answer_settings || report.len() != usb::COMMAND_LENGTH {
            return false;
        }
        let Some(last) = s.features.last() else {
            return false;
        };
        report.fill(0);
        match last.get(1).copied() {
            Some(0x83) => {
                report[1] = 0x83;
                report[2] = s.windows_key_locked as u8;
                true
            }
            Some(0xB0) => {
                report[1] = 0xB0;
                report[3] = s.auto_off as u8;
                true
            }
            _ => false,
        }
    }

    fn set_feature(&self, report: &[u8]) -> bool {
        let mut s = lock(&self.state);
        if report.len() == usb::COMMAND_LENGTH {
            if report[1] == 0x03 {
                s.windows_key_locked = report[2] == 3;
            } else if report[1] == 0x30 {
                s.auto_off = report[3] == 1;
            }
        }
        s.features.push(report.to_vec());
        true
    }

    fn write(&self, report: &[u8]) -> bool {
        let mut s = lock(&self.state);
        if s.reject_writes {
            return false;
        }
        s.writes.push(report.to_vec());
        true
    }
}

fn open_with_delays(device: Arc<dyn SharedHid>) -> (HidLights, Arc<Mutex<Vec<Duration>>>) {
    let bus = FakeHidBus::new();
    bus.put(device);
    let delays = Arc::new(Mutex::new(Vec::new()));
    let record = delays.clone();
    let sleep = Some(Arc::new(move |d: Duration| lock(&record).push(d)) as _);
    let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, sleep);
    (hid, delays)
}

#[test]
fn static_red_matches_the_sequence_verified_on_ph717_71() {
    let sequence = darfon_keyboard::static_sequence(RgbColor::new(255, 0, 0), 30);

    assert_eq!(
        vec!["0008020000000000F5", "00140000FF000000EC", "00080001050F0100E1"],
        hex_list(&sequence)
    );
}

#[test]
fn only_the_verified_products_and_their_ff01_command_collection_are_enabled() {
    let ansi = descriptor(darfon_keyboard::PRODUCT_ID);
    let iso = descriptor(darfon_keyboard::ISO_PRODUCT_ID);

    assert!(usb::find(0x0D62, 0x9A1A).unwrap().lighting());
    assert!(usb::find(0x0D62, 0x9A1B).unwrap().lighting());
    assert_eq!(Some(KeyboardLayout::Ansi), usb::find(0x0D62, 0x9A1A).unwrap().layout);
    assert_eq!(Some(KeyboardLayout::Iso), usb::find(0x0D62, 0x9A1B).unwrap().layout);
    assert!(usb::is_command_interface(&iso));
    assert!(usb::is_lighting_interface(&iso));
    assert!(!usb::is_lighting_interface(&HidDeviceInfo {
        usage_page: 0xFF02,
        ..iso.clone()
    }));
    assert!(!usb::is_command_interface(&HidDeviceInfo {
        usage_page: 0xFF00,
        ..iso
    }));
    assert!(!usb::find(0x0D62, 0x6A0C).unwrap().lighting());
    assert!(!usb::find(0x0D62, 0x0ABA).unwrap().lighting());
    assert!(usb::is_command_interface(&ansi));
    assert!(usb::is_lighting_interface(&ansi));
    assert!(!usb::is_command_interface(&HidDeviceInfo {
        usage_page: 0xFF00,
        ..ansi.clone()
    }));
    assert!(!usb::is_lighting_interface(&HidDeviceInfo {
        usage_page: 0xFF02,
        ..ansi.clone()
    }));
    assert!(!usb::is_lighting_interface(&HidDeviceInfo {
        usage: 2,
        ..ansi.clone()
    }));
    assert!(!usb::is_lighting_interface(&HidDeviceInfo {
        feature_length: 8,
        ..ansi
    }));
}

#[test]
fn usb_rgb_replaces_the_orphaned_ec_brightness_light_after_auto_off_moves_to_usb() {
    for (product_id, expected_layout) in [
        (darfon_keyboard::PRODUCT_ID, KeyboardLayout::Ansi),
        (darfon_keyboard::ISO_PRODUCT_ID, KeyboardLayout::Iso),
    ] {
        let device = FakeDarfonKeyboard::with_settings(product_id);
        let (hid, delays) = open_with_delays(device.clone());
        let caps = hid.merge(&DeviceCapabilities {
            keyboard: KeyboardCapabilities {
                backlight_hotkey: Some(0x84),
                ..Default::default()
            },
            lights: vec![EcKeyboardBrightness::describe()],
            ..DeviceCapabilities::none()
        });
        assert_eq!(1, caps.lights.len(), "{product_id:04X}");
        let light = &caps.lights[0];
        assert_eq!(LightingBackendKind::UsbKeyboard, light.backend);
        assert_eq!("Keyboard", light.id);
        assert_eq!(4, light.zones);
        assert!(light.zone_switches);
        assert_eq!(Some(expected_layout), light.layout);
        assert_eq!(
            vec![
                LightingEffect::Breathing,
                LightingEffect::Wave,
                LightingEffect::Neon,
                LightingEffect::Snake,
                LightingEffect::Ripple,
                LightingEffect::Raindrop,
            ],
            light.effects.iter().map(|e| e.effect).collect::<Vec<_>>()
        );
        assert_eq!(
            vec![LightingDirection::Left, LightingDirection::Right],
            light.traits(LightingEffect::Wave).unwrap().directions
        );
        assert!(light.effects.iter().all(|e| !e.random_color));
        assert!(light.keys.is_empty());
        assert!(light.brightness_levels.contains(&30));
        assert_eq!(11, light.brightness_levels.len());
        assert!(caps.keyboard.usb_backlight_timeout);
        assert!(caps.keyboard.usb_windows_key);
        assert_eq!(None, caps.keyboard.backlight_hotkey);
        assert!(hid.keyboard.as_ref().unwrap().leds().is_none());

        let worker = LightingWorker::new();
        let backends = hid.create_backends(&worker, std::slice::from_ref(light));
        assert_eq!(1, backends.len());
        lock(&device.state).features.clear();
        lock(&delays).clear();

        let ok = backends[0]
            .apply(&LightingSettings {
                brightness: 30,
                zones: vec![ZoneSetting::new(true, "#FF0000")],
                ..Default::default()
            })
            .wait()
            .unwrap();
        assert!(ok);
        assert_eq!(
            vec!["0008020000000000F5", "00140000FF000000EC", "00080001050F0100E1"],
            hex_list(&lock(&device.state).features)
        );
        assert_eq!(
            vec![Duration::from_millis(50), Duration::from_millis(50)],
            *lock(&delays)
        );
        assert!(lock(&device.state).writes.is_empty());

        lock(&device.state).features.clear();
        let rejected = backends[0]
            .apply(&LightingSettings {
                effect: LightingEffect::Lightning,
                ..Default::default()
            })
            .wait()
            .unwrap();
        assert!(!rejected);
        assert!(lock(&device.state).features.is_empty());
        worker.dispose().unwrap();
    }
}

#[test]
fn animations_match_the_nine_hardware_confirmed_test_steps() {
    let cases = [
        (
            LightingEffect::Breathing,
            5,
            LightingDirection::Right,
            "0008000205190100D6",
        ),
        (LightingEffect::Wave, 5, LightingDirection::Right, "0008000305190101D4"),
        (LightingEffect::Wave, 2, LightingDirection::Right, "0008000308190101D1"),
        (LightingEffect::Wave, 8, LightingDirection::Right, "0008000302190101D7"),
        (LightingEffect::Wave, 8, LightingDirection::Left, "0008000302190102D6"),
        (LightingEffect::Neon, 5, LightingDirection::Right, "0008000805190100D0"),
        (LightingEffect::Snake, 5, LightingDirection::Right, "0008000505190101D2"),
        (
            LightingEffect::Ripple,
            5,
            LightingDirection::Right,
            "0008000605190100D2",
        ),
        (
            LightingEffect::Raindrop,
            5,
            LightingDirection::Right,
            "0008000A05190100CE",
        ),
    ];

    for product_id in [darfon_keyboard::PRODUCT_ID, darfon_keyboard::ISO_PRODUCT_ID] {
        let device = FakeDarfonKeyboard::new(product_id);
        let bus = FakeHidBus::new();
        bus.put(device.clone());
        let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
        let worker = LightingWorker::new();
        let backends = hid.create_backends(&worker, &hid.lights());
        assert_eq!(1, backends.len());

        for (effect, speed, direction, expected) in cases {
            lock(&device.state).features.clear();
            lock(&device.state).writes.clear();
            let ok = backends[0]
                .apply(&LightingSettings {
                    effect,
                    speed,
                    brightness: 50,
                    direction,
                    effect_color: "#FF0000".to_owned(),
                    ..Default::default()
                })
                .wait()
                .unwrap();
            assert!(ok, "{product_id:04X} {effect:?} speed={speed} dir={direction:?}");
            assert_eq!(
                vec!["0008020000000000F5", "00140000FF000000EC", expected],
                hex_list(&lock(&device.state).features)
            );
            assert!(lock(&device.state).writes.is_empty());
        }
        worker.dispose().unwrap();
    }
}

#[test]
fn turning_an_animation_off_uses_the_verified_static_zero_brightness_sequence() {
    for product_id in [darfon_keyboard::PRODUCT_ID, darfon_keyboard::ISO_PRODUCT_ID] {
        let device = FakeDarfonKeyboard::new(product_id);
        let bus = FakeHidBus::new();
        bus.put(device.clone());
        let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
        let worker = LightingWorker::new();
        let backends = hid.create_backends(&worker, &hid.lights());
        lock(&device.state).features.clear();

        assert!(
            backends[0]
                .apply(&LightingSettings {
                    effect: LightingEffect::Breathing,
                    brightness: 0,
                    ..Default::default()
                })
                .wait()
                .unwrap()
        );
        assert_eq!("0008000105000100F0", hex(lock(&device.state).features.last().unwrap()));
        worker.dispose().unwrap();
    }
}

#[test]
fn four_regions_upload_the_hardware_verified_red_green_blue_yellow_table() {
    for product_id in [darfon_keyboard::PRODUCT_ID, darfon_keyboard::ISO_PRODUCT_ID] {
        let device = FakeDarfonKeyboard::new(product_id);
        let (hid, delays) = open_with_delays(device.clone());
        let worker = LightingWorker::new();
        let backends = hid.create_backends(&worker, &hid.lights());
        lock(&device.state).features.clear();
        lock(&delays).clear();

        assert!(
            backends[0]
                .apply(&LightingSettings {
                    brightness: 50,
                    zones: vec![
                        ZoneSetting::new(true, "#FF0000"),
                        ZoneSetting::new(true, "#00FF00"),
                        ZoneSetting::new(true, "#0000FF"),
                        ZoneSetting::new(true, "#FFFF00"),
                    ],
                    ..Default::default()
                })
                .wait()
                .unwrap()
        );
        let state = lock(&device.state);
        assert_eq!(
            vec!["0012000008000000E5", "00080233051908019B"],
            hex_list(&state.features)
        );
        assert_eq!(8, state.writes.len());
        let colors = [
            "00FF0000", "00FF0000", "0000FF00", "0000FF00", "000000FF", "000000FF", "00FFFF00",
        ];
        for (report, color) in colors.iter().enumerate() {
            assert_eq!(format!("00{}", color.repeat(16)), hex(&state.writes[report]));
        }
        assert_eq!(
            format!("00{}0000000000000000", "00FFFF00".repeat(14)),
            hex(&state.writes[7])
        );
        let mut expected_delays = vec![Duration::from_millis(150)];
        expected_delays.extend(std::iter::repeat_n(Duration::from_millis(5), 8));
        expected_delays.push(Duration::from_millis(100));
        assert_eq!(expected_delays, *lock(&delays));
        drop(state);
        worker.dispose().unwrap();
    }
}

#[test]
fn region_boundaries_cover_exactly_126_leds_and_leave_no_keys_assumed() {
    let colors = darfon_keyboard::zone_colors(&[
        RgbColor::new(255, 0, 0),
        RgbColor::new(0, 255, 0),
        RgbColor::new(0, 0, 255),
        RgbColor::new(255, 255, 0),
    ])
    .unwrap();
    assert_eq!(126, colors.len());
    assert_eq!(RgbColor::new(255, 0, 0), colors[&31]);
    assert_eq!(RgbColor::new(0, 255, 0), colors[&32]);
    assert_eq!(RgbColor::new(0, 255, 0), colors[&63]);
    assert_eq!(RgbColor::new(0, 0, 255), colors[&64]);
    assert_eq!(RgbColor::new(0, 0, 255), colors[&95]);
    assert_eq!(RgbColor::new(255, 255, 0), colors[&96]);
    assert_eq!(RgbColor::new(255, 255, 0), colors[&125]);
    assert!(!colors.contains_key(&126));
    assert!(darfon_keyboard::zone_colors(&[RgbColor::BLACK]).is_none());
}

#[test]
fn a_disabled_region_is_black_while_other_regions_remain_colored() {
    let device = FakeDarfonKeyboard::new(darfon_keyboard::ISO_PRODUCT_ID);
    let bus = FakeHidBus::new();
    bus.put(device.clone());
    let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
    let worker = LightingWorker::new();
    let backends = hid.create_backends(&worker, &hid.lights());
    lock(&device.state).features.clear();

    assert!(
        backends[0]
            .apply(&LightingSettings {
                zones: vec![
                    ZoneSetting::new(true, "#FF0000"),
                    ZoneSetting::new(false, "#00FF00"),
                    ZoneSetting::new(true, "#0000FF"),
                    ZoneSetting::new(true, "#FFFF00"),
                ],
                ..Default::default()
            })
            .wait()
            .unwrap()
    );
    let state = lock(&device.state);
    assert!(state.writes[2..4].iter().all(|r| *r == vec![0u8; 65]));
    assert_eq!("000000FF", hex(&state.writes[4][1..5]));
    drop(state);
    worker.dispose().unwrap();
}

#[test]
fn zero_brightness_with_four_different_regions_uses_the_known_global_off_sequence() {
    let device = FakeDarfonKeyboard::new(darfon_keyboard::ISO_PRODUCT_ID);
    let bus = FakeHidBus::new();
    bus.put(device.clone());
    let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
    let worker = LightingWorker::new();
    let backends = hid.create_backends(&worker, &hid.lights());
    lock(&device.state).features.clear();

    assert!(
        backends[0]
            .apply(&LightingSettings {
                brightness: 0,
                zones: vec![
                    ZoneSetting::new(true, "#FF0000"),
                    ZoneSetting::new(true, "#00FF00"),
                    ZoneSetting::new(true, "#0000FF"),
                    ZoneSetting::new(true, "#FFFF00"),
                ],
                ..Default::default()
            })
            .wait()
            .unwrap()
    );
    let state = lock(&device.state);
    assert!(state.writes.is_empty());
    assert_eq!("0008000105000100F0", hex(state.features.last().unwrap()));
    drop(state);
    worker.dispose().unwrap();
}

#[test]
fn a_failed_table_write_does_not_display_an_incomplete_upload() {
    let device = FakeDarfonKeyboard::rejecting_writes(darfon_keyboard::ISO_PRODUCT_ID);
    let bus = FakeHidBus::new();
    bus.put(device.clone());
    let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
    let worker = LightingWorker::new();
    let backends = hid.create_backends(&worker, &hid.lights());
    lock(&device.state).features.clear();

    assert!(
        !backends[0]
            .apply(&LightingSettings {
                zones: vec![
                    ZoneSetting::new(true, "#FF0000"),
                    ZoneSetting::new(true, "#00FF00"),
                    ZoneSetting::new(true, "#0000FF"),
                    ZoneSetting::new(true, "#FFFF00"),
                ],
                ..Default::default()
            })
            .wait()
            .unwrap()
    );
    assert_eq!(vec!["0012000008000000E5"], hex_list(&lock(&device.state).features));
    worker.dispose().unwrap();
}

#[test]
fn zero_brightness_or_a_disabled_zone_sends_static_at_zero_brightness() {
    for (brightness, on) in [(0, true), (100, false)] {
        let device = FakeDarfonKeyboard::new(darfon_keyboard::ISO_PRODUCT_ID);
        let bus = FakeHidBus::new();
        bus.put(device.clone());
        let hid = HidLights::open(bus, Some("Predator PH717-71"), &mut |_| {}, no_sleep());
        let worker = LightingWorker::new();
        let backends = hid.create_backends(&worker, &hid.lights());
        lock(&device.state).features.clear();

        assert!(
            backends[0]
                .apply(&LightingSettings {
                    brightness,
                    zones: vec![ZoneSetting::new(on, "#123456")],
                    ..Default::default()
                })
                .wait()
                .unwrap()
        );
        let state = lock(&device.state);
        assert_eq!(3, state.features.len());
        assert_eq!(0, state.features[2][5]);
        assert_eq!(1, state.features[2][3]);
        drop(state);
        worker.dispose().unwrap();
    }
}

#[test]
fn helios700_darfon_9a1b_and_9a1a_cross_the_wire_end_to_end() {
    for (product_id, expected_layout, layout_name) in [
        (darfon_keyboard::PRODUCT_ID, KeyboardLayout::Ansi, "Ansi"),
        (darfon_keyboard::ISO_PRODUCT_ID, KeyboardLayout::Iso, "Iso"),
    ] {
        let keyboard = FakeDarfonKeyboard::with_settings(product_id);
        let machine = SimulatedMachine::new(SimulatedModel::Nitro2021);
        machine.hid.put(keyboard.clone());
        let harness = Harness::start(machine);
        let service = harness.service();
        let snapshot = service.get_snapshot().unwrap();

        let light = snapshot
            .capabilities
            .lights
            .iter()
            .find(|l| l.id == "Keyboard")
            .expect("Keyboard light");
        assert_eq!(LightingBackendKind::UsbKeyboard, light.backend);
        assert_eq!(4, light.zones);
        assert!(light.zone_switches);
        assert_eq!(Some(expected_layout), light.layout);
        assert_eq!(darfon_keyboard::BRIGHTNESS_LEVELS.to_vec(), light.brightness_levels);
        assert!(snapshot.capabilities.keyboard.usb_windows_key);
        assert!(snapshot.capabilities.keyboard.usb_backlight_timeout);
        assert!(
            snapshot.detected.diagnostics.contains(&format!(
                "USB keyboard: 0D62:{product_id:04X} rev 3318 usage page FF01 usage 0001 reports in 65 out 65 feature 9; Darfon DarfonLegacy {layout_name}; lighting interface yes"
            )),
            "{}",
            snapshot.detected.diagnostics
        );

        let four_zones = LightingSettings {
            effect: LightingEffect::Static,
            brightness: 50,
            zones: vec![
                ZoneSetting::new(true, "#FF0000"),
                ZoneSetting::new(true, "#00FF00"),
                ZoneSetting::new(true, "#0000FF"),
                ZoneSetting::new(true, "#FFFF00"),
            ],
            ..Default::default()
        };
        service
            .set_lighting(&LightingConfig::default().with(&light.id, four_zones.clone()))
            .unwrap();
        assert_eq!(8, lock(&keyboard.state).writes.len());
        assert_eq!(
            Some(&four_zones),
            service.get_snapshot().unwrap().settings.lighting.get(&light.id)
        );

        lock(&keyboard.state).features.clear();
        let wave = LightingSettings {
            effect: LightingEffect::Wave,
            speed: 8,
            brightness: 50,
            direction: LightingDirection::Left,
            effect_color: "#FF0000".to_owned(),
            ..Default::default()
        };
        service
            .set_lighting(&LightingConfig::default().with(&light.id, wave))
            .unwrap();
        assert_eq!(
            vec!["0008020000000000F5", "00140000FF000000EC", "0008000302190102D6"],
            hex_list(&lock(&keyboard.state).features)
        );

        service
            .set_keyboard(&KeyboardSettings {
                windows_key: Some(false),
                backlight_auto_off: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(lock(&keyboard.state).windows_key_locked);
        assert!(lock(&keyboard.state).auto_off);
    }
}
