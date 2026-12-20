//! The pictures the firmware shows at power-on, and the screen they must fit.

#[cfg(windows)]
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use opensense_contract::boot::PixelSize;
use opensense_contract::boot::{BootLogoFormat, BootLogoImage, BootLogoResult, rules};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{FILE_FLAG_WRITE_THROUGH, GetDiskFreeSpaceExW};
#[cfg(windows)]
use windows::core::PCWSTR;

#[cfg(windows)]
use crate::wmi_query;

/// The custom picture now in use: its format, and its bytes unless it is larger than [`rules::MAX_BYTES`].
pub type StoredLogo = (BootLogoFormat, Option<Vec<u8>>);

/// The pictures the firmware shows at power-on, kept in `\EFI\OEM` on the EFI system partition.
pub trait BootLogoStore: Send + Sync {
    /// The custom picture, or None while Acer's logo shows.
    fn read(&self) -> io::Result<Option<StoredLogo>>;

    fn write(&self, image: &BootLogoImage, data: &[u8]) -> BootLogoResult;

    /// Removes the custom picture, so Acer's logo shows again. False if a file couldn't be deleted.
    fn restore(&self) -> bool;
}

const TEMP_NAME: &str = "AcerLogo.new";

/// Room left for the file system's own bookkeeping.
const SPACE_MARGIN: u64 = 1024 * 1024;

const FORMATS: [BootLogoFormat; 2] = [BootLogoFormat::Gif, BootLogoFormat::Jpeg];

pub type FreeSpace = Box<dyn Fn() -> Option<u64> + Send + Sync>;

/// The `\EFI\OEM` folder under a root. A new picture is written and flushed next to the old one before the old one is
/// removed, so running out of space or a failed write leaves the previous logo in place.
pub struct BootLogoFolder {
    pub folder: PathBuf,
    free_space: FreeSpace,
}

impl BootLogoFolder {
    pub fn new(root: impl AsRef<Path>, free_space: FreeSpace) -> Self {
        BootLogoFolder {
            folder: root.as_ref().join("EFI").join("OEM"),
            free_space,
        }
    }

    /// The EFI system partition Windows boots from (it has no drive letter), or None when there is none.
    #[cfg(windows)]
    pub fn open_system_partition(log: &mut dyn FnMut(&str)) -> Option<BootLogoFolder> {
        let volume = find_system_partition(log)?;
        let probe = volume.clone();
        Some(BootLogoFolder::new(&volume, Box::new(move || free_space(&probe))))
    }

    fn delete_if_present(path: &Path) -> io::Result<()> {
        if path.exists() { fs::remove_file(path) } else { Ok(()) }
    }

    fn try_write(&self, image: &BootLogoImage, data: &[u8], temp: &Path) -> io::Result<BootLogoResult> {
        fs::create_dir_all(&self.folder)?;
        Self::delete_if_present(temp)?;
        if (self.free_space)().is_some_and(|free| free < data.len() as u64 + SPACE_MARGIN) {
            return Ok(BootLogoResult::NoSpace);
        }
        {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(windows)]
            options.custom_flags(FILE_FLAG_WRITE_THROUGH.0);
            let mut file = options.open(temp)?;
            file.write_all(data)?;
            file.sync_all()?;
        }
        // The firmware takes whichever picture it finds; there must be only one.
        for format in FORMATS {
            Self::delete_if_present(&self.folder.join(BootLogoImage::file_name_for(format)))?;
        }
        fs::rename(temp, self.folder.join(image.file_name()))?;
        Ok(BootLogoResult::Done)
    }
}

impl BootLogoStore for BootLogoFolder {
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
                let _ = Self::delete_if_present(&temp);
                BootLogoResult::WriteFailed
            }
        }
    }

    fn restore(&self) -> bool {
        FORMATS
            .iter()
            .all(|format| Self::delete_if_present(&self.folder.join(BootLogoImage::file_name_for(*format))).is_ok())
    }
}

