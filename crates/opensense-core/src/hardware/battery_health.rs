//! The laptop's battery through Windows' battery class driver; needs no administrator rights.

#[cfg(windows)]
mod windows_impl {
    use opensense_contract::hardware::BatteryHealth;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
        CR_BUFFER_SMALL, CR_SUCCESS,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Power::{
        BATTERY_CAPACITY_RELATIVE, BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION, BATTERY_QUERY_INFORMATION_LEVEL,
        GUID_DEVICE_BATTERY, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_TAG,
    };
    use windows::core::PCWSTR;

    const INFORMATION: i32 = 0;
    const DEVICE_NAME: i32 = 4;
    const MANUFACTURE_NAME: i32 = 6;

    /// The first battery that answers; None without one.
    pub fn read() -> Option<BatteryHealth> {
        for path in battery_paths() {
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: a NUL-terminated path; the handle is closed below.
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            };
            let Ok(handle) = handle else {
                continue;
            };
            let health = describe(handle);
            // SAFETY: opened above.
            let _ = unsafe { CloseHandle(handle) };
            if health.is_some() {
                return health;
            }
        }
        None
    }

    fn describe(handle: HANDLE) -> Option<BatteryHealth> {
        // The tag names the battery now in the slot; queries about another one fail.
        let wait = 0u32;
        let mut tag = 0u32;
        // SAFETY: input and output are one u32 each, as their sizes say.
        let tagged = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_TAG,
                Some((&raw const wait).cast()),
                size_of::<u32>() as u32,
                Some((&raw mut tag).cast()),
                size_of::<u32>() as u32,
                None,
                None,
            )
        };
        if tagged.is_err() || tag == 0 {
            return None;
        }

        let mut info = BATTERY_INFORMATION::default();
        if !query(
            handle,
            tag,
            INFORMATION,
            (&raw mut info).cast(),
            size_of::<BATTERY_INFORMATION>() as u32,
        ) || info.DesignedCapacity == 0
        {
            return None;
        }
        Some(BatteryHealth {
            design_capacity: info.DesignedCapacity.min(i32::MAX as u32) as i32,
            full_charge_capacity: info.FullChargedCapacity.min(i32::MAX as u32) as i32,
            cycle_count: (info.CycleCount > 0 && info.CycleCount < i32::MAX as u32).then_some(info.CycleCount as i32),
            relative: info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0,
            manufacturer: text(handle, tag, MANUFACTURE_NAME),
            name: text(handle, tag, DEVICE_NAME),
        })
    }

    fn query(handle: HANDLE, tag: u32, level: i32, output: *mut core::ffi::c_void, size: u32) -> bool {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: BATTERY_QUERY_INFORMATION_LEVEL(level),
            ..Default::default()
        };
        let mut returned = 0u32;
        // SAFETY: the output buffer is `size` bytes long, as the caller says.
        let done = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some((&raw const query).cast()),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(output),
                size,
                Some(&mut returned),
                None,
            )
        };
        done.is_ok() && returned > 0
    }

    fn text(handle: HANDLE, tag: u32, level: i32) -> Option<String> {
        const LENGTH: usize = 128;
        let mut buffer = [0u16; LENGTH];
        if !query(handle, tag, level, buffer.as_mut_ptr().cast(), (LENGTH * 2) as u32) {
            return None;
        }
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(LENGTH);
        let text = String::from_utf16_lossy(&buffer[..end]).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    fn battery_paths() -> Vec<String> {
        loop {
            let mut length = 0u32;
            // SAFETY: the size call, then a buffer of that size.
            unsafe {
                if CM_Get_Device_Interface_List_SizeW(
                    &mut length,
                    &GUID_DEVICE_BATTERY,
                    PCWSTR::null(),
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                ) != CR_SUCCESS
                {
                    return Vec::new();
                }
                let mut buffer = vec![0u16; length as usize];
                let result = CM_Get_Device_Interface_ListW(
                    &GUID_DEVICE_BATTERY,
                    PCWSTR::null(),
                    &mut buffer,
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                );
                if result == CR_SUCCESS {
                    return buffer
                        .split(|c| *c == 0)
                        .filter(|s| !s.is_empty())
                        .map(String::from_utf16_lossy)
                        .collect();
                }
                if result != CR_BUFFER_SMALL {
                    // a battery arrived in between: ask again (only on a small buffer)
                    return Vec::new();
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::read;
