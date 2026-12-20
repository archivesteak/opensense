//! NVIDIA's management library (NVML, the library behind nvidia-smi), shared by the GPU temperature sensor and the
//! clock offsets. Loading it touches nothing; it is initialised on first use, which powers up a sleeping Optimus GPU,
//! so callers use it only while the GPU is on.

use std::ffi::{CStr, CString, c_char, c_void};
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use opensense_contract::hardware::{ClockOffsets, GpuClock, GpuClockLimits, GpuClockReading};
use opensense_contract::monitoring::{ChipSensor, SensorStatus};
#[cfg(windows)]
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
#[cfg(windows)]
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
#[cfg(windows)]
use windows::core::HSTRING;

use super::adapters::GpuAdapter;
use super::{GpuClockControl, TemperatureSensor, export};
use crate::error::Result;

#[cfg(windows)]
type ModuleHandle = HMODULE;
#[cfg(unix)]
type ModuleHandle = *mut c_void;

const SUCCESS: i32 = 0;
/// NVML_ERROR_NOT_SUPPORTED
const NOT_SUPPORTED: i32 = 3;

type Device = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct PciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    /// Device id << 16 | vendor id.
    pci_device_id: u32,
    pci_sub_system_id: u32,
    bus_id: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

type Init = unsafe extern "C" fn() -> i32;
type Shutdown = unsafe extern "C" fn() -> i32;
type DeviceCount = unsafe extern "C" fn(*mut u32) -> i32;
type DeviceByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
type DeviceByBusId = unsafe extern "C" fn(*const c_char, *mut Device) -> i32;
type PciInfoFn = unsafe extern "C" fn(Device, *mut PciInfo) -> i32;
type DriverVersion = unsafe extern "C" fn(*mut u8, u32) -> i32;
type UtilizationFn = unsafe extern "C" fn(Device, *mut Utilization) -> i32;

struct State {
    initialized: bool,
    device: usize,
}

pub struct NvmlLibrary {
    /// The loaded module, kept as a number: handles aren't Send, the library is used from any thread under `state`.
    module: isize,
    gpu: Option<GpuAdapter>,
    pci_bus_id: Option<String>,
    init: Init,
    shutdown: Shutdown,
    device_count: DeviceCount,
    device_by_index: DeviceByIndex,
    device_by_bus_id: Option<DeviceByBusId>,
    pci_info: Option<PciInfoFn>,
    driver_version: Option<DriverVersion>,
    utilization: Option<UtilizationFn>,
    state: Mutex<State>,
}

#[cfg(windows)]
fn system_directory() -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer's length is passed with it.
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    (length > 0 && length < buffer.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..length])))
}

#[cfg(windows)]
fn load(path: PathBuf) -> Option<ModuleHandle> {
    // SAFETY: a full path; the module is freed when the library drops.
    unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }.ok()
}

#[cfg(windows)]
fn open_module() -> Option<ModuleHandle> {
    // Full paths: loading by bare name could pick up an unrelated module that happens to share it.
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    system_directory()
        .and_then(|d| load(d.join("nvml.dll")))
        .or_else(|| load(program_files?.join(r"NVIDIA Corporation\NVSMI\nvml.dll")))
}

