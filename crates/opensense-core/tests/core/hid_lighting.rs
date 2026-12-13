//! The per-key USB keyboards', lighting interface's and Darfon lights' encodings, the HID lights behind fakes
//! (detection, precedence over the embedded controller, what goes out), and a 2024 Predator with them all behind the
//! real JSON-RPC stack.

use std::collections::BTreeMap;
use std::sync::Arc;

use opensense_contract::control::KeyboardSettings;
use opensense_contract::hardware::{
    CapabilityOverrides, DeviceCapabilities, KeyboardCapabilities, LightBar, LightBarId, RgbColor,
};
use opensense_contract::ipc::ServiceEvent;
use opensense_contract::lighting::{
    KeyboardLayout, LightingBackendKind, LightingConfig, LightingEffect, LightingLocation, LightingSettings,
    ZoneSetting,
};
use opensense_core::control::dispatcher::ImmediateDispatcher;
use opensense_core::control::keyboard::KeyboardService;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::hid::bus::HidDeviceInfo;
use opensense_core::hardware::hid::darfon::{self, DarfonEffect, DarfonPart};
use opensense_core::hardware::hid::kyd100::{self, Kyd100Light, Kyd100LightInfo, Kyd100Mode, Kyd100Update};
use opensense_core::hardware::hid::usb_keyboard_leds;
use opensense_core::hardware::hid::usb_keyboard_protocol::{
    self as usb, MagKeyEffect, UsbKeyboardEffect, UsbKeyboardGeneration,
};
use opensense_core::hardware::keyboard_protocol::ZONED_EFFECTS;
use opensense_core::lighting::ec::{EcKeyboard, EcKeyboardBrightness, EcLightBars, EcLogo};
use opensense_core::lighting::hid::HidLights;
use opensense_core::lighting::worker::LightingWorker;

use crate::fake_hid::{FakeHidBus, FakeHidDevice, FakeKyd100, FakeUsbKeyboard, SharedHid, no_sleep};
use crate::fakes::FakeFirmware;
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::{Harness, events, wait_for};

const COLOR: RgbColor = RgbColor::new(0x01, 0x02, 0x03);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn hex_all<'a>(reports: impl IntoIterator<Item = &'a Vec<u8>>) -> String {
    reports.into_iter().map(|r| hex(r)).collect::<Vec<_>>().join(" ")
}

#[test]
fn commands_carry_report_id_zero_and_a_checksum() {
    assert_eq!(
        "0008020305190102D1",
        hex(&usb::command(&[0x08, 0x02, 0x03, 0x05, 0x19, 0x01, 0x02]))
    );
    assert_eq!("00B10000000000004E", hex(&usb::prepare()));
    assert_eq!("0003030000000000F9", hex(&usb::windows_keys(true)));
    assert_eq!(25, usb::brightness_byte(50));
    assert_eq!(1, usb::speed_byte(9));
    assert_eq!(9, usb::speed_byte(1));
}

#[test]
fn chicony_effect_is_prepare_colour_effect() {
    let model = usb::find(0x04F2, 0x0117).unwrap();

    let sequence = usb::effect_sequence(&model, UsbKeyboardEffect::Wave, 5, 50, usb::DIRECTION_LEFT, COLOR, true);

    // Chicony takes no random colours: c is always 1.
    assert_eq!(
        "00B10000000000004E 0014000001020300E5 0008020305190103D0",
        hex_all(&sequence)
    );
}

#[test]
fn sunrex_effect_is_prepare_clear_effect_colour_and_the_2023_keyboards_take_it_twice() {
    let older = usb::find(0x05AF, 0x766C).unwrap();
    let newer = usb::find(0x05AF, 0x668A).unwrap();

    let breathing = usb::effect_sequence(&older, UsbKeyboardEffect::Breathing, 5, 100, 1, COLOR, true);
    let wave = usb::effect_sequence(
        &newer,
        UsbKeyboardEffect::Wave,
        5,
        100,
        usb::DIRECTION_RIGHT,
        COLOR,
        false,
    );

    assert_eq!(8, breathing.len());
    assert_eq!(hex_all(&breathing[..4]), hex_all(&breathing[4..]));
    assert_eq!("B1", &hex(&breathing[0])[2..4]);
    assert_eq!("0802", &hex(&breathing[1])[2..6]);
    assert_eq!("08020205".to_owned() + "32" + "E0" + "00", &hex(&breathing[2])[2..16]); // random colours, no direction
    assert_eq!("14000001020300", &hex(&breathing[3])[2..16]);
    assert_eq!(4, wave.len());
    assert_eq!("08020305320002", &hex(&wave[2])[2..16]); // Wave's direction + 1
}

