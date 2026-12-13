//! What a model's BIOS does, from its decompiled firmware (the version reviewed per model below): where the WMI methods
//! answer without anything behind them, and quirks that change how they are used. Nothing here comes from Acer's
//! software. Models not listed get the generic profile, and their firmware's answers decide.

use super::acer_protocol::names_model;

/// What the model's reviewed BIOS does with the keyboard's WMI methods (`Set/GetGamingKBBacklight`, `SetGamingRgbKb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EcKeyboardControl {
    /// Not reviewed: SMBIOS, the catalog and the firmware's answers decide.
    #[default]
    Default,
    /// The embedded controller drives a zoned RGB keyboard from them, whatever SMBIOS record 0x0A says.
    Rgb,
    /// The embedded controller passes the brightness on and nothing else.
    BrightnessOnly,
    /// Nothing reads what they store (the methods answer anyway).
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcerFirmwareProfile {
    /// The reviewed model the name matched; None for the generic profile.
    pub model_code: Option<String>,
    /// Which of the model's boards, where one BIOS package holds two that behave differently (the ANV15-51's ZYP and ZYQ).
    pub board: Option<String>,
    /// False where `APGeAction` function 7 answers but isn't CoolBoost: nothing acts on it on the Nitro V 16s (a stub, or
    /// a register the EC never reads), and it is the operating mode on the NL16-71G (which its own answer says too).
    pub wmi_cool_boost_supported: Option<bool>,
    /// False where misc 0x0A/0x0B are refused or do nothing (the modes then go through the EC HID interface or function 7).
    pub wmi_operating_modes_supported: Option<bool>,
    /// The firmware moves the mode relative to the one in force (the AN515-57's ACPI steps Intel DTT's profile index), so
    /// a mode goes out from Balanced. The reviewed BIOSes store the mode itself.
    pub requires_balanced_mode_reset: bool,
    /// `GetGamingFanSpeed` echoes what was set (the ANV16S-61's answers the CPU fan's value for the GPU and fails for the
    /// CPU).
    pub fan_boost_readback_reliable: bool,
    /// A fan's Custom speed is its duty, not a boost over Auto: `SetGamingFanSpeed` writes 255 × percent / 100 to the
    /// fan's PWM register at once, and Custom stops the EC's own curve for that fan and writes the last speed set
    /// (PH717-71, ANV15-51 ZYP).
    pub fixed_fan_speeds: bool,
    /// Where speeds are duties, the lowest one sent (a lower Custom speed goes out as this). The ANV15-51 ZYP's Custom
    /// behaviour writes the duty with no minimum, and nothing in its EC speeds a slow fan up; the BIOS's own speed path
    /// never goes below 23 % (CPU) and 20 % (GPU).
    pub minimum_fixed_fan_speed: i32,
    /// Misc 0x0F switches the firmware's Fn lock (1 locked, 2 unlocked); elsewhere it is refused or does nothing.
    pub supports_fn_lock_probe: bool,
    pub keyboard_control: EcKeyboardControl,
    /// Whether `SetGamingLED` switches keyboard zones; false where the method is a stub or the EC never reads the mask,
    /// so a zone that is off goes out black.
    pub keyboard_zone_switches: Option<bool>,
    /// The firmware puts its default red back over all-black static zones (the ANV16-41's ACPI, on every sensor read).
    pub resets_black_static_colors: bool,
    /// False where `GetGamingProfile` answers LCD overdrive as 0 but nothing handles it (the PH717-71's setter takes the
    /// Windows key and the lighting profile only).
    pub wmi_lcd_overdrive_supported: Option<bool>,
    /// False where the Windows key lock the EC keeps reaches no keyboard: the PH717-71's EC applies it on its PS/2 path,
    /// and its keyboard is a USB one (whose own lock goes through the keyboard when it answers).
    pub wmi_windows_key_supported: Option<bool>,
    /// False where the backlight auto-off function answers but nothing acts on what it keeps: the PH717-71's is a flag
    /// only its EC's own Fn-key handler flips and nothing reads (its keyboard, a USB one, has its own auto-off).
    pub wmi_backlight_timeout_supported: Option<bool>,
    /// The longest BIOS password that can be typed at the next start: 16 unless the reviewed BIOS's password check takes
    /// 128 (a longer one set through WMI would be cut short, or refused when asked for).
    pub bios_password_max_length: i32,
    /// `EcHidStatus::BatteryBoost`, `Adapter` and `ModeLimit` refresh from live EC state on read. False on the ANV15-51
    /// and ANV15-52's ZYQ board, whose EC answers cached bytes without refreshing them and never clears `ModeLimit`
    /// (the inverse of the battery-boost bit) when battery boost returns after unplugging and replugging the adapter;
    /// WMI `GetGamingSysInfo(0x02)` reads that bit live, and `ModeLimit` is ignored there.
    pub ec_hid_power_status_live: bool,
}