#[cfg(unix)]
fn open_module() -> Option<ModuleHandle> {
    // SAFETY: NUL-terminated SONAME; resolved through the dynamic linker and closed with `dlclose` on drop.
    let handle = unsafe { libc::dlopen(c"libnvidia-ml.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    (!handle.is_null()).then_some(handle)
}

#[cfg(windows)]
fn close_module(module: ModuleHandle) {
    // SAFETY: loaded by open_module; nothing of it is used after this.
    let _ = unsafe { FreeLibrary(module) };
}

#[cfg(unix)]
fn close_module(module: ModuleHandle) {
    // SAFETY: loaded by open_module; nothing of it is used after this.
    unsafe {
        libc::dlclose(module);
    }
}

impl NvmlLibrary {
    /// Loads NVML for `gpu` (the discrete GPU, if found) without touching the GPU; None without an NVIDIA driver, or one
    /// too old.
    pub fn try_open(gpu: Option<&GpuAdapter>) -> Option<Arc<NvmlLibrary>> {
        Self::try_open_for_pci(gpu, None)
    }

    /// Loads NVML without touching the GPU, preferring `pci_bus_id` (e.g. `"0000:01:00.0"`) when matching the device.
    pub fn try_open_for_pci(gpu: Option<&GpuAdapter>, pci_bus_id: Option<String>) -> Option<Arc<NvmlLibrary>> {
        let module = open_module()?;
        let functions = (|| {
            Some((
                export!(module, "nvmlInit_v2", Init)?,
                export!(module, "nvmlShutdown", Shutdown)?,
                export!(module, "nvmlDeviceGetCount_v2", DeviceCount)?,
                export!(module, "nvmlDeviceGetHandleByIndex_v2", DeviceByIndex)?,
            ))
        })();
        let Some((init, shutdown, device_count, device_by_index)) = functions else {
            close_module(module);
            return None;
        };
        #[cfg(windows)]
        let raw_module = module.0 as isize;
        #[cfg(unix)]
        let raw_module = module as isize;
        Some(Arc::new(NvmlLibrary {
            module: raw_module,
            gpu: gpu.cloned(),
            pci_bus_id,
            init,
            shutdown,
            device_count,
            device_by_index,
            device_by_bus_id: export!(module, "nvmlDeviceGetHandleByPciBusId_v2", DeviceByBusId),
            pci_info: export!(module, "nvmlDeviceGetPciInfo_v3", PciInfoFn),
            driver_version: export!(module, "nvmlSystemGetDriverVersion", DriverVersion),
            utilization: export!(module, "nvmlDeviceGetUtilizationRates", UtilizationFn),
            state: Mutex::new(State {
                initialized: false,
                device: 0,
            }),
        }))
    }

    #[cfg(windows)]
    fn handle(&self) -> ModuleHandle {
        HMODULE(self.module as *mut c_void)
    }

    #[cfg(unix)]
    fn handle(&self) -> ModuleHandle {
        self.module as *mut c_void
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The GPU's handle, initialising NVML first if needed; None when the driver doesn't answer.
    fn device(&self) -> Option<Device> {
        let mut state = self.lock();
        if !state.initialized {
            // SAFETY: NVML's own API.
            if unsafe { (self.init)() } != SUCCESS {
                return None;
            }
            state.initialized = true;
        }
        if state.device == 0 {
            state.device = self.find_device() as usize;
        }
        (state.device != 0).then_some(state.device as Device)
    }

    /// Drops the handle after a failed call (e.g. after a driver reset); the next use looks it up again.
    fn forget_device(&self) {
        self.lock().device = 0;
    }

    /// Current GPU core utilisation in percent (0–100). Call only while the GPU is already awake.
    pub fn utilization(&self) -> Option<f64> {
        let function = self.utilization?;
        let device = self.device()?;
        let mut util = Utilization::default();
        // SAFETY: NVML's own API, with an out-pointer to a local.
        if unsafe { function(device, &mut util) } != SUCCESS {
            self.forget_device();
            return None;
        }
        Some((util.gpu as f64).clamp(0.0, 100.0))
    }

    /// The driver's version, e.g. "610.62"; None before NVML has been initialised.
    fn driver_version(&self) -> Option<String> {
        let function = self.driver_version?;
        if !self.lock().initialized {
            return None;
        }
        let mut buffer = [0u8; 96];
        // SAFETY: the buffer's length is passed with it.
        if unsafe { function(buffer.as_mut_ptr(), buffer.len() as u32) } != SUCCESS {
            return None;
        }
        CStr::from_bytes_until_nul(&buffer)
            .ok()
            .map(|s| s.to_string_lossy().into_owned())
    }

    /// The discrete GPU found by PCI bus ID or PCI ids; without one (or a match), the first NVIDIA GPU.
    fn find_device(&self) -> Device {
        let mut device: Device = std::ptr::null_mut();
        if let (Some(bus_id), Some(by_bus_id)) = (&self.pci_bus_id, self.device_by_bus_id)
            && let Ok(c_bus_id) = CString::new(bus_id.as_str())
        {
            // SAFETY: NUL-terminated bus id string and out-pointer to a local.
            if unsafe { by_bus_id(c_bus_id.as_ptr(), &mut device) } == SUCCESS && !device.is_null() {
                return device;
            }
            device = std::ptr::null_mut();
        }
        let mut count = 0u32;
        // SAFETY: NVML's own API, with out-pointers to locals.
        unsafe {
            if (self.device_count)(&mut count) != SUCCESS || count == 0 {
                return std::ptr::null_mut();
            }
            if let (Some(gpu), Some(pci_info)) = (&self.gpu, self.pci_info) {
                let id = gpu.device_id << 16 | gpu.vendor_id;
                for i in 0..count {
                    let mut pci = PciInfo::default();
                    if (self.device_by_index)(i, &mut device) == SUCCESS
                        && pci_info(device, &mut pci) == SUCCESS
                        && pci.pci_device_id == id
                        && pci.pci_sub_system_id == gpu.subsystem_id
                    {
                        return device;
                    }
                }
            }
            if (self.device_by_index)(0, &mut device) == SUCCESS {
                device
            } else {
                std::ptr::null_mut()
            }
        }
    }
}

// SAFETY: NVML is thread-safe; the handle and device are guarded by `state`.
unsafe impl Send for NvmlLibrary {}
unsafe impl Sync for NvmlLibrary {}

impl Drop for NvmlLibrary {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|p| p.into_inner());
        if state.initialized {
            // SAFETY: initialised by device().
            unsafe { (self.shutdown)() };
            state.initialized = false;
        }
        close_module(self.handle());
    }
}

/// NVML_TEMPERATURE_GPU
const TEMPERATURE_GPU: i32 = 0;

/// NVML_TEMPERATURE_THRESHOLD_GPS_CURR: where GPU Boost starts lowering the clocks (87 °C on the RTX 3070 Laptop GPU,
/// the target temperature nvidia-smi lists). Its slowdown threshold (98 °C there) is the hard brake above it.
const THRESHOLD_PERFORMANCE_SCALING: i32 = 7;

#[repr(C)]
struct NvmlTemperature {
    version: u32,
    sensor_type: i32,
    temperature: i32,
}

type TemperatureV = unsafe extern "C" fn(Device, *mut NvmlTemperature) -> i32;
type Temperature = unsafe extern "C" fn(Device, i32, *mut u32) -> i32;
type Threshold = unsafe extern "C" fn(Device, i32, *mut u32) -> i32;

#[derive(Default)]
struct Limit {
    asked: bool,
    value: Option<i32>,
}

/// GPU core temperature from the NVIDIA driver. Read only while the GPU is already awake: on Optimus laptops a query
/// can power a sleeping GPU back up.
pub struct NvmlGpuSensor {
    nvml: Arc<NvmlLibrary>,
    /// Newer drivers only.
    temperature_v: Option<TemperatureV>,
    temperature: Temperature,
    threshold: Option<Threshold>,
    /// Asked once, with the first reading: only then is the GPU known to be awake.
    limit: Mutex<Limit>,
}

impl NvmlGpuSensor {
    /// The sensor, on a driver that has it.
    pub fn try_open(nvml: &Arc<NvmlLibrary>) -> Option<NvmlGpuSensor> {
        let module = nvml.handle();
        Some(NvmlGpuSensor {
            temperature: export!(module, "nvmlDeviceGetTemperature", Temperature)?,
            temperature_v: export!(module, "nvmlDeviceGetTemperatureV", TemperatureV),
            threshold: export!(module, "nvmlDeviceGetTemperatureThreshold", Threshold),
            nvml: nvml.clone(),
            limit: Mutex::new(Limit::default()),
        })
    }
}

impl TemperatureSensor for NvmlGpuSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::NvidiaDriver, None)
    }

    fn read(&self) -> Result<Option<f64>> {
        // NVML is initialised on first use, not on open, so a sleeping GPU is never touched at startup.
        let Some(device) = self.nvml.device() else {
            return Ok(None);
        };
        let mut limit = self.limit.lock().unwrap_or_else(|p| p.into_inner());

        if !limit.asked
            && let Some(threshold) = self.threshold
        {
            limit.asked = true;
            let mut value = 0u32;
            // SAFETY: NVML's own API, with an out-pointer to a local.
            if unsafe { threshold(device, THRESHOLD_PERFORMANCE_SCALING, &mut value) } == SUCCESS
                && (60..=110).contains(&value)
            {
                limit.value = Some(value as i32);
            }
        }

        if let Some(temperature_v) = self.temperature_v {
            let mut reading = NvmlTemperature {
                version: size_of::<NvmlTemperature>() as u32 | (1 << 24),
                sensor_type: TEMPERATURE_GPU,
                temperature: 0,
            };
            // SAFETY: a versioned struct of the size it states.
            if unsafe { temperature_v(device, &mut reading) } == SUCCESS {
                return Ok((reading.temperature > 0).then_some(reading.temperature as f64));
            }
        }
        let mut celsius = 0u32;
        // SAFETY: NVML's own API, with an out-pointer to a local.
        if unsafe { (self.temperature)(device, TEMPERATURE_GPU, &mut celsius) } == SUCCESS {
            return Ok((celsius > 0).then_some(celsius as f64));
        }

        self.nvml.forget_device(); // look it up again next time, e.g. after a driver reset
        limit.asked = false;
        Ok(None)
    }

    fn limit(&self) -> Option<i32> {
        self.limit.lock().unwrap_or_else(|p| p.into_inner()).value
    }
}