#[test]
fn magkey_effects_use_colour_slot_one_and_slash_goes_out_as_4c() {
    let model = usb::find(0x05AF, 0x667A).unwrap();

    let slash = usb::mag_key_sequence(&model, MagKeyEffect::Slash, 5, 100, 1, COLOR, false);
    let fixed_color = usb::mag_key_sequence(&model, MagKeyEffect::Static, 5, 100, 1, COLOR, false);

    assert_eq!(0x4C, slash[2][3]);
    assert_eq!(0x00, slash[3][3]);
    assert_eq!(0x41, fixed_color[2][3]);
    assert_eq!(0x01, fixed_color[3][3]);
}

#[test]
fn per_key_data_puts_each_led_at_four_n_plus_one() {
    let sunrex = usb::find(0x05AF, 0x666A).unwrap();
    let chicony = usb::find(0x04F2, 0x0117).unwrap();
    let leds = BTreeMap::from([(0, RgbColor::new(0xFF, 0, 0)), (125, COLOR), (126, COLOR), (127, COLOR)]);

    let data = usb::upload_data(&sunrex, &leds);
    let chicony_data = usb::upload_data(&chicony, &leds);

    assert_eq!(8, data.len());
    assert!(data.iter().all(|r| r.len() == 65));
    assert_eq!("0000FF0000", hex(&data[0][..5]));
    let at = 1 + 501 - 448;
    assert_eq!("010203", hex(&data[7][at..at + 3]));
    assert!(data[7][1 + 504 - 448..].iter().all(|b| *b == 0)); // Sunrex carries 126 LEDs
    let at = 1 + 509 - 448;
    assert_eq!("010203", hex(&chicony_data[7][at..at + 3]));
    assert_eq!(
        "00000000FF000000FF000000FF",
        hex(&usb::mag_key_data(&[RgbColor::new(0, 0, 0xFF)])[..13])
    );
    assert_eq!(49, usb::mag_key_data(&[]).len());
}

#[test]
fn keyboards_and_their_layouts_follow_acers_type_table() {
    let layout = |vendor, product| usb::find(vendor, product).unwrap().layout;
    assert_eq!(Some(KeyboardLayout::Jis), layout(0x04F2, 0x0119));
    assert_eq!(Some(KeyboardLayout::Iso), layout(0x05AF, 0x766A)); // the 766s' letters differ
    assert_eq!(Some(KeyboardLayout::Ansi), layout(0x05AF, 0x766C));
    assert_eq!(Some(KeyboardLayout::Ansi), layout(0x05AF, 0x666A));
    assert_eq!(Some(KeyboardLayout::Iso), layout(0x05AF, 0x868E));
    assert_eq!(
        UsbKeyboardGeneration::Sunrex2025,
        usb::find(0x05AF, 0x767B).unwrap().generation
    );
    assert!(!usb::find(0x0D62, 0x0ABD).unwrap().lighting());
    assert_eq!(None, layout(0x0D62, 0x0ABD));
    assert_eq!(None, usb::find(0x05AF, 0x669A));
    assert_eq!(None, usb::find(0x04F2, 0x1516));
}

