//! Linux temperature sensors, GPU discovery, runtime power state, and CPU/GPU load monitoring.
//!
//! Reads directly from sysfs (`/sys/class/hwmon`, `/sys/class/drm`, `/sys/bus/pci/devices`) and procfs
//! (`/proc/cpuinfo`, `/proc/stat`), and uses NVIDIA's NVML (`libnvidia-ml.so.1`) lazily for NVIDIA discrete GPUs so a
//! sleeping Optimus GPU is never woken unnecessarily.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use opensense_contract::monitoring::{ChipSensor, SensorProblem, SensorStatus, ThermalLimits, plausible_temperature};

use crate::error::Result;
use crate::monitoring::adapters::GpuAdapter;
use crate::monitoring::direct::DirectSensors;
use crate::monitoring::nvml::{NvmlGpuClocks, NvmlGpuSensor, NvmlLibrary};
use crate::monitoring::{GpuClockControl, GpuPowerState, LoadMonitor, TemperatureSensor, cpu};

const HWMON_ROOT: &str = "/sys/class/hwmon";
const DRM_ROOT: &str = "/sys/class/drm";
const PROC_CPUINFO: &str = "/proc/cpuinfo";
const PROC_STAT: &str = "/proc/stat";

/// Known CPU hwmon drivers ordered from highest to lowest accuracy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuHwmonKind {
    Coretemp,
    K10temp,
    Zenpower,
    Acpitz,
}

impl CpuHwmonKind {
    fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "coretemp" => Some(Self::Coretemp),
            "k10temp" => Some(Self::K10temp),
            "zenpower" => Some(Self::Zenpower),
            "acpitz" => Some(Self::Acpitz),
            _ => None,
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Coretemp | Self::K10temp => 0,
            Self::Zenpower => 1,
            Self::Acpitz => 2,
        }
    }

    fn preferred_labels(self) -> &'static [&'static str] {
        match self {
            Self::Coretemp => &["Package id 0", "Core 0"],
            Self::K10temp | Self::Zenpower => &["Tctl", "Tdie", "Tccd1"],
            Self::Acpitz => &[],
        }
    }
}

/// CPU temperature read from Linux hwmon (`coretemp`, `k10temp`, `zenpower`, or `acpitz`).
pub struct LinuxCpuSensor {
    input_path: PathBuf,
    crit_path: Option<PathBuf>,
    sensor: ChipSensor,
    limit: Mutex<Option<i32>>,
}

impl LinuxCpuSensor {
    /// Scans `/sys/class/hwmon` for the best CPU thermal sensor.
    pub fn try_open() -> Option<Self> {
        let vendor = fs::read_to_string(PROC_CPUINFO)
            .ok()
            .and_then(|text| parse_cpu_vendor(&text).map(str::to_owned));
        Self::open_from(Path::new(HWMON_ROOT), vendor.as_deref())
    }

    /// Scans `hwmon_root` for the best CPU thermal sensor using an optional `/proc/cpuinfo` `vendor_id`.
    pub fn open_from(hwmon_root: &Path, cpu_vendor: Option<&str>) -> Option<Self> {
        let entries = read_hwmon_names(hwmon_root);
        let (hwmon_dir, kind) = pick_hwmon_sensor(&entries)?;
        let (input_path, crit_path) = pick_temp_channel(&hwmon_dir, kind.preferred_labels())?;
        let initial_limit = crit_path
            .as_deref()
            .and_then(read_temp_celsius)
            .map(|c| c.round() as i32)
            .filter(|l| (60..=130).contains(l));
        let sensor = chip_sensor_for(kind, cpu_vendor);
        // Require a plausible initial reading before accepting the sensor.
        let initial_temp = read_temp_celsius(&input_path);
        plausible_temperature(initial_temp)?;
        Some(Self {
            input_path,
            crit_path,
            sensor,
            limit: Mutex::new(initial_limit),
        })
    }
}

impl TemperatureSensor for LinuxCpuSensor {
    fn status(&self) -> SensorStatus {
        let limit = *crate::lock(&self.limit);
        let tj_max = (self.sensor == ChipSensor::IntelPackage).then_some(limit).flatten();
        SensorStatus::new(self.sensor, tj_max)
    }

