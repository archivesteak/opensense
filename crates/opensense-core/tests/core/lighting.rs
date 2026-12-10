//! C#'s LightingTests: the lighting service over the embedded controller's keyboard, light bars and logo (what goes out,
//! what is read back, what is refused, resume), their encodings, detection, a Predator's lights over JSON-RPC, the
//! keyboard's zone count, and adapting settings from one light to another.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::control::{ControlNotice, NoticeKind};
use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, DeviceCapabilities, KeyboardCapabilities, KeyboardEffect, KeyboardPayloadLayout,
    LightBar, LightBarId, RgbColor,
};
use opensense_contract::lighting::{
    EffectTraits, LightingBackendKind, LightingConfig, LightingDeviceInfo, LightingDirection, LightingEffect,
    LightingLocation, LightingSettings, ZoneSetting,
};
use opensense_contract::settings::MachineSettings;
use opensense_core::control::dispatcher::{DeviceDispatcher, ImmediateDispatcher};
use opensense_core::control::lighting::LightingService;
use opensense_core::engine::Machine;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::keyboard_protocol::{self as kp, KeyboardDirection};
use opensense_core::hardware::light_bar_protocol::{self as bar_protocol, LightBarEffect};
use opensense_core::hardware::logo_protocol::{self, LogoBehavior};
use opensense_core::lighting::ec::{EcKeyboard, EcLightBars, EcLogo};
use opensense_core::lighting::{EcBackend, LightingBackend};

use crate::simulated::{SharedMachine, SimulatedMachine, SimulatedModel, SimulatedTransport};
use crate::support::{FakeTime, Harness};

const WAIT: Duration = Duration::from_secs(10);
const KEYBOARD_ID: &str = MachineSettings::KEYBOARD_LIGHT_ID;

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn notices_of(service: &LightingService) -> Arc<Mutex<Vec<ControlNotice>>> {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = notices.clone();
    service.set_notice_handler(Some(Arc::new(move |n| sink.lock().unwrap().push(n))));
    notices
}

fn apply(service: &Arc<LightingService>, config: LightingConfig) {
    service.apply(config).wait_timeout(WAIT).expect("applied").unwrap();
}

// ---- LightingServiceTests

fn keyboard_caps() -> KeyboardCapabilities {
    KeyboardCapabilities {
        rgb_backlight: true,
        zones: 4,
        effects: kp::ZONED_EFFECTS.to_vec(),
        ..Default::default()
    }
}

fn dispatcher(laptop: &Arc<SimulatedTransport>) -> Arc<dyn DeviceDispatcher> {
    Arc::new(ImmediateDispatcher {
        device: AcerDevice::new(laptop.clone()),
    })
}

fn keyboard_backend(laptop: &Arc<SimulatedTransport>, caps: KeyboardCapabilities) -> Arc<dyn LightingBackend> {
    Arc::new(EcBackend::new(dispatcher(laptop), EcKeyboard::new(caps)))
}

fn create(time: Option<Arc<FakeTime>>) -> (Arc<LightingService>, Arc<SimulatedTransport>) {
    let laptop = SimulatedTransport::new(SimulatedModel::Nitro2021, 1, None);
    let service = LightingService::new(
        vec![keyboard_backend(&laptop, keyboard_caps())],
        time.map(|t| t.provider()),
    );
    (service, laptop)
}

fn keyboard_only(settings: LightingSettings) -> LightingConfig {
    LightingConfig::default().with(KEYBOARD_ID, settings)
}

fn zones(zones: &[(bool, &str)]) -> Vec<ZoneSetting> {
    zones.iter().map(|(on, color)| ZoneSetting::new(*on, *color)).collect()
}

fn neon_payload() -> [u8; 16] {
    kp::backlight_payload(
        KeyboardEffect::Neon,
        5,
        100,
        KeyboardDirection::Right,
        RgbColor::BLACK,
        KeyboardPayloadLayout::NitroSense,
    )
}

#[test]
fn keyboard_light_describes_the_ec_keyboard() {
    let device = EcKeyboard::describe(&keyboard_caps());

    assert_eq!("Keyboard", device.id);
    assert_eq!(4, device.zones);
    assert!(device.zone_switches);
    assert_eq!(kp::BRIGHTNESS_LEVELS.to_vec(), device.brightness_levels);
    assert_eq!(7, device.effects.len());
    assert!(!device.traits(LightingEffect::Neon).unwrap().color);
    let left_right = vec![LightingDirection::Left, LightingDirection::Right];
    assert_eq!(left_right, device.traits(LightingEffect::Shifting).unwrap().directions);
    assert_eq!(left_right, device.traits(LightingEffect::Wave).unwrap().directions);
    assert!(!device.traits(LightingEffect::Meteor).unwrap().direction());
    assert!(device.offers(LightingEffect::Static));
}