/// nvmlClockType_t
const GRAPHICS_CLOCK: i32 = 0;
const MEMORY_CLOCK: i32 = 2;
const PSTATE_0: i32 = 0;

/// nvmlClockOffset_v1_t
#[repr(C)]
#[derive(Default)]
struct ClockOffset {
    version: u32,
    kind: i32,
    pstate: i32,
    offset: i32,
    min: i32,
    max: i32,
}

fn clock_offset(kind: i32, offset: i32) -> ClockOffset {
    ClockOffset {
        version: size_of::<ClockOffset>() as u32 | (1 << 24),
        kind,
        pstate: PSTATE_0,
        offset,
        ..Default::default()
    }
}

/// A range the driver reports upside down counts as none.
fn limits(core_min: i32, core_max: i32, memory_min: i32, memory_max: i32) -> GpuClockLimits {
    let core = core_min <= core_max;
    let memory = memory_min <= memory_max;
    GpuClockLimits::new(
        if core { core_min } else { 0 },
        if core { core_max } else { 0 },
        if memory { memory_min } else { 0 },
        if memory { memory_max } else { 0 },
    )
}

type Offsets = unsafe extern "C" fn(Device, *mut ClockOffset) -> i32;
type GetOffset = unsafe extern "C" fn(Device, *mut i32) -> i32;
type Range = unsafe extern "C" fn(Device, *mut i32, *mut i32) -> i32;
type SetOffset = unsafe extern "C" fn(Device, i32) -> i32;

