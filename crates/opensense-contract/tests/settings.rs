//! C#'s SettingsTests and ReleasedSettingsTests: the settings files round trip, fall back to defaults, upgrade, survive
//! corruption, and load from every released version without losing a value. (The released `user.json` files are the
//! app's to test.)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use opensense_contract::control::{
    ControlProfile, CurveFanSetting, FanControlMode, FanCurve, KeyboardSettings, ManualFanSetting, SafetySettings,
    anti_throttle,
};
use opensense_contract::hardware::{CapabilityOverrides, FanId, OperatingMode};
use opensense_contract::lighting::{LightingConfig, LightingDirection, LightingEffect, LightingSettings, ZoneSetting};
use opensense_contract::monitoring::ThermalLimits;
use opensense_contract::settings::{MachineSettings, RuntimeState, SettingsStore, UiSettings, UserSettings, disk_json};
use serde_json::Value;

/// A folder of the test's own, removed afterwards.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir()
            .join("OpenSense.Tests")
            .join(format!("{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn settings(&self) -> PathBuf {
        self.0.join("settings.json")
    }

    fn write(&self, text: &str) -> PathBuf {
        std::fs::write(self.settings(), text).unwrap();
        self.settings()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const KEYBOARD: &str = MachineSettings::KEYBOARD_LIGHT_ID;

#[test]
fn machine_settings_round_trip_through_json() {
    let dir = TempDir::new();
    let store = SettingsStore::<MachineSettings>::new(dir.settings());
    let original = MachineSettings {
        profile: ControlProfile {
            mode: FanControlMode::Custom,
            manual: BTreeMap::from([
                (FanId::Cpu, ManualFanSetting::new(40, true)),
                (FanId::Gpu, ManualFanSetting::new(20, false)),
            ]),
            curves: BTreeMap::from([
                (
                    FanId::Cpu,
                    CurveFanSetting::new(FanCurve::from_pairs(&[(35, 10), (70, 60), (90, 100)])),
                ),
                (
                    FanId::Gpu,
                    CurveFanSetting::new(anti_throttle::gpu(ThermalLimits::GPU_DEFAULT)),
                ),
            ]),
            auto_boost: false,
            operating_mode: Some(OperatingMode::Performance),
            safety: SafetySettings {
                restore_auto_on_exit: false,
            },
            ..Default::default()
        },
        keyboard: KeyboardSettings {
            windows_key: Some(false),
            ..Default::default()
        },
        lighting: LightingConfig::default().with(
            KEYBOARD,
            LightingSettings {
                effect: LightingEffect::Wave,
                speed: 7,
                direction: LightingDirection::Up,
                effect_color: "#00FF88".to_owned(),
                ..Default::default()
            },
        ),
        overrides: CapabilityOverrides {
            operating_modes: Some(true),
            ..Default::default()
        },
        ..Default::default()
    };

    store.save(&original).unwrap();
    let loaded = store.load();

    assert_eq!(FanControlMode::Custom, loaded.profile.mode);
    assert_eq!(ManualFanSetting::new(40, true), loaded.profile.manual_for(FanId::Cpu));
    assert_eq!(
        original.profile.curve_for(FanId::Cpu),
        loaded.profile.curve_for(FanId::Cpu)
    );
    assert_eq!(
        anti_throttle::gpu(ThermalLimits::GPU_DEFAULT),
        loaded.profile.curve_for(FanId::Gpu).curve
    );
    assert!(!loaded.profile.auto_boost);
    assert_eq!(Some(OperatingMode::Performance), loaded.profile.operating_mode);
    assert_eq!(original.profile.safety, loaded.profile.safety);
    let keyboard = loaded.lighting.get(KEYBOARD).unwrap();
    assert_eq!(LightingEffect::Wave, keyboard.effect);
    assert_eq!(LightingDirection::Up, keyboard.direction);
    assert_eq!("#00FF88", keyboard.effect_color);
    assert_eq!(None, loaded.keyboard.legacy_lighting);
    assert_eq!(MachineSettings::CURRENT_VERSION, loaded.version);
    assert_eq!(Some(false), loaded.keyboard.windows_key);
    assert_eq!(None, loaded.keyboard.lcd_overdrive);
    assert_eq!(Some(true), loaded.overrides.operating_modes);
}

#[test]
fn user_settings_round_trip_through_json() {
    let dir = TempDir::new();
    let store = SettingsStore::<UserSettings>::new(dir.settings());
    let original = UserSettings {
        ui: UiSettings {
            use_fahrenheit: true,
            theme: 2,
            close_to_tray: false,
            ..Default::default()
        },
        ..Default::default()
    };

    store.save(&original).unwrap();

    assert_eq!(original.ui, store.load().ui);
}

#[test]
fn missing_members_fall_back_to_defaults() {
    let dir = TempDir::new();
    let path = dir.write(r#"{ "Version": 1, "Profile": { "Mode": "Max" } }"#);

    let loaded = SettingsStore::<MachineSettings>::new(path).load();

    assert_eq!(FanControlMode::Max, loaded.profile.mode);
    assert!(loaded.profile.auto_boost);
    assert_eq!(
        anti_throttle::cpu(ThermalLimits::INTEL_CPU_DEFAULT),
        loaded.profile.curve_for(FanId::Cpu).curve
    );
}

#[test]
fn settings_from_a_two_fan_version_still_load_and_a_second_gpu_fan_round_trips() {
    let dir = TempDir::new();
    let path = dir.write(
        r#"{ "Version": 1, "Profile": { "Mode": "Custom",
              "Manual": { "Cpu": { "Percent": 40, "UseCurve": false }, "Gpu": { "Percent": 20, "UseCurve": true } } } }"#,
    );
    let store = SettingsStore::<MachineSettings>::new(&path);

    let loaded = store.load();
    assert_eq!(ManualFanSetting::new(40, false), loaded.profile.manual_for(FanId::Cpu));
    assert_eq!(ManualFanSetting::new(20, true), loaded.profile.manual_for(FanId::Gpu));
    assert_eq!(ManualFanSetting::default(), loaded.profile.manual_for(FanId::Gpu2));
    assert_eq!(
        anti_throttle::gpu(ThermalLimits::GPU_DEFAULT),
        loaded.profile.curve_for(FanId::Gpu2).curve
    );

    let mut manual = loaded.profile.manual.clone();
    manual.insert(FanId::Gpu2, ManualFanSetting::new(70, false));
    store
        .save(&MachineSettings {
            profile: ControlProfile {
                manual,
                ..loaded.profile.clone()
            },
            ..loaded
        })
        .unwrap();
    assert_eq!(
        ManualFanSetting::new(70, false),
        store.load().profile.manual_for(FanId::Gpu2)
    );
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"Gpu2\""));
}