    fn read(&self) -> Result<Option<f64>> {
        if let Some(crit_path) = &self.crit_path
            && let Some(crit) = read_temp_celsius(crit_path)
        {
            let rounded = crit.round() as i32;
            if (60..=130).contains(&rounded) {
                *crate::lock(&self.limit) = Some(rounded);
            }
        }
        Ok(plausible_temperature(read_temp_celsius(&self.input_path)))
    }

    fn limit(&self) -> Option<i32> {
        *crate::lock(&self.limit)
    }
}

/// A DRM GPU adapter discovered under `/sys/class/drm/card*/device`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxGpuAdapter {
    pub adapter: GpuAdapter,
    pub pci_bus_id: Option<String>,
    pub sysfs_dir: PathBuf,
    pub driver: Option<String>,
    pub boot_vga: bool,
}

/// Enumerates hardware GPU adapters from `/sys/class/drm/card*/device`.
pub fn enumerate_gpu_adapters() -> Vec<LinuxGpuAdapter> {
    enumerate_gpu_adapters_from(Path::new(DRM_ROOT))
}

fn enumerate_gpu_adapters_from(drm_root: &Path) -> Vec<LinuxGpuAdapter> {
    let Ok(entries) = fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let index = parse_drm_card_index(&name)?;
            Some((index, e.path().join("device")))
        })
        .collect();
    cards.sort_by_key(|(index, _)| *index);
    cards
        .into_iter()
        .filter_map(|(_, device_dir)| parse_gpu_adapter(&device_dir))
        .collect()
}

/// Chooses the discrete GPU from `adapters`.
///
/// NVIDIA GPUs do not expose `mem_info_vram_total` in sysfs, whereas AMD integrated GPUs do (their UMA carveout), so
/// an NVIDIA adapter with unknown VRAM takes priority over non-NVIDIA adapters with small or unknown VRAM.
pub fn find_discrete_gpu(adapters: &[LinuxGpuAdapter]) -> Option<&LinuxGpuAdapter> {
    if adapters.len() <= 1 {
        return adapters.first();
    }
    let has_nvidia = adapters
        .iter()
        .any(|a| a.adapter.vendor_id == GpuAdapter::NVIDIA_VENDOR_ID);
    let any_large_vram = adapters.iter().any(|a| a.adapter.dedicated_memory >= (1 << 30));
    if has_nvidia && !any_large_vram {
        // Prefer a non-boot NVIDIA GPU if there are multiple.
        return adapters
            .iter()
            .filter(|a| a.adapter.vendor_id == GpuAdapter::NVIDIA_VENDOR_ID)
            .min_by_key(|a| a.boot_vga);
    }
    let max_vram = adapters.iter().map(|a| a.adapter.dedicated_memory).max().unwrap_or(0);
    if max_vram > 0 {
        return adapters.iter().find(|a| a.adapter.dedicated_memory == max_vram);
    }
    // All adapters report 0 VRAM and none is NVIDIA: prefer a secondary (non-boot) adapter.
    adapters.iter().find(|a| !a.boot_vga).or_else(|| adapters.first())
}

/// GPU temperature read from a DRM device's `hwmon/hwmon*/temp*_input` files (e.g. `amdgpu`, `nouveau`, `i915`).
pub struct LinuxHwmonGpuSensor {
    input_path: PathBuf,
    crit_path: Option<PathBuf>,
    limit: Mutex<Option<i32>>,
}

impl LinuxHwmonGpuSensor {
    /// Opens the hwmon temperature sensor under `device_dir/hwmon`.
    pub fn try_open(device_dir: &Path) -> Option<Self> {
        let hwmon_root = device_dir.join("hwmon");
        let entries = fs::read_dir(&hwmon_root).ok()?;
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            if let Some((input_path, crit_path)) = pick_temp_channel(&dir, &["edge", "junction", "GPU"]) {
                let initial_limit = crit_path
                    .as_deref()
                    .and_then(read_temp_celsius)
                    .map(|c| c.round() as i32)
                    .filter(|l| (60..=130).contains(l));
                return Some(Self {
                    input_path,
                    crit_path,
                    limit: Mutex::new(initial_limit),
                });
            }
        }
        None
    }
}

impl TemperatureSensor for LinuxHwmonGpuSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::GraphicsDriver, None)
    }

    fn read(&self) -> Result<Option<f64>> {
        if let Some(crit_path) = &self.crit_path
            && let Some(crit) = read_temp_celsius(crit_path)
        {
            let rounded = crit.round() as i32;
            if (60..=130).contains(&rounded) {
                *crate::lock(&self.limit) = Some(rounded);
            }
        }
        Ok(plausible_temperature(read_temp_celsius(&self.input_path)))
    }

    fn limit(&self) -> Option<i32> {
        *crate::lock(&self.limit)
    }
}

