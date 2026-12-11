//! What the laptop has: the capability probe (C#'s `CapabilityProbe`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use opensense_contract::hardware::{
    AcerSmbios, ActionFunction, BatteryCapabilities, DEFAULT_OPERATING_MODES, DeviceCapabilities, EcHidCapabilities,
    FanChannel, GamingRecord, KeyboardCapabilities, LightBar, OperatingMode, SensorId,
};
use opensense_contract::lighting::LightingDeviceInfo;

use super::acer_device::AcerDevice;
use super::acer_protocol::*;
use super::acpi::{AcpiModeCode, AcpiTable};
use super::battery_protocol;
use super::firmware_profile::EcKeyboardControl;
use super::hid::ec_hid::{self, EcHidDevice, EcHidStatus};
use super::keyboard_protocol;
use super::light_bar_protocol;
use super::model_profile::AcerModelProfile;
use super::wmi::{WmiArgument, hex};
use crate::error::{Result, catch_panic};
use crate::lighting::ec::{EcKeyboard, EcKeyboardBrightness, EcLightBars, EcLogo};

/// The probe's log, which ends up in the diagnostics.
struct Log(String);

impl Log {
    fn line(&mut self, text: impl AsRef<str>) {
        self.0.push_str(text.as_ref());
        // As .NET's AppendLine on Windows.
        self.0.push_str("\r\n");
    }
}

fn hex_answer(value: Option<u64>) -> String {
    match value {
        Some(x) => format!("0x{x:X}"),
        None => "error".to_owned(),
    }
}

fn join<T: std::fmt::Display>(items: impl IntoIterator<Item = T>, separator: &str) -> String {
    items
        .into_iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(separator)
}

fn mode_names(modes: &[OperatingMode]) -> String {
    join(modes.iter().map(|m| m.name()), ", ")
}

