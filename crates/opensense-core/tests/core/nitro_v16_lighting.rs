//! C#'s NitroV16LightingTests: the Nitro V 16 BIOSes' keyboard lighting (docs/PROTOCOL.md "Nitro V 16 BIOSes"): which
//! route each one's keyboard takes, writes that keep what the firmware holds, read-back, USB keyboard settings, and
//! optional HID parts that fail.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use opensense_contract::hardware::{
    AcerSmbios, AcerSmbiosRecord, CapabilityOverrides, DeviceCapabilities, KeyboardCapabilities, RgbColor, SensorId,
};
use opensense_contract::lighting::{LightingBackendKind, LightingEffect, LightingSettings, ZoneSetting};
use opensense_core::Error;
use opensense_core::Result;
use opensense_core::control::dispatcher::ImmediateDispatcher;
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acer_protocol;
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_profile::AcerFirmwareProfile;
use opensense_core::hardware::hid::bus::{HidBus, HidChanged, HidDevice, HidDeviceInfo};
use opensense_core::hardware::hid::ec_hid::EcHidDevice;
use opensense_core::hardware::keyboard_protocol as kp;
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport};
use opensense_core::lighting::ec::{EcKeyboard, EcKeyboardBrightness};
use opensense_core::lighting::hid::HidLights;
use opensense_core::lighting::{EcBackend, EcLight, LightingBackend};

use crate::fake_hid::{FakeEcHid, FakeHidBus, FakeKyd100, FakeUsbKeyboard, SharedHid, no_sleep};
use crate::fakes::{FakeFirmware, bytes, int, lock, outputs};
use crate::recovery::fault;

fn rgb() -> KeyboardCapabilities {
    KeyboardCapabilities {
        rgb_backlight: true,
        zones: 4,
        effects: kp::ZONED_EFFECTS.to_vec(),
        ..Default::default()
    }
}

/// What [`LightingFirmware`] holds beyond the fake firmware's own.
struct Lighting {
    /// The keyboard's backlight record.
    record: Vec<u8>,
    /// Zone colours by zone (1..4).
    colors: BTreeMap<i32, RgbColor>,
    /// The zone switch (`SetGamingLED`) refuses: these BIOSes have none.
    reject_zones: bool,
    /// Backlight auto-off's brightness and seconds.
    timeout: (i32, i32),
}

/// A Nitro V 16's firmware as far as its keyboard goes: the backlight record, zone colours, the auto-off function, and
/// optionally no zone switch; everything else the fake firmware answers (with modes and the CoolBoost stub).
struct LightingFirmware {
    base: Arc<FakeFirmware>,
    state: Mutex<Lighting>,
}

impl LightingFirmware {
    fn new() -> Arc<LightingFirmware> {
        LightingFirmware::with(|_| {})
    }

    fn with(setup: impl FnOnce(&mut Lighting)) -> Arc<LightingFirmware> {
        let mut state = Lighting {
            record: vec![1, 5, 75, 0, 1, 0x12, 0x34, 0x56, 0x2A, 0, 0, 0, 0, 0, 0, 0],
            colors: BTreeMap::new(),
            reject_zones: false,
            timeout: (75, 30),
        };
        setup(&mut state);
        let base = FakeFirmware::with(|s| {
            s.supports_modes = true;
            s.supports_cool_boost = true;
        });
        Arc::new(LightingFirmware {
            base,
            state: Mutex::new(state),
        })
    }

    fn state(&self) -> MutexGuard<'_, Lighting> {
        lock(&self.state)
    }

    /// Whether anything was sent through `method`, as a plain or an array call.
    fn wrote(&self, method: &str) -> bool {
        let base = self.base.state();
        base.writes().iter().any(|c| c.0 == method) || base.array_calls.iter().any(|c| c.0 == method)
    }

    fn zone(mask: u64) -> i32 {
        (1..=4).find(|i| mask & (1 << (i - 1)) != 0).expect("a zone")
    }
}