/// Discrete GPU runtime power state read from `/sys/bus/pci/devices/<bdf>/power/runtime_status` without waking it.
pub struct LinuxGpuPowerState {
    runtime_status_path: PathBuf,
    only_gpu: bool,
}

impl LinuxGpuPowerState {
    pub fn try_open(gpu: &LinuxGpuAdapter, only_gpu: bool) -> Option<Self> {
        let pci_path = gpu.pci_bus_id.as_deref().map(|bdf| {
            PathBuf::from("/sys/bus/pci/devices")
                .join(bdf)
                .join("power/runtime_status")
        });
        let runtime_status_path = pci_path
            .filter(|p| p.exists())
            .unwrap_or_else(|| gpu.sysfs_dir.join("power/runtime_status"));
        (runtime_status_path.exists() || only_gpu).then_some(Self {
            runtime_status_path,
            only_gpu,
        })
    }
}

impl GpuPowerState for LinuxGpuPowerState {
    fn is_on(&self) -> Option<bool> {
        match fs::read_to_string(&self.runtime_status_path) {
            Ok(text) => parse_runtime_status(&text).or(self.only_gpu.then_some(true)),
            Err(_) => self.only_gpu.then_some(true),
        }
    }
}

/// CPU utilisation from `/proc/stat`, and GPU utilisation from NVML (when active) or sysfs `gpu_busy_percent`.
pub struct LinuxLoadMonitor {
    cpu_name: Option<String>,
    gpu_name: Option<String>,
    prev_cpu: Mutex<Option<(u64, u64)>>,
    nvml: Option<Arc<NvmlLibrary>>,
    gpu_busy_path: Option<PathBuf>,
    gpu_power: Option<Arc<dyn GpuPowerState>>,
    only_gpu: bool,
}

impl LinuxLoadMonitor {
    pub fn open() -> Option<Self> {
        let cpu_name = fs::read_to_string(PROC_CPUINFO)
            .ok()
            .and_then(|text| parse_cpu_model(&text));
        let prev_cpu = fs::read_to_string(PROC_STAT)
            .ok()
            .and_then(|text| parse_proc_stat_totals(&text));
        let adapters = enumerate_gpu_adapters();
        let discrete = find_discrete_gpu(&adapters);
        let only_gpu = adapters.len() <= 1;
        let gpu_name = discrete.map(|g| g.adapter.name.clone());
        let gpu_power = discrete
            .and_then(|g| LinuxGpuPowerState::try_open(g, only_gpu))
            .map(|p| Arc::new(p) as Arc<dyn GpuPowerState>);
        let nvml = discrete
            .filter(|g| g.adapter.vendor_id == GpuAdapter::NVIDIA_VENDOR_ID)
            .and_then(|g| NvmlLibrary::try_open_for_pci(Some(&g.adapter), g.pci_bus_id.clone()));
        let gpu_busy_path = discrete
            .map(|g| g.sysfs_dir.join("gpu_busy_percent"))
            .filter(|p| p.exists());
        Some(Self {
            cpu_name,
            gpu_name,
            prev_cpu: Mutex::new(prev_cpu),
            nvml,
            gpu_busy_path,
            gpu_power,
            only_gpu,
        })
    }

    fn sample_gpu(&self) -> Option<f64> {
        match self.gpu_power.as_ref().and_then(|p| p.is_on()) {
            Some(false) => return Some(0.0),
            None if !self.only_gpu => return None,
            Some(true) | None => {}
        }
        if let Some(nvml) = &self.nvml
            && let Some(util) = nvml.utilization()
        {
            return Some(util);
        }
        if let Some(path) = &self.gpu_busy_path
            && let Ok(text) = fs::read_to_string(path)
            && let Ok(pct) = text.trim().parse::<f64>()
        {
            return Some(pct.clamp(0.0, 100.0));
        }
        None
    }
}

impl LoadMonitor for LinuxLoadMonitor {
    fn cpu_name(&self) -> Option<String> {
        self.cpu_name.clone()
    }