#[test]
fn every_known_keyboard_has_its_keys_once() {
    for product in [0x0117, 0x011A, 0x0119] {
        assert!(
            usb_keyboard_leds::for_keyboard(usb::CHICONY_VENDOR, product).is_some(),
            "{product:04X}"
        );
    }
    for family in [0x666u16, 0x667, 0x668, 0x766, 0x767, 0x866, 0x867, 0x868] {
        for letter in [0xA, 0xB, 0xC, 0xD, 0xE] {
            let leds = usb_keyboard_leds::for_keyboard(usb::SUNREX_VENDOR, family << 4 | letter);
            if family == 0x767 && letter == 0xC {
                assert!(leds.is_none()); // Acer's software has no table for it either
            } else {
                assert!(leds.is_some_and(|l| l.len() > 80), "{family:03X}{letter:X}");
            }
        }
    }

    let us = usb_keyboard_leds::for_keyboard(0x04F2, 0x0117).unwrap();
    let uk = usb_keyboard_leds::for_keyboard(0x04F2, 0x011A).unwrap();
    let jp = usb_keyboard_leds::for_keyboard(0x04F2, 0x0119).unwrap();
    let sunrex_2023 = usb_keyboard_leds::for_keyboard(0x05AF, 0x666A).unwrap();
    let sunrex_triton = usb_keyboard_leds::for_keyboard(0x05AF, 0x766C).unwrap();
    let sunrex_2026 = usb_keyboard_leds::for_keyboard(0x05AF, 0x668C).unwrap();
    assert_eq!(103, us.len());
    assert_eq!(104, uk.len());
    assert_eq!(107, jp.len());
    assert_eq!(13, us["Backslash"]);
    assert_eq!(13, uk["IntlBackslash"]);
    assert_eq!(87, uk["IntlHash"]);
    for table in [&us, &uk, &jp] {
        assert_eq!(103, table["MediaTrackNext"]);
        assert_eq!(104, table["MediaTrackPrevious"]);
        assert_eq!(105, table["MediaPlayPause"]);
        assert_eq!(106, table["PredatorSense"]);
        assert_eq!(107, table["Power"]);
        for ghost in [
            "Pause",
            "Home",
            "PageUp",
            "PageDown",
            "AudioVolumeMute",
            "AudioVolumeDown",
            "AudioVolumeUp",
        ] {
            assert!(!table.contains_key(ghost), "unexpected key {ghost}");
        }
    }
    for table in [&sunrex_2023, &sunrex_triton] {
        assert!(table.contains_key("MediaTrackPrevious"));
        assert!(table.contains_key("MediaPlayPause"));
        assert!(table.contains_key("MediaTrackNext"));
        assert!(!table.contains_key("AudioVolumeMute"));
        assert!(!table.contains_key("AudioVolumeDown"));
        assert!(!table.contains_key("AudioVolumeUp"));
    }
    assert_eq!(53, sunrex_2026["Convert"]);
    assert_eq!(73, sunrex_2026["Equal"]);
    assert_eq!(67, sunrex_2026["Minus"]);
    // Its LED is past the upload.
    assert!(
        !usb_keyboard_leds::for_keyboard(0x05AF, 0x666C)
            .unwrap()
            .contains_key("Convert")
    );
}

#[test]
fn chicony_0117_uploads_media_keys_to_their_verified_leds() {
    let keyboard = FakeUsbKeyboard::new(0x04F2, 0x0117);
    let lights = open(&bus_with(keyboard.clone()), "Predator PH18-71");
    let caps = lights.merge(&ec_lights());
    let light = caps
        .lights
        .iter()
        .find(|l| l.location == LightingLocation::Keyboard)
        .unwrap();
    let worker = LightingWorker::new();
    let backends = lights.create_backends(&worker, std::slice::from_ref(light));

    let ok = backends[0]
        .apply(&LightingSettings {
            effect: LightingEffect::PerKey,
            brightness: 100,
            key_colors: BTreeMap::from([
                ("MediaTrackNext".to_owned(), "#112233".to_owned()),
                ("MediaTrackPrevious".to_owned(), "#445566".to_owned()),
                ("MediaPlayPause".to_owned(), "#778899".to_owned()),
                ("PredatorSense".to_owned(), "#AABBCC".to_owned()),
                ("Power".to_owned(), "#DDEEFF".to_owned()),
            ]),
            ..Default::default()
        })
        .wait()
        .unwrap();

    assert!(ok);
    assert!(caps.keyboard.usb_windows_key);
    assert!(caps.keyboard.usb_backlight_timeout);
    let k = keyboard.state();
    assert_eq!(8, k.data.len());
    // FakeUsbKeyboard strips report id 0 from each 64-byte chunk; LED n sits at payload offset 4*n+1..4*n+4.
    let led_hex = |led: usize| {
        let offset = 4 * led + 1;
        let chunk = offset / 64;
        let within = offset % 64;
        hex(&k.data[chunk][within..within + 3])
    };
    assert_eq!("112233", led_hex(103));
    assert_eq!("445566", led_hex(104));
    assert_eq!("778899", led_hex(105));
    assert_eq!("AABBCC", led_hex(106));
    assert_eq!("DDEEFF", led_hex(107));
    assert_eq!(0, k.bad_checksums);
    drop(k);
    worker.dispose().unwrap();
}