#[test]
fn static_colours_set_zones_brightness_and_colours() {
    let (service, laptop) = create(None);

    apply(
        &service,
        keyboard_only(LightingSettings {
            brightness: 50,
            zones: zones(&[
                (true, "#102030"),
                (false, "#FFFFFF"),
                (true, "#00FF00"),
                (true, "#0000FF"),
            ]),
            ..Default::default()
        }),
    );

    assert_eq!(Some(RgbColor::new(0x10, 0x20, 0x30)), laptop.zone_color(1));
    assert_eq!(None, laptop.zone_color(2));
    assert_eq!(Some(RgbColor::new(0, 255, 0)), laptop.zone_color(3));
    assert_eq!(KeyboardEffect::Static as u8, laptop.backlight()[0]);
    assert_eq!(50, laptop.backlight()[2]);
}

#[test]
fn zone_colours_and_switches_are_read_from_the_firmware() {
    let (service, laptop) = create(None);
    apply(
        &service,
        keyboard_only(LightingSettings {
            zones: zones(&[
                (true, "#102030"),
                (false, "#FFFFFF"),
                (true, "#00FF00"),
                (true, "#0000FF"),
            ]),
            ..Default::default()
        }),
    );

    // A new service knows nothing of what was sent: it reads what the firmware keeps.
    let fresh = LightingService::new(vec![keyboard_backend(&laptop, keyboard_caps())], None);
    let read = fresh.read().wait_timeout(WAIT).expect("read").unwrap();
    let zones = &read[KEYBOARD_ID].zones;

    assert_eq!(
        vec![true, false, true, true],
        zones.iter().map(|z| z.on).collect::<Vec<_>>()
    );
    assert_eq!(
        vec!["#102030", "#00FF00", "#0000FF"],
        [&zones[0], &zones[2], &zones[3]].map(|z| z.color.as_str())
    );
}

#[test]
fn effect_round_trips_through_the_firmware() {
    let (service, _) = create(None);

    apply(
        &service,
        keyboard_only(LightingSettings {
            effect: LightingEffect::Shifting,
            speed: 3,
            brightness: 75,
            direction: LightingDirection::Left,
            effect_color: "#FF8000".to_owned(),
            ..Default::default()
        }),
    );
    let read = service.read().wait_timeout(WAIT).expect("read").unwrap();
    let state = &read[KEYBOARD_ID];

    assert_eq!(LightingEffect::Shifting, state.effect);
    assert_eq!(3, state.speed);
    assert_eq!(75, state.brightness);
    assert_eq!(LightingDirection::Left, state.direction);
    assert_eq!("#FF8000", state.effect_color);
}

#[test]
fn keyboard_directions_go_out_as_acers_software_numbers_them() {
    for (direction, expected) in [(LightingDirection::Right, 1), (LightingDirection::Left, 2)] {
        let (service, laptop) = create(None);

        apply(
            &service,
            keyboard_only(LightingSettings {
                effect: LightingEffect::Wave,
                direction,
                ..Default::default()
            }),
        );

        assert_eq!(expected, laptop.backlight()[4], "{direction:?}");
    }
}

#[test]
fn lights_without_settings_are_left_alone() {
    let (service, laptop) = create(None);
    let before = laptop.backlight();

    apply(&service, LightingConfig::default());

    assert_eq!(before, laptop.backlight());
}

#[test]
fn unchanged_settings_are_not_sent_again_until_reapplied() {
    let (service, laptop) = create(None);
    let settings = LightingSettings {
        effect: LightingEffect::Breathing,
        effect_color: "#00FF00".to_owned(),
        ..Default::default()
    };
    apply(&service, keyboard_only(settings.clone()));

    laptop.overwrite_backlight(&neon_payload());
    apply(&service, keyboard_only(settings));
    assert_eq!(KeyboardEffect::Neon as u8, laptop.backlight()[0]);

    service.reapply().wait_timeout(WAIT).expect("reapplied").unwrap();
    assert_eq!(KeyboardEffect::Breathing as u8, laptop.backlight()[0]);
}