    fn gpu_name(&self) -> Option<String> {
        self.gpu_name.clone()
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        let cpu = fs::read_to_string(PROC_STAT)
            .ok()
            .and_then(|text| parse_proc_stat_totals(&text))
            .and_then(|curr| {
                let mut prev_guard = crate::lock(&self.prev_cpu);
                let prev = prev_guard.replace(curr)?;
                compute_cpu_load_percent(prev, curr)
            });
        let gpu = self.sample_gpu();
        (cpu, gpu)
    }
}

/// Default CPU thermal limit inferred from `/proc/cpuinfo` vendor, falling back to `cpu::default_limit()`.
fn default_cpu_limit() -> i32 {
    if let Ok(text) = fs::read_to_string(PROC_CPUINFO)
        && let Some(vendor) = parse_cpu_vendor(&text)
    {
        return if vendor == "AuthenticAMD" {
            ThermalLimits::AMD_CPU_DEFAULT
        } else {
            ThermalLimits::INTEL_CPU_DEFAULT
        };
    }
    cpu::default_limit()
}

/// Opens Linux direct sensors (hwmon CPU/GPU sensors, PCI runtime power state, and NVML when NVIDIA is present).
pub fn open_direct_sensors() -> DirectSensors {
    let cpu_sensor: Option<Arc<dyn TemperatureSensor>> = LinuxCpuSensor::try_open().map(|s| Arc::new(s) as _);
    let cpu_status = cpu_sensor
        .as_ref()
        .map(|s| s.status())
        .unwrap_or_else(|| SensorStatus::failed(SensorProblem::NoReading, None));

    let adapters = enumerate_gpu_adapters();
    let discrete = find_discrete_gpu(&adapters);
    let only_gpu = adapters.len() <= 1;

    let mut gpu_failure = None;
    let nvml = discrete
        .filter(|g| g.adapter.vendor_id == GpuAdapter::NVIDIA_VENDOR_ID)
        .and_then(|g| NvmlLibrary::try_open_for_pci(Some(&g.adapter), g.pci_bus_id.clone()));

    let mut gpu_sensor: Option<Arc<dyn TemperatureSensor>> = nvml
        .as_ref()
        .and_then(NvmlGpuSensor::try_open)
        .map(|s| Arc::new(s) as Arc<dyn TemperatureSensor>);
    let clocks: Option<Arc<dyn GpuClockControl>> = nvml.as_ref().and_then(|lib| {
        let device = discrete.map(|d| d.adapter.pnp_hardware_id()).unwrap_or_default();
        NvmlGpuClocks::try_open(lib, device).map(|c| Arc::new(c) as Arc<dyn GpuClockControl>)
    });

    match (gpu_sensor.is_none(), discrete) {
        (true, Some(discrete)) => {
            gpu_sensor = LinuxHwmonGpuSensor::try_open(&discrete.sysfs_dir).map(|s| Arc::new(s) as _);
            if gpu_sensor.is_none() {
                gpu_failure = Some(SensorStatus::failed(SensorProblem::NoReading, None));
            }
        }
        (true, None) => {
            gpu_failure = Some(SensorStatus::failed(SensorProblem::NoDiscreteGpu, None));
        }
        _ => {}
    }

    let gpu_power = match (&gpu_sensor, discrete) {
        (Some(_), Some(discrete)) => {
            LinuxGpuPowerState::try_open(discrete, only_gpu).map(|p| Arc::new(p) as Arc<dyn GpuPowerState>)
        }
        _ => None,
    };

    let gpu_status = gpu_sensor
        .as_ref()
        .map(|s| s.status())
        .or(gpu_failure)
        .unwrap_or(SensorStatus::NOT_USED);

    DirectSensors::new(
        cpu_sensor,
        gpu_sensor,
        gpu_power,
        cpu_status,
        gpu_status,
        clocks,
        default_cpu_limit(),
    )
}

/// Opens the Linux load monitor (`/proc/stat` + NVML / `gpu_busy_percent`).
pub fn open_load_monitor() -> Result<Arc<dyn LoadMonitor>> {
    Ok(match LinuxLoadMonitor::open() {
        Some(monitor) => Arc::new(monitor),
        None => Arc::new(crate::monitoring::UnavailableLoadMonitor),
    })
}

fn chip_sensor_for(kind: CpuHwmonKind, cpu_vendor: Option<&str>) -> ChipSensor {
    match kind {
        CpuHwmonKind::Coretemp => ChipSensor::IntelPackage,
        CpuHwmonKind::K10temp | CpuHwmonKind::Zenpower => ChipSensor::AmdTctl,
        CpuHwmonKind::Acpitz => {
            if cpu_vendor == Some("AuthenticAMD") {
                ChipSensor::AmdTctl
            } else {
                ChipSensor::IntelPackage
            }
        }
    }
}