#[test]
fn update_packs_values_as_wide_as_the_descriptor_says() {
    let update = Kyd100Update {
        mode: Kyd100Mode::Breathing,
        brightness: 100,
        speed: 3,
        direction: 0,
        color: RgbColor::new(0x10, 0x20, 0x30),
        zones: 0x0102,
    };
    let report = kyd100::update(&FakeKyd100::descriptor(), Kyd100Light::Keyboard, &update);

    assert_eq!(FakeKyd100::REPORT_LENGTH, report.len());
    assert_eq!("A4210464030010203002010000", hex(&report[..13]));
}

#[test]
fn a_value_the_descriptor_lacks_is_left_out() {
    let mut descriptor = FakeKyd100::descriptor();
    descriptor.feature_values.retain(|v| v.usage != 0x44);

    let update = Kyd100Update {
        mode: Kyd100Mode::Static,
        brightness: 50,
        speed: 0,
        direction: 4,
        color: RgbColor::new(1, 2, 3),
        zones: 1,
    };
    let report = kyd100::update(&descriptor, Kyd100Light::Logo, &update);

    assert_eq!("A480023200010203010000", hex(&report[..11]));
}

#[test]
fn light_list_and_info_decode() {
    assert_eq!(
        vec![Kyd100Light::LightBar, Kyd100Light::Keyboard],
        kyd100::decode_list(&[0xA1, 3, 0x20, 0x99, 0x21])
    );
    let info = [0xA3, 0x21, 9, 9, 16, 9, 0x08, 0x10, 0, 0];
    let descriptor = FakeKyd100::descriptor();
    assert_eq!(
        Some(Kyd100LightInfo {
            id: Kyd100Light::Keyboard,
            leds: 16,
            attributes: 0x1008
        }),
        kyd100::decode_info(&descriptor, &info, Kyd100Light::Keyboard)
    );
    assert_eq!(None, kyd100::decode_info(&descriptor, &info, Kyd100Light::Logo)); // the answer names another light
}

#[test]
fn each_kind_of_light_offers_its_modes_the_interface_reports() {
    use Kyd100Mode::*;
    assert_eq!(vec![Breathing, Ripple], kyd100::modes(Kyd100Light::Keyboard, 0x1008));
    assert_eq!(
        vec![Breathing, Neon, Wave, Twinkling, FollowOperatingMode],
        kyd100::modes(Kyd100Light::RearLightBar, 0x7FF8)
    );
    assert_eq!(
        vec![Breathing, Neon, FollowOperatingMode],
        kyd100::modes(Kyd100Light::CoverLogo, 0x7FF8)
    );
}

#[test]
fn effect_is_colour_then_effect() {
    let sequence = darfon::effect_sequence(DarfonPart::LightBar, DarfonEffect::Snake, 3, 80, 1, COLOR, false);

    assert_eq!("00145705010203", &hex(&sequence[0])[..14]);
    assert_eq!("00080557055000", &hex(&sequence[1])[..14]);
    assert_eq!(0x02, sequence[1][7]);
    let random = darfon::effect_sequence(
        DarfonPart::CoverLogo,
        DarfonEffect::Breathing,
        1,
        100,
        1,
        RgbColor::BLACK,
        true,
    );
    assert_eq!(0x08, random[1][6]);
}

#[test]
fn static_colours_of_the_logo_and_the_bar() {
    let logo = darfon::logo_static_sequence(100, &[RgbColor::new(1, 1, 1), RgbColor::new(2, 2, 2)]);
    let bar = darfon::bar_static_steps(DarfonPart::InfiniteRing, 60, RgbColor::new(9, 8, 7));

    assert_eq!(4, logo.len());
    assert_eq!("00080101056401", &hex(&logo[0])[..14]);
    assert_eq!("00140103020202", &hex(&logo[3])[..14]); // the last LED takes the last colour
    assert_eq!(3, bar.len());
    assert_eq!("003A", &hex(&bar[1][0])[..4]);
    assert_eq!("00140000090807", &hex(&bar[2][0])[..14]);
    assert_eq!("00410100", &hex(&darfon::hello())[..8]);
}