/// The partition Windows marks as its system partition, if it is an EFI system partition, as a volume path
/// (`\\?\Volume{...}\`). Acer's software looks for a volume labelled "ESP", which only its factory image sets.
#[cfg(windows)]
fn find_system_partition(log: &mut dyn FnMut(&str)) -> Option<String> {
    const ESP_TYPE: &str = "{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}";
    match wmi_query::query(
        "ROOT\\Microsoft\\Windows\\Storage",
        "SELECT DiskNumber, PartitionNumber, GptType, IsSystem, AccessPaths FROM MSFT_Partition",
    ) {
        Ok(partitions) => {
            for partition in partitions {
                let system = matches!(partition.get("IsSystem"), wmi_query::WmiProperty::Bool(true));
                if !system
                    || !partition
                        .text("GptType")
                        .is_some_and(|t| t.eq_ignore_ascii_case(ESP_TYPE))
                {
                    continue;
                }
                let volume = partition
                    .texts("AccessPaths")
                    .unwrap_or_default()
                    .iter()
                    .find(|p| p.to_ascii_lowercase().starts_with(r"\\?\volume{"))
                    .cloned();
                log(&format!(
                    "EFI system partition: disk {} partition {}, {}",
                    partition.display("DiskNumber").unwrap_or_default(),
                    partition.display("PartitionNumber").unwrap_or_default(),
                    volume.as_deref().unwrap_or("no volume path")
                ));
                if volume.is_some() {
                    return volume;
                }
            }
            log("EFI system partition: none");
        }
        Err(e) => log(&format!("EFI system partition: {}", e.message())),
    }
    None
}

#[cfg(windows)]
fn free_space(volume: &str) -> Option<u64> {
    let wide: Vec<u16> = volume.encode_utf16().chain(std::iter::once(0)).collect();
    let mut available = 0u64;
    // SAFETY: a NUL-terminated path and an owned counter.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None) }.ok()?;
    Some(available)
}

/// The native resolution (the monitor's preferred mode) of the laptop's own screen, where the firmware shows the boot
/// logo; None when Windows doesn't list it, e.g. with the lid closed. Works in a service: the monitor driver's WMI
/// classes need no desktop.
#[cfg(windows)]
pub fn read_internal_screen() -> Option<PixelSize> {
    // D3DKMDT_VIDEO_OUTPUT_TECHNOLOGY values of built-in panels: LVDS, embedded DisplayPort, embedded UDI, internal.
    const BUILT_IN: [u64; 4] = [6, 11, 13, 0x8000_0000];
    let connections = wmi_query::query(
        "ROOT\\WMI",
        "SELECT InstanceName, VideoOutputTechnology FROM WmiMonitorConnectionParams",
    )
    .ok()?;
    let built_in: HashSet<String> = connections
        .iter()
        .filter(|c| {
            c.unsigned("VideoOutputTechnology")
                .is_some_and(|t| BUILT_IN.contains(&t))
        })
        .filter_map(|c| c.text("InstanceName").map(str::to_ascii_lowercase))
        .collect();

    let modes = wmi_query::query(
        "ROOT\\WMI",
        "SELECT InstanceName, MonitorSourceModes, PreferredMonitorSourceModeIndex FROM WmiMonitorListedSupportedSourceModes",
    )
    .ok()?;
    for monitor in modes {
        let Some(name) = monitor.text("InstanceName") else {
            continue;
        };
        if !built_in.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let (Some(list), Some(preferred)) = (
            monitor.objects("MonitorSourceModes"),
            monitor.unsigned("PreferredMonitorSourceModeIndex"),
        ) else {
            continue;
        };
        let Some(mode) = list.get(preferred as usize) else {
            continue;
        };
        if let (Some(width), Some(height)) = (
            mode.unsigned("HorizontalActivePixels"),
            mode.unsigned("VerticalActivePixels"),
        ) && width > 0
            && height > 0
        {
            return Some(PixelSize::new(width as i32, height as i32));
        }
    }
    None
}