#[test]
fn after_a_sleep_the_lights_go_out_again_once_acers_agent_has_restored_its_own() {
    let time = FakeTime::new();
    let (service, laptop) = create(Some(time.clone()));
    apply(
        &service,
        keyboard_only(LightingSettings {
            effect: LightingEffect::Breathing,
            effect_color: "#00FF00".to_owned(),
            ..Default::default()
        }),
    );

    let resumed = service.on_resume();
    laptop.overwrite_backlight(&neon_payload());
    time.advance(Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(20));
    assert!(!resumed.is_completed()); // not while the agent may still overwrite them

    time.advance(Duration::from_secs(1));
    resumed.wait_timeout(WAIT).expect("resumed").unwrap();
    assert_eq!(KeyboardEffect::Breathing as u8, laptop.backlight()[0]);
}

#[test]
fn an_effect_the_light_lacks_is_refused_with_a_notice() {
    let laptop = SimulatedTransport::new(SimulatedModel::Nitro2021, 1, None);
    let caps = KeyboardCapabilities {
        effects: vec![KeyboardEffect::Breathing],
        ..keyboard_caps()
    };
    let service = LightingService::new(vec![keyboard_backend(&laptop, caps)], None);
    let notices = notices_of(&service);

    apply(
        &service,
        keyboard_only(LightingSettings {
            effect: LightingEffect::Wave,
            ..Default::default()
        }),
    );

    let notices = notices.lock().unwrap();
    assert_eq!(1, notices.len());
    assert_eq!(NoticeKind::LightingRejected, notices[0].kind);
    assert_eq!(Some(LightingLocation::Keyboard), notices[0].light);
}

// ---- LightBarProtocolTests

#[test]
fn layout_counts_zone_fields_that_are_not_11() {
    // 16-byte form (interface 2.91): no front/left/right bar, a rear bar of seven zones (the eighth field reads 11).
    let wide = unhex("0000000000FFFFFFFFFFFF55D50000");
    assert_eq!(
        vec![LightBar {
            id: LightBarId::Rear,
            zones: 7
        }],
        bar_protocol::decode_layout(&wide, true)
    );

    // 11-byte form: a two-zone front bar (F5: zones 3-4 absent), no left bar, an all-zero bar counts as absent.
    let narrow = unhex("0000000000F5FF0000");
    assert_eq!(
        vec![LightBar {
            id: LightBarId::Front,
            zones: 2
        }],
        bar_protocol::decode_layout(&narrow, false)
    );
}

#[test]
fn on_off_addresses_one_bar_and_leaves_the_others_alone() {
    assert_eq!(
        unhex("100000000000FFFFFF150000"),
        bar_protocol::on_off_array(LightBarId::Rear, &[true; 3], 12)
    );
    assert_eq!(
        unhex("100000000000FFFFFFFFFFFF15000000"),
        bar_protocol::on_off_array(LightBarId::Rear, &[true; 3], 16)
    );
    // Eight zones need the second byte; dark zones are 00.
    let eight = [true, false, true, false, false, false, false, true];
    assert_eq!(
        unhex("100000000000FFFFFFFFFFFF11400000"),
        bar_protocol::on_off_array(LightBarId::Rear, &eight, 16)
    );
}

#[test]
fn zone_colour_carries_the_bar_and_zone() {
    let input = bar_protocol::zone_color_input(LightBarId::Rear, 2, RgbColor::new(0xFF, 0x00, 0x80));
    assert_eq!(0x0000_0208_8000_FF00u64, input);
}

#[test]
fn effect_payload_is_predatorsense_layout_for_device_2() {
    let payload = bar_protocol::backlight_payload(LightBarEffect::Breathing, 3, 75, 1, RgbColor::new(0x00, 0xAE, 0xC7));
    assert_eq!(unhex("01034B000100AEC70302000000000000"), payload);
    // Static carries only the brightness; Wave its direction and no colour; speed stays within 1-5.
    let fixed = bar_protocol::backlight_payload(LightBarEffect::Static, 3, 50, 1, RgbColor::new(1, 2, 3));
    assert_eq!(unhex("00003200000000000302000000000000"), fixed);
    let wave = bar_protocol::backlight_payload(
        LightBarEffect::Wave,
        9,
        100,
        bar_protocol::DIRECTION_LEFT,
        RgbColor::new(1, 2, 3),
    );
    assert_eq!(unhex("03056400020000000302000000000000"), wave);
}

