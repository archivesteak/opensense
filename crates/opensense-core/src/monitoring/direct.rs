//! CPU and GPU temperatures read from the chips themselves, as ThrottleStop and HWiNFO do, instead of the embedded
//! controller's slower, rounded copy. Either sensor may be missing; callers then fall back to the firmware reading.

#[cfg(windows)]
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use opensense_contract::monitoring::{SensorProblem, SensorStatus, ThermalLimits, plausible_temperature};

#[cfg(windows)]
use super::gpu_power::WindowsGpuPowerState;
#[cfg(windows)]
use super::nvml::{NvmlGpuClocks, NvmlGpuSensor, NvmlLibrary};
#[cfg(windows)]
use super::windows_gpu::WindowsGpuSensor;
#[cfg(windows)]
use super::{adapters, cpu};
use super::{GpuClockControl, GpuPowerState, TemperatureSensor};

struct Statuses {
    cpu: SensorStatus,
    gpu: SensorStatus,
}

pub struct DirectSensors {
    pub cpu: Option<Arc<dyn TemperatureSensor>>,
    pub gpu: Option<Arc<dyn TemperatureSensor>>,
    /// Whether the GPU is on, as Windows sees it; without it the firmware's reading decides.
    pub gpu_power: Option<Arc<dyn GpuPowerState>>,
    /// The NVIDIA GPU's clock offsets, where its driver has them.
    pub gpu_clocks: Option<Arc<dyn GpuClockControl>>,
    statuses: Mutex<Statuses>,
    cpu_default_limit: i32,
}

impl DirectSensors {
    /// `cpu_default_limit` is the CPU's limit when its sensor doesn't report one.
    pub fn new(
        cpu: Option<Arc<dyn TemperatureSensor>>,
        gpu: Option<Arc<dyn TemperatureSensor>>,
        gpu_power: Option<Arc<dyn GpuPowerState>>,
        cpu_status: SensorStatus,
        gpu_status: SensorStatus,
        gpu_clocks: Option<Arc<dyn GpuClockControl>>,
        cpu_default_limit: i32,
    ) -> DirectSensors {
        DirectSensors {
            cpu,
            gpu,
            gpu_power,
            gpu_clocks,
            statuses: Mutex::new(Statuses {
                cpu: cpu_status,
                gpu: gpu_status,
            }),
            cpu_default_limit,
        }
    }

    /// No direct sensors: the firmware's readings are used.
    pub fn none() -> DirectSensors {
        DirectSensors::new(
            None,
            None,
            None,
            SensorStatus::NOT_USED,
            SensorStatus::NOT_USED,
            None,
            ThermalLimits::INTEL_CPU_DEFAULT,
        )
    }

    fn statuses(&self) -> std::sync::MutexGuard<'_, Statuses> {
        self.statuses.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Where CPU temperatures come from, and why when it is the fallback.
    pub fn cpu_status(&self) -> SensorStatus {
        self.statuses().cpu.clone()
    }

    pub fn gpu_status(&self) -> SensorStatus {
        self.statuses().gpu.clone()
    }

    /// Where the chips start slowing down, as far as their sensors have said so by now.
    pub fn limits(&self) -> ThermalLimits {
        let limit = |sensor: &Option<Arc<dyn TemperatureSensor>>, fallback: i32| {
            sensor
                .as_ref()
                .and_then(|s| s.limit())
                .filter(|l| (60..=130).contains(l))
                .unwrap_or(fallback)
        };
        ThermalLimits::new(
            limit(&self.cpu, self.cpu_default_limit),
            limit(&self.gpu, ThermalLimits::GPU_DEFAULT),
        )
    }

    pub fn read_cpu(&self) -> Option<f64> {
        let status = read(self.cpu.as_deref());
        status.map(|(reading, status)| {
            self.statuses().cpu = status;
            reading
        })?
    }

    pub fn read_gpu(&self) -> Option<f64> {
        let status = read(self.gpu.as_deref());
        status.map(|(reading, status)| {
            self.statuses().gpu = status;
            reading
        })?
    }

    /// What the log should hear about a reading the CPU's sensor discarded since the last call, or None.
    pub fn take_cpu_glitch_note(&self) -> Option<String> {
        self.cpu.as_ref()?.take_glitch_note()
    }