fn bus_with(device: Arc<dyn SharedHid>) -> Arc<FakeHidBus> {
    let bus = FakeHidBus::new();
    bus.put(device);
    bus
}

fn open(bus: &Arc<FakeHidBus>, model: &str) -> HidLights {
    HidLights::open(bus.clone(), Some(model), &mut |_| {}, no_sleep())
}

fn ec_lights() -> DeviceCapabilities {
    DeviceCapabilities {
        lights: vec![
            EcKeyboard::describe(&KeyboardCapabilities {
                rgb_backlight: true,
                zones: 4,
                effects: ZONED_EFFECTS.to_vec(),
                ..Default::default()
            }),
            EcLightBars::describe(
                &[LightBar {
                    id: LightBarId::Front,
                    zones: 2,
                }],
                12,
            ),
            EcLogo::describe(),
        ],
        keyboard: KeyboardCapabilities {
            backlight_hotkey: Some(0x84),
            windows_key: true,
            ..Default::default()
        },
        ..DeviceCapabilities::none()
    }
}

fn ids(caps: &DeviceCapabilities) -> Vec<&str> {
    caps.lights.iter().map(|l| l.id.as_str()).collect()
}

#[test]
fn lighting_interface_keyboard_replaces_the_ec_keyboard_and_its_other_lights_the_bars_and_logo() {
    let kyd = FakeKyd100::new(&[(0x21, (4, 0x7FF8)), (0x83, (1, 0x0038))]);
    let lights = open(&bus_with(kyd), "Predator PHN16-72");

    let caps = lights.merge(&ec_lights());

    assert_eq!(vec!["Keyboard", "CoverLogo"], ids(&caps));
    assert!(caps.lights.iter().all(|l| l.backend == LightingBackendKind::Kyd100));
    assert_eq!(4, caps.lights[0].zones);
    assert_eq!(9, caps.lights[0].traits(LightingEffect::Wave).unwrap().max_speed);
    assert_eq!(5, caps.lights[1].traits(LightingEffect::Breathing).unwrap().max_speed);
}

#[test]
fn lighting_interface_with_only_a_keyboard_leaves_the_ec_bars_and_logo() {
    let kyd = FakeKyd100::new(&[(0x21, (4, 0x0008))]);
    let lights = open(&bus_with(kyd), "Predator PHN16-72");

    let caps = lights.merge(&ec_lights());

    let backends: Vec<_> = caps.lights.iter().map(|l| l.backend).collect();
    assert_eq!(
        vec![
            LightingBackendKind::EcLightBar,
            LightingBackendKind::EcLogo,
            LightingBackendKind::Kyd100
        ],
        backends
    );
}

#[test]
fn lighting_interface_static_colours_go_led_by_led() {
    let kyd = FakeKyd100::new(&[(0x21, (4, 0x0008))]);
    let lights = open(&bus_with(kyd.clone()), "Predator PHN16-72");
    let worker = LightingWorker::new();
    let backends = lights.create_backends(&worker, &lights.lights());
    assert_eq!(1, backends.len());
    let backend = &backends[0];

    let ok = backend
        .apply(&LightingSettings {
            brightness: 75,
            zones: vec![
                ZoneSetting::new(true, "#FF0000"),
                ZoneSetting::new(false, "#00FF00"),
                ZoneSetting::new(true, "#0000FF"),
                ZoneSetting::new(true, "#FFFFFF"),
            ],
            ..Default::default()
        })
        .wait()
        .unwrap();
    let breathing = backend
        .apply(&LightingSettings {
            effect: LightingEffect::Breathing,
            speed: 4,
            effect_color: "#102030".to_owned(),
            ..Default::default()
        })
        .wait()
        .unwrap();

    assert!(ok && breathing);
    let updates = kyd.state().updates.clone();
    assert_eq!(
        vec!["2102"; 4],
        updates[..4].iter().map(|u| hex(&u[..2])).collect::<Vec<_>>()
    );
    assert_eq!(
        vec!["0100", "0200", "0400", "0800"],
        updates[..4].iter().map(|u| hex(&u[8..10])).collect::<Vec<_>>()
    );
    assert_eq!("000000", hex(&updates[1][5..8])); // a zone switched off is dark
    assert_eq!("21046404001020300000", hex(&updates[4]));
    worker.dispose().unwrap();
}

