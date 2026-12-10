//! The CPU's own digital thermal sensor, read through PawnIO: the same registers ThrottleStop, HWiNFO and Core Temp
//! use. Updates instantly and to the degree, unlike the embedded controller's copy.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Instant;

use opensense_contract::monitoring::{ChipSensor, SensorProblem, SensorStatus, ThermalLimits, plausible_temperature};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::w;

use super::TemperatureSensor;
use super::pawnio::{Fail, PawnIOModule};
use crate::error::Result;

#[cfg(target_arch = "x86_64")]
fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    let r = std::arch::x86_64::__cpuid_count(leaf, 0);
    (r.eax, r.ebx, r.ecx, r.edx)
}

#[cfg(target_arch = "x86_64")]
fn vendor() -> Option<String> {
    let (_, ebx, ecx, edx) = cpuid(0);
    let bytes: Vec<u8> = [ebx, edx, ecx].iter().flat_map(|p| p.to_le_bytes()).collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(not(target_arch = "x86_64"))]
fn vendor() -> Option<String> {
    None
}

/// Opens the sensor, or returns None and reports why (no PawnIO, unsupported CPU, ...).
pub fn try_open(fail: Fail) -> Option<Box<dyn TemperatureSensor>> {
    let Some(vendor) = vendor() else {
        fail(SensorProblem::NotX86Cpu, None);
        return None;
    };
    match vendor.as_str() {
        "GenuineIntel" => IntelPackageSensor::try_open(fail).map(|s| Box::new(s) as Box<dyn TemperatureSensor>),
        "AuthenticAMD" => AmdTctlSensor::try_open(fail).map(|s| Box::new(s) as Box<dyn TemperatureSensor>),
        _ => {
            fail(SensorProblem::UnsupportedCpuVendor, Some(vendor));
            None
        }
    }
}

/// The CPU's own limit where it doesn't report one ([`TemperatureSensor::limit`]).
pub fn default_limit() -> i32 {
    if vendor().as_deref() == Some("AuthenticAMD") {
        ThermalLimits::AMD_CPU_DEFAULT
    } else {
        ThermalLimits::INTEL_CPU_DEFAULT
    }
}

/// MSR_TEMPERATURE_TARGET; bits 23:16 = TjMax, 29:24 = TCC offset.
const TEMPERATURE_TARGET: u64 = 0x1A2;
/// IA32_PACKAGE_THERM_STATUS; bits 22:16 = degrees below TjMax.
const PACKAGE_THERM_STATUS: u64 = 0x1B1;

/// Intel: package temperature = TjMax − the IA32_PACKAGE_THERM_STATUS digital readout. The CPU slows down at TjMax less
/// its TCC offset, which Intel's Dynamic Tuning sets per profile on some Acer boards (8 °C in their Quiet and Default
/// profiles, none in Extreme and Turbo), so the offset is read along with every temperature.
struct IntelPackageSensor {
    module: PawnIOModule,
    tj_max: i32,
    limit: Mutex<Option<i32>>,
}

impl IntelPackageSensor {
    #[cfg(target_arch = "x86_64")]
    fn try_open(fail: Fail) -> Option<IntelPackageSensor> {
        // CPUID.06H:EAX[6]: package thermal management, i.e. IA32_PACKAGE_THERM_STATUS exists.
        if cpuid(6).0 & (1 << 6) == 0 {
            fail(SensorProblem::NoPackageSensor, None);
            return None;
        }
        let module = PawnIOModule::try_open("IntelMSR", fail)?;
        let tj_max = module
            .call("ioctl_read_msr", TEMPERATURE_TARGET)
            .map_or(0, |t| ((t >> 16) & 0xFF) as i32);
        if !(60..=130).contains(&tj_max) {
            fail(SensorProblem::ImplausibleTjMax, Some(tj_max.to_string()));
            return None;
        }
        let sensor = IntelPackageSensor {
            module,
            tj_max,
            limit: Mutex::new(None),
        };
        if sensor.read_celsius().is_none() {
            fail(SensorProblem::NoReading, None);
            return None;
        }
        Some(sensor)
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn try_open(fail: Fail) -> Option<IntelPackageSensor> {
        fail(SensorProblem::NotX86Cpu, None);
        None
    }

    fn read_celsius(&self) -> Option<f64> {
        let status = self.module.call("ioctl_read_msr", PACKAGE_THERM_STATUS)?;
        if let Some(target) = self.module.call("ioctl_read_msr", TEMPERATURE_TARGET) {
            *self.limit.lock().unwrap_or_else(|p| p.into_inner()) = Some(self.tj_max - ((target >> 24) & 0x3F) as i32);
        }
        let celsius = self.tj_max - ((status >> 16) & 0x7F) as i32;
        (celsius > 0).then_some(celsius as f64)
    }
}

impl TemperatureSensor for IntelPackageSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::IntelPackage, Some(self.tj_max))
    }

    fn read(&self) -> Result<Option<f64>> {
        Ok(self.read_celsius())
    }

    fn limit(&self) -> Option<i32> {
        *self.limit.lock().unwrap_or_else(|p| p.into_inner())
    }
}

const THM_TCON_CUR_TMP: u64 = 0x0005_9800;

