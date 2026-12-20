//! Linux system interfaces: DMI, SMBIOS, ACPI tables, power supply, battery health, sleep inhibition, ESP boot logo,
//! internal panel mode, and cross-process named mutexes (`flock`).

use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use opensense_contract::boot::{BootLogoFormat, BootLogoImage, BootLogoResult, PixelSize, rules};
use opensense_contract::hardware::{AcerSmbios, BatteryHealth};
use opensense_contract::settings::SavedPowerScheme;

use crate::hardware::acpi::AcpiTable;
use crate::hardware::boot::{BootLogoStore, StoredLogo};
use crate::hardware::system_info::{PowerSource, PowerStatus};
use crate::hardware::system_power::{PowerOverride, SystemPower};

const DMI_DIR: &str = "/sys/class/dmi/id";
const SMBIOS_TABLE_PATH: &str = "/sys/firmware/dmi/tables/DMI";
const ACPI_TABLES_DIR: &str = "/sys/firmware/acpi/tables";
const POWER_SUPPLY_DIR: &str = "/sys/class/power_supply";
const DRM_DIR: &str = "/sys/class/drm";
const PROC_MOUNTS_PATH: &str = "/proc/mounts";
const ESP_CANDIDATES: [&str; 3] = ["/boot/efi", "/efi", "/boot"];
const FORMATS: [BootLogoFormat; 2] = [BootLogoFormat::Gif, BootLogoFormat::Jpeg];
const TEMP_NAME: &str = "AcerLogo.new";
const SPACE_MARGIN: u64 = 1024 * 1024;
const CALIBRATION_REASON: &str = "OpenSense is calibrating the battery";

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Manufacturer and product name from `/sys/class/dmi/id/{sys_vendor,product_name}`.
pub fn model() -> Option<String> {
    let vendor = read_trimmed(Path::new(DMI_DIR).join("sys_vendor"));
    let product = read_trimmed(Path::new(DMI_DIR).join("product_name"));
    match (vendor, product) {
        (Some(v), Some(p)) => Some(format!("{v} {p}")),
        (Some(v), None) => Some(v),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

/// BIOS version string from `/sys/class/dmi/id/bios_version`.
pub fn bios_version() -> Option<String> {
    read_trimmed(Path::new(DMI_DIR).join("bios_version"))
}

/// System serial number from `/sys/class/dmi/id/product_serial` (typically root-readable only).
pub fn serial_number() -> Option<String> {
    read_trimmed(Path::new(DMI_DIR).join("product_serial"))
}

/// Acer's OEM SMBIOS structures parsed from `/sys/firmware/dmi/tables/DMI`.
pub fn read_smbios() -> AcerSmbios {
    fs::read(SMBIOS_TABLE_PATH)
        .map(|bytes| AcerSmbios::parse(&bytes))
        .unwrap_or_default()
}

fn ssdt_sort_key(name: &str) -> (u8, u32, &str) {
    if name == "DSDT" {
        return (0, 0, name);
    }
    let suffix = name.strip_prefix("SSDT").unwrap_or("");
    let index = if suffix.is_empty() {
        0
    } else {
        suffix.parse::<u32>().unwrap_or(u32::MAX)
    };
    (1, index, name)
}

/// Reads `DSDT` and all `SSDT*` tables from `/sys/firmware/acpi/tables/`.
pub fn read_acpi_tables() -> Vec<AcpiTable> {
    let root = Path::new(ACPI_TABLES_DIR);
    let mut names = Vec::new();
    if root.join("DSDT").is_file() {
        names.push("DSDT".to_owned());
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with("SSDT") && entry.path().is_file() {
                names.push(name);
            }
        }
    }
    names.sort_by(|a, b| ssdt_sort_key(a).cmp(&ssdt_sort_key(b)));
    names
        .into_iter()
        .filter_map(|name| fs::read(root.join(&name)).ok().map(|data| AcpiTable::new(name, data)))
        .collect()
}

/// Linux power-source reader backed by `/sys/class/power_supply/*`.
#[derive(Default)]
pub struct LinuxPowerSource;

impl LinuxPowerSource {
    pub fn new() -> Self {
        LinuxPowerSource
    }
}

fn read_power_status(root: &Path) -> PowerStatus {
    let Ok(entries) = fs::read_dir(root) else {
        return PowerStatus::new(true);
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut saw_mains = false;
    let mut mains_online = false;
    let mut saw_usb = false;
    let mut usb_online = false;
    let mut battery_percent = None;
    let mut charging = None;
    let mut battery_discharging = false;

    for (_, dir) in dirs {
        let Some(kind) = read_trimmed(dir.join("type")) else {
            continue;
        };
        match kind.as_str() {
            "Mains" => {
                saw_mains = true;
                if read_trimmed(dir.join("online")).as_deref() == Some("1") {
                    mains_online = true;
                }
            }
            "USB" => {
                if read_trimmed(dir.join("scope")).as_deref() == Some("Device") {
                    continue;
                }
                saw_usb = true;
                if read_trimmed(dir.join("online")).as_deref() == Some("1") {
                    usb_online = true;
                }
            }
            "Battery" if battery_percent.is_none() && charging.is_none() => {
                if read_trimmed(dir.join("scope")).as_deref() == Some("Device") {
                    continue;
                }
                if read_trimmed(dir.join("present")).as_deref() == Some("0") {
                    continue;
                }
                battery_percent = read_trimmed(dir.join("capacity"))
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&p| (0..=100).contains(&p));
                if let Some(status) = read_trimmed(dir.join("status")) {
                    charging = match status.as_str() {
                        "Charging" => Some(true),
                        "Discharging" => {
                            battery_discharging = true;
                            Some(false)
                        }
                        "Full" | "Not charging" => Some(false),
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }

    let on_ac = if saw_mains || saw_usb {
        mains_online || usb_online
    } else {
        !battery_discharging
    };
    PowerStatus {
        on_ac,
        battery_percent,
        charging,
    }
}

impl PowerSource for LinuxPowerSource {
    fn read(&self) -> PowerStatus {
        read_power_status(Path::new(POWER_SUPPLY_DIR))
    }
}

fn read_u64_file(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn read_battery_health_at(root: &Path) -> Option<BatteryHealth> {
    let mut dirs: Vec<(String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("BAT").then(|| (name, entry.path()))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (_, dir) in dirs {
        if read_trimmed(dir.join("present")).as_deref() == Some("0") {
            continue;
        }
        let (design, full, relative) = if let (Some(d), Some(f)) = (
            read_u64_file(&dir.join("energy_full_design")),
            read_u64_file(&dir.join("energy_full")),
        ) {
            (d / 1000, f / 1000, false)
        } else if let (Some(d), Some(f)) = (
            read_u64_file(&dir.join("charge_full_design")),
            read_u64_file(&dir.join("charge_full")),
        ) {
            if let Some(voltage_uv) = read_u64_file(&dir.join("voltage_min_design")).filter(|&v| v > 0) {
                let to_mwh = |uah: u64| ((uah as u128 * voltage_uv as u128) / 1_000_000_000) as u64;
                (to_mwh(d), to_mwh(f), false)
            } else {
                (d / 1000, f / 1000, true)
            }
        } else {
            continue;
        };
        if design == 0 {
            continue;
        }
        let cycle_count = read_u64_file(&dir.join("cycle_count"))
            .filter(|&c| c > 0 && c < i32::MAX as u64)
            .map(|c| c as i32);
        return Some(BatteryHealth {
            design_capacity: design.min(i32::MAX as u64) as i32,
            full_charge_capacity: full.min(i32::MAX as u64) as i32,
            cycle_count,
            relative,
            manufacturer: read_trimmed(dir.join("manufacturer")),
            name: read_trimmed(dir.join("model_name")),
        });
    }
    None
}

/// Reads battery wear and identity information from `/sys/class/power_supply/BAT*`.
pub fn read_battery_health() -> Option<BatteryHealth> {
    read_battery_health_at(Path::new(POWER_SUPPLY_DIR))
}

/// Linux [`SystemPower`] implementation using `systemd-inhibit` with graceful fallback when unavailable.
#[derive(Default)]
pub struct LinuxSystemPower {
    inhibitor: Mutex<Option<Child>>,
}

impl LinuxSystemPower {
    pub fn new() -> Self {
        LinuxSystemPower::default()
    }
}

impl SystemPower for LinuxSystemPower {
    fn hold_awake(&self) {
        let mut guard = crate::lock(&self.inhibitor);
        if let Some(child) = guard.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return;
            }
            *guard = None;
        }
        match Command::new("systemd-inhibit")
            .args([
                "--what=sleep:idle:handle-lid-switch",
                "--who=OpenSense",
                &format!("--why={CALIBRATION_REASON}"),
                "--mode=block",
                "sleep",
                "infinity",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => *guard = Some(child),
            Err(err) => log::warn!("Could not inhibit sleep via systemd-inhibit: {err}"),
        }
    }

    fn release_awake(&self) {
        if let Some(mut child) = crate::lock(&self.inhibitor).take() {
            // Send SIGTERM first so systemd-inhibit tears down its child cleanly instead of orphaning `sleep`.
            // SAFETY: `child.id()` is the live PID of our still-unreaped child process.
            unsafe {
                let _ = libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                    _ => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn override_settings(&self, _changes: &[PowerOverride]) -> Option<SavedPowerScheme> {
        None
    }

    fn restore(&self, _saved: &SavedPowerScheme) -> bool {
        true
    }
}

impl Drop for LinuxSystemPower {
    fn drop(&mut self) {
        self.release_awake();
    }
}

fn unescape_mount_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn find_mounted_esp(log: &mut dyn FnMut(&str)) -> Option<PathBuf> {
    let mut vfat_mounts = Vec::new();
    if let Ok(mounts) = fs::read_to_string(PROC_MOUNTS_PATH) {
        for line in mounts.lines() {
            let mut cols = line.split_whitespace();
            let (_dev, Some(mount_point), Some(fstype)) = (cols.next(), cols.next(), cols.next()) else {
                continue;
            };
            if matches!(fstype, "vfat" | "msdos") {
                vfat_mounts.push(PathBuf::from(unescape_mount_path(mount_point)));
            }
        }
    }
    for candidate in ESP_CANDIDATES {
        let path = Path::new(candidate);
        if vfat_mounts.iter().any(|m| m == path) && path.is_dir() {
            log(&format!("EFI system partition: {candidate}"));
            return Some(path.to_path_buf());
        }
    }
    // Fallback for automounted ESPs (e.g. systemd-boot autofs) where probing EFI triggers mounting.
    for candidate in ESP_CANDIDATES {
        let path = Path::new(candidate);
        if path.join("EFI").is_dir() {
            log(&format!("EFI system partition: {candidate}"));
            return Some(path.to_path_buf());
        }
    }
    log("EFI system partition: none");
    None
}

fn free_space_bytes(path: &Path) -> Option<u64> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is NUL-terminated and `stat` points to writable memory of size `sizeof(statvfs)`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0, so `stat` is initialized.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    Some((stat.f_bavail as u64).saturating_mul(block_size))
}

fn delete_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Writes and reads custom boot logos directly under `<esp>/EFI/OEM`.
pub struct LinuxBootLogoStore {
    pub folder: PathBuf,
}

impl LinuxBootLogoStore {
    pub fn new(esp_root: impl AsRef<Path>) -> Self {
        LinuxBootLogoStore {
            folder: esp_root.as_ref().join("EFI").join("OEM"),
        }
    }

    fn try_write(&self, image: &BootLogoImage, data: &[u8], temp: &Path) -> io::Result<BootLogoResult> {
        fs::create_dir_all(&self.folder)?;
        delete_if_present(temp)?;
        if free_space_bytes(&self.folder).is_some_and(|free| free < data.len() as u64 + SPACE_MARGIN) {
            return Ok(BootLogoResult::NoSpace);
        }
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_SYNC)
                .open(temp)?;
            file.write_all(data)?;
            file.sync_all()?;
        }
        for format in FORMATS {
            delete_if_present(&self.folder.join(BootLogoImage::file_name_for(format)))?;
        }
        fs::rename(temp, self.folder.join(image.file_name()))?;
        if let Ok(dir) = File::open(&self.folder) {
            let _ = dir.sync_all();
        }
        Ok(BootLogoResult::Done)
    }
}

impl BootLogoStore for LinuxBootLogoStore {
    fn read(&self) -> io::Result<Option<StoredLogo>> {
        for format in FORMATS {
            let file = self.folder.join(BootLogoImage::file_name_for(format));
            let Ok(meta) = fs::metadata(&file) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let data = if meta.len() <= rules::MAX_BYTES as u64 {
                Some(fs::read(&file)?)
            } else {
                None
            };
            return Ok(Some((format, data)));
        }
        Ok(None)
    }

    fn write(&self, image: &BootLogoImage, data: &[u8]) -> BootLogoResult {
        let temp = self.folder.join(TEMP_NAME);
        match self.try_write(image, data, &temp) {
            Ok(result) => result,
            Err(_) => {
                let _ = delete_if_present(&temp);
                BootLogoResult::WriteFailed
            }
        }
    }

    fn restore(&self) -> bool {
        FORMATS
            .iter()
            .all(|format| delete_if_present(&self.folder.join(BootLogoImage::file_name_for(*format))).is_ok())
    }
}

/// Locates the mounted EFI system partition (`/boot/efi`, `/efi`, `/boot`) and opens its `EFI/OEM` directory.
pub fn open_boot_logo(log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
    let esp = find_mounted_esp(log)?;
    Some(Arc::new(LinuxBootLogoStore::new(esp)))
}

fn parse_mode(text: &str) -> Option<PixelSize> {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let (w, h) = first.split_once('x')?;
    let width = w.parse::<i32>().ok()?;
    let height = h.parse::<i32>().ok()?;
    (width > 0 && height > 0).then_some(PixelSize::new(width, height))
}

fn read_internal_screen_at(drm_dir: &Path) -> Option<PixelSize> {
    let mut connectors: Vec<(String, PathBuf)> = fs::read_dir(drm_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with("card") && name.contains("-eDP-")).then(|| (name, entry.path()))
        })
        .collect();
    connectors.sort_by(|a, b| a.0.cmp(&b.0));

    let mut fallback = None;
    for (_, dir) in connectors {
        let Ok(modes) = fs::read_to_string(dir.join("modes")) else {
            continue;
        };
        let Some(size) = parse_mode(&modes) else {
            continue;
        };
        if read_trimmed(dir.join("status")).as_deref() == Some("connected") {
            return Some(size);
        }
        fallback.get_or_insert(size);
    }
    fallback
}

/// Reads the internal eDP panel's preferred resolution from `/sys/class/drm/card*-eDP-*/modes`.
pub fn read_internal_screen() -> Option<PixelSize> {
    read_internal_screen_at(Path::new(DRM_DIR))
}

fn sanitize_mutex_name(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "opensense.lock".to_owned()
    } else {
        format!("{sanitized}.lock")
    }
}

fn open_lock_file(file_name: &str) -> io::Result<File> {
    let primary = Path::new("/run/lock").join(file_name);
    if let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&primary)
    {
        return Ok(file);
    }
    let fallback_dir = env::var_os("TMPDIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let fallback = fallback_dir.join(file_name);
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&fallback)
}

/// Cross-process named mutex backed by `flock(LOCK_EX | LOCK_NB)` on `/run/lock/` (with `$TMPDIR` / `/tmp` fallback).
pub struct LinuxNamedMutex {
    file: File,
}

/// Guard releasing a [`LinuxNamedMutex`] on drop.
pub struct LinuxNamedMutexGuard<'a> {
    mutex: &'a LinuxNamedMutex,
}

impl Drop for LinuxNamedMutexGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: unlocks the valid fd acquired by `LinuxNamedMutex::lock`.
        unsafe {
            let _ = libc::flock(self.mutex.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl LinuxNamedMutex {
    /// Opens or creates the lock file corresponding to `name`.
    pub fn open(name: &str) -> io::Result<Self> {
        let file = open_lock_file(&sanitize_mutex_name(name))?;
        Ok(LinuxNamedMutex { file })
    }

    /// Attempts to acquire the exclusive lock within `timeout_ms` milliseconds.
    pub fn lock(&self, timeout_ms: u32) -> Option<LinuxNamedMutexGuard<'_>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let fd = self.file.as_raw_fd();
        loop {
            // SAFETY: valid open file descriptor held by `&self`.
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Some(LinuxNamedMutexGuard { mutex: self });
            }
            let errno = io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::EINTR) {
                continue;
            }
            if errno != Some(libc::EWOULDBLOCK) && errno != Some(libc::EAGAIN) {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let sleep = (deadline - now).min(Duration::from_millis(5));
            thread::sleep(sleep);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_drm_mode_and_mutex_name() {
        assert_eq!(parse_mode("2560x1600\n1920x1080\n"), Some(PixelSize::new(2560, 1600)));
        assert_eq!(parse_mode("\n  1920x1080 \n"), Some(PixelSize::new(1920, 1080)));
        assert_eq!(parse_mode("0x1080"), None);
        assert_eq!(parse_mode("invalid"), None);
        assert_eq!(
            sanitize_mutex_name(r"Global\ECHIDFeatureVID_1025&PID_174B"),
            "Global_ECHIDFeatureVID_1025_PID_174B.lock"
        );
    }

    #[test]
    fn ssdt_tables_sort_numerically() {
        let mut names = vec!["SSDT10", "SSDT2", "SSDT", "DSDT", "SSDT1"];
        names.sort_by(|a, b| ssdt_sort_key(a).cmp(&ssdt_sort_key(b)));
        assert_eq!(names, vec!["DSDT", "SSDT", "SSDT1", "SSDT2", "SSDT10"]);
    }

    #[test]
    fn named_mutex_excludes_across_separate_opens() {
        let name = format!("opensense-test-{}", std::process::id());
        let a = LinuxNamedMutex::open(&name).unwrap();
        let b = LinuxNamedMutex::open(&name).unwrap();
        let guard = a.lock(100).unwrap();
        assert!(b.lock(20).is_none());
        drop(guard);
        assert!(b.lock(100).is_some());
    }
}