/// What the laptop has, from the firmware's own answers, Acer's SMBIOS structures, the built-in model catalog
/// ([`AcerModelProfile`]) and what the model's reviewed BIOS is known to do (`AcerDevice::firmware_profile`). Nothing
/// written; nothing read from Acer's software. `model`: the laptop's model name, for the features Acer's software
/// offers by model. `acpi_tables`: the firmware's ACPI tables, for what its code does with each operating mode.
pub fn probe(
    device: &AcerDevice,
    smbios: Option<&AcerSmbios>,
    model: Option<&str>,
    acpi_tables: Option<&[AcpiTable]>,
) -> Result<DeviceCapabilities> {
    if !device.is_present()? {
        return Ok(DeviceCapabilities::none());
    }

    let empty = AcerSmbios::default();
    let smbios = smbios.unwrap_or(&empty);
    let catalog = AcerModelProfile::for_model(model);
    let profile = &device.firmware_profile;
    let mut log = Log(String::new());

    log.line(format!("OpenSense {} capability probe", env!("CARGO_PKG_VERSION")));
    log.line(format!(
        "Model catalog: {}; firmware profile: {}{}",
        catalog.model_code.as_deref().unwrap_or("not listed"),
        profile.model_code.as_deref().unwrap_or("generic"),
        profile
            .board
            .as_deref()
            .map(|b| format!(" ({b} board)"))
            .unwrap_or_default()
    ));
    log.line(format!(
        "SMBIOS 0xAC gaming interface: {}; records: {}",
        smbios
            .gaming_version()
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "absent".to_owned()),
        join(
            smbios
                .gaming_records
                .iter()
                .map(|r| format!("{:02X}={:X}", r.id, r.value)),
            " "
        )
    ));
    log.line(format!(
        "SMBIOS 0xAA hotkey functions (id/flag=value): {}",
        join(
            smbios
                .hotkey_functions
                .iter()
                .map(|r| format!("{:02X}/{:02X}={:X}", r.id, r.flag, r.value)),
            " "
        )
    ));
    // The interface is optional: what WMI has stays (its calls answer None rather than fail, and a fault in handling
    // its answers loses only the interface).
    let mut ec_hid = match catch_panic(|| Ok(probe_ec_hid(device.ec_hid.as_deref(), &mut log))) {
        Ok(ec_hid) => ec_hid,
        Err(error) => {
            log.line(format!("EC HID capability probe failed: {error}"));
            None
        }
    };

    // Sensors: every read answers "ok" (absent sensors read 0), so the supported-sensor bitmap decides and only its
    // sensors are read. Without one, every sensor is read and those above 0 count (older firmware); where that finds no
    // fan, the model's fan counts stand in.
    let mask_answer = device.raw(GAMING_CLASS, "GetGamingSysInfo", SUPPORTED_SENSORS_QUERY)?;
    log.line(format!("GetGamingSysInfo(0x00) = {}", hex_answer(mask_answer)));
    let listed = match mask_answer {
        Some(ma) if is_ok(ma) => decode_sensor_mask(ma),
        _ => Vec::new(),
    };
    let mut sensors = BTreeSet::new();
    let candidates: Vec<SensorId> = if listed.is_empty() {
        SensorId::ALL.to_vec()
    } else {
        listed.clone()
    };
    for id in candidates {
        let raw = device.raw(GAMING_CLASS, "GetGamingSysInfo", sensor_read_input(id))?;
        log.line(format!("sensor {:<18} raw={}", id.name(), hex_answer(raw)));
        if !listed.is_empty() || raw.is_some_and(|r| is_ok(r) && sensor_value(r) > 0) {
            sensors.insert(id);
        }
    }
    if listed.is_empty() && !FanChannel::KNOWN.iter().any(|f| sensors.contains(&f.rpm_sensor)) {
        let known = model_fan_sensors(&catalog);
        if !known.is_empty() {
            log.line(format!(
                "sensors: none found; the model's fans ({})",
                join(known.iter().map(|s| s.name()), ", ")
            ));
        }
        sensors.extend(known);
    }
    if sensors.contains(&SensorId::GpuFanSpeed) {
        sensors.insert(SensorId::GpuTemperature); // reads 0 while the dGPU sleeps, so the fallback above can miss it
    }

    // A fan is there when its RPM sensor is (as Acer's software counts them); system fans only report their speed.
    let fans: Vec<FanChannel> = FanChannel::KNOWN
        .into_iter()
        .filter(|f| sensors.contains(&f.rpm_sensor))
        .collect();

    // APGeAction function 7 is CoolBoost on some firmware and the operating mode on others (where a CoolBoost or Dust
    // Defender write would switch the mode); its sub-function 0 says which. Firmware with neither marker keeps the older
    // rule, a CoolBoost that answers, until a BIOS of its kind is read: older Nitros' answers aren't known.
    let action_class = device.transport.is_class_available(ACTION_CLASS)?;
    let function_raw = if action_class {
        device.raw(ACTION_CLASS, "GetFunction", ACTION_FUNCTION_QUERY)?
    } else {
        None
    };
    let action_function = function_raw.filter(|r| is_ok(*r)).map(action_function_kind);
    log.line(format!(
        "APGeAction function 7 raw={} ({})",
        hex_answer(function_raw),
        action_function.map(|f| f.name()).unwrap_or("no answer")
    ));
    let mode_function = action_function == Some(ActionFunction::OperatingMode);

    // CoolBoost. NitroSense offers it only on models without operating modes. On the reviewed Nitro V 16s the method
    // answers without anything behind it (a stub, or a register the EC never reads).
    let cool_raw = if action_class {
        device.raw(ACTION_CLASS, "GetFunction", COOL_BOOST_GET_INPUT)?
    } else {
        None
    };
    log.line(format!("APGeAction CoolBoost raw={}", hex_answer(cool_raw)));
    let cool_boost_unsupported = profile.wmi_cool_boost_supported == Some(false) || mode_function;
    let firmware_cool_boost = cool_raw.is_some_and(is_ok) && !cool_boost_unsupported;

    // Dust Defender (the same function, sub-function 1): every sub-function answers, byte 3 tells.
    let dust_raw = if action_class {
        device.raw(ACTION_CLASS, "GetFunction", DUST_DEFENDER_QUERY)?
    } else {
        None
    };
    let dust_status_raw = if action_class {
        device.raw(ACTION_CLASS, "GetFunction", DUST_DEFENDER_STATUS_QUERY)?
    } else {
        None
    };
    log.line(format!(
        "APGeAction Dust Defender raw={} status raw={}",
        hex_answer(dust_raw),
        hex_answer(dust_status_raw)
    ));
    let dust_defender = !mode_function && dust_raw.is_some_and(|d| is_ok(d) && dust_defender_value(d));

    // The embedded controller's fan curves (Get/SetGamingFanTable): where the firmware answers the Get, on the models
    // Acer's software sets them on. The AN515-57's firmware answers, but nothing in it reads the value.
    let fan_table_raw = device.get_fan_table_raw()?;
    log.line(format!("GetGamingFanTable = {}", hex_answer(fan_table_raw)));
    let fan_table = fan_table_raw.is_some_and(is_ok) && uses_fan_table(model);

    // Operating modes. Firmware may list modes on models where Acer's software never uses them (the AN515-57 lists
    // Quiet/Balanced/Performance/Turbo: its firmware hands them to Intel DTT's CPU profiles and NVIDIA's Dynamic Boost,
    // not to the power limit registers). Whether they are offered: the reviewed BIOS, or function 7 saying it is the
    // mode, where either settles it, else the model catalog, else SMBIOS record 0x0F, else not where the firmware has
    // CoolBoost instead. The user can still turn them on, except where the reviewed BIOS has none. Only modes the
    // firmware answers are offered.
    let mask_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::SupportedOperatingModes),
    )?;
    let mode_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::OperatingMode),
    )?;
    log.line(format!("misc SupportedOperatingModes raw={}", hex_answer(mask_raw)));
    log.line(format!("misc OperatingMode raw={}", hex_answer(mode_raw)));
    let mut firmware_modes: Vec<OperatingMode> = Vec::new();
    let decoded = mask_raw
        .filter(|m| is_ok(*m))
        .map(decode_operating_mode_mask)
        .unwrap_or_default();
    if profile.wmi_operating_modes_supported == Some(false) {
        log.line("misc operating modes: none behind them on this model's BIOS");
    } else if !decoded.is_empty() {
        firmware_modes = decoded;
    } else if mode_raw.is_some_and(|cur| is_ok(cur) && OperatingMode::from_number(misc_value(cur) as i64).is_some()) {
        firmware_modes = DEFAULT_OPERATING_MODES.to_vec();
    }
    // A listed mode the BIOS's ACPI code doesn't act on wherever it acts on Balanced does nothing on some boards (the
    // AN515-58's Turbo): not offered, not even when the user turns the modes on.
    if !firmware_modes.is_empty() {
        match AcpiModeCode::find(acpi_tables.unwrap_or(&[])) {
            None => log.line("ACPI mode code: not found (the BIOS decides elsewhere)"),
            Some(code) => {
                log.line(format!(
                    "ACPI mode code ({}), places acting on each mode: {}",
                    code.table,
                    code.describe()
                ));
                let idle: Vec<OperatingMode> = firmware_modes.iter().copied().filter(|m| !code.handles(*m)).collect();
                if !idle.is_empty() {
                    log.line(format!(
                        "=> not offered, the code doesn't act on them everywhere: {}",
                        mode_names(&idle)
                    ));
                    firmware_modes.retain(|m| !idle.contains(m));
                }
            }
        }
    }
    // Where misc 0x0B has none and function 7 says it is the operating mode (the NL16-71G), its modes are the ones.
    let mut action_modes = false;
    if firmware_modes.is_empty() && mode_function {
        let action_mode_raw = device.raw(ACTION_CLASS, "GetFunction", ACTION_MODE_QUERY)?;
        log.line(format!("APGeAction operating mode raw={}", hex_answer(action_mode_raw)));
        action_modes = action_mode_raw.is_some_and(|am| is_ok(am) && action_mode_value(am).is_some());
        if action_modes {
            firmware_modes = ACTION_MODES.to_vec();
        }
    }
    let smbios_modes = smbios.gaming(GamingRecord::OperatingModes);
    // The firmware's own word that function 7 is the mode settles it, as the reviewed BIOS's does for misc 0x0B.
    let modes_wanted = if profile.wmi_operating_modes_supported == Some(true) || action_modes {
        Some(true)
    } else {
        catalog.operating_modes.or(smbios_modes.map(|sm| sm == 1))
    };
    let mut modes = match modes_wanted {
        Some(false) => Vec::new(),
        Some(true) => firmware_modes.clone(),
        None if firmware_cool_boost => Vec::new(),
        None => firmware_modes.clone(),
    };
    // Where the embedded controller's HID interface sets the mode, its list is the one Acer's software offers.
    if let Some(hid) = ec_hid.as_ref().filter(|h| !h.modes.is_empty()) {
        firmware_modes = hid.modes.clone();
        modes = hid.modes.clone();
        action_modes = false;
    }
    let modes_unsupported = profile.wmi_operating_modes_supported == Some(false) && firmware_modes.is_empty();

    // GPU MUX switch.
    let gpu_support_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::GpuModeSupport),
    )?;
    let gpu_mode_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::GpuMode),
    )?;
    log.line(format!("misc GpuModeSupport raw={}", hex_answer(gpu_support_raw)));
    log.line(format!("misc GpuMode raw={}", hex_answer(gpu_mode_raw)));
    // A bit per mode: 1 hybrid, 2 discrete only, 4 automatic selection. The BIOSes seen answer 3 or 7. Without an answer
    // there is no switch: the AN515-45's SMM code writes a misc 2 value into the EC's own flags. Misc 2 must answer too,
    // with something other than 0xFF (a setting the firmware hasn't): the ANV15-51 ZYQ's misc 9 can answer 7 while its
    // misc 2 answers 0xFF and every write is refused.
    let gpu_modes = gpu_support_raw.filter(|g| is_ok(*g)).map(misc_value).unwrap_or(0);
    let gpu_switch = (gpu_modes & 3) == 3 && gpu_mode_raw.is_some_and(|gm| is_ok(gm) && misc_value(gm) != 0xFF);
    let gpu_automatic = gpu_switch && (gpu_modes & 4) != 0;

    let cool_boost = firmware_cool_boost && modes.is_empty();

    let ec_hid_backlight = ec_hid.as_ref().is_some_and(|h| h.backlight_timeout);
    let keyboard = probe_keyboard(
        device,
        smbios,
        &catalog,
        model,
        action_class,
        ec_hid_backlight,
        &mut log,
    )?;
    let mut lights: Vec<LightingDeviceInfo> = Vec::new();
    // Brightness alone: through the backlight record, or the auto-off function's brightness, except where the reviewed
    // BIOS has nothing behind the keyboard's WMI methods (ANV16-72, PH717-71: auto-off works, its brightness byte is
    // ignored).
    if keyboard.rgb_backlight {
        lights.push(EcKeyboard::describe(&keyboard));
    } else if keyboard.wmi_backlight_brightness
        || (profile.keyboard_control != EcKeyboardControl::Unsupported
            && (keyboard.backlight_hotkey.is_some() || keyboard.ec_hid_backlight_timeout))
    {
        lights.push(EcKeyboardBrightness::describe());
    }

    // Light bars where SMBIOS record 0x17 says the embedded controller has them; the lid logo where
    // GetGamingLEDBehavior(1) answers with status 0 (AN515-57: no bars, status 2; no logo, status 1).
    let layout = device.light_bar_layout()?;
    log.line(format!(
        "GetGamingLED(0x10) = {}",
        match &layout {
            Some((status, data)) => format!(
                "status {status}, {}",
                data.as_deref().map(hex).unwrap_or_else(|| "no layout".to_owned())
            ),
            None => "error".to_owned(),
        }
    ));
    let light_bars: Vec<LightBar> = match &layout {
        Some((0, Some(bytes))) if smbios.has_ec_light_bars() => {
            light_bar_protocol::decode_layout(bytes, smbios.led_array_length() >= 16)
        }
        _ => Vec::new(),
    };
    if !light_bars.is_empty() {
        lights.push(EcLightBars::describe(&light_bars, smbios.led_array_length()));
    }
    let logo_raw = device.raw(GAMING_CLASS, "GetGamingLEDBehavior", super::logo_protocol::GROUP)?;
    log.line(format!("GetGamingLEDBehavior(0x1) = {}", hex_answer(logo_raw)));
    if logo_raw.is_some_and(is_ok) {
        lights.push(EcLogo::describe());
    }

    // Battery charge limit and calibration (BatteryControl); power-off USB charging (APGeAction function 4).
    let battery_outputs = if device.transport.is_class_available(BATTERY_CLASS)? {
        device.call(
            BATTERY_CLASS,
            "GetBatteryHealthControlStatus",
            &battery_protocol::status_arguments(),
        )?
    } else {
        None
    };
    log.line(format!(
        "BatteryControl status = {}",
        battery_outputs
            .as_ref()
            .map(|o| o.to_string())
            .unwrap_or_else(|| "error".to_owned())
    ));
    let battery_status = battery_outputs.as_ref().and_then(battery_protocol::decode_status);
    let battery = BatteryCapabilities {
        charge_limit: battery_status.is_some_and(|s| s.health_mode_supported),
        calibration: battery_status.is_some_and(|s| s.calibration_supported),
    };
    let usb_raw = if action_class {
        device.raw(ACTION_CLASS, "GetFunction", USB_CHARGING_QUERY)?
    } else {
        None
    };
    log.line(format!("APGeAction USB charging raw={}", hex_answer(usb_raw)));
    let usb_charging = usb_raw.is_some_and(is_ok);
    let boost_raw = device.raw(GAMING_CLASS, "GetGamingSysInfo", BATTERY_STATUS_QUERY)?;
    log.line(format!("GetGamingSysInfo(0x02) = {}", hex_answer(boost_raw)));
    // A flag that answers may still be a constant (the NL16-71G's 0): the control loop lets it hold the modes back only
    // once it has been seen on.
    let wmi_battery_boost = boost_raw.is_some_and(is_ok);
    if !profile.ec_hid_power_status_live
        && let Some(hid) = ec_hid.as_mut()
    {
        if wmi_battery_boost {
            hid.battery_boost = false;
            log.line("EC HID power status: cached on this BIOS; using WMI battery-boost and ignoring ModeLimit");
        } else {
            log.line("EC HID power status: cached on this BIOS; ignoring ModeLimit");
        }
    }
    let hid_battery_boost = ec_hid.as_ref().is_some_and(|h| h.battery_boost);
    let battery_boost_flag = wmi_battery_boost || hid_battery_boost;

    // The boot animation and sound (misc 6). Firmware without one answers too (AN515-57: 1), and nothing else tells the
    // models apart, so it is offered wherever the firmware answers, as Acer's software does.
    let boot_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::BootAnimation),
    )?;
    log.line(format!("GetGamingMiscSetting(0x06) = {}", hex_answer(boot_raw)));
    let boot_animation = boot_raw.is_some_and(|br| is_ok(br) && matches!(misc_value(br), 0 | 1));

    // The BIOS setup's "Customize POST animation" (misc 8), which shows the picture in \EFI\OEM at power-on. Where it
    // answers 0 or 1 the firmware has the custom boot logo, whatever SMBIOS record 0x0D says (AN515-57: 0 there, yet the
    // setting is on and the firmware reads the picture); ids the firmware lacks answer 0xFF.
    let custom_logo_raw = device.raw(
        GAMING_CLASS,
        "GetGamingMiscSetting",
        misc_get_input(MiscSetting::CustomBootLogo),
    )?;
    log.line(format!("GetGamingMiscSetting(0x08) = {}", hex_answer(custom_logo_raw)));
    let custom_boot_logo_switch = custom_logo_raw.is_some_and(|cl| is_ok(cl) && matches!(misc_value(cl), 0 | 1));

    // The BIOS's own settings: the two classes (MOF version 2.94 on the PHN16-73), not read here.
    let bios_settings = device.has_bios_settings()?;
    log.line(format!(
        "BIOS settings classes: {}",
        if bios_settings { "True" } else { "False" }
    ));

    // Extra read-only probes that help map new models.
    for (method, input) in [
        ("GetGamingFanBehavior", 0x1u64),
        ("GetGamingFanBehavior", 0x8),
        ("GetGamingFanBehavior", 0x9),
        ("GetGamingFanBehavior", 0x10),
        ("GetGamingFanBehavior", 0x19),
        ("GetGamingFanSpeed", 0x1),
        ("GetGamingFanSpeed", 0x4),
        ("GetGamingFanSpeed", 0x5),
    ] {
        log.line(format!(
            "{method}(0x{input:X}) = {}",
            hex_answer(device.raw(GAMING_CLASS, method, input)?)
        ));
    }

    let yes = |b: bool| if b { "True" } else { "False" };
    log.line(format!("=> sensors: {}", join(sensors.iter().map(|s| s.name()), ", ")));
    let mut fan_line = format!(
        "=> fans: {}; Dust Defender: {}; fan table: {}",
        join(
            fans.iter().map(|f| if f.controllable() {
                f.name.to_string()
            } else {
                format!("{} (speed only)", f.name)
            }),
            ", "
        ),
        yes(dust_defender),
        yes(fan_table)
    );
    if profile.fixed_fan_speeds {
        fan_line.push_str("; Custom speeds are the fans' own");
        if profile.minimum_fixed_fan_speed > 0 {
            let _ = write!(fan_line, ", at least {} %", profile.minimum_fixed_fan_speed);
        }
    }
    log.line(fan_line);
    let mut mode_line = format!(
        "=> operating modes: {}",
        if modes.is_empty() {
            "none".to_owned()
        } else {
            mode_names(&modes)
        }
    );
    if !firmware_modes.is_empty() {
        mode_line.push_str(if ec_hid.as_ref().is_some_and(|h| !h.modes.is_empty()) {
            " (EC HID)"
        } else if action_modes {
            " (APGeAction function 7)"
        } else {
            " (misc 0x0B)"
        });
        if modes.is_empty() {
            let _ = write!(
                mode_line,
                "; firmware lists {}, off by default on this model",
                mode_names(&firmware_modes)
            );
        }
    }
    log.line(mode_line);
    log.line(format!(
        "=> CoolBoost: {}{}, GPU mode switch: {}{}",
        yes(cool_boost),
        if mode_function {
            " (function 7 is the operating mode here)"
        } else if cool_boost_unsupported {
            " (nothing behind it on this model's BIOS)"
        } else {
            ""
        },
        yes(gpu_switch),
        if gpu_automatic {
            " (with automatic selection)"
        } else {
            ""
        }
    ));
    log.line(format!(
        "=> keyboard: rgb={} zones={} effects={} ledArray={} layout={} brightness={} zoneSwitches={}/{} autoOff={}{} \
         winKey={} overdrive={} fnLock={}",
        yes(keyboard.rgb_backlight),
        keyboard.zones,
        join(keyboard.effects.iter().map(|e| e.name()), ","),
        keyboard.led_array_length,
        keyboard.payload_layout.name(),
        yes(keyboard.wmi_backlight_brightness),
        yes(keyboard.zone_switches),
        yes(keyboard.zone_switch_readback),
        yes(keyboard.backlight_auto_off()),
        keyboard
            .backlight_hotkey
            .map(|hk| format!(" (0x{hk:02X})"))
            .unwrap_or_default(),
        yes(keyboard.windows_key),
        yes(keyboard.lcd_overdrive),
        yes(keyboard.fn_lock)
    ));
    log.line(format!(
        "=> lights: {}; light bars: {}",
        if lights.is_empty() {
            "none".to_owned()
        } else {
            join(lights.iter().map(|l| format!("{} ({} zones)", l.id, l.zones)), ", ")
        },
        if light_bars.is_empty() {
            "none".to_owned()
        } else {
            join(light_bars.iter().map(|b| format!("{} {}", b.id.name(), b.zones)), ", ")
        }
    ));
    log.line(format!(
        "=> battery: charge limit={} calibration={}; USB charging when off: {}; battery-boost flag: {}{}",
        yes(battery.charge_limit),
        yes(battery.calibration),
        yes(usb_charging),
        if hid_battery_boost {
            "EC HID"
        } else if wmi_battery_boost {
            if boost_raw.is_some_and(battery_boost_value) {
                "on"
            } else {
                "off"
            }
        } else {
            "absent"
        },
        if battery_boost_flag {
            " (holds the modes back once seen on)"
        } else {
            ""
        }
    ));
    log.line(match &ec_hid {
        None => "=> EC HID: none".to_owned(),
        Some(hid) => format!(
            "=> EC HID {}: modes {}; adapter={}; overclock profiles {} ({}); backlight timeout={}",
            hid.version,
            if hid.modes.is_empty() {
                "none".to_owned()
            } else {
                mode_names(&hid.modes)
            },
            yes(hid.adapter),
            hid.overclock_profiles,
            join(
                hid.gpu_offsets
                    .iter()
                    .map(|(m, o)| format!("{} +{}/+{}", m.name(), o.core_mhz, o.memory_mhz)),
                ", "
            ),
            yes(hid.backlight_timeout)
        ),
    });
    log.line(format!(
        "=> startup: boot animation={}, custom boot logo record={}, custom boot logo switch={}",
        yes(boot_animation),
        smbios
            .gaming(GamingRecord::CustomBootLogo)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "absent".to_owned()),
        yes(custom_boot_logo_switch)
    ));

    Ok(DeviceCapabilities {
        firmware_present: true,
        sensors,
        fans,
        cool_boost,
        operating_modes: modes,
        gpu_mode_switch: gpu_switch,
        diagnostics: log.0,
        firmware_operating_modes: firmware_modes,
        firmware_cool_boost,
        action_operating_modes: action_modes,
        operating_modes_unsupported: modes_unsupported,
        gpu_mode_automatic: gpu_automatic,
        keyboard,
        lights,
        light_bars,
        battery,
        usb_charging,
        boot_animation,
        bios_settings,
        bios_password_max_length: profile.bios_password_max_length,
        custom_boot_logo_switch,
        dust_defender,
        fan_table,
        fixed_fan_speeds: profile.fixed_fan_speeds,
        minimum_fixed_fan_speed: if profile.fixed_fan_speeds {
            profile.minimum_fixed_fan_speed
        } else {
            0
        },
        battery_boost_flag,
        ec_hid,
        smbios: smbios.clone(),
        ..DeviceCapabilities::default()
    })
}