fn read_hwmon_names(hwmon_root: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = fs::read_dir(hwmon_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let dir = entry.path();
        if let Ok(name) = fs::read_to_string(dir.join("name")) {
            found.push((dir, name.trim().to_owned()));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

fn pick_hwmon_sensor(entries: &[(PathBuf, String)]) -> Option<(PathBuf, CpuHwmonKind)> {
    entries
        .iter()
        .filter_map(|(dir, name)| CpuHwmonKind::from_name(name).map(|kind| (dir, kind)))
        .min_by_key(|(_, kind)| kind.priority())
        .map(|(dir, kind)| (dir.clone(), kind))
}

fn pick_temp_channel(dir: &Path, preferred_labels: &[&str]) -> Option<(PathBuf, Option<PathBuf>)> {
    let entries = fs::read_dir(dir).ok()?;
    let mut indices: Vec<u32> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            parse_hwmon_temp_index(&name)
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    if indices.is_empty() {
        return None;
    }

    let chosen = preferred_labels
        .iter()
        .find_map(|wanted| {
            indices.iter().copied().find(|&idx| {
                fs::read_to_string(dir.join(format!("temp{idx}_label")))
                    .is_ok_and(|label| label.trim().eq_ignore_ascii_case(wanted))
            })
        })
        .unwrap_or(indices[0]);

    let input_path = dir.join(format!("temp{chosen}_input"));
    let crit_path = dir.join(format!("temp{chosen}_crit"));
    let max_path = dir.join(format!("temp{chosen}_max"));
    let limit_path = if crit_path.exists() {
        Some(crit_path)
    } else if max_path.exists() {
        Some(max_path)
    } else {
        None
    };
    Some((input_path, limit_path))
}

fn parse_hwmon_temp_index(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix("temp")?.strip_suffix("_input")?;
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        .then(|| rest.parse().ok())
        .flatten()
}

fn read_temp_celsius(path: &Path) -> Option<f64> {
    parse_millidegrees(&fs::read_to_string(path).ok()?)
}

fn parse_millidegrees(text: &str) -> Option<f64> {
    let raw: i64 = text.trim().parse().ok()?;
    Some(raw as f64 / 1000.0)
}

fn parse_cpu_vendor(cpuinfo: &str) -> Option<&str> {
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "vendor_id").then(|| value.trim())
    })
}

fn parse_cpu_model(cpuinfo: &str) -> Option<String> {
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "model name")
            .then(|| value.trim())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}

fn parse_drm_card_index(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("card")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

fn parse_hex_u32(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).ok()
}

fn parse_uevent_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim()).filter(|v| !v.is_empty())
    })
}

fn vendor_display_name(vendor_id: u32) -> &'static str {
    match vendor_id {
        0x10DE => "NVIDIA",
        0x1002 => "AMD",
        0x8086 => "Intel",
        _ => "PCI",
    }
}

fn parse_gpu_adapter(device_dir: &Path) -> Option<LinuxGpuAdapter> {
    let vendor_id = parse_hex_u32(&fs::read_to_string(device_dir.join("vendor")).ok()?)?;
    let device_id = parse_hex_u32(&fs::read_to_string(device_dir.join("device")).ok()?)?;
    let subsystem_vendor = fs::read_to_string(device_dir.join("subsystem_vendor"))
        .ok()
        .and_then(|s| parse_hex_u32(&s))
        .unwrap_or(0);
    let subsystem_device = fs::read_to_string(device_dir.join("subsystem_device"))
        .ok()
        .and_then(|s| parse_hex_u32(&s))
        .unwrap_or(0);
    let revision = fs::read_to_string(device_dir.join("revision"))
        .ok()
        .and_then(|s| parse_hex_u32(&s))
        .unwrap_or(0);
    let dedicated_memory = fs::read_to_string(device_dir.join("mem_info_vram_total"))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let boot_vga = fs::read_to_string(device_dir.join("boot_vga"))
        .ok()
        .is_some_and(|s| s.trim() == "1");
    let uevent = fs::read_to_string(device_dir.join("uevent")).ok();
    let pci_bus_id = uevent
        .as_deref()
        .and_then(|u| parse_uevent_field(u, "PCI_SLOT_NAME"))
        .map(str::to_owned);
    let driver = uevent
        .as_deref()
        .and_then(|u| parse_uevent_field(u, "DRIVER"))
        .map(str::to_owned);
    let subsystem_id = (subsystem_device << 16) | (subsystem_vendor & 0xFFFF);
    let name = format!(
        "{} GPU ({vendor_id:04X}:{device_id:04X})",
        vendor_display_name(vendor_id)
    );
    let sysfs_dir = fs::canonicalize(device_dir).unwrap_or_else(|_| device_dir.to_path_buf());

    Some(LinuxGpuAdapter {
        adapter: GpuAdapter {
            name,
            vendor_id,
            dedicated_memory,
            luid_low: 0,
            luid_high: 0,
            device_id,
            subsystem_id,
            revision,
        },
        pci_bus_id,
        sysfs_dir,
        driver,
        boot_vga,
    })
}

