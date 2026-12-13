//! The BIOS's own settings (Acer's settings interface, 2025 Predators on): what they are, who may change them, and the
//! text the firmware speaks. Pure.

use serde::{Deserialize, Serialize};

use crate::wire::wire_enum;

wire_enum! {
    /// What a BIOS setting is: a choice between the values the BIOS lists, or one of its two passwords.
    pub enum BiosSettingKind {
        Choice,
        Password,
    }
}

wire_enum! {
    /// How much a wrong change can cost (see [`risk_of`]).
    pub enum BiosRisk {
        Normal,
        /// A wrong value can stop the laptop from starting, or cut it off from its keyboard, drive or ports.
        Dangerous,
    }
}

/// One BIOS setting as the firmware lists it, with the words the BIOS gives it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BiosSetting {
    pub name: String,
    pub kind: BiosSettingKind,
    /// The value now set; not among `options` when the BIOS shows none (its own word for that).
    pub current: String,
    /// The values it accepts, in the BIOS's order; empty for a password.
    #[serde(default)]
    pub options: Vec<String>,
    pub risk: BiosRisk,
}

wire_enum! {
    /// What became of a change to the BIOS settings.
    pub enum BiosChangeResult {
        Done,
        /// Stored; the BIOS applies it when the laptop starts again (what every stored change reports).
        RestartNeeded,
        /// OpenSense's own switches for BIOS settings are off, or this one is a dangerous one and they don't allow
        /// those.
        NotAllowed,
        /// This laptop or its BIOS does not offer the setting to Windows.
        Unavailable,
        /// The BIOS does not do this (for a saved set of user defaults: none saved).
        Unsupported,
        WrongPassword,
        /// The BIOS did not accept the name or the value.
        Rejected,
        /// The wrong password was tried too often; the BIOS listens again after the next start.
        TooManyAttempts,
        Failed,
    }
}

/// Whether the user lets OpenSense change BIOS settings, kept with the machine settings and checked by the engine, so no
/// client can go around it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BiosAccess {
    /// The BIOS settings can be seen and changed, apart from the dangerous ones.
    pub enabled: bool,
    /// The dangerous ones too (only while `enabled`).
    pub dangerous: bool,
}

impl BiosAccess {
    pub fn allows(&self, risk: BiosRisk) -> bool {
        self.enabled && (risk == BiosRisk::Normal || self.dangerous)
    }
}

pub const METHOD_CLASS: &str = "MethodForPowerShell";
pub const LIST_CLASS: &str = "ListBIOSSettings";
pub const LIST_PROPERTY: &str = "CurrentSetting";

pub const SET_METHOD: &str = "SetBiosSetting";
pub const LOAD_DEFAULTS_METHOD: &str = "LoadBIOSDefault";
pub const LOAD_USER_DEFAULTS_METHOD: &str = "LoadUserDefault";

/// The setting that sets the supervisor password; its new value is the password.
pub const SUPERVISOR_PASSWORD: &str = "Set Supervisor Password";

/// The setting that sets the user password; its new value is the password.
pub const USER_PASSWORD: &str = "Set User Password";

/// How long a password or a setting's name and value can be: the BIOS copies each into a buffer of its own.
pub const MAX_LENGTH: usize = 128;

/// The settings whose wrong value costs nothing that switching back doesn't undo: the devices, wake-up and power
/// options, the keyboard's and sound's conveniences and the passwords, as the BIOS setup treats them. Every other
/// setting counts as dangerous: a wrong value can stop the laptop from starting or cut it off from its keyboard, drive
/// or ports (the storage modes and ports, the USB, Thunderbolt and Type-C controllers, the keyboard's interface, the
/// graphics mode), change what the BIOS trusts or locks, or can never be undone (Absolute's module). A name the BIOS adds
/// later is not known to be safe.
const SAFE: &[&str] = &[
    "Intel VTX",
    "Intel VTD",
    "Trusted Execution Technology",
    "AMD-IOMMU",
    "AMD-SVM",
    "Above 4G decoding",
    "Re-Size BAR Support",
    "Active Efficient Cores",
    "GNA Device",
    "Dash Support",
    "KVM Feature",
    "AIMT-Support",
    "Wi-Fi",
    "WiGig",
    "Bluetooth",
    "WWAN",
    "Card Reader",
    "Wired LAN",
    "Audio",
    "Camera",
    "Fingerprint",
    "TBT Detection Gain",
    "Optical Drive",
    "Speader & Headphone",
    "Microphone",
    "CNVi WLAN/BT",
    "Privacy Screen",
    "Network Boot",
    "Wake on LAN",
    "Lid Open Resume",
    "Wake on WLAN",
    "Power-off USB Charge",
    "Battery Threshold",
    "USB Boot",
    "TBT Wake",
    "Wake on USB while lid closed",
    "TBT Wake from S4 Support",
    "USB Wake from S4 Support",
    "Wake on LAN from Dock",
    SUPERVISOR_PASSWORD,
    USER_PASSWORD,
    "Password on Boot",
    "F12 Boot Menu",
    "Function Key behavior",
    "D2D Recovery",
    "Keyboard backlight timeout",
    "Internal KB Numpad",
    "Fast Boot",
    "POST Animation & Sound",
    "Sound",
];