/// The embedded controller's HID interface: its version, then what it answers. The modes it offers replace the WMI list
/// where its capability is 3–5 (Balanced alone, 1 or 2, is no choice). Each mode's GPU overclock profile is read here,
/// once: the firmware's own values don't change.
fn probe_ec_hid(hid: Option<&EcHidDevice>, log: &mut Log) -> Option<EcHidCapabilities> {
    let hid = hid?;
    log.line(format!("EC HID: {}", hid.info()));
    let Some(version) = hid.read_version() else {
        log.line("EC HID version: no answer");
        return None;
    };
    log.line(format!("EC HID version: {version}"));

    let mut status = |kind: EcHidStatus| {
        let value = hid.read_status(kind);
        log.line(format!(
            "EC HID status {kind:?} = {}",
            value
                .map(|v| format!("0x{v:X}"))
                .unwrap_or_else(|| "no answer".to_owned())
        ));
        value
    };
    let capability = status(EcHidStatus::ModeCapability);
    let modes = match capability {
        Some(c @ 3..=5) => ec_hid::modes(c),
        _ => Vec::new(),
    };
    let boost = status(EcHidStatus::BatteryBoost);
    let adapter = status(EcHidStatus::Adapter);
    status(EcHidStatus::ModeLimit);
    status(EcHidStatus::UsbCAdapter);
    let profiles = match status(EcHidStatus::OverclockProfiles) {
        Some(count) if count < 0xFF => count as i32,
        _ => 0,
    };

    let mut offsets = BTreeMap::new();
    for &mode in &modes {
        let Some(index) = ec_hid::overclock_profile_for(&modes, mode, profiles) else {
            continue;
        };
        let profile = hid.read_overclock_profile(index);
        log.line(format!(
            "EC HID overclock profile {index} ({}) = {}",
            mode.name(),
            profile
                .map(|p| format!("core +{} MHz, memory +{} MHz", p.core_mhz, p.memory_mhz))
                .unwrap_or_else(|| "no answer".to_owned())
        ));
        if let Some(p) = profile.filter(|p| !p.is_none()) {
            offsets.insert(mode, p);
        }
    }

    let backlight = if version.has_backlight_timeout() {
        hid.read_backlight_timeout()
    } else {
        None
    };
    if version.has_backlight_timeout() {
        log.line(format!(
            "EC HID backlight timeout = {}",
            backlight
                .map(|(b, t)| format!("{b}% / {t}s"))
                .unwrap_or_else(|| "no answer".to_owned())
        ));
    }

    Some(EcHidCapabilities {
        version,
        modes,
        battery_boost: boost.is_some(),
        adapter: adapter.is_some(),
        overclock_profiles: profiles,
        gpu_offsets: offsets,
        backlight_timeout: backlight.is_some(),
    })
}

