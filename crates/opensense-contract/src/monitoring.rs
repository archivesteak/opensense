//! Where temperatures come from, and where the chips start slowing themselves down.

use serde::{Deserialize, Serialize};

use crate::wire::wire_enum;

wire_enum! {
    /// A chip's own temperature sensor.
    pub enum ChipSensor {
        /// The Intel CPU's package sensor, via PawnIO.
        IntelPackage,
        /// The AMD CPU's Tctl sensor, via PawnIO.
        AmdTctl,
        /// The NVIDIA driver (NVML).
        NvidiaDriver,
        /// The GPU's driver, through Windows (what Task Manager shows).
        GraphicsDriver,
    }
}

wire_enum! {
    /// Why a chip's own sensor is not used, so the embedded controller's reading is.
    #[derive(Default)]
    pub enum SensorProblem {
        #[default]
        None,
        NotX86Cpu,
        /// The CPU vendor is neither Intel nor AMD (the detail is its CPUID vendor string).
        UnsupportedCpuVendor,
        NoPackageSensor,
        /// The detail is the TjMax the CPU reported, in °C.
        ImplausibleTjMax,
        /// The sensor opened but gave no reading.
        NoReading,
        /// The detail is the error.
        PciLockUnavailable,
        NoDiscreteGpu,
        /// Windows' graphics kernel would not open the GPU's adapter; the detail is the error code.
        GpuAdapterUnavailable,
        PawnIONotInstalled,
        /// The detail is the error code.
        PawnIOUnavailable,
        /// The detail is the module and the error code.
        PawnIOModuleRefused,
    }
}

wire_enum! {
    /// Where a temperature came from.
    #[derive(Default)]
    pub enum TemperatureOrigin {
        /// The embedded controller over Acer's WMI interface (what NitroSense shows).
        #[default]
        Firmware,
        /// The CPU's own thermal sensor, via PawnIO.
        Processor,
        /// The GPU driver: NVIDIA's library, or what the driver reports to Windows.
        GpuDriver,
    }
}

/// Where one chip's temperature comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SensorStatus {
    /// The chip's own sensor, or `None` when the embedded controller's reading is used.
    pub sensor: Option<ChipSensor>,
    /// For [`ChipSensor::IntelPackage`]: the temperature (°C) its readout counts down from.
    pub tj_max: Option<i32>,
    /// Why the chip's own sensor is not used.
    pub problem: SensorProblem,
    /// What `problem` refers to (a vendor, an error code), shown as it is.
    pub detail: Option<String>,
}

impl SensorStatus {
    /// No direct sensor was tried; the embedded controller's reading is used.
    pub const NOT_USED: SensorStatus = SensorStatus {
        sensor: None,
        tj_max: None,
        problem: SensorProblem::None,
        detail: None,
    };

    pub fn new(sensor: ChipSensor, tj_max: Option<i32>) -> Self {
        Self {
            sensor: Some(sensor),
            tj_max,
            problem: SensorProblem::None,
            detail: None,
        }
    }

    pub fn failed(problem: SensorProblem, detail: Option<String>) -> Self {
        Self {
            sensor: None,
            tj_max: None,
            problem,
            detail,
        }
    }
}

/// Where the chips start slowing themselves down because they are hot (°C): each as the chip reports it where it does,
/// else the usual value for its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ThermalLimits {
    /// Intel: TjMax less the TCC offset, if one is set. AMD's processors don't report theirs.
    pub cpu: i32,
    /// NVIDIA: the temperature GPU Boost holds the GPU under by lowering its clocks (the target temperature nvidia-smi
    /// lists).
    pub gpu: i32,
}

impl ThermalLimits {
    /// TjMax of most of Intel's H and HX processors.
    pub const INTEL_CPU_DEFAULT: i32 = 100;

    /// AMD's mobile Ryzen processors stop at 95 to 105 °C, by generation, and don't report where: the lowest.
    pub const AMD_CPU_DEFAULT: i32 = 95;

    /// NVIDIA's rated maximum for its RTX laptop GPUs, also used for GPUs whose driver doesn't say.
    pub const GPU_DEFAULT: i32 = 87;

    pub const DEFAULT: ThermalLimits = ThermalLimits {
        cpu: Self::INTEL_CPU_DEFAULT,
        gpu: Self::GPU_DEFAULT,
    };

    pub const fn new(cpu: i32, gpu: i32) -> Self {
        Self { cpu, gpu }
    }
}

impl Default for ThermalLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Malformed sensor readings must not become temperatures or poison the control step.
pub fn plausible_temperature(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v > 0.0 && *v <= 150.0)
}