impl WmiTransport for LightingFirmware {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        self.base.is_class_available(class)
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        let mut s = self.state();
        if method == "GetFunction" && input == kp::backlight_timeout_query(0x84) {
            return Ok(((s.timeout.0 as u64) << 32) | ((s.timeout.1 as u64) << 40));
        }
        if method == "SetFunction" && input & 0xFF_FFFF == kp::backlight_timeout_input(0x84, 0, 0) & 0xFF_FFFF {
            s.timeout = (
                kp::backlight_brightness_value(input),
                kp::backlight_timeout_value(input),
            );
            return Ok(0);
        }
        if method == "GetGamingRgbKb" {
            return Ok(match s.colors.get(&Self::zone(input)) {
                Some(color) => kp::zone_color_input(1, *color) & !0xFF,
                None => 1,
            });
        }
        if method == "SetGamingRgbKb" {
            s.colors.insert(Self::zone(input & 0xFF), kp::zone_color_value(input));
            drop(s);
            self.base.invoke(class, method, input)?;
            return Ok(0);
        }
        if method == "SetGamingLED" && s.reject_zones {
            return Err(Error::other("Unsupported zone setter must not be called."));
        }
        drop(s);
        self.base.invoke(class, method, input)
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        if method == "SetGamingKBBacklight" {
            self.state().record = input.unwrap().to_vec();
        }
        if method == "SetGamingLED" && self.state().reject_zones {
            return Err(Error::other("Unsupported zone setter must not be called."));
        }
        self.base.invoke_array(class, method, input)
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        let s = self.state();
        match method {
            "GetGamingKBBacklight" => Ok(outputs(&[("gmReturn", int(0)), ("gmOutput", bytes(&s.record))])),
            "GetGamingLED" => Ok(outputs(&[("gmOutput", int(if s.reject_zones { 1 } else { 15 << 40 }))])),
            _ => {
                drop(s);
                self.base.invoke_named(class, method, inputs)
            }
        }
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        self.base.read_strings(class, property)
    }

    fn has_array_input(&self, class: &str, method: &str) -> Result<bool> {
        self.base.has_array_input(class, method)
    }
}

fn device(firmware: &Arc<LightingFirmware>, model: Option<&str>) -> AcerDevice {
    AcerDevice {
        firmware_profile: AcerFirmwareProfile::for_model(model, None, false),
        ..AcerDevice::new(firmware.clone())
    }
}

fn smbios(records: &[(u8, u16)]) -> AcerSmbios {
    let records = records
        .iter()
        .map(|(id, value)| AcerSmbiosRecord::new(*id, *value))
        .collect();
    AcerSmbios::new(None, None, records, Vec::new())
}

fn probed(firmware: &Arc<LightingFirmware>, model: &str, records: Option<&[(u8, u16)]>) -> DeviceCapabilities {
    let smbios = records.map(smbios);
    probe(&device(firmware, Some(model)), smbios.as_ref(), Some(model), None).unwrap()
}

fn backend<L: EcLight>(firmware: &Arc<LightingFirmware>, light: L) -> EcBackend<L> {
    EcBackend::new(
        Arc::new(ImmediateDispatcher {
            device: device(firmware, None),
        }),
        light,
    )
}

fn applied(backend: &dyn LightingBackend, settings: LightingSettings) -> bool {
    backend.apply(&settings).wait().unwrap()
}

#[test]
fn unreviewed_dotted_bios_revision_keeps_conservative_password_length() {
    for version in ["V1.50.1", "V2.1.50"] {
        let profile = AcerFirmwareProfile::for_model(Some("ANV16-72"), Some(version), false);
        assert_eq!(16, profile.bios_password_max_length, "{version}");
    }
}

#[test]
fn mailbox_only_rgb_does_not_override_brightness_control() {
    for model in ["ANV16-A31", "ANV16-A71", "ANV16S-41", "ANV16S-61"] {
        let caps = probed(&LightingFirmware::new(), model, Some(&[(0x0A, 2)]));

        assert!(!caps.keyboard.rgb_backlight, "{model}");
        assert!(caps.keyboard.wmi_backlight_brightness, "{model}");
        assert!(
            caps.lights
                .iter()
                .any(|l| l.backend == LightingBackendKind::EcKeyboardBrightness && l.zones == 0),
            "{model}"
        );
        assert!(
            !caps.lights.iter().any(|l| l.backend == LightingBackendKind::EcKeyboard),
            "{model}"
        );
    }
}