#[test]
fn per_key_keyboard_uploads_its_colours_and_takes_the_keyboard_settings() {
    let keyboard = FakeUsbKeyboard::new(0x05AF, 0x668A);
    let lights = open(&bus_with(keyboard.clone()), "Predator PHN16-72");
    let caps = lights.merge(&ec_lights());
    let worker = LightingWorker::new();
    let light = caps
        .lights
        .iter()
        .find(|l| l.location == LightingLocation::Keyboard)
        .unwrap();
    assert_eq!(
        1,
        caps.lights
            .iter()
            .filter(|l| l.location == LightingLocation::Keyboard)
            .count()
    );
    let backends = lights.create_backends(&worker, std::slice::from_ref(light));
    assert_eq!(1, backends.len());

    let ok = backends[0]
        .apply(&LightingSettings {
            effect: LightingEffect::PerKey,
            brightness: 100,
            key_colors: BTreeMap::from([
                ("KeyW".to_owned(), "#112233".to_owned()),
                ("Escape".to_owned(), "#FFFFFF".to_owned()),
            ]),
            ..Default::default()
        })
        .wait()
        .unwrap();

    assert!(ok);
    assert_eq!(LightingBackendKind::UsbKeyboard, light.backend);
    assert_eq!(Some(KeyboardLayout::Ansi), light.layout);
    assert!(light.keys.iter().any(|k| k == "NumpadEnter"));
    assert_eq!(LightingEffect::PerKey, light.effects[0].effect);
    assert!(light.traits(LightingEffect::Breathing).unwrap().random_color);
    assert!(!caps.lights.iter().any(|l| l.backend == LightingBackendKind::EcKeyboard));
    {
        let k = keyboard.state();
        assert_eq!(8, k.data.len());
        assert_eq!("112233", hex(&k.data[0][4 * 14 + 1..4 * 14 + 4])); // W is LED 14
        assert_eq!("FFFFFF", hex(&k.data[0][1..4]));
        assert_eq!("12000008", hex(&k.commands[k.commands.len() - 2][..4]));
        assert_eq!("08023305320801", hex(&k.commands[k.commands.len() - 1][..7]));
        assert_eq!(0, k.bad_checksums);
    }

    assert!(caps.keyboard.usb_windows_key);
    assert!(caps.keyboard.usb_backlight_timeout);
    assert_eq!(None, caps.keyboard.backlight_hotkey);
    let dispatcher = Arc::new(ImmediateDispatcher {
        device: AcerDevice::new(FakeFirmware::new().transport()),
    });
    let service = KeyboardService::new(dispatcher, caps.keyboard.clone(), lights.keyboard.clone(), None);
    service
        .apply(KeyboardSettings {
            windows_key: Some(false),
            backlight_auto_off: Some(true),
            ..Default::default()
        })
        .wait()
        .unwrap();
    assert!(keyboard.state().windows_key_locked);
    assert!(keyboard.state().auto_off);
    let state = service.read_state().wait().unwrap();
    assert_eq!(Some(false), state.windows_key);
    assert_eq!(Some(true), state.backlight_auto_off);
    worker.dispose().unwrap();
}

#[test]
fn a_usb_keyboard_that_takes_auto_off_takes_the_brightness_that_went_with_it() {
    // PH717-71 (issue #8): its Darfon keyboard answered auto-off, which left the firmware's brightness light nothing to
    // go through, so every change was "rejected". The PH717-71's 9A1A and 9A1B now have USB lighting of their own, so
    // this keeps the case with another Darfon keyboard that has none (0ABA).
    let lights = open(&bus_with(FakeUsbKeyboard::new(0x0D62, 0x0ABA)), "Predator PH717-71");

    let caps = lights.merge(&DeviceCapabilities {
        lights: vec![EcKeyboardBrightness::describe()],
        keyboard: KeyboardCapabilities {
            backlight_hotkey: Some(0x84),
            ..Default::default()
        },
        ..DeviceCapabilities::none()
    });

    assert!(caps.lights.is_empty());
    assert!(caps.keyboard.usb_backlight_timeout);
}