impl Default for AcerFirmwareProfile {
    fn default() -> Self {
        AcerFirmwareProfile {
            model_code: None,
            board: None,
            wmi_cool_boost_supported: None,
            wmi_operating_modes_supported: None,
            requires_balanced_mode_reset: true,
            fan_boost_readback_reliable: true,
            fixed_fan_speeds: false,
            minimum_fixed_fan_speed: 0,
            supports_fn_lock_probe: false,
            keyboard_control: EcKeyboardControl::Default,
            keyboard_zone_switches: None,
            resets_black_static_colors: false,
            wmi_lcd_overdrive_supported: None,
            wmi_windows_key_supported: None,
            wmi_backlight_timeout_supported: None,
            bios_password_max_length: 16,
            ec_hid_power_status_live: true,
        }
    }
}

/// The reviewed models and the BIOS version reviewed for each.
const REVIEWED_BIOS: [(&str, &str); 18] = [
    ("ANV16-41", "1.16"),
    ("ANV16-71", "1.11"),
    ("ANV16-72", "1.50"),
    ("ANV16-I31", "1.08"),
    ("ANV16-42", "1.15"),
    ("ANV16-61", "1.15"),
    ("ANV16-A31", "1.04"),
    ("ANV16-A71", "1.04"),
    ("ANV16S-41", "1.14"),
    ("ANV16S-61", "1.14"),
    ("ANV16S-71", "1.06"),
    ("PH18-71", "1.16"),
    ("PHN16-73", "1.28"),
    ("PHN16-I71", "1.02"),
    ("NL16-71G", "1.19"),
    ("PH717-71", "1.10"),
    ("ANV15-51", "1.53"),
    ("ANV15-52", "1.53"),
];