#[derive(Default)]
struct ClockState {
    /// The older calls answered where the newer ones don't.
    legacy: bool,
    driver_version: Option<String>,
    unsupported: bool,
}

/// The NVIDIA GPU's clock offsets through NVML: `nvmlDeviceGet/SetClockOffsets` for P0, the performance state games
/// run in (drivers from 555 on), else the older `nvmlDevice{Get,Set}{Gpc,Mem}ClkVfOffset`. The driver keeps them until
/// it restarts. Setting needs administrator rights.
pub struct NvmlGpuClocks {
    nvml: Arc<NvmlLibrary>,
    device: String,
    get_offsets: Option<Offsets>,
    set_offsets: Option<Offsets>,
    get_core: Option<GetOffset>,
    get_memory: Option<GetOffset>,
    core_range: Option<Range>,
    memory_range: Option<Range>,
    set_core: Option<SetOffset>,
    set_memory: Option<SetOffset>,
    state: Mutex<ClockState>,
}

impl NvmlGpuClocks {
    /// The control, on a driver that has either set of calls; `device` names the GPU.
    pub fn try_open(nvml: &Arc<NvmlLibrary>, device: String) -> Option<NvmlGpuClocks> {
        let module = nvml.handle();
        let clocks = NvmlGpuClocks {
            nvml: nvml.clone(),
            device,
            get_offsets: export!(module, "nvmlDeviceGetClockOffsets", Offsets),
            set_offsets: export!(module, "nvmlDeviceSetClockOffsets", Offsets),
            get_core: export!(module, "nvmlDeviceGetGpcClkVfOffset", GetOffset),
            get_memory: export!(module, "nvmlDeviceGetMemClkVfOffset", GetOffset),
            core_range: export!(module, "nvmlDeviceGetGpcClkMinMaxVfOffset", Range),
            memory_range: export!(module, "nvmlDeviceGetMemClkMinMaxVfOffset", Range),
            set_core: export!(module, "nvmlDeviceSetGpcClkVfOffset", SetOffset),
            set_memory: export!(module, "nvmlDeviceSetMemClkVfOffset", SetOffset),
            state: Mutex::new(ClockState::default()),
        };
        (clocks.get_offsets.is_some() || (clocks.get_core.is_some() && clocks.core_range.is_some())).then_some(clocks)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn read_current(&self, get: Offsets, device: Device) -> (i32, Option<GpuClockReading>) {
        let mut core = clock_offset(GRAPHICS_CLOCK, 0);
        // SAFETY: a versioned struct of the size it states.
        let result = unsafe { get(device, &mut core) };
        if result != SUCCESS {
            return (result, None);
        }
        // A GPU whose memory clock takes no offset keeps it at 0.
        let mut memory = clock_offset(MEMORY_CLOCK, 0);
        // SAFETY: as above.
        if unsafe { get(device, &mut memory) } != SUCCESS {
            memory = ClockOffset::default();
        }
        self.lock().legacy = false;
        let reading = GpuClockReading {
            offsets: ClockOffsets::new(core.offset, memory.offset),
            limits: limits(core.min, core.max, memory.min, memory.max),
        };
        (result, Some(reading))
    }

    fn read_legacy(&self, device: Device) -> (i32, Option<GpuClockReading>) {
        let (Some(get_core), Some(core_range)) = (self.get_core, self.core_range) else {
            return (NOT_SUPPORTED, None);
        };
        let (mut core, mut core_min, mut core_max) = (0, 0, 0);
        // SAFETY: NVML's own API, with out-pointers to locals.
        let mut result = unsafe { get_core(device, &mut core) };
        if result == SUCCESS {
            // SAFETY: as above.
            result = unsafe { core_range(device, &mut core_min, &mut core_max) };
        }
        if result != SUCCESS {
            return (result, None);
        }
        let (mut memory, mut memory_min, mut memory_max) = (0, 0, 0);
        let memory_read = match (self.get_memory, self.memory_range) {
            // SAFETY: as above.
            (Some(get), Some(range)) => unsafe {
                get(device, &mut memory) == SUCCESS && range(device, &mut memory_min, &mut memory_max) == SUCCESS
            },
            _ => false,
        };
        if !memory_read {
            (memory, memory_min, memory_max) = (0, 0, 0);
        }
        self.lock().legacy = true;
        let reading = GpuClockReading {
            offsets: ClockOffsets::new(core, memory),
            limits: limits(core_min, core_max, memory_min, memory_max),
        };
        (result, Some(reading))
    }
}

impl GpuClockControl for NvmlGpuClocks {
    fn device(&self) -> String {
        self.device.clone()
    }

