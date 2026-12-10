//! Typed access to the Acer gaming firmware.

use std::sync::Arc;
use std::time::Duration;

use opensense_contract::bios::{self, BiosChangeResult, BiosSetting};
use opensense_contract::hardware::{
    DustDefenderStart, FanBehavior, FanChannel, FanTable, GpuMode, KeyboardCapabilities, LightBar, LightBarId,
    OperatingMode, RgbColor, SensorId, UsbChargingState,
};

use super::acer_protocol::*;
use super::battery_protocol::{self, BatteryFunction, BatteryHealthStatus};
use super::firmware_profile::AcerFirmwareProfile;
use super::hid::ec_hid::EcHidDevice;
use super::keyboard_protocol;
use super::light_bar_protocol::{self, LightBarEffect};
use super::logo_protocol::{self, LogoBehavior};
use super::wmi::{WmiArgument, WmiOutputs, WmiTransport};
use crate::error::{Error, Result};

/// Firmware settle time Acer's service waits after lighting writes.
const LIGHTING_SETTLE: Duration = Duration::from_millis(30);

/// A failed firmware call is no answer; anything else (access denied above all, which means the whole engine needs
/// elevation) goes on up (C#'s `catch (AcerWmiException) when not access denied`).
pub fn soft<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Wmi(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Typed access to the Acer gaming firmware. Reads give None and writes false when the firmware rejects a call, so
/// unsupported features degrade instead of failing. Access-denied is the one firmware error that goes on up, because it
/// means the whole engine needs elevation.
#[derive(Clone)]
pub struct AcerDevice {
    pub transport: Arc<dyn WmiTransport>,
    /// The embedded controller's HID interface (2024+ Predators); None on laptops without one.
    pub ec_hid: Option<Arc<EcHidDevice>>,
    /// What the model's reviewed BIOS is known to do; the generic one elsewhere.
    pub firmware_profile: AcerFirmwareProfile,
}

impl AcerDevice {
    pub fn new(transport: Arc<dyn WmiTransport>) -> Self {
        AcerDevice {
            transport,
            ec_hid: None,
            firmware_profile: AcerFirmwareProfile::default(),
        }
    }

    pub fn is_present(&self) -> Result<bool> {
        self.transport.is_class_available(GAMING_CLASS)
    }

    // --- sensors ---------------------------------------------------------------------------

    pub fn read_sensor(&self, id: SensorId) -> Result<Option<i32>> {
        Ok(self
            .get(GAMING_CLASS, "GetGamingSysInfo", sensor_read_input(id))?
            .map(sensor_value))
    }

    // --- fans ------------------------------------------------------------------------------

    pub fn set_fan_behavior(&self, settings: &[(FanChannel, FanBehavior)]) -> Result<bool> {
        if settings.is_empty() {
            return Ok(false);
        }
        self.set(GAMING_CLASS, "SetGamingFanBehavior", fan_behavior_input(settings))
    }

    pub fn set_fan_speed(&self, fan: &FanChannel, percent: i32) -> Result<bool> {
        self.set(GAMING_CLASS, "SetGamingFanSpeed", fan_speed_input(fan, percent))
    }

    pub fn get_fan_behavior(&self, fan: &FanChannel) -> Result<Option<FanBehavior>> {
        Ok(self
            .get(GAMING_CLASS, "GetGamingFanBehavior", fan_behavior_query(fan))?
            .and_then(|o| fan_behavior_value(o, fan)))
    }

    /// The boost last set for the fan, whatever its behaviour now (see [`fan_boost_value`]). None without asking where the
    /// firmware's getter doesn't echo the setter ([`AcerFirmwareProfile::fan_boost_readback_reliable`]).
    pub fn get_fan_boost(&self, fan: &FanChannel) -> Result<Option<i32>> {
        if !self.firmware_profile.fan_boost_readback_reliable {
            return Ok(None);
        }
        Ok(self
            .get(GAMING_CLASS, "GetGamingFanSpeed", fan_boost_query(fan))?
            .map(fan_boost_value)
            .filter(|&b| b <= 100))
    }

    // --- fan table -------------------------------------------------------------------------

    /// The raw `GetGamingFanTable` answer, or None when the firmware lacks it. Most BIOSes declare it without an input;
    /// the PH717-71's and PH517-61's declare one (which their SMM code ignores), and a call without it failed on a
    /// PH717-71 whose SMM getter can't fail.
    pub fn get_fan_table_raw(&self) -> Result<Option<u64>> {
        let outputs = match self.call(GAMING_CLASS, "GetGamingFanTable", &[])? {
            Some(outputs) => Some(outputs),
            None => self.call(GAMING_CLASS, "GetGamingFanTable", &[WmiArgument::integer("gmInput", 0)])?,
        };
        Ok(outputs.and_then(|o| o.value("gmOutput")))
    }

    /// The embedded controller's fan curve; None when none has been picked, or on an error.
    pub fn get_fan_table(&self) -> Result<Option<FanTable>> {
        Ok(self
            .get_fan_table_raw()?
            .filter(|&o| is_ok(o))
            .and_then(fan_table_value))
    }

    pub fn set_fan_table(&self, table: FanTable) -> Result<bool> {
        self.set(GAMING_CLASS, "SetGamingFanTable", fan_table_input(table))
    }

    // --- CoolBoost -------------------------------------------------------------------------

    pub fn get_cool_boost(&self) -> Result<Option<bool>> {
        Ok(self
            .get(ACTION_CLASS, "GetFunction", COOL_BOOST_GET_INPUT)?
            .map(cool_boost_value))
    }

    pub fn set_cool_boost(&self, on: bool) -> Result<bool> {
        self.set(ACTION_CLASS, "SetFunction", cool_boost_set_input(on))
    }

    // --- Dust Defender ---------------------------------------------------------------------

    /// Whether a cleaning run is going; None when the firmware doesn't answer.
    pub fn get_dust_defender_running(&self) -> Result<Option<bool>> {
        Ok(self
            .get(ACTION_CLASS, "GetFunction", DUST_DEFENDER_STATUS_QUERY)?
            .map(dust_defender_value))
    }

    pub fn start_dust_defender(&self) -> Result<DustDefenderStart> {
        Ok(
            match self.raw(ACTION_CLASS, "SetFunction", DUST_DEFENDER_START_INPUT)? {
                Some(output) if is_ok(output) => DustDefenderStart::Started,
                Some(output) if status(output) == DUST_DEFENDER_BUSY => DustDefenderStart::Busy,
                _ => DustDefenderStart::Failed,
            },
        )
    }

    // --- battery and USB charging ----------------------------------------------------------

    pub fn get_battery_health(&self) -> Result<Option<BatteryHealthStatus>> {
        Ok(self
            .call(
                BATTERY_CLASS,
                "GetBatteryHealthControlStatus",
                &battery_protocol::status_arguments(),
            )?
            .and_then(|o| battery_protocol::decode_status(&o)))
    }

    pub fn set_battery_function(&self, function: BatteryFunction, on: bool) -> Result<bool> {
        Ok(self
            .call(
                BATTERY_CLASS,
                "SetBatteryHealthControl",
                &battery_protocol::set_arguments(function, on),
            )?
            .is_some_and(|o| battery_protocol::set_succeeded(&o)))
    }

    /// The firmware's battery-boost flag (see [`battery_boost_value`]).
    pub fn get_battery_boost(&self) -> Result<Option<bool>> {
        Ok(self
            .get(GAMING_CLASS, "GetGamingSysInfo", BATTERY_STATUS_QUERY)?
            .map(battery_boost_value))
    }

    pub fn get_usb_charging(&self) -> Result<Option<UsbChargingState>> {
        Ok(self
            .get(ACTION_CLASS, "GetFunction", USB_CHARGING_QUERY)?
            .map(usb_charging_value))
    }

    pub fn set_usb_charging(&self, on: bool, floor: i32) -> Result<bool> {
        if !USB_CHARGING_FLOORS.contains(&floor) {
            return Ok(false);
        }
        self.set(ACTION_CLASS, "SetFunction", usb_charging_input(on, floor))
    }

    // --- operating mode / GPU mode ---------------------------------------------------------

    /// None without asking where the reviewed BIOS has no WMI operating modes.
    pub fn get_operating_mode(&self) -> Result<Option<OperatingMode>> {
        if self.firmware_profile.wmi_operating_modes_supported == Some(false) {
            return Ok(None);
        }
        Ok(self
            .get_misc(MiscSetting::OperatingMode)?
            .and_then(|v| OperatingMode::from_number(v as i64)))
    }

    /// Where the firmware moves the mode relative to the one in force, goes through Balanced first. The AN515-57 (V1.17)
    /// moves the Intel DTT profile index from where it is (Quiet one down, Performance one up, Turbo two up) and only
    /// Balanced sets it, so writing a mode again, or going from one of those modes straight to another, would leave DTT
    /// on another mode's power limits; a failed reset leaves the target unsent. Firmware that sets the mode itself
    /// ([`AcerFirmwareProfile::requires_balanced_mode_reset`] off) gets the mode alone; firmware without WMI modes gets
    /// nothing.
    pub fn set_operating_mode(&self, mode: OperatingMode) -> Result<bool> {
        if self.firmware_profile.wmi_operating_modes_supported == Some(false) {
            return Ok(false);
        }
        if self.firmware_profile.requires_balanced_mode_reset
            && mode != OperatingMode::Balanced
            && !self.set_misc(MiscSetting::OperatingMode, OperatingMode::Balanced as u8)?
        {
            return Ok(false);
        }
        self.set_misc(MiscSetting::OperatingMode, mode as u8)
    }

    /// The WMI copy of a mode the embedded controller's HID interface has just set, as Acer's software writes it there:
    /// once, whatever the firmware does with it. The controller's answer is what counts, so the result isn't checked.
    pub fn synchronize_hid_operating_mode(&self, mode: OperatingMode) -> Result<()> {
        if self.firmware_profile.wmi_operating_modes_supported == Some(false)
            || !self.firmware_profile.requires_balanced_mode_reset
        {
            self.set_misc(MiscSetting::OperatingMode, mode as u8)?;
        } else {
            self.set_operating_mode(mode)?;
        }
        Ok(())
    }

    /// The mode where it is `APGeAction` function 7's (`DeviceCapabilities.ActionOperatingModes`).
    pub fn get_action_operating_mode(&self) -> Result<Option<OperatingMode>> {
        Ok(self
            .get(ACTION_CLASS, "GetFunction", ACTION_MODE_QUERY)?
            .and_then(action_mode_value))
    }

    pub fn set_action_operating_mode(&self, mode: OperatingMode) -> Result<bool> {
        match action_mode_input(mode) {
            Some(input) => self.set(ACTION_CLASS, "SetFunction", input),
            None => Ok(false),
        }
    }

    pub fn get_gpu_mode(&self) -> Result<Option<GpuMode>> {
        Ok(self
            .get_misc(MiscSetting::GpuMode)?
            .and_then(|v| GpuMode::from_number(v as i64)))
    }

    /// Takes effect after a reboot. The ANV16-41/42/61 BIOSes answer status 8 for a mode they stored (as the BIOS
    /// settings interface says "stored, applies at the next start"), so that counts as done too.
    pub fn set_gpu_mode(&self, mode: GpuMode) -> Result<bool> {
        Ok(self
            .raw(
                GAMING_CLASS,
                "SetGamingMiscSetting",
                misc_set_input(MiscSetting::GpuMode, mode as u8),
            )?
            .is_some_and(|o| matches!(status(o), 0 | 8)))
    }

    /// The animation and sound at power-on; None when the firmware answers anything but 0 or 1.
    pub fn get_boot_animation(&self) -> Result<Option<bool>> {
        Ok(match self.get_misc(MiscSetting::BootAnimation)? {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        })
    }

    /// Takes effect the next time the laptop starts.
    pub fn set_boot_animation(&self, on: bool) -> Result<bool> {
        self.set_misc(MiscSetting::BootAnimation, on as u8)
    }

    /// Whether the firmware shows the custom boot logo; None when it answers anything but 0 or 1.
    pub fn get_custom_boot_logo(&self) -> Result<Option<bool>> {
        Ok(match self.get_misc(MiscSetting::CustomBootLogo)? {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        })
    }

    pub fn set_custom_boot_logo(&self, on: bool) -> Result<bool> {
        self.set_misc(MiscSetting::CustomBootLogo, on as u8)
    }

    /// Fn lock (misc 0x0F): 1 locked, 2 unlocked; None for any other answer or a failed call.
    pub fn get_fn_lock(&self) -> Result<Option<bool>> {
        Ok(match self.get_misc(MiscSetting::FnLock)? {
            Some(1) => Some(true),
            Some(2) => Some(false),
            _ => None,
        })
    }

    pub fn set_fn_lock(&self, locked: bool) -> Result<bool> {
        self.set_misc(MiscSetting::FnLock, if locked { 1 } else { 2 })
    }

    pub fn get_misc(&self, setting: MiscSetting) -> Result<Option<u8>> {
        Ok(self
            .get(GAMING_CLASS, "GetGamingMiscSetting", misc_get_input(setting))?
            .map(misc_value))
    }

    pub fn set_misc(&self, setting: MiscSetting, value: u8) -> Result<bool> {
        self.set(GAMING_CLASS, "SetGamingMiscSetting", misc_set_input(setting, value))
    }

    // --- keyboard lighting -----------------------------------------------------------------

    /// `payload`: the 16-byte record ([`keyboard_protocol::backlight_payload`]).
    pub fn set_keyboard_backlight(&self, payload: &[u8]) -> Result<bool> {
        let ok = self.set_array(GAMING_CLASS, "SetGamingKBBacklight", payload)?;
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    /// Current backlight record (16 bytes) or None when the firmware has no RGB backlight. Where the method takes an
    /// input it gets 1, as PredatorSense passes: the PHN16-73 (BIOS 1.28) refuses anything else. The AN515-57's takes
    /// none.
    pub fn get_keyboard_backlight(&self) -> Result<Option<Vec<u8>>> {
        let named = self.transport.invoke_named(
            GAMING_CLASS,
            "GetGamingKBBacklight",
            &[WmiArgument::integer("gmInput", 1)],
        );
        if let Some(outputs) = soft(named)?
            && let Some(answer) = outputs.bytes("gmOutput")
        {
            return Ok((is_ok(outputs.value("gmReturn").unwrap_or(0)) && answer.len() >= 8).then(|| answer.to_vec()));
        }
        // Declared without an input: called as such.
        Ok(
            soft(self.transport.invoke_array(GAMING_CLASS, "GetGamingKBBacklight", None))?
                .and_then(|result| result.data.filter(|d| is_ok(result.status) && d.len() >= 8)),
        )
    }

    /// The brightness alone, sent back in the record the firmware answered so effect, colour and status stay as they
    /// are (the keyboards whose firmware only acts on the brightness). Byte 3 goes back as 0, as the setters send it.
    /// `record`: what [`AcerDevice::get_keyboard_backlight`] answered.
    pub fn set_keyboard_brightness(&self, brightness: i32, record: &[u8]) -> Result<bool> {
        if record.len() < 9 {
            return Ok(false);
        }
        let mut payload = [0u8; 16];
        payload[..9].copy_from_slice(&record[..9]);
        payload[2] = brightness.clamp(0, 100) as u8;
        if payload[3] == 0xFF {
            payload[3] = 0;
        }
        payload[9] = 1;
        let ok = self.set_array(GAMING_CLASS, "SetGamingKBBacklight", &payload)?;
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    pub fn set_zone_color(&self, zone: i32, color: RgbColor) -> Result<bool> {
        self.set(
            GAMING_CLASS,
            "SetGamingRgbKb",
            keyboard_protocol::zone_color_input(zone, color),
        )
    }

    /// A zone's colour as the firmware keeps it (`GetGamingRgbKb`), or None.
    pub fn get_zone_color(&self, zone: i32) -> Result<Option<RgbColor>> {
        Ok(self
            .get(
                GAMING_CLASS,
                "GetGamingRgbKb",
                keyboard_protocol::zone_color_query(zone),
            )?
            .map(keyboard_protocol::zone_color_value))
    }

    /// Which of the first `zones` zones are lit (`GetGamingLED(0x08)`), or None. The answer is the setter's u64 (status
    /// in its low byte, zone n at bit 40 + n − 1), or the same bytes as an array: with the status in byte 0, or (newer
    /// firmware) in a separate `gmReturn` with the array starting one byte later.
    pub fn get_zones_enabled(&self, zones: i32) -> Result<Option<Vec<bool>>> {
        let Some(outputs) = self.call(
            GAMING_CLASS,
            "GetGamingLED",
            &[WmiArgument::integer("gmInput", keyboard_protocol::ZONE_ENABLE_QUERY)],
        )?
        else {
            return Ok(None);
        };
        if let Some(bytes) = outputs.bytes("gmOutput") {
            let separate = outputs.value("gmReturn");
            let mask_at = if separate.is_none() { 5 } else { 4 };
            let status = separate.unwrap_or_else(|| bytes.first().map_or(1, |&b| b as u64));
            if !is_ok(status) || bytes.len() <= mask_at {
                return Ok(None);
            }
            return Ok(Some(keyboard_protocol::zone_enable_value(
                (bytes[mask_at] as u64) << 40,
                zones,
            )));
        }
        Ok(outputs
            .value("gmOutput")
            .filter(|&o| is_ok(o))
            .map(|o| keyboard_protocol::zone_enable_value(o, zones)))
    }

    /// `length`: what the firmware takes (`AcerSmbios.LedArrayLength`): 8 is the plain integer.
    pub fn set_zones_enabled(&self, zones_on: &[bool], length: i32) -> Result<bool> {
        let input = keyboard_protocol::zone_enable_input(zones_on);
        let ok = if length > 8 {
            self.set_array(
                GAMING_CLASS,
                "SetGamingLED",
                &keyboard_protocol::zone_enable_array(input, length),
            )?
        } else {
            self.set(GAMING_CLASS, "SetGamingLED", input)?
        };
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    // --- light bars and logo ---------------------------------------------------------------

    /// The light bars `GetGamingLED(0x10)` reports, or None when it answers no layout: firmware without light bars
    /// declares the output as an integer (AN515-57: status 2). `wide`: gaming interface 2.91 on, two bytes per bar.
    pub fn get_light_bars(&self, wide: bool) -> Result<Option<Vec<LightBar>>> {
        Ok(match self.light_bar_layout()? {
            Some((0, Some(data))) => Some(light_bar_protocol::decode_layout(&data, wide)),
            _ => None,
        })
    }

    /// The raw `GetGamingLED(0x10)` answer, for diagnostics.
    pub fn light_bar_layout(&self) -> Result<Option<(u64, Option<Vec<u8>>)>> {
        let Some(outputs) = self.call(
            GAMING_CLASS,
            "GetGamingLED",
            &[WmiArgument::integer("gmInput", light_bar_protocol::LAYOUT_QUERY)],
        )?
        else {
            return Ok(None);
        };
        let data = outputs.bytes("gmOutput").map(<[u8]>::to_vec);
        let status = if data.is_none() {
            outputs.value("gmOutput").unwrap_or(1)
        } else {
            outputs.value("gmReturn").unwrap_or(0)
        };
        Ok(Some((status & 0xFF, data)))
    }

    /// Switches a bar's zones on and off: the array form from interface 2.86, else Acer's fixed value.
    pub fn set_light_bar_zones(&self, bar: LightBarId, zones_on: &[bool], length: i32) -> Result<bool> {
        let ok = if length > 8 {
            self.set_array(
                GAMING_CLASS,
                "SetGamingLED",
                &light_bar_protocol::on_off_array(bar, zones_on, length),
            )?
        } else {
            self.set(GAMING_CLASS, "SetGamingLED", light_bar_protocol::LEGACY_ON_OFF)?
        };
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    pub fn set_light_bar_zone_color(&self, bar: LightBarId, zone: i32, color: RgbColor) -> Result<bool> {
        let ok = self.set(
            GAMING_CLASS,
            "SetGamingRgbKb",
            light_bar_protocol::zone_color_input(bar, zone, color),
        )?;
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    /// An effect (or, for static, the brightness) on every light bar.
    pub fn set_light_bar_backlight(
        &self,
        effect: LightBarEffect,
        speed: i32,
        brightness: i32,
        direction: u8,
        color: RgbColor,
    ) -> Result<bool> {
        let payload = light_bar_protocol::backlight_payload(effect, speed, brightness, direction, color);
        let ok = self.set_array(GAMING_CLASS, "SetGamingKBBacklight", &payload)?;
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    /// The lid logo is there: `GetGamingLEDBehavior(1)` answers with status 0 (AN515-57: 1).
    pub fn has_logo(&self) -> Result<bool> {
        Ok(self
            .raw(GAMING_CLASS, "GetGamingLEDBehavior", logo_protocol::GROUP)?
            .is_some_and(is_ok))
    }

    /// The logo's colour, brightness and speed, then its behaviour, in that order as Acer's software sends them.
    pub fn set_logo(&self, behavior: LogoBehavior, color: RgbColor, brightness: i32, speed: i32) -> Result<bool> {
        let mut ok = self.set(
            GAMING_CLASS,
            "SetGamingLEDColor",
            logo_protocol::color_input(color, brightness, speed),
        )?;
        std::thread::sleep(LIGHTING_SETTLE);
        ok &= self.set(
            GAMING_CLASS,
            "SetGamingLEDBehavior",
            logo_protocol::behavior_input(behavior),
        )?;
        std::thread::sleep(LIGHTING_SETTLE);
        Ok(ok)
    }

    // --- keyboard / display settings ------------------------------------------------------

    /// (brightness %, auto-off seconds) or None.
    pub fn get_backlight_timeout_hotkey(&self, hotkey: u8) -> Result<Option<(i32, i32)>> {
        Ok(self
            .get(
                ACTION_CLASS,
                "GetFunction",
                keyboard_protocol::backlight_timeout_query(hotkey),
            )?
            .map(|o| {
                (
                    keyboard_protocol::backlight_brightness_value(o),
                    keyboard_protocol::backlight_timeout_value(o),
                )
            }))
    }

    pub fn set_backlight_timeout_hotkey(&self, hotkey: u8, brightness: i32, timeout_seconds: i32) -> Result<bool> {
        self.set(
            ACTION_CLASS,
            "SetFunction",
            keyboard_protocol::backlight_timeout_input(hotkey, brightness, timeout_seconds),
        )
    }

    /// (brightness %, auto-off seconds) through the interface the keyboard uses for it, or None.
    pub fn get_backlight_timeout(&self, keyboard: &KeyboardCapabilities) -> Result<Option<(i32, i32)>> {
        if keyboard.ec_hid_backlight_timeout {
            return Ok(self.ec_hid.as_ref().and_then(|h| h.read_backlight_timeout()));
        }
        match keyboard.backlight_hotkey {
            Some(hotkey) => self.get_backlight_timeout_hotkey(hotkey),
            None => Ok(None),
        }
    }

    pub fn set_backlight_timeout(
        &self,
        keyboard: &KeyboardCapabilities,
        brightness: i32,
        timeout_seconds: i32,
    ) -> Result<bool> {
        if keyboard.ec_hid_backlight_timeout {
            return Ok(self
                .ec_hid
                .as_ref()
                .is_some_and(|h| h.write_backlight_timeout(brightness, timeout_seconds)));
        }
        match keyboard.backlight_hotkey {
            Some(hotkey) => self.set_backlight_timeout_hotkey(hotkey, brightness, timeout_seconds),
            None => Ok(false),
        }
    }

    pub fn get_gaming_profile(&self) -> Result<Option<u64>> {
        self.get(GAMING_CLASS, "GetGamingProfile", keyboard_protocol::PROFILE_QUERY)
    }

    pub fn set_windows_key_enabled(&self, enabled: bool) -> Result<bool> {
        self.set(
            GAMING_CLASS,
            "SetGamingProfile",
            keyboard_protocol::windows_key_input(enabled),
        )
    }

    pub fn set_lcd_overdrive(&self, on: bool) -> Result<bool> {
        self.set(
            GAMING_CLASS,
            "SetGamingProfile",
            keyboard_protocol::lcd_overdrive_input(on),
        )
    }

    // --- BIOS settings ---------------------------------------------------------------------

    /// The BIOS offers its settings to Windows (the classes exist; whether it lists any is
    /// [`AcerDevice::get_bios_settings`]'s to tell).
    pub fn has_bios_settings(&self) -> Result<bool> {
        Ok(self.transport.is_class_available(bios::METHOD_CLASS)?
            && self.transport.is_class_available(bios::LIST_CLASS)?)
    }

    /// The settings the BIOS lists with their values now; empty when it lists none (its own switch for this is off).
    pub fn get_bios_settings(&self) -> Result<Vec<BiosSetting>> {
        Ok(
            soft(self.transport.read_strings(bios::LIST_CLASS, bios::LIST_PROPERTY))?
                .map(|lines| bios::parse_list(lines.iter().map(String::as_str)))
                .unwrap_or_default(),
        )
    }

    /// Sets `name` to `value` (a password setting takes the new password). The BIOS keeps it for the next start.
    pub fn set_bios_setting(&self, name: &str, value: &str, password: &str) -> Result<BiosChangeResult> {
        self.bios_call(
            bios::SET_METHOD,
            &[
                WmiArgument::text("Password", password),
                WmiArgument::text("BiosItem", name),
                WmiArgument::text("BiosNewSetting", value),
            ],
        )
    }

    pub fn load_bios_defaults(&self, password: &str) -> Result<BiosChangeResult> {
        self.bios_call(bios::LOAD_DEFAULTS_METHOD, &[WmiArgument::text("Password", password)])
    }

    /// Loads the defaults the user saved in the BIOS setup; the BIOS says unsupported when it has none.
    pub fn load_bios_user_defaults(&self, password: &str) -> Result<BiosChangeResult> {
        self.bios_call(
            bios::LOAD_USER_DEFAULTS_METHOD,
            &[WmiArgument::text("Password", password)],
        )
    }

    fn bios_call(&self, method: &str, inputs: &[WmiArgument]) -> Result<BiosChangeResult> {
        Ok(match self.call(bios::METHOD_CLASS, method, inputs)? {
            Some(outputs) => bios::result(outputs.text("Return")),
            None => BiosChangeResult::Failed,
        })
    }

    // --- raw access (diagnostics) ----------------------------------------------------------

    /// Raw output of a call, or None if the call failed. Status is not checked.
    pub fn raw(&self, class: &str, method: &str, input: u64) -> Result<Option<u64>> {
        soft(self.transport.invoke(class, method, input))
    }

    /// Outputs of a call with named parameters, or None if the call failed. Statuses are not checked.
    pub fn call(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<Option<WmiOutputs>> {
        soft(self.transport.invoke_named(class, method, inputs))
    }

    fn get(&self, class: &str, method: &str, input: u64) -> Result<Option<u64>> {
        Ok(self.raw(class, method, input)?.filter(|&o| is_ok(o)))
    }

    fn set(&self, class: &str, method: &str, input: u64) -> Result<bool> {
        Ok(self.raw(class, method, input)?.is_some_and(is_ok))
    }

    fn set_array(&self, class: &str, method: &str, input: &[u8]) -> Result<bool> {
        Ok(soft(self.transport.invoke_array(class, method, Some(input)))?.is_some_and(|r| is_ok(r.status)))
    }
}