/// Ordinal, ignoring case (.NET's `OrdinalIgnoreCase` on these ASCII names).
fn same_name(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_uppercase)
        .eq(b.chars().flat_map(char::to_uppercase))
}

pub fn risk_of(name: &str) -> BiosRisk {
    if SAFE.iter().any(|safe| same_name(safe, name)) {
        BiosRisk::Normal
    } else {
        BiosRisk::Dangerous
    }
}

pub fn is_password(name: &str) -> bool {
    same_name(name, SUPERVISOR_PASSWORD) || same_name(name, USER_PASSWORD)
}

/// The settings in the `ListBIOSSettings` strings, in their order. A setting this laptop lacks has an empty string (or
/// none the BIOS could list); those, and anything not in the form "Name, Current[Value;Value;]", are left out.
pub fn parse_list<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<BiosSetting> {
    lines.into_iter().filter_map(parse_setting).collect()
}

/// One setting from "Name, Current[Value;Value;]". A password has no values: the BIOS lists it as "Name, Unsupported".
fn parse_setting(line: &str) -> Option<BiosSetting> {
    let (raw_name, rest) = line.split_once(',')?;
    if raw_name.is_empty() || raw_name.contains('\n') {
        return None;
    }
    let name = raw_name.trim();
    if name.is_empty() {
        return None;
    }
    let rest = rest.trim();
    let (current, raw_options) = if let Some(open) = rest.find('[') {
        let before = &rest[..open];
        if before.contains(']') {
            return None;
        }
        let after_open = &rest[open + 1..];
        let close = after_open.find(']')?;
        if !after_open[close + 1..].trim().is_empty() {
            return None;
        }
        (before.trim(), Some(&after_open[..close]))
    } else {
        if rest.contains(']') {
            return None;
        }
        (rest, None)
    };
    if is_password(name) {
        return Some(BiosSetting {
            name: name.to_owned(),
            kind: BiosSettingKind::Password,
            current: String::new(),
            options: Vec::new(),
            risk: risk_of(name),
        });
    }
    let options: Vec<String> = raw_options
        .map(|opts| {
            opts.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    (!options.is_empty()).then(|| BiosSetting {
        name: name.to_owned(),
        kind: BiosSettingKind::Choice,
        current: current.to_owned(),
        options,
        risk: risk_of(name),
    })
}

fn parse_status_code(text: &str) -> Option<u8> {
    let rest = text.trim_start().strip_prefix("0x")?;
    let hex_len = rest.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
    if !(1..=2).contains(&hex_len) {
        return None;
    }
    u8::from_str_radix(&rest[..hex_len], 16).ok()
}

/// What a method's `Return` text says: it starts with the status, as in "0x02 - Incorrect Password" (0 done, 8 done once
/// the laptop restarts, 1 not supported, 2 wrong password, 3 wrong parameters, 7 too many tries).
pub fn result(text: Option<&str>) -> BiosChangeResult {
    let Some(code) = text.and_then(parse_status_code) else {
        return BiosChangeResult::Failed;
    };
    match code {
        0 => BiosChangeResult::Done,
        8 => BiosChangeResult::RestartNeeded,
        1 => BiosChangeResult::Unsupported,
        2 => BiosChangeResult::WrongPassword,
        3 => BiosChangeResult::Rejected,
        7 => BiosChangeResult::TooManyAttempts,
        _ => BiosChangeResult::Failed,
    }
}

pub fn succeeded(result: BiosChangeResult) -> bool {
    matches!(result, BiosChangeResult::Done | BiosChangeResult::RestartNeeded)
}

/// Text the BIOS can take: it keeps one byte of each character, so anything but plain printable ASCII would arrive as
/// something else. Empty is fine only for `allow_empty` (the supervisor password when none is set).
pub fn is_plain_text(text: &str, allow_empty: bool) -> bool {
    (allow_empty || !text.is_empty())
        && text.chars().count() <= MAX_LENGTH
        && text.chars().all(|c| (' '..='~').contains(&c))
}