#[test]
fn magforce_keys_come_with_the_models_that_have_them_or_when_turned_on() {
    let keyboard = FakeUsbKeyboard::new(0x05AF, 0x667A);
    let bus = bus_with(keyboard.clone());

    {
        let helios = open(&bus, "Predator PH16-73");
        let caps = helios.merge(&ec_lights());
        let mags: Vec<_> = caps
            .lights
            .iter()
            .filter(|l| l.location == LightingLocation::MagKey)
            .collect();
        assert_eq!(1, mags.len());
        let mag = mags[0];
        assert_eq!(usb::MAG_KEYS.to_vec(), mag.keys);
        assert!(mag.traits(LightingEffect::Swiping).is_some()); // the 2025 list
        let worker = LightingWorker::new();
        let backends = helios.create_backends(&worker, std::slice::from_ref(mag));
        assert_eq!(1, backends.len());
        let applied = backends[0].apply(&LightingSettings {
            effect: LightingEffect::PerKey,
            key_colors: BTreeMap::from([("KeyD".to_owned(), "#0000FF".to_owned())]),
            ..Default::default()
        });
        assert!(applied.wait().unwrap());
        let k = keyboard.state();
        assert_eq!(1, k.data.len());
        assert_eq!("000000FF000000FF000000FF", hex(&k.data[0][36..48]));
        assert_eq!("13000008", hex(&k.commands[k.commands.len() - 2][..4]));
        assert_eq!("08024F05", hex(&k.commands[k.commands.len() - 1][..4]));
        drop(k);
        worker.dispose().unwrap();
        helios.close();
    }

    let other = open(&bus, "Predator PHN16-72");
    let caps = other.merge(&ec_lights());
    assert!(!caps.lights.iter().any(|l| l.location == LightingLocation::MagKey));
    assert!(caps.mag_key_light.is_some());
    let turned_on = CapabilityOverrides {
        mag_key: Some(true),
        ..Default::default()
    }
    .apply(&caps);
    assert!(turned_on.lights.iter().any(|l| l.location == LightingLocation::MagKey));
}

#[test]
fn darfon_lights_are_greeted_and_get_their_own_ids() {
    let info = HidDeviceInfo::new(
        r"\\?\hid#vid_0d62&pid_a00a#simulated",
        0x0D62,
        0xA00A,
        1,
        darfon::USAGE_PAGE,
        1,
        0,
        65,
        9,
    );
    let darfon = FakeHidDevice::new(info);
    let lights = open(&bus_with(darfon.clone()), "Predator PHN16-72");
    let caps = lights.merge(&ec_lights());
    let worker = LightingWorker::new();

    assert_eq!("00410100", hex(&darfon.state().writes[0][..4]));
    assert_eq!(
        vec!["Keyboard", "LightBar", "Logo", "CoverLogo", "LightBar2"],
        ids(&caps)
    );
    let bar = caps.lights.last().unwrap();
    assert!(bar.traits(LightingEffect::RowWave).is_some());
    assert!(caps.lights[3].traits(LightingEffect::Swiping).is_some()); // a 2025 logo
    let backends = lights.create_backends(&worker, std::slice::from_ref(bar));
    assert_eq!(1, backends.len());
    let racing = LightingSettings {
        effect: LightingEffect::Racing,
        speed: 5,
        brightness: 100,
        ..Default::default()
    };
    assert!(backends[0].apply(&racing).wait().unwrap());
    let features = darfon.state().features.clone();
    assert_eq!("0014", hex(&features[features.len() - 2][..2]));
    assert_eq!("0008055E0164", hex(&features[features.len() - 1][..6]));
    worker.dispose().unwrap();
}

// A 2024 Predator with HID and USB lights, the engine behind the real JSON-RPC stack.

struct Lit {
    h: Harness,
    keyboard: Arc<FakeUsbKeyboard>,
    darfon_path: String,
}