#[test]
fn logo_colour_then_behaviour() {
    assert_eq!(
        0x03_4B_C7_AE_00_01u64,
        logo_protocol::color_input(RgbColor::new(0x00, 0xAE, 0xC7), 75, 3)
    );
    assert_eq!(0x0001_0001u64, logo_protocol::behavior_input(LogoBehavior::Static));
    assert_eq!(0x0003_0001u64, logo_protocol::behavior_input(LogoBehavior::Breathing));
    assert_eq!(0x0004_0001u64, logo_protocol::behavior_input(LogoBehavior::Neon));
}

// ---- LightBarBackendTests

struct Predator {
    service: Arc<LightingService>,
    laptop: Arc<SimulatedTransport>,
    mirror: LightingDeviceInfo,
    logo: LightingDeviceInfo,
}

fn predator() -> Predator {
    let laptop = SimulatedTransport::new(SimulatedModel::Predator2024, 1, None);
    let device = AcerDevice::new(laptop.clone());
    let bars = device.get_light_bars(true).unwrap().unwrap();
    let dispatcher = dispatcher(&laptop);
    let mirror = EcBackend::new(dispatcher.clone(), EcLightBars::new(bars, 16));
    let logo = EcBackend::new(dispatcher, EcLogo::default());
    let (mirror_info, logo_info) = (mirror.device().clone(), logo.device().clone());
    let service = LightingService::new(vec![Arc::new(mirror), Arc::new(logo)], None);
    Predator {
        service,
        laptop,
        mirror: mirror_info,
        logo: logo_info,
    }
}

fn effects(device: &LightingDeviceInfo) -> Vec<LightingEffect> {
    device.effects.iter().map(|e| e.effect).collect()
}

#[test]
fn a_rear_bar_of_seven_zones_is_the_infinity_mirror() {
    let mirror = predator().mirror;

    assert_eq!(LightingLocation::InfinityMirror, mirror.location);
    assert_eq!(7, mirror.zones);
    assert!(mirror.zone_switches);
    use LightingEffect::*;
    assert_eq!(
        vec![Breathing, Wave, Neon, Snake, Lightning, Stack, MotionPoint, ZoomIn],
        effects(&mirror)
    );
    assert!(mirror.effects.iter().all(|e| e.max_speed == 5));
    assert_eq!(
        vec![LightingDirection::Left, LightingDirection::Right],
        mirror.traits(Wave).unwrap().directions
    );
}

#[test]
fn an_ordinary_bar_has_twinkling_but_not_the_mirrors_effects() {
    let front = EcLightBars::describe(
        &[LightBar {
            id: LightBarId::Front,
            zones: 2,
        }],
        12,
    );

    assert_eq!(LightingLocation::LightBar, front.location);
    use LightingEffect::*;
    assert_eq!(vec![Breathing, Wave, Neon, Twinkling], effects(&front));
    assert!(front.traits(Twinkling).unwrap().color);
    assert!(!front.traits(Neon).unwrap().color);
    // Before interface 2.86 Acer's software sends only a fixed on/off value, so zones can't be switched.
    assert!(
        !EcLightBars::describe(
            &[LightBar {
                id: LightBarId::Front,
                zones: 2
            }],
            8
        )
        .zone_switches
    );
}

#[test]
fn static_colours_go_zone_by_zone_and_leave_the_keyboard_alone() {
    let p = predator();
    let keyboard_before = p.laptop.backlight();
    let zones: Vec<ZoneSetting> = (0..7)
        .map(|i| ZoneSetting::new(i != 1, format!("#0000{:02X}", i * 16)))
        .collect();

    let settings = LightingSettings {
        brightness: 50,
        zones,
        ..Default::default()
    };
    apply(&p.service, LightingConfig::default().with(&p.mirror.id, settings));

    assert_eq!(Some(RgbColor::new(0, 0, 0)), p.laptop.mirror_color(1));
    assert_eq!(None, p.laptop.mirror_color(2));
    assert_eq!(Some(RgbColor::new(0, 0, 0x60)), p.laptop.mirror_color(7));
    assert_eq!(
        unhex("00003200000000000302000000000000"),
        p.laptop.light_bar_backlight()
    );
    assert_eq!(keyboard_before, p.laptop.backlight());
}

#[test]
fn an_effect_is_one_record_for_every_bar() {
    let p = predator();

    let snake = LightingSettings {
        effect: LightingEffect::Snake,
        speed: 4,
        brightness: 100,
        effect_color: "#00AEC7".to_owned(),
        ..Default::default()
    };
    apply(&p.service, LightingConfig::default().with(&p.mirror.id, snake));

    let record = p.laptop.light_bar_backlight();
    assert_eq!(LightBarEffect::Snake as u8, record[0]);
    assert_eq!(4, record[1]);
    assert_eq!(100, record[2]);
    assert_eq!(bar_protocol::BACKLIGHT_DEVICE, record[9]);
}