/// The first standalone `digits.digits` in `version` (not adjacent to other digits or dots); empty when there is
/// none.
fn bios_revision(version: &str) -> String {
    version
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|run| {
            let mut parts = run.split('.');
            matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

impl AcerFirmwareProfile {
    /// `ec_hid`: the embedded controller's HID interface answered: it tells the ANV15-51's boards apart (ZYQ's EC has
    /// one, ZYP's hasn't; its BIOS reports gaming interface 2.94 there, 2.93 on ZYP).
    pub fn for_model(model: Option<&str>, bios_version: Option<&str>, ec_hid: bool) -> AcerFirmwareProfile {
        let Some((code, reviewed)) = model.and_then(|m| REVIEWED_BIOS.iter().copied().find(|(c, _)| names_model(m, c)))
        else {
            return AcerFirmwareProfile::default();
        };
        let revision = bios_version.map(bios_revision);
        let predator = matches!(code, "PHN16-73" | "PHN16-I71");
        // The Nitro Lite's whole gaming interface is stubs in SMM but the temperatures; its modes are function 7's, which
        // says so itself, and its battery-boost flag is a constant 0, which never holds anything back.
        let lite = code == "NL16-71G";
        // The Helios 700 has CoolBoost and no modes; its fan speeds are duties, its keyboard is a USB one, and overdrive,
        // the EC's Windows key lock and the auto-off function have nothing behind them.
        let helios700 = code == "PH717-71";
        // The Helios 18 (PH18-71, BIOS 1.16; 1.18 is a Windows-Update-only Secure Boot update) sets modes directly
        // through misc 0x0B (Quiet, Balanced, Performance, Turbo, Eco), has a stub for function 7 (no CoolBoost or Dust
        // Defender), writes fan speeds as direct PWM duties (23 % floor in SetGamingFanSpeed, no floor in Custom while
        // stopping the EC's auto curve), never reads EC 0x0543 bit 2 for the WMI Windows key lock (per-key USB units
        // use HID instead), and implements 4-zone EC RGB + zone switches (0x0F4C) only when SMBIOS 0x08 reports one.
        let helios18_71 = code == "PH18-71";
        // The ANV15-51 and ANV15-52 share the same BIOS package, which holds two boards. ZYP: misc 0x0B sets the mode
        // itself (Quiet, Balanced, Performance, Eco), fan speeds are duties, and the keyboard methods are stubs (its EC
        // changes the brightness with the Fn keys alone). ZYQ: misc 0x0A/0x0B are refused and the EC HID interface sets
        // the modes and the brightness; fan speeds are boosts; its EC HID power-status queries return cached bytes and
        // never clear ModeLimit after an unplug/replug. Function 7 is a stub on both. Without an answering HID
        // interface it is taken for ZYP: fans then go to full speed near the limit instead of slowing there.
        let nitro_v15 = matches!(code, "ANV15-51" | "ANV15-52");
        let zyp = nitro_v15 && !ec_hid;
        let zyq = nitro_v15 && ec_hid;
        // Misc 0x0A/0x0B and the keyboard methods are stubs in SMM (refused on the PH717-71); the modes, where there are
        // any, go through the EC HID interface or function 7.
        let no_wmi_modes = lite || helios700 || matches!(code, "ANV16-72" | "ANV16-I31");
        // The record is stored but the EC reads none of it: the 71's keyboard colour follows the operating mode, the
        // KH62 boards' keyboard is the EC's own I2C one.
        let unsupported = zyp || no_wmi_modes || matches!(code, "ANV16-71" | "ANV16-42" | "ANV16-61");
        // The EC sends the lighting chip the brightness alone (the S71's the effect number too, without colours).
        let brightness_only = predator
            || matches!(
                code,
                "ANV16-A31" | "ANV16-A71" | "ANV16S-41" | "ANV16S-61" | "ANV16S-71"
            );
        // The password check takes 128 characters here; the others take 16, or their setup does.
        let long_password = matches!(code, "ANV16-72" | "ANV16-I31" | "ANV16S-71" | "PHN16-73" | "PHN16-I71")
            && revision.as_deref() == Some(reviewed);
        AcerFirmwareProfile {
            model_code: Some(code.to_owned()),
            board: if zyp {
                Some("ZYP".to_owned())
            } else if zyq {
                Some("ZYQ".to_owned())
            } else {
                None
            },
            wmi_cool_boost_supported: if predator || helios700 { None } else { Some(false) },
            wmi_operating_modes_supported: if predator { None } else { Some(!no_wmi_modes && !zyq) },
            requires_balanced_mode_reset: false,
            fan_boost_readback_reliable: code != "ANV16S-61",
            fixed_fan_speeds: helios700 || helios18_71 || zyp,
            minimum_fixed_fan_speed: if zyp || helios18_71 { 30 } else { 0 },
            supports_fn_lock_probe: matches!(code, "ANV16-71" | "ANV16S-71"),
            // ZYQ's brightness goes through the EC HID interface, which the probe finds; its WMI keyboard methods are stubs
            // too. On the PH18-71, SMBIOS record 0x08 tells 4-zone EC RGB units apart from per-key USB units.
            keyboard_control: if unsupported {
                EcKeyboardControl::Unsupported
            } else if zyq || helios18_71 {
                EcKeyboardControl::Default
            } else if brightness_only {
                EcKeyboardControl::BrightnessOnly
            } else {
                EcKeyboardControl::Rgb
            },
            // A stub on the 41, 72 and I31; elsewhere the EC never reads the mask it stores (the PH717-71's method sets
            // indicator lights), except on the PH18-71 whose EC masks each zone against 0x0F4C.
            keyboard_zone_switches: Some(helios18_71),
            resets_black_static_colors: code == "ANV16-41",
            wmi_lcd_overdrive_supported: if helios700 { Some(false) } else { None },
            wmi_windows_key_supported: if helios700 || helios18_71 { Some(false) } else { None },
            wmi_backlight_timeout_supported: if helios700 { Some(false) } else { None },
            bios_password_max_length: if long_password { 128 } else { 16 },
            ec_hid_power_status_live: !zyq,
        }
    }
}