#[test]
fn version_1_keyboard_lighting_moves_to_the_keyboard_light() {
    let dir = TempDir::new();
    // As OpenSense 0.2 wrote it.
    let path = dir.write(
        r##"{ "Version": 1,
              "Keyboard": { "Lighting": { "Effect": "Shifting", "Brightness": 75, "Speed": 3, "Direction": "Left", "EffectColor": "#FF8000",
                "Zones": [ { "On": true, "Color": "#102030" }, { "On": false, "Color": "#FFFFFF" } ] }, "WindowsKey": false } }"##,
    );
    let store = SettingsStore::<MachineSettings>::new(&path);

    let upgraded = store.load().upgrade();

    assert_eq!(MachineSettings::CURRENT_VERSION, upgraded.version);
    assert_eq!(None, upgraded.keyboard.legacy_lighting);
    assert_eq!(Some(false), upgraded.keyboard.windows_key);
    let keyboard = upgraded.lighting.get(KEYBOARD).expect("the keyboard's light");
    assert_eq!(LightingEffect::Shifting, keyboard.effect);
    assert_eq!(75, keyboard.brightness);
    assert_eq!(LightingDirection::Left, keyboard.direction);
    assert_eq!(ZoneSetting::new(false, "#FFFFFF"), keyboard.zone(1));

    store.save(&upgraded).unwrap();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(saved["Keyboard"].get("Lighting").is_none());
    assert_eq!("Shifting", saved["Lighting"]["Devices"]["Keyboard"]["Effect"]);
    assert_eq!(
        LightingEffect::Shifting,
        store.load().upgrade().lighting.get(KEYBOARD).unwrap().effect
    );
}