#[test]
fn unsupported_wmi_controls_stay_disabled_even_with_smbios_rgb_and_overrides() {
    for model in ["ANV16-72", "ANV16-I31"] {
        let caps = probed(&LightingFirmware::new(), model, Some(&[(0x0A, 2), (0x0F, 1)]));
        let forced = CapabilityOverrides {
            operating_modes: Some(true),
            ..Default::default()
        }
        .apply(&caps);

        assert!(!caps.keyboard.rgb_backlight, "{model}");
        assert!(!forced.cool_boost, "{model}");
        assert!(forced.operating_modes.is_empty(), "{model}");
    }
}

#[test]
fn the_anv16_41s_rgb_zones_are_driven_though_its_bios_reports_a_single_colour() {
    // Record 0x0A is 1 on every ANV16-41 (a fixed default), yet its EC drives effects, colours and zones.
    let caps = probed(&LightingFirmware::new(), "ANV16-41", Some(&[(0x08, 4), (0x0A, 1)]));

    assert!(caps.keyboard.rgb_backlight);
    assert_eq!(4, caps.keyboard.zones);
    assert!(!caps.keyboard.zone_switches);
    assert!(caps.lights.iter().any(|l| l.backend == LightingBackendKind::EcKeyboard));
}

#[test]
fn modes_are_offered_and_the_coolboost_stub_is_not() {
    // Function 7 answers status 0 on these, but nothing acts on it; the modes work. CoolBoost doesn't come back when the
    // user turns them off either.
    for model in ["ANV16-41", "ANV16-42", "ANV16-A31"] {
        let caps = probed(&LightingFirmware::new(), model, None);
        let modes_off = CapabilityOverrides {
            operating_modes: Some(false),
            ..Default::default()
        }
        .apply(&caps);

        assert!(!caps.cool_boost, "{model}");
        assert!(!modes_off.cool_boost, "{model}");
        assert!(!caps.operating_modes.is_empty(), "{model}");
    }
}

#[test]
fn reviewed_v16_sensor_mask_prevents_extra_queries_and_absent_system_fan() {
    let firmware = LightingFirmware::new();
    let caps = probed(&firmware, "ANV16-42", None);

    let gpu2 = [
        acer_protocol::sensor_read_input(SensorId::Gpu2FanSpeed),
        acer_protocol::sensor_read_input(SensorId::Gpu2Temperature),
    ];
    assert!(
        !firmware
            .base
            .state()
            .calls
            .iter()
            .any(|c| c.0 == "GetGamingSysInfo" && gpu2.contains(&c.1))
    );
    assert!(!caps.sensors.contains(&SensorId::SystemFanSpeed));
}

#[test]
fn brightness_only_write_preserves_existing_fields_and_selects_keyboard() {
    let firmware = LightingFirmware::new();
    let before = firmware.state().record.clone();
    let caps = KeyboardCapabilities {
        wmi_backlight_brightness: true,
        ..Default::default()
    };
    let backend = backend(&firmware, EcKeyboardBrightness::new(caps));

    let meteor = LightingSettings {
        effect: LightingEffect::Meteor,
        brightness: 62,
        effect_color: "#FFFFFF".to_owned(),
        ..Default::default()
    };
    assert!(applied(&backend, meteor));

    let record = firmware.state().record.clone();
    assert_eq!(50, record[2]);
    assert_eq!(1, record[9]);
    let others = |r: &[u8]| {
        r.iter()
            .enumerate()
            .filter(|(i, _)| *i != 2)
            .map(|(_, b)| *b)
            .take(8)
            .collect::<Vec<_>>()
    };
    assert_eq!(others(&before), others(&record));
    assert!(!firmware.wrote("SetGamingLED") && !firmware.wrote("SetGamingRgbKb"));
}

#[test]
fn brightness_fallback_preserves_current_auto_off_delay() {
    let firmware = LightingFirmware::with(|s| s.timeout = (75, 90));
    let caps = KeyboardCapabilities {
        backlight_hotkey: Some(0x84),
        ..Default::default()
    };
    let backend = backend(&firmware, EcKeyboardBrightness::new(caps));

    assert!(applied(
        &backend,
        LightingSettings {
            brightness: 28,
            ..Default::default()
        }
    ));

    assert_eq!((25, 90), firmware.state().timeout);
}