/// The keyboard. RGB: not where the reviewed BIOS has no RGB behind WMI, else SMBIOS record 0x0A (1 single colour, 2
/// RGB), else the catalog, else whether the firmware answers the backlight record; SMBIOS record 0x08 of 0 is a per-key
/// keyboard, which the zoned controls don't reach. Its zones: record 0x08 (1, 3 or 4), else the catalog's, else 4.
/// `ec_hid_backlight`: the embedded controller's HID interface keeps the backlight timeout (it then replaces
/// `APGeAction`'s).
fn probe_keyboard(
    device: &AcerDevice,
    smbios: &AcerSmbios,
    catalog: &AcerModelProfile,
    model: Option<&str>,
    action_class: bool,
    ec_hid_backlight: bool,
    log: &mut Log,
) -> Result<KeyboardCapabilities> {
    let firmware = &device.firmware_profile;
    let backlight = device.get_keyboard_backlight()?;
    log.line(format!(
        "GetGamingKBBacklight = {}",
        backlight.as_deref().map(hex).unwrap_or_else(|| "error".to_owned())
    ));
    let kind = smbios.gaming(GamingRecord::KeyboardType);
    let rgb = match firmware.keyboard_control {
        EcKeyboardControl::Unsupported | EcKeyboardControl::BrightnessOnly => false,
        // The ANV16-41's EC drives RGB zones while its BIOS reports a single colour on every unit.
        EcKeyboardControl::Rgb => true,
        EcKeyboardControl::Default => {
            kind != Some(0)
                && match smbios.gaming(GamingRecord::KeyboardColor) {
                    Some(2) => true,
                    Some(1) => false,
                    _ => catalog.rgb_keyboard.unwrap_or(backlight.is_some()),
                }
        }
    };
    let zones = if !rgb {
        0
    } else {
        match kind {
            Some(t @ (1 | 3 | 4)) => t as i32,
            _ => catalog.keyboard_zones.unwrap_or(4).clamp(1, 4),
        }
    };
    let brightness = firmware.keyboard_control == EcKeyboardControl::BrightnessOnly
        && backlight.as_ref().is_some_and(|b| b.len() >= 9);

    // Backlight auto-off: the hotkey function SMBIOS names for it, else the one measured for the model, as long as the
    // firmware answers it and the reviewed BIOS has something behind it.
    let mut hotkey = None;
    if firmware.wmi_backlight_timeout_supported == Some(false) {
        log.line("backlight timeout: nothing behind the firmware's function on this BIOS");
    } else if !ec_hid_backlight
        && action_class
        && let Some(h) = smbios.backlight_hotkey().or(catalog.keyboard_timeout_hotkey)
    {
        let timeout = device.get_backlight_timeout_hotkey(h)?;
        log.line(format!(
            "backlight timeout (hotkey 0x{h:02X}) = {}",
            timeout
                .map(|(b, t)| format!("{b}% / {t}s"))
                .unwrap_or_else(|| "error".to_owned())
        ));
        if timeout.is_some() {
            hotkey = Some(h);
        }
    }

    // Overdrive depends on the panel, so the firmware's answer counts, whatever the model, unless the reviewed BIOS has
    // nothing behind it.
    let profile = device.get_gaming_profile()?;
    log.line(format!(
        "GetGamingProfile(0) = {}",
        profile
            .map(|p| format!("0x{p:X}"))
            .unwrap_or_else(|| "error".to_owned())
    ));
    let windows_key = catalog.windows_key_lock != Some(false)
        && firmware.wmi_windows_key_supported != Some(false)
        && profile.is_some_and(|wp| keyboard_protocol::windows_key_value(wp).is_some());
    let overdrive = catalog.lcd_overdrive != Some(false)
        && firmware.wmi_lcd_overdrive_supported != Some(false)
        && profile.is_some_and(keyboard_protocol::lcd_overdrive_supported);

    // Which zones are lit, each zone's colour (their raw answers, for keyboards whose zones misbehave), and Fn lock: asked
    // only where they are used.
    let zone_switches = firmware.keyboard_zone_switches.unwrap_or(true);
    let switch_readback = rgb && zone_switches && device.get_zones_enabled(zones)?.is_some();
    if rgb {
        let switch_answer = device.call(
            GAMING_CLASS,
            "GetGamingLED",
            &[WmiArgument::integer("gmInput", keyboard_protocol::ZONE_ENABLE_QUERY)],
        )?;
        log.line(format!(
            "GetGamingLED(0x08) = {}",
            switch_answer
                .map(|a| a.to_string())
                .unwrap_or_else(|| "error".to_owned())
        ));
        let mut colors = Vec::new();
        for zone in 1..=zones {
            let raw = device.raw(
                GAMING_CLASS,
                "GetGamingRgbKb",
                keyboard_protocol::zone_color_query(zone),
            )?;
            colors.push(format!("{zone}:{}", hex_answer(raw)));
        }
        log.line(format!("GetGamingRgbKb = {}", colors.join(" ")));
    }
    let fn_lock = if firmware.supports_fn_lock_probe {
        device.get_fn_lock()?
    } else {
        None
    };
    if firmware.supports_fn_lock_probe {
        log.line(format!(
            "misc FnLock = {}",
            match fn_lock {
                Some(true) => "locked",
                Some(false) => "unlocked",
                None => "no answer",
            }
        ));
    }

    Ok(KeyboardCapabilities {
        rgb_backlight: rgb,
        zones,
        effects: if rgb {
            catalog
                .keyboard_effects
                .clone()
                .unwrap_or_else(|| keyboard_protocol::ZONED_EFFECTS.to_vec())
        } else {
            Vec::new()
        },
        led_array_length: smbios.led_array_length(),
        payload_layout: keyboard_protocol::payload_layout(model),
        backlight_hotkey: hotkey,
        ec_hid_backlight_timeout: ec_hid_backlight,
        windows_key,
        lcd_overdrive: overdrive,
        fn_lock: fn_lock.is_some(),
        wmi_backlight_brightness: brightness,
        zone_switches,
        zone_switch_readback: switch_readback,
        resets_black_static_colors: firmware.resets_black_static_colors,
        color_adjust: catalog.keyboard_color_scale.clone(),
        ..KeyboardCapabilities::default()
    })
}

/// The RPM sensors of the fans the catalog gives the model.
fn model_fan_sensors(catalog: &AcerModelProfile) -> Vec<SensorId> {
    let mut sensors = Vec::new();
    let count = |c: Option<i32>| c.unwrap_or(0);
    if count(catalog.cpu_fan_count) > 0 {
        sensors.push(SensorId::CpuFanSpeed);
    }
    if count(catalog.gpu_fan_count) > 0 {
        sensors.push(SensorId::GpuFanSpeed);
    }
    if count(catalog.gpu_fan_count) > 1 {
        sensors.push(SensorId::Gpu2FanSpeed);
    }
    if count(catalog.system_fan_count) > 0 {
        sensors.push(SensorId::SystemFanSpeed);
    }
    if count(catalog.system_fan_count) > 1 {
        sensors.push(SensorId::System2FanSpeed);
    }
    sensors
}