#[test]
fn corrupt_file_is_kept_aside_and_defaults_are_used() {
    let dir = TempDir::new();
    let path = dir.write("{ not json");

    let loaded = SettingsStore::<MachineSettings>::new(&path).load();

    assert_eq!(FanControlMode::Auto, loaded.profile.mode);
    assert!(dir.0.join("settings.json.bad").is_file());
}

// ---- ReleasedSettingsTests: settings files written by released versions (`fixtures/settings/<version>`, written by that
// version with every member changed from its default) load in this one without losing a value. A release that changes
// the settings adds its own folder.

/// Where today's settings keep what a release kept elsewhere: (release, path then, path now).
const MOVED: [(&str, &str, &str); 1] = [
    ("0.2.0", "Keyboard.Lighting", "Lighting.Devices.Keyboard"), // settings version 2 keeps lighting per light
];

/// What today's settings no longer keep, on purpose: overrides only settings.json could set, removed.
const DROPPED: [&str; 2] = ["Overrides.CoolBoost", "Overrides.GpuModeSwitch"];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("settings")
}

/// Every value in `node` by its path (list items by their index). Numbers as numbers: C# writes 92.0 as 92.
fn values(node: &Value, path: &str, found: &mut BTreeMap<String, String>) {
    let at = |name: &str| {
        if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}.{name}")
        }
    };
    match node {
        Value::Object(members) => members.iter().for_each(|(name, child)| values(child, &at(name), found)),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .for_each(|(i, item)| values(item, &at(&i.to_string()), found)),
        Value::Number(number) => {
            found.insert(
                path.to_owned(),
                number.as_f64().map_or_else(|| number.to_string(), |n| n.to_string()),
            );
        }
        other => {
            found.insert(path.to_owned(), other.to_string());
        }
    }
}

fn values_of(text: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    values(
        &serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap(),
        "",
        &mut found,
    );
    found
}

#[test]
fn a_file_a_release_wrote_loads_with_every_value() {
    let mut checked = 0;
    for release in std::fs::read_dir(fixtures()).unwrap().map(|e| e.unwrap().path()) {
        let release_name = release.file_name().unwrap().to_string_lossy().into_owned();
        for file in ["settings.json", "state.json"] {
            let source = release.join(file);
            if !source.is_file() {
                continue;
            }
            let dir = TempDir::new();
            let path = dir.0.join(file);
            std::fs::copy(&source, &path).unwrap();

            let now = match file {
                "settings.json" => disk_json::to_string(&SettingsStore::<MachineSettings>::new(&path).load().upgrade()),
                _ => disk_json::to_string(&SettingsStore::<RuntimeState>::new(&path).load()),
            }
            .unwrap();

            let mut bad = path.clone().into_os_string();
            bad.push(".bad");
            assert!(
                !Path::new(&bad).exists(),
                "{release_name}/{file} was taken for a corrupt one"
            );
            let now = values_of(&now);
            let mut lost = Vec::new();
            // Upgrade raises Version.
            for (at, value) in values_of(&std::fs::read_to_string(&path).unwrap()) {
                if at == "Version" || DROPPED.contains(&at.as_str()) {
                    continue;
                }
                let place = MOVED
                    .iter()
                    .find(|(r, then, _)| *r == release_name && at.starts_with(&format!("{then}.")))
                    .map_or_else(
                        || at.clone(),
                        |(_, then, moved)| format!("{moved}{}", &at[then.len()..]),
                    );
                if now.get(&place) != Some(&value) {
                    lost.push(format!(
                        "{at} = {value}, read as {}",
                        now.get(&place).map_or("nothing", String::as_str)
                    ));
                }
            }
            assert!(lost.is_empty(), "{release_name}/{file}: {lost:#?}");
            checked += 1;
        }
    }
    assert_eq!(7, checked);
}