#[test]
fn unsupported_zone_switch_does_not_reject_working_rgb_writes() {
    let firmware = LightingFirmware::with(|s| s.reject_zones = true);
    let backend = backend(
        &firmware,
        EcKeyboard::new(KeyboardCapabilities {
            zone_switches: false,
            ..rgb()
        }),
    );

    let zones = vec![ZoneSetting::new(true, "#123456"), ZoneSetting::new(false, "#FFFFFF")];
    assert!(applied(
        &backend,
        LightingSettings {
            zones,
            ..Default::default()
        }
    ));

    assert_eq!(Some(&RgbColor::new(0x12, 0x34, 0x56)), firmware.state().colors.get(&1));
    assert_eq!(Some(&RgbColor::BLACK), firmware.state().colors.get(&2));
    assert!(!firmware.wrote("SetGamingLED"));
}

#[test]
fn all_black_or_off_uses_brightness_zero_without_triggering_kbdf() {
    for on in [true, false] {
        let firmware = LightingFirmware::with(|s| {
            s.colors.insert(1, RgbColor::new(10, 20, 30));
        });
        let backend = backend(
            &firmware,
            EcKeyboard::new(KeyboardCapabilities {
                resets_black_static_colors: true,
                ..rgb()
            }),
        );

        let zones = vec![ZoneSetting::new(on, "#000000"); 4];
        assert!(
            applied(
                &backend,
                LightingSettings {
                    zones,
                    ..Default::default()
                }
            ),
            "{on}"
        );

        assert_eq!(0, firmware.state().record[2], "{on}");
        assert_eq!(
            Some(&RgbColor::new(10, 20, 30)),
            firmware.state().colors.get(&1),
            "{on}"
        );
        assert!(
            !firmware.wrote("SetGamingLED") && !firmware.wrote("SetGamingRgbKb"),
            "{on}"
        );
    }
}

#[test]
fn dynamic_readback_reverses_channel_correction_and_preserves_black() {
    let firmware = LightingFirmware::new();
    let backend = backend(
        &firmware,
        EcKeyboard::new(KeyboardCapabilities {
            color_adjust: vec![0.5, 1.0, 0.5],
            ..rgb()
        }),
    );
    let breathing = |color: &str| LightingSettings {
        effect: LightingEffect::Breathing,
        effect_color: color.to_owned(),
        ..Default::default()
    };

    assert!(applied(&backend, breathing("#804020")));
    assert_eq!("#804020", backend.read().wait().unwrap().unwrap().effect_color);
    assert!(applied(&backend, breathing("#000000")));
    assert_eq!("#000000", backend.read().wait().unwrap().unwrap().effect_color);
}

#[test]
fn unreadable_static_zone_mask_is_not_adopted_as_all_on_red() {
    let firmware = LightingFirmware::with(|s| s.record[0] = 0);
    let backend = backend(
        &firmware,
        EcKeyboard::new(KeyboardCapabilities {
            zone_switch_readback: false,
            ..rgb()
        }),
    );

    assert_eq!(None, backend.read().wait().unwrap());
}

#[test]
fn malformed_saved_colour_does_not_throw() {
    for color in [Some("#ZZ1122"), Some("malformed"), Some("#+12345"), None] {
        assert_eq!(RgbColor::WHITE, RgbColor::from_hex(color), "{color:?}");
    }
}

// ---- HID parts that answer only some of their settings, or fail.

/// A HID interface that leaves some of a USB keyboard's reads unanswered, or panics on every read (a fault in an
/// optional part), and counts the handles opened on it that are still open.
struct SelectiveHid {
    inner: Arc<dyn SharedHid>,
    windows_key: bool,
    auto_off: bool,
    panic_on_read: bool,
    command: Mutex<u8>,
    open: AtomicUsize,
    opened: AtomicBool,
}

impl SelectiveHid {
    fn new(inner: Arc<dyn SharedHid>, windows_key: bool, auto_off: bool, panic_on_read: bool) -> Arc<SelectiveHid> {
        Arc::new(SelectiveHid {
            inner,
            windows_key,
            auto_off,
            panic_on_read,
            command: Mutex::new(0),
            open: AtomicUsize::new(0),
            opened: AtomicBool::new(false),
        })
    }

    /// It was opened, and every handle opened on it has been closed.
    fn disposed(&self) -> bool {
        self.opened.load(Ordering::SeqCst) && self.open.load(Ordering::SeqCst) == 0
    }
}

struct SelectiveHandle {
    hid: Arc<SelectiveHid>,
    info: HidDeviceInfo,
}

