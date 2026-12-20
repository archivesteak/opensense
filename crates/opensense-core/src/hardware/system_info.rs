//! What the OS says about the laptop: model, BIOS, serial number, power source, and whether this process is elevated.

#[cfg(windows)]
use windows::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, PSID, SECURITY_MAX_SID_SIZE, WinBuiltinAdministratorsSid,
};
#[cfg(windows)]
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
#[cfg(windows)]
use windows::core::BOOL;

#[cfg(windows)]
use crate::wmi_query;

/// Where the laptop's power comes from, as Windows reports it. `battery_percent` and `charging` are None without a
/// battery or when Windows does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerStatus {
    pub on_ac: bool,
    pub battery_percent: Option<i32>,
    pub charging: Option<bool>,
}

impl PowerStatus {
    pub fn new(on_ac: bool) -> Self {
        PowerStatus {
            on_ac,
            battery_percent: None,
            charging: None,
        }
    }
}

pub trait PowerSource: Send + Sync {
    fn read(&self) -> PowerStatus;
}

#[cfg(windows)]
#[derive(Default)]
pub struct SystemPowerSource;

#[cfg(windows)]
impl PowerSource for SystemPowerSource {
    fn read(&self) -> PowerStatus {
        const UNKNOWN: u8 = 255;
        const NO_BATTERY: u8 = 128;
        const CHARGING_FLAG: u8 = 8;
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: plain call into an owned struct.
        if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
            return PowerStatus::new(true);
        }
        let battery = status.BatteryFlag != UNKNOWN && status.BatteryFlag & NO_BATTERY == 0;
        PowerStatus {
            on_ac: status.ACLineStatus != 0,
            battery_percent: (battery && status.BatteryLifePercent <= 100).then_some(status.BatteryLifePercent as i32),
            charging: battery.then_some(status.BatteryFlag & CHARGING_FLAG != 0),
        }
    }
}

/// This process runs with administrator rights (an elevated token, or LocalSystem).
#[cfg(windows)]
pub fn is_elevated() -> bool {
    let mut sid = [0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
    let mut size = size_of_val(&sid) as u32;
    let sid = PSID(sid.as_mut_ptr().cast());
    let mut member = BOOL(0);
    // SAFETY: the SID buffer is as large as any SID; the token is the caller's own (None).
    unsafe {
        CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(sid), &mut size).is_ok()
            && CheckTokenMembership(Some(HANDLE::default()), sid, &mut member).is_ok()
            && member.as_bool()
    }
}

/// This process runs as root (effective uid 0).
#[cfg(unix)]
pub fn is_elevated() -> bool {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(windows)]
fn first(wql: &str) -> Option<wmi_query::WmiObject> {
    wmi_query::query("ROOT\\CIMV2", wql).ok()?.into_iter().next()
}

/// Manufacturer and model, e.g. "Acer Nitro AN515-57". Does not need elevation.
#[cfg(windows)]
pub fn read_model() -> Option<String> {
    let item = first("SELECT Manufacturer, Model FROM Win32_ComputerSystem")?;
    Some(
        format!(
            "{} {}",
            item.display("Manufacturer").unwrap_or_default(),
            item.display("Model").unwrap_or_default()
        )
        .trim()
        .to_owned(),
    )
}

#[cfg(windows)]
pub fn read_bios_version() -> Option<String> {
    first("SELECT SMBIOSBIOSVersion FROM Win32_BIOS")?.display("SMBIOSBIOSVersion")
}

/// The serial number on the label under the laptop (SMBIOS system serial). Does not need elevation.
#[cfg(windows)]
pub fn read_serial_number() -> Option<String> {
    let serial = first("SELECT SerialNumber FROM Win32_BIOS")?.display("SerialNumber")?;
    let serial = serial.trim();
    (!serial.is_empty()).then(|| serial.to_owned())
}

/// Acer's SNID, the all-digit form of a 22-character Acer serial number, as Acer Care Center shows it: characters 11 to
/// 13 as they are, characters 14 to 18 (hexadecimal) in decimal and padded to six digits, character 19 as it is, and
/// character 20 as a number (a digit as itself, a letter counting from 10 for A). None for other serials.
pub fn snid(serial_number: Option<&str>) -> Option<String> {
    let serial: Vec<char> = serial_number?.chars().collect();
    if serial.len() != 22 {
        return None;
    }
    let middle_text: String = serial[13..18].iter().collect();
    // Hex digits only (no sign or prefix).
    if !middle_text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let middle = i32::from_str_radix(&middle_text, 16).ok()?;
    let last = match serial[19].to_ascii_uppercase() {
        digit @ '0'..='9' => digit as i32 - '0' as i32,
        letter @ 'A'..='Z' => letter as i32 - 'A' as i32 + 10,
        _ => return None,
    };
    let start: String = serial[10..13].iter().collect();
    Some(format!("{start}{middle:06}{}{last}", serial[18]))
}
