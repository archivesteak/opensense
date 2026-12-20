//! Temperatures, loads and the GPU's clock offsets, read from the chips and their drivers rather than the embedded
//! controller's slower copy.

pub mod adapters;
pub mod cpu;
pub mod direct;
pub mod gpu_power;
pub mod load;
pub mod nvml;
#[cfg(windows)]
mod pawnio;
pub mod windows_gpu;

use opensense_contract::hardware::{GpuClock, GpuClockReading};
use opensense_contract::monitoring::SensorStatus;

use crate::error::Result;

pub trait TemperatureSensor: Send + Sync {
    /// What is being read.
    fn status(&self) -> SensorStatus;

    /// Degrees Celsius, or None when the reading failed.
    fn read(&self) -> Result<Option<f64>>;

    /// Where the chip starts slowing itself down because it is hot (°C), as it reports it, or None when it doesn't (or
    /// hasn't been asked yet). Kept up to date by [`TemperatureSensor::read`].
    fn limit(&self) -> Option<i32> {
        None
    }

    /// What the log should hear about a reading the chip returned that cannot be a temperature (the caller discards
    /// it), or None when there is nothing new. Each note is handed out once, on the thread that reads.
    fn take_glitch_note(&self) -> Option<String> {
        None
    }
}

/// Whether the discrete GPU is powered, told without touching it.
pub trait GpuPowerState: Send + Sync {
    /// True while it is powered, false while it is powered down, None when this can't be told.
    fn is_on(&self) -> Option<bool>;
}

/// The discrete GPU's clock offsets, through its driver. Only to be used while the GPU is on: asking the driver powers
/// up a sleeping (Optimus) GPU. Writing needs administrator rights, which the engine has.
pub trait GpuClockControl: Send + Sync {
    /// The GPU this is for (its PCI hardware id), known without asking the driver.
    fn device(&self) -> String;

    /// The driver's version once it has answered, e.g. "610.62".
    fn driver_version(&self) -> Option<String>;

    /// The driver answered that it has no clock offsets for this GPU.
    fn unsupported(&self) -> bool;

    /// The offsets in force and the limits; None when the driver didn't answer.
    fn read(&self) -> Option<GpuClockReading>;

    /// Sets one clock's offset; false when the driver refused it.
    fn write(&self, clock: GpuClock, offset_mhz: i32) -> bool;
}

/// CPU and discrete-GPU utilisation.
pub trait LoadMonitor: Send + Sync {
    fn cpu_name(&self) -> Option<String>;
    fn gpu_name(&self) -> Option<String>;

    /// CPU and discrete-GPU utilisation in percent, sampled since the previous call.
    fn sample(&self) -> (Option<f64>, Option<f64>);
}

/// Missing performance counters do not prevent firmware temperature and fan control.
pub struct UnavailableLoadMonitor;

impl LoadMonitor for UnavailableLoadMonitor {
    fn cpu_name(&self) -> Option<String> {
        None
    }

    fn gpu_name(&self) -> Option<String> {
        None
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        (None, None)
    }
}

/// A function exported by a library loaded at run time, as a typed pointer; None where the library lacks it.
#[cfg(windows)]
macro_rules! export {
    ($module:expr, $name:literal, $ty:ty) => {{
        // SAFETY: the name is NUL-terminated; the caller states the export's real signature in `$ty`.
        unsafe {
            windows::Win32::System::LibraryLoader::GetProcAddress($module, windows::core::s!($name))
                .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f))
        }
    }};
}

/// A function exported by a shared library loaded via `dlopen`, as a typed pointer; None where the library lacks it.
#[cfg(unix)]
macro_rules! export {
    ($module:expr, $name:literal, $ty:ty) => {{
        // SAFETY: `$name` is appended with a NUL byte; the caller states the export's real signature in `$ty`.
        unsafe {
            let ptr = libc::dlsym($module, concat!($name, "\0").as_ptr().cast::<libc::c_char>());
            if ptr.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut libc::c_void, $ty>(ptr))
            }
        }
    }};
}
pub(crate) use export;