impl HidDevice for SelectiveHandle {
    fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    fn get_feature(&mut self, report: &mut [u8]) -> bool {
        if self.hid.panic_on_read {
            fault("Optional HID probe failed.");
        }
        let command = *lock(&self.hid.command);
        (command != 0x83 || self.hid.windows_key)
            && (command != 0xB0 || self.hid.auto_off)
            && self.hid.inner.get_feature(report)
    }

    fn set_feature(&mut self, report: &[u8]) -> bool {
        *lock(&self.hid.command) = report.get(1).copied().unwrap_or(0);
        self.hid.inner.set_feature(report)
    }

    fn write(&mut self, report: &[u8]) -> bool {
        self.hid.inner.write(report)
    }
}

impl Drop for SelectiveHandle {
    fn drop(&mut self) {
        self.hid.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A bus with one [`SelectiveHid`].
struct SelectiveBus(Arc<SelectiveHid>);

impl HidBus for SelectiveBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        vec![self.0.inner.info()]
    }

    fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        (*device == self.0.inner.info()).then(|| {
            self.0.open.fetch_add(1, Ordering::SeqCst);
            self.0.opened.store(true, Ordering::SeqCst);
            Box::new(SelectiveHandle {
                hid: self.0.clone(),
                info: device.clone(),
            }) as Box<dyn HidDevice>
        })
    }

    fn watch(&self, _handler: Option<HidChanged>) {}
}

#[test]
fn usb_settings_are_advertised_independently() {
    for (windows_key, auto_off) in [(true, false), (false, true)] {
        let keyboard = SelectiveHid::new(FakeUsbKeyboard::new(0x05AF, 0x668A), windows_key, auto_off, false);
        let lights = HidLights::open(Arc::new(SelectiveBus(keyboard)), None, &mut |_| {}, no_sleep());
        let caps = lights.merge(&DeviceCapabilities {
            keyboard: KeyboardCapabilities {
                backlight_hotkey: Some(0x84),
                ..Default::default()
            },
            ..DeviceCapabilities::none()
        });

        assert_eq!(windows_key, caps.keyboard.usb_windows_key);
        assert_eq!(auto_off, caps.keyboard.usb_backlight_timeout);
        assert_eq!(if auto_off { None } else { Some(0x84) }, caps.keyboard.backlight_hotkey);
        lights.close();
    }
}

#[test]
fn an_opened_rgb_interface_replaces_the_wmi_brightness_fallback() {
    let bus = FakeHidBus::new();
    bus.put(FakeKyd100::new(&[(0x21, (4, 0x0008))]));
    let lights = HidLights::open(bus, Some("ANV16-A31"), &mut |_| {}, no_sleep());

    let caps = lights.merge(&DeviceCapabilities {
        lights: vec![EcKeyboardBrightness::describe()],
        ..DeviceCapabilities::none()
    });

    assert!(
        !caps
            .lights
            .iter()
            .any(|l| l.backend == LightingBackendKind::EcKeyboardBrightness)
    );
    assert!(caps.lights.iter().any(|l| l.backend == LightingBackendKind::Kyd100));
    lights.close();
}

#[test]
fn optional_hid_failure_keeps_wmi_capabilities_and_disposes_partial_lighting_open() {
    let ec = SelectiveHid::new(FakeEcHid::new(), true, true, true);
    let hid = EcHidDevice::open(Arc::new(SelectiveBus(ec)), no_sleep(), false).map(Arc::new);
    assert!(hid.is_some());
    let device = AcerDevice {
        ec_hid: hid,
        ..AcerDevice::new(FakeFirmware::new().transport())
    };
    let caps = probe(&device, None, None, None).unwrap();
    assert!(caps.firmware_present);
    assert!(caps.ec_hid.is_none());
    assert!(
        caps.diagnostics.contains("EC HID capability probe failed"),
        "{}",
        caps.diagnostics
    );

    let usb = SelectiveHid::new(FakeUsbKeyboard::new(0x05AF, 0x668A), true, true, true);
    let bus: Arc<dyn HidBus> = Arc::new(SelectiveBus(usb.clone()));
    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        HidLights::open(bus, None, &mut |_| {}, no_sleep())
    }));
    assert!(opened.is_err());
    assert!(usb.disposed());
}