#[test]
fn the_mirror_refuses_twinkling() {
    let p = predator();
    let notices = notices_of(&p.service);

    let twinkling = LightingSettings {
        effect: LightingEffect::Twinkling,
        ..Default::default()
    };
    apply(&p.service, LightingConfig::default().with(&p.mirror.id, twinkling));

    let notices = notices.lock().unwrap();
    assert_eq!(1, notices.len());
    assert_eq!(Some(LightingLocation::InfinityMirror), notices[0].light);
}

#[test]
fn logo_takes_colour_brightness_and_speed_then_its_behaviour() {
    let p = predator();

    let breathing = LightingSettings {
        effect: LightingEffect::Breathing,
        speed: 3,
        brightness: 75,
        effect_color: "#00AEC7".to_owned(),
        ..Default::default()
    };
    apply(&p.service, LightingConfig::default().with(&p.logo.id, breathing));
    assert_eq!((0x03_4B_C7_AE_00_01, 0x0003_0001), p.laptop.logo());

    let neon = LightingSettings {
        effect: LightingEffect::Neon,
        speed: 5,
        brightness: 100,
        effect_color: "#00AEC7".to_owned(),
        ..Default::default()
    };
    apply(&p.service, LightingConfig::default().with(&p.logo.id, neon));
    assert_eq!((0x05_64_00_00_00_01, 0x0004_0001), p.laptop.logo());
}

fn probe_machine(machine: SimulatedMachine) -> DeviceCapabilities {
    let machine = SharedMachine(machine.share());
    let device = AcerDevice::new(machine.open_firmware().unwrap());
    probe(&device, Some(&machine.read_smbios()), machine.model().as_deref(), None).unwrap()
}

#[test]
fn detection_finds_the_predators_lights_and_none_on_an_an515_57() {
    let caps = probe_machine(SimulatedMachine::new(SimulatedModel::Predator2024));

    let locations: Vec<_> = caps.lights.iter().map(|l| l.location).collect();
    assert_eq!(
        vec![
            LightingLocation::Keyboard,
            LightingLocation::InfinityMirror,
            LightingLocation::Logo
        ],
        locations
    );
    assert_eq!(
        vec![LightBar {
            id: LightBarId::Rear,
            zones: 7
        }],
        caps.light_bars
    );
    assert_eq!(16, caps.keyboard.led_array_length);
    assert!(
        caps.diagnostics.contains("GetGamingLED(0x10) = status 0"),
        "{}",
        caps.diagnostics
    );

    let nitro = probe_machine(SimulatedMachine::new(SimulatedModel::Nitro2021));
    assert_eq!(
        vec![LightingLocation::Keyboard],
        nitro.lights.iter().map(|l| l.location).collect::<Vec<_>>()
    );
    assert!(nitro.light_bars.is_empty());
    assert!(
        nitro.diagnostics.contains("GetGamingLED(0x10) = status 2, no layout"),
        "{}",
        nitro.diagnostics
    );
}

// ---- PredatorLightingIpcTests

#[test]
fn every_light_crosses_the_wire_and_is_applied() {
    let h = Harness::start(SimulatedMachine::new(SimulatedModel::Predator2024));
    let service = h.service();
    let snapshot = service.get_snapshot().unwrap();

    let ids: Vec<_> = snapshot.capabilities.lights.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(vec!["Keyboard", "InfinityMirror", "Logo"], ids);
    assert_eq!(
        vec![LightBar {
            id: LightBarId::Rear,
            zones: 7
        }],
        snapshot.capabilities.light_bars
    );
    let mirror = &snapshot.capabilities.lights[1];
    assert_eq!(5, mirror.traits(LightingEffect::Lightning).unwrap().max_speed);
    // The keyboard can be read at start; the light bars and the logo can't.
    assert_eq!(
        vec!["Keyboard"],
        snapshot.lighting.as_ref().unwrap().keys().collect::<Vec<_>>()
    );

    let config = LightingConfig::default()
        .with(
            "InfinityMirror",
            LightingSettings {
                effect: LightingEffect::Stack,
                speed: 2,
                ..Default::default()
            },
        )
        .with(
            "Logo",
            LightingSettings {
                effect: LightingEffect::Neon,
                ..Default::default()
            },
        );
    service.set_lighting(&config).unwrap();

    let settings = service.get_snapshot().unwrap().settings.lighting;
    assert_eq!(LightingEffect::Stack, settings.get("InfinityMirror").unwrap().effect);
    assert_eq!(LightingEffect::Neon, settings.get("Logo").unwrap().effect);
}