fn lit() -> Lit {
    let kyd = FakeKyd100::new(&[(0x20, (1, 0x0478))]);
    let keyboard = FakeUsbKeyboard::new(0x05AF, 0x668A);
    let darfon_info = HidDeviceInfo::new(
        r"\\?\hid#vid_0d62&pid_ba51#simulated",
        0x0D62,
        0xBA51,
        1,
        darfon::USAGE_PAGE,
        1,
        0,
        65,
        9,
    );
    let darfon_path = darfon_info.path.clone();
    let machine = SimulatedMachine::new(SimulatedModel::Predator2024);
    machine.hid.put(kyd);
    machine.hid.put(keyboard.clone());
    machine.hid.put(FakeHidDevice::new(darfon_info));
    Lit {
        h: Harness::start(machine),
        keyboard,
        darfon_path,
    }
}

#[test]
fn lights_cross_the_wire_and_per_key_colours_reach_the_keyboard() {
    let lit = lit();
    let service = lit.h.service();
    let snapshot = service.get_snapshot().unwrap();

    // The embedded controller's keyboard, light bars and logo give way.
    assert_eq!(vec!["LightBar", "Keyboard", "CoverLogo"], ids(&snapshot.capabilities));
    let keyboard = &snapshot.capabilities.lights[1];
    assert_eq!(LightingBackendKind::UsbKeyboard, keyboard.backend);
    assert_eq!(Some(KeyboardLayout::Ansi), keyboard.layout);
    assert!(keyboard.keys.iter().any(|k| k == "IntlHash"));
    assert_eq!(LightingBackendKind::Kyd100, snapshot.capabilities.lights[0].backend);
    assert!(snapshot.capabilities.lights[2].traits(LightingEffect::Neon).is_some()); // a 2024 logo
    assert!(snapshot.capabilities.mag_key_light.is_some());
    assert!(snapshot.capabilities.keyboard.usb_windows_key);
    assert!(
        snapshot.detected.diagnostics.contains("USB keyboard: 05AF:668A"),
        "{}",
        snapshot.detected.diagnostics
    );

    let settings = LightingSettings {
        effect: LightingEffect::PerKey,
        random_color: true,
        layout: Some(KeyboardLayout::Iso),
        key_colors: BTreeMap::from([("KeyA".to_owned(), "#ABCDEF".to_owned())]),
        ..Default::default()
    };
    service
        .set_lighting(&LightingConfig::default().with(&keyboard.id, settings.clone()))
        .unwrap();

    assert_eq!("ABCDEF", hex(&lit.keyboard.state().data[0][4 * 9 + 1..4 * 9 + 4])); // A is LED 9
    let stored = service
        .get_snapshot()
        .unwrap()
        .settings
        .lighting
        .get(&keyboard.id)
        .cloned()
        .unwrap();
    assert_eq!(settings, stored);
    let darker = BTreeMap::from([("KeyA".to_owned(), "#000000".to_owned())]);
    assert_ne!(
        LightingSettings {
            key_colors: darker,
            ..settings
        },
        stored
    );
}

#[test]
fn magkey_override_rebuilds_with_the_light() {
    let lit = lit();
    let service = lit.h.service();
    let (_subscription, received) = events(service);

    service
        .set_overrides(&CapabilityOverrides {
            mag_key: Some(true),
            ..Default::default()
        })
        .unwrap();
    let snapshot = wait_for(&received, |e| match e {
        ServiceEvent::Rebuilt(s) => Some(s.clone()),
        _ => None,
    })
    .expect("rebuilt");

    assert!(
        snapshot
            .capabilities
            .lights
            .iter()
            .any(|l| l.location == LightingLocation::MagKey)
    );
    assert!(
        !snapshot
            .detected
            .lights
            .iter()
            .any(|l| l.location == LightingLocation::MagKey)
    );
    assert_eq!(Some(true), snapshot.settings.overrides.mag_key);
}

#[test]
fn devices_that_leave_are_rescanned_and_clients_told() {
    let lit = lit();
    let service = lit.h.service();
    let (_subscription, received) = events(service);

    lit.h.machine.hid.remove(&lit.darfon_path);
    let snapshot = wait_for(&received, |e| match e {
        ServiceEvent::Rebuilt(s) => Some(s.clone()),
        _ => None,
    })
    .expect("rebuilt");

    assert_eq!(vec!["LightBar", "Keyboard"], ids(&snapshot.capabilities));
}