fn parse_runtime_status(text: &str) -> Option<bool> {
    match text.trim() {
        "active" => Some(true),
        "suspended" | "suspending" | "resuming" => Some(false),
        _ => None,
    }
}

/// Parses the aggregate `cpu` line of `/proc/stat` into `(total_jiffies, idle_jiffies)`.
///
/// Linux reports `guest` and `guest_nice` already included inside `user` and `nice`, so only the first 8 columns are
/// summed.
fn parse_proc_stat_totals(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let mut fields = line.split_whitespace().skip(1).take(8).map(|s| s.parse::<u64>().ok());
    let user = fields.next()??;
    let nice = fields.next()??;
    let system = fields.next()??;
    let idle = fields.next()??;
    let iowait = fields.next().flatten().unwrap_or(0);
    let irq = fields.next().flatten().unwrap_or(0);
    let softirq = fields.next().flatten().unwrap_or(0);
    let steal = fields.next().flatten().unwrap_or(0);
    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let idle_all = idle.saturating_add(iowait);
    Some((total, idle_all))
}

fn compute_cpu_load_percent(prev: (u64, u64), curr: (u64, u64)) -> Option<f64> {
    let total_delta = curr.0.checked_sub(prev.0)?;
    if total_delta == 0 {
        return None;
    }
    let idle_delta = curr.1.saturating_sub(prev.1).min(total_delta);
    let busy = total_delta - idle_delta;
    Some(((busy as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("opensense-linux-mon-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_cpuinfo_vendor_and_model() {
        let info = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: 13th Gen Intel(R) Core(TM) i7-13700HX\n";
        assert_eq!(Some("GenuineIntel"), parse_cpu_vendor(info));
        assert_eq!(
            Some("13th Gen Intel(R) Core(TM) i7-13700HX".to_owned()),
            parse_cpu_model(info)
        );
    }

    #[test]
    fn parses_millidegrees_and_hex_ids() {
        assert_eq!(Some(67.5), parse_millidegrees("67500\n"));
        assert_eq!(Some(0.0), parse_millidegrees("0"));
        assert_eq!(None, parse_millidegrees("invalid"));
        assert_eq!(Some(0x10DE), parse_hex_u32("0x10de\n"));
        assert_eq!(Some(0x249D), parse_hex_u32("0X249D"));
        assert_eq!(Some(0xA1), parse_hex_u32("a1"));
        assert_eq!(None, parse_hex_u32("zz"));
    }

    #[test]
    fn parses_proc_stat_deltas() {
        let stat1 = "cpu  100 20 30 800 50 0 0 0 10 0\ncpu0 50 10 15 400 25 0 0 0 5 0\n";
        let stat2 = "cpu  150 20 55 825 50 0 0 0 15 0\n";
        let p1 = parse_proc_stat_totals(stat1).unwrap();
        let p2 = parse_proc_stat_totals(stat2).unwrap();
        // total: 1000 -> 1100 (+100), idle+iowait: 850 -> 875 (+25) => 75% busy.
        assert_eq!((1000, 850), p1);
        assert_eq!((1100, 875), p2);
        assert!((compute_cpu_load_percent(p1, p2).unwrap() - 75.0).abs() < 1e-6);
        assert_eq!(None, compute_cpu_load_percent(p2, p2));
        assert_eq!(None, compute_cpu_load_percent(p2, p1));
    }

    #[test]
    fn picks_best_hwmon_cpu_sensor_and_channel() {
        let dir = TempDir::new();
        let acpi = dir.0.join("hwmon0");
        let coretemp = dir.0.join("hwmon1");
        fs::create_dir_all(&acpi).unwrap();
        fs::create_dir_all(&coretemp).unwrap();
        fs::write(acpi.join("name"), "acpitz\n").unwrap();
        fs::write(acpi.join("temp1_input"), "45000\n").unwrap();

        fs::write(coretemp.join("name"), "coretemp\n").unwrap();
        fs::write(coretemp.join("temp2_label"), "Core 0\n").unwrap();
        fs::write(coretemp.join("temp2_input"), "51000\n").unwrap();
        fs::write(coretemp.join("temp1_label"), "Package id 0\n").unwrap();
        fs::write(coretemp.join("temp1_input"), "62000\n").unwrap();
        fs::write(coretemp.join("temp1_crit"), "100000\n").unwrap();

        let sensor = LinuxCpuSensor::open_from(&dir.0, Some("GenuineIntel")).unwrap();
        assert_eq!(SensorStatus::new(ChipSensor::IntelPackage, Some(100)), sensor.status());
        assert_eq!(Ok(Some(62.0)), sensor.read());
        assert_eq!(Some(100), sensor.limit());
    }

    #[test]
    fn parses_drm_cards_and_prefers_nvidia_over_amd_igpu_without_vram() {
        let dir = TempDir::new();
        assert_eq!(Some(0), parse_drm_card_index("card0"));
        assert_eq!(Some(12), parse_drm_card_index("card12"));
        assert_eq!(None, parse_drm_card_index("card0-DP-1"));
        assert_eq!(None, parse_drm_card_index("renderD128"));

        let igpu = dir.0.join("card0/device");
        let dgpu = dir.0.join("card1/device");
        fs::create_dir_all(&igpu).unwrap();
        fs::create_dir_all(&dgpu).unwrap();

        fs::write(igpu.join("vendor"), "0x1002\n").unwrap();
        fs::write(igpu.join("device"), "0x1681\n").unwrap();
        fs::write(igpu.join("subsystem_vendor"), "0x1025\n").unwrap();
        fs::write(igpu.join("subsystem_device"), "0x153a\n").unwrap();
        fs::write(igpu.join("revision"), "0x01\n").unwrap();
        fs::write(igpu.join("mem_info_vram_total"), "536870912\n").unwrap();
        fs::write(igpu.join("boot_vga"), "1\n").unwrap();
        fs::write(igpu.join("uevent"), "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:05:00.0\n").unwrap();

        fs::write(dgpu.join("vendor"), "0x10de\n").unwrap();
        fs::write(dgpu.join("device"), "0x249d\n").unwrap();
        fs::write(dgpu.join("subsystem_vendor"), "0x1025\n").unwrap();
        fs::write(dgpu.join("subsystem_device"), "0x153a\n").unwrap();
        fs::write(dgpu.join("revision"), "0xa1\n").unwrap();
        fs::write(dgpu.join("boot_vga"), "0\n").unwrap();
        fs::write(dgpu.join("uevent"), "DRIVER=nvidia\nPCI_SLOT_NAME=0000:01:00.0\n").unwrap();

        let adapters = enumerate_gpu_adapters_from(&dir.0);
        assert_eq!(2, adapters.len());
        let discrete = find_discrete_gpu(&adapters).unwrap();
        assert_eq!(0x10DE, discrete.adapter.vendor_id);
        assert_eq!(0x249D, discrete.adapter.device_id);
        assert_eq!(0x153A_1025, discrete.adapter.subsystem_id);
        assert_eq!(0xA1, discrete.adapter.revision);
        assert_eq!(Some("0000:01:00.0"), discrete.pci_bus_id.as_deref());
        assert_eq!(Some("nvidia"), discrete.driver.as_deref());
        assert_eq!(
            r"PCI\VEN_10DE&DEV_249D&SUBSYS_153A1025&REV_A1",
            discrete.adapter.pnp_hardware_id()
        );
    }

    #[test]
    fn parses_runtime_status_strings() {
        assert_eq!(Some(true), parse_runtime_status("active\n"));
        assert_eq!(Some(false), parse_runtime_status("suspended\n"));
        assert_eq!(Some(false), parse_runtime_status("suspending"));
        assert_eq!(None, parse_runtime_status("unsupported"));
    }
}