    pub fn read_gpu_power(&self) -> Option<bool> {
        self.gpu_power.as_ref()?.is_on()
    }

    /// Opens both sensors. Needs an elevated process for the CPU sensor. The discrete GPU's is NVIDIA's own library for
    /// an NVIDIA GPU, else what its driver reports to Windows (any vendor, e.g. AMD). NVIDIA's library also gives the
    /// GPU's clock offsets.
    #[cfg(windows)]
    pub fn open() -> DirectSensors {
        let mut cpu_failure = None;
        let cpu: Option<Arc<dyn TemperatureSensor>> =
            cpu::try_open(&mut |problem, detail| cpu_failure = Some(SensorStatus::failed(problem, detail)))
                .map(Arc::from);

        let mut gpu_failure = None;
        let adapters = adapters::enumerate();
        let discrete = adapters::find_discrete(&adapters);
        let nvml = match discrete {
            None => NvmlLibrary::try_open(None),
            Some(gpu) if gpu.vendor_id == adapters::GpuAdapter::NVIDIA_VENDOR_ID => NvmlLibrary::try_open(Some(gpu)),
            Some(_) => None,
        };
        let mut gpu: Option<Arc<dyn TemperatureSensor>> = nvml
            .as_ref()
            .and_then(NvmlGpuSensor::try_open)
            .map(|s| Arc::new(s) as Arc<dyn TemperatureSensor>);
        let clocks = nvml.as_ref().and_then(|nvml| {
            NvmlGpuClocks::try_open(nvml, discrete.map(|d| d.pnp_hardware_id()).unwrap_or_default())
                .map(|c| Arc::new(c) as Arc<dyn GpuClockControl>)
        });
        match (gpu.is_none(), discrete) {
            (true, Some(discrete)) => {
                gpu = WindowsGpuSensor::try_open(discrete, &mut |problem, detail| {
                    gpu_failure = Some(SensorStatus::failed(problem, detail))
                })
                .map(|s| Arc::new(s) as Arc<dyn TemperatureSensor>);
            }
            (true, None) => gpu_failure = Some(SensorStatus::failed(SensorProblem::NoDiscreteGpu, None)),
            _ => {}
        }

        // Only needed to know when the driver may be asked. One GPU can be listed twice (e.g. again for a virtual
        // display).
        let only_gpu = adapters
            .iter()
            .map(|a| a.pnp_hardware_id())
            .collect::<HashSet<_>>()
            .len()
            == 1;
        let gpu_power = match (&gpu, discrete) {
            (Some(_), Some(discrete)) => {
                WindowsGpuPowerState::try_open(discrete, only_gpu).map(|p| Arc::new(p) as Arc<dyn GpuPowerState>)
            }
            _ => None,
        };
        let cpu_status = cpu
            .as_ref()
            .map(|c| c.status())
            .or(cpu_failure)
            .unwrap_or(SensorStatus::NOT_USED);
        let gpu_status = gpu
            .as_ref()
            .map(|g| g.status())
            .or(gpu_failure)
            .unwrap_or(SensorStatus::NOT_USED);
        DirectSensors::new(
            cpu,
            gpu,
            gpu_power,
            cpu_status,
            gpu_status,
            clocks,
            cpu::default_limit(),
        )
    }

    /// Opens Linux direct sensors (hwmon CPU/GPU temps, runtime PM power state, and NVML when available).
    #[cfg(target_os = "linux")]
    pub fn open() -> DirectSensors {
        crate::linux::monitoring::open_direct_sensors()
    }
}

/// The reading and the sensor's status after it; None without a sensor.
fn read(sensor: Option<&dyn TemperatureSensor>) -> Option<(Option<f64>, SensorStatus)> {
    let sensor = sensor?;
    Some(match sensor.read() {
        Ok(value) => {
            let reading = plausible_temperature(value);
            let status = if reading.is_none() {
                SensorStatus::failed(SensorProblem::NoReading, None)
            } else {
                sensor.status()
            };
            (reading, status)
        }
        Err(e) => (
            None,
            SensorStatus::failed(SensorProblem::NoReading, Some(e.to_string())),
        ),
    })
}