// ---- KeyboardZoneTests

fn probe_records(records: &[AcerSmbiosRecord]) -> DeviceCapabilities {
    let laptop = SimulatedTransport::new(SimulatedModel::Predator2024, 1, None);
    let smbios = AcerSmbios::new(Some(2), Some(0x5B), records.to_vec(), Vec::new());
    probe(&AcerDevice::new(laptop), Some(&smbios), None, None).unwrap()
}

#[test]
fn the_zone_count_is_the_one_the_bios_names() {
    let record = AcerSmbiosRecord::new;
    // The firmware drops a fourth zone unless SMBIOS record 0x08 says 4, so a 3-zone keyboard must not show one.
    assert_eq!(3, probe_records(&[record(0x08, 3), record(0x0A, 2)]).keyboard.zones);
    assert_eq!(4, probe_records(&[record(0x08, 4), record(0x0A, 2)]).keyboard.zones);
    assert_eq!(1, probe_records(&[record(0x08, 1), record(0x0A, 2)]).keyboard.zones);
    assert_eq!(4, probe_records(&[record(0x0A, 2)]).keyboard.zones);

    // 0 is a per-key keyboard, which the zoned controls don't reach.
    let per_key = probe_records(&[record(0x08, 0), record(0x0A, 2)]);
    assert!(!per_key.keyboard.rgb_backlight);
    assert!(
        !per_key
            .lights
            .iter()
            .any(|l| l.backend == LightingBackendKind::EcKeyboard)
    );
}

// ---- LightingSettingsTests

fn logo() -> LightingDeviceInfo {
    LightingDeviceInfo {
        zones: 1,
        effects: vec![EffectTraits {
            min_speed: 1,
            max_speed: 5,
            ..EffectTraits::new(LightingEffect::Breathing, true, true)
        }],
        brightness_levels: vec![0, 50, 100],
        ..LightingDeviceInfo::new("Logo", LightingLocation::Logo, LightingBackendKind::EcLogo)
    }
}

#[test]
fn adapting_keeps_an_effect_the_other_light_has_within_its_ranges() {
    let keyboard = LightingSettings {
        effect: LightingEffect::Breathing,
        speed: 9,
        brightness: 75,
        effect_color: "#00FF00".to_owned(),
        ..Default::default()
    };

    let adapted = keyboard.adapt_to(&logo());

    assert_eq!(LightingEffect::Breathing, adapted.effect);
    assert_eq!(5, adapted.speed);
    assert!(logo().brightness_levels.contains(&adapted.brightness));
    assert_eq!("#00FF00", adapted.effect_color);
    assert_eq!(1, adapted.zones.len());
}

#[test]
fn adapting_an_effect_the_other_light_lacks_gives_its_colour_as_static() {
    let keyboard = LightingSettings {
        effect: LightingEffect::Wave,
        effect_color: "#123456".to_owned(),
        ..Default::default()
    };

    let adapted = keyboard.adapt_to(&logo());

    assert_eq!(LightingEffect::Static, adapted.effect);
    assert_eq!(vec![ZoneSetting::new(true, "#123456")], adapted.zones);
}

#[test]
fn adapting_static_zones_uses_the_first_lit_zone_when_the_counts_differ() {
    let keyboard = LightingSettings {
        zones: zones(&[
            (false, "#FFFFFF"),
            (true, "#FF0000"),
            (true, "#00FF00"),
            (true, "#0000FF"),
        ]),
        ..Default::default()
    };

    let adapted = keyboard.adapt_to(&logo());

    assert_eq!(vec![ZoneSetting::new(true, "#FF0000")], adapted.zones);
}

/// C# compared records' zone lists by reference and needed `SameAs`; here equality is by contents.
#[test]
fn settings_compare_by_zone_contents() {
    let a = LightingSettings::default();
    let b = LightingSettings {
        zones: a.zones.clone(),
        ..a.clone()
    };

    assert_eq!(a, b);
    assert_ne!(
        a,
        LightingSettings {
            zones: vec![ZoneSetting::new(false, "#000000")],
            ..b
        }
    );
}
