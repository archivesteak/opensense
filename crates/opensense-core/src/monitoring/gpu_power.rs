//! The discrete GPU's power state as Windows records it (Device Manager's "Power data"): read from Windows' own records
//! of the device, never from the GPU, so it can't wake it. Windows only knows the GPU is off when it powers it off
//! itself, i.e. when the driver has enabled D3cold for it; older Optimus drivers cut the power on their own while Windows
//! goes on reporting D0. There this answers None rather than a D0 that may be wrong, unless the GPU is the laptop's
//! only one: then it runs the display, and nothing powers it off.

#[cfg(windows)]
mod windows_impl {
    use windows::Wdk::System::SystemServices::PciDeviceD3Cold_State_Enabled_BitIndex;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_PropertyW, CM_Get_Device_ID_List_SizeW,
        CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, GUID_DEVCLASS_DISPLAY,
    };
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_PowerData, DEVPROPTYPE};
    use windows::Win32::Foundation::DEVPROPKEY;
    use windows::Win32::System::Power::{CM_POWER_DATA, PowerDeviceD0, PowerDeviceD1, PowerDeviceD2, PowerDeviceD3};
    use windows::core::{GUID, HSTRING, PCWSTR};

    use crate::monitoring::GpuPowerState;
    use crate::monitoring::adapters::GpuAdapter;

    /// DEVPKEY_PciDevice_D3ColdSupport (pciprop.h); the windows crate only has it among the Wi-Fi APIs.
    const D3_COLD_SUPPORT: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0x3ab22e31_8264_4b4e_9af5_a8d2d8e33e62),
        pid: 38,
    };

    pub struct WindowsGpuPowerState {
        instance_id: HSTRING,
        only_gpu: bool,
    }

    impl WindowsGpuPowerState {
        /// Finds `gpu`'s display adapter device; None when there is none.
        pub fn try_open(gpu: &GpuAdapter, only_gpu: bool) -> Option<WindowsGpuPowerState> {
            let filter = HSTRING::from(format!("{{{:?}}}", GUID_DEVCLASS_DISPLAY).to_ascii_lowercase());
            let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
            let mut length = 0u32;
            // SAFETY: the size call, then a buffer of that size.
            let ids = unsafe {
                if CM_Get_Device_ID_List_SizeW(&mut length, &filter, flags) != CR_SUCCESS || length == 0 {
                    return None;
                }
                let mut buffer = vec![0u16; length as usize];
                if CM_Get_Device_ID_ListW(&filter, &mut buffer, flags) != CR_SUCCESS {
                    return None;
                }
                buffer
            };
            let prefix = format!("{}\\", gpu.pnp_hardware_id()).to_ascii_lowercase();
            let id = ids
                .split(|c| *c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .find(|i| i.to_ascii_lowercase().starts_with(&prefix))?;
            Some(WindowsGpuPowerState {
                instance_id: HSTRING::from(id),
                only_gpu,
            })
        }
    }

    /// A fixed-size property of a device node.
    fn read_property<T: Default + Copy>(node: u32, key: &DEVPROPKEY) -> Option<T> {
        let mut value = T::default();
        let mut kind = DEVPROPTYPE::default();
        let mut size = size_of::<T>() as u32;
        // SAFETY: the buffer is one T, as its size says.
        let result =
            unsafe { CM_Get_DevNode_PropertyW(node, key, &mut kind, Some((&raw mut value).cast()), &mut size, 0) };
        (result == CR_SUCCESS && size as usize == size_of::<T>()).then_some(value)
    }

    impl GpuPowerState for WindowsGpuPowerState {
        fn is_on(&self) -> Option<bool> {
            let mut node = 0u32;
            // SAFETY: a NUL-terminated id.
            if unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(self.instance_id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) }
                != CR_SUCCESS
            {
                return None;
            }
            let power: CM_POWER_DATA = read_property(node, &DEVPKEY_Device_PowerData)?;
            let state = power.PD_MostRecentPowerState;
            if state == PowerDeviceD0 {
                let d3_cold = || {
                    read_property::<u32>(node, &D3_COLD_SUPPORT)
                        .is_some_and(|v| v & (1 << PciDeviceD3Cold_State_Enabled_BitIndex.0) != 0)
                };
                (self.only_gpu || d3_cold()).then_some(true)
            } else if [PowerDeviceD1, PowerDeviceD2, PowerDeviceD3].contains(&state) {
                Some(false)
            } else {
                None
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WindowsGpuPowerState;
