//! Reading Acer's OEM SMBIOS structures (parsed by [`AcerSmbios::parse`]). Readable without elevation.

#[cfg(windows)]
use opensense_contract::hardware::AcerSmbios;
#[cfg(windows)]
use windows::Win32::System::SystemInformation::{FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable};

/// The structures in this PC's SMBIOS table; empty when Windows gives none.
#[cfg(windows)]
pub fn read() -> AcerSmbios {
    const RSMB: u32 = 0x5253_4D42; // 'RSMB'
    let provider = FIRMWARE_TABLE_PROVIDER(RSMB);
    // SAFETY: a null buffer asks for the size only.
    let size = unsafe { GetSystemFirmwareTable(provider, 0, None) };
    if size == 0 {
        return AcerSmbios::default();
    }
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: the buffer is as long as the call is told.
    if unsafe { GetSystemFirmwareTable(provider, 0, Some(&mut buffer)) } != size || buffer.len() < 8 {
        return AcerSmbios::default();
    }

    // RawSMBIOSData header: 4 bytes of version info, then the table length.
    let declared = u32::from_le_bytes([buffer[4], buffer[5], buffer[6], buffer[7]]) as usize;
    let length = declared.min(buffer.len() - 8);
    AcerSmbios::parse(&buffer[8..8 + length])
}
