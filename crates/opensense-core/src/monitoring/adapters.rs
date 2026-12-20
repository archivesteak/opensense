//! The hardware GPUs, through DXGI on Windows (no Direct3D device is created).

#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuAdapter {
    pub name: String,
    pub vendor_id: u32,
    pub dedicated_memory: u64,
    pub luid_low: u32,
    pub luid_high: i32,
    pub device_id: u32,
    pub subsystem_id: u32,
    pub revision: u32,
}

impl GpuAdapter {
    pub const NVIDIA_VENDOR_ID: u32 = 0x10DE;

    /// The LUID as it appears in "GPU Engine" counter instance names.
    pub fn counter_luid(&self) -> String {
        format!("luid_0x{:08X}_0x{:08X}", self.luid_high, self.luid_low)
    }

    /// The PCI hardware ID its device instance ID starts with, e.g. `PCI\VEN_10DE&DEV_249D&SUBSYS_153A1025&REV_A1`.
    pub fn pnp_hardware_id(&self) -> String {
        format!(
            r"PCI\VEN_{:04X}&DEV_{:04X}&SUBSYS_{:08X}&REV_{:02X}",
            self.vendor_id, self.device_id, self.subsystem_id, self.revision
        )
    }
}

#[cfg(windows)]
const MICROSOFT_BASIC_RENDER_VENDOR_ID: u32 = 0x1414;

/// The hardware GPUs; empty when DXGI fails.
#[cfg(windows)]
pub fn enumerate() -> Vec<GpuAdapter> {
    let mut result = Vec::new();
    // SAFETY: plain DXGI calls; descriptions are copied out.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return result;
        };
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                break;
            };
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            if !software && desc.VendorId != MICROSOFT_BASIC_RENDER_VENDOR_ID {
                let end = desc
                    .Description
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(desc.Description.len());
                result.push(GpuAdapter {
                    name: String::from_utf16_lossy(&desc.Description[..end]),
                    vendor_id: desc.VendorId,
                    dedicated_memory: desc.DedicatedVideoMemory as u64,
                    luid_low: desc.AdapterLuid.LowPart,
                    luid_high: desc.AdapterLuid.HighPart,
                    device_id: desc.DeviceId,
                    subsystem_id: desc.SubSysId,
                    revision: desc.Revision,
                });
            }
        }
    }
    result
}

/// The discrete GPU: the hardware adapter with the most dedicated memory (the first of two with as much).
pub fn find_discrete(adapters: &[GpuAdapter]) -> Option<&GpuAdapter> {
    adapters.iter().fold(None, |best: Option<&GpuAdapter>, a| match best {
        Some(b) if b.dedicated_memory >= a.dedicated_memory => Some(b),
        _ => Some(a),
    })
}