    fn driver_version(&self) -> Option<String> {
        self.lock().driver_version.clone()
    }

    fn unsupported(&self) -> bool {
        self.lock().unsupported
    }

    fn read(&self) -> Option<GpuClockReading> {
        let device = self.nvml.device()?;
        {
            let mut state = self.lock();
            if state.driver_version.is_none() {
                state.driver_version = self.nvml.driver_version();
            }
        }

        let (mut result, mut reading) = match self.get_offsets {
            Some(get) => self.read_current(get, device),
            None => (NOT_SUPPORTED, None),
        };
        if result == NOT_SUPPORTED {
            (result, reading) = self.read_legacy(device);
        }
        if result == SUCCESS {
            self.lock().unsupported = false;
            return reading;
        }
        if result == NOT_SUPPORTED {
            self.lock().unsupported = true;
        } else {
            self.nvml.forget_device();
        }
        None
    }

    fn write(&self, clock: GpuClock, offset_mhz: i32) -> bool {
        let Some(device) = self.nvml.device() else { return false };
        let legacy = self.lock().legacy;
        if !legacy && let Some(set) = self.set_offsets {
            let mut info = clock_offset(
                if clock == GpuClock::Core {
                    GRAPHICS_CLOCK
                } else {
                    MEMORY_CLOCK
                },
                offset_mhz,
            );
            // SAFETY: a versioned struct of the size it states.
            let result = unsafe { set(device, &mut info) };
            if result == SUCCESS {
                return true;
            }
            if result != NOT_SUPPORTED {
                return false;
            }
            self.lock().legacy = true;
        }
        let set = if clock == GpuClock::Core {
            self.set_core
        } else {
            self.set_memory
        };
        // SAFETY: NVML's own API.
        set.is_some_and(|set| unsafe { set(device, offset_mhz) } == SUCCESS)
    }
}