// Readings that cannot be temperatures are counted and told to the log (take_glitch_note): the first ones in full,
// then one in GLITCH_TELL_EVERY, and always a raw value not seen before.
const GLITCHES_TOLD: i64 = 20;
const GLITCH_TELL_EVERY: i64 = 50;
const GLITCH_VALUES_KEPT: usize = 16;

#[derive(Default)]
struct Glitches {
    values: HashSet<u32>,
    reads: i64,
    count: i64,
    last_at: Option<Instant>,
    note: Option<String>,
}

/// The `Global\Access_PCI` mutex monitoring tools serialise SMN reads on.
struct PciLock(HANDLE);

// SAFETY: a mutex handle may be waited on and released from any thread (each wait is released on the same thread).
unsafe impl Send for PciLock {}
unsafe impl Sync for PciLock {}

impl Drop for PciLock {
    fn drop(&mut self) {
        // SAFETY: opened by try_open, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// AMD Zen (families 17h–1Ah): Tctl from the SMU's THM_TCON_CUR_TMP register, decoded like Linux k10temp. Ryzen laptop
/// chips report Tctl = Tdie (the +10/+20/+27 °C offsets only exist on some desktop parts).
struct AmdTctlSensor {
    module: PawnIOModule,
    pci_lock: PciLock,
    glitches: Mutex<Glitches>,
}

impl AmdTctlSensor {
    fn try_open(fail: Fail) -> Option<AmdTctlSensor> {
        // The module itself refuses to load outside families 17h–1Ah.
        let module = PawnIOModule::try_open("AMDFamily17", fail)?;
        // SMN reads go through a shared PCI index/data pair; monitoring tools serialise on this mutex.
        // SAFETY: plain call; the handle is owned by PciLock.
        let lock = match unsafe { CreateMutexW(None, false, w!("Global\\Access_PCI")) } {
            Ok(handle) => PciLock(handle),
            Err(e) => {
                fail(SensorProblem::PciLockUnavailable, Some(e.message()));
                return None;
            }
        };
        let sensor = AmdTctlSensor {
            module,
            pci_lock: lock,
            glitches: Mutex::new(Glitches::default()),
        };
        if sensor.read_celsius().is_none() {
            fail(SensorProblem::NoReading, None);
            return None;
        }
        Some(sensor)
    }

    fn read_register(&self) -> Option<u32> {
        self.module.call("ioctl_read_smn", THM_TCON_CUR_TMP).map(|v| v as u32)
    }

    fn read_celsius(&self) -> Option<f64> {
        // SAFETY: waiting on and releasing our own mutex handle.
        let wait = unsafe { WaitForSingleObject(self.pci_lock.0, 100) };
        // An abandoned mutex is ours now: the previous owner died.
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            return None;
        }
        let result = (|| {
            let raw = self.read_register()?;
            let mut glitches = self.glitches.lock().unwrap_or_else(|p| p.into_inner());
            glitches.reads += 1;
            let celsius = decode(raw);
            if celsius > 0.0 && plausible_temperature(Some(celsius)).is_none() {
                self.note_glitch(&mut glitches, raw);
            }
            (celsius > 0.0).then_some(celsius)
        })();
        // SAFETY: held since the wait above.
        let _ = unsafe { ReleaseMutex(self.pci_lock.0) };
        result
    }

    /// A bus read that gave back something that cannot be a temperature, e.g. all ones: 0xFFFFFFFF decodes to 206.9 °C.
    /// Called with the PCI lock held.
    fn note_glitch(&self, glitches: &mut Glitches, raw: u32) {
        glitches.count += 1;
        let now = Instant::now();
        let after = glitches.last_at.map(|last| now.duration_since(last).as_secs());
        glitches.last_at = Some(now);
        let unseen = glitches.values.len() < GLITCH_VALUES_KEPT && glitches.values.insert(raw);
        if glitches.count > GLITCHES_TOLD && !unseen && glitches.count % GLITCH_TELL_EVERY != 0 {
            return;
        }

        // Asked again at once, is it still wrong? That tells a passing clash on the bus from a chip that isn't answering.
        let again = self
            .read_register()
            .map(describe)
            .unwrap_or_else(|| "no answer".to_owned());
        let since = after
            .map(|a| format!(", {a} s after the previous one"))
            .unwrap_or_default();
        glitches.note = Some(format!(
            "Discarded {}; read again at once: {again}; {} discarded of {} readings{since}",
            describe(raw),
            glitches.count,
            glitches.reads
        ));
    }
}

impl TemperatureSensor for AmdTctlSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::AmdTctl, None)
    }

    fn read(&self) -> Result<Option<f64>> {
        Ok(self.read_celsius())
    }

    fn take_glitch_note(&self) -> Option<String> {
        self.glitches.lock().unwrap_or_else(|p| p.into_inner()).note.take()
    }
}

/// The register's temperature: eighths of a degree in bits 31:21.
pub fn decode(raw: u32) -> f64 {
    let mut celsius = (raw >> 21) as f64 * 0.125;
    // Range select (bit 19), or both TJ select bits (17:16): the value carries a 49 °C offset.
    if raw & (1 << 19) != 0 || raw & (3 << 16) == 3 << 16 {
        celsius -= 49.0;
    }
    celsius
}

/// .NET's `0.#`: one decimal at most, halves away from zero.
fn one_decimal(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

fn describe(raw: u32) -> String {
    format!("0x{raw:08X} ({} °C)", one_decimal(decode(raw)))
}
