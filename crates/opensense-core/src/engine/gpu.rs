//! The discrete GPU's clock offsets: what the driver accepts, and the guard against overclocking again after a crash.

use opensense_contract::control::GpuClockTelemetry;
use opensense_contract::hardware::{ClockOffsets, GpuClockLimits};
use opensense_contract::settings::GpuClockRecord;

use super::{OpenSenseEngine, lock};

/// As the C# product's diagnostics wrote these records.
fn limits_text(limits: &GpuClockLimits) -> String {
    format!(
        "GpuClockLimits {{ CoreMin = {}, CoreMax = {}, MemoryMin = {}, MemoryMax = {} }}",
        limits.core_min, limits.core_max, limits.memory_min, limits.memory_max
    )
}

fn offsets_text(offsets: Option<ClockOffsets>) -> String {
    offsets.map_or(String::new(), |o| {
        format!(
            "ClockOffsets {{ CoreMhz = {}, MemoryMhz = {} }}",
            o.core_mhz, o.memory_mhz
        )
    })
}

fn telemetry_text(clocks: &GpuClockTelemetry) -> String {
    format!(
        "GpuClockTelemetry {{ Limits = {}, Applied = {}, Target = {} }}",
        clocks.limits.as_ref().map(limits_text).unwrap_or_default(),
        offsets_text(clocks.applied),
        offsets_text(clocks.target)
    )
}

impl OpenSenseEngine {
    /// What the GPU's driver said about clock offsets last time, if it was this GPU.
    pub(super) fn known_gpu_clocks(&self) -> Option<GpuClockRecord> {
        let clocks = self.parts().sensors.gpu_clocks.clone()?;
        self.runtime()
            .gpu_clocks
            .filter(|record| record.device == clocks.device())
    }

    /// Remembered, so the limits are known before the GPU is next on (asking would wake it).
    pub(super) fn on_gpu_clock_limits(&self, limits: Option<GpuClockLimits>) {
        let Some(clocks) = self.parts().sensors.gpu_clocks.clone() else {
            return;
        };
        let (device, driver) = (clocks.device(), clocks.driver_version());
        self.update_runtime(|r| {
            r.gpu_clocks = Some(GpuClockRecord {
                device: device.clone(),
                driver: driver.clone(),
                limits,
            });
        });
        let driver = driver.as_deref().unwrap_or("(null)");
        match limits {
            None => log::info!("GPU {device}, driver {driver}: no clock offsets"),
            Some(limits) => log::info!("GPU {device}, driver {driver}: clock offsets {}", limits_text(&limits)),
        }
    }

    /// Kept on disk at once, so a crash while overclocked is found at the next start.
    pub(super) fn on_gpu_overclock_applied(&self, applied: bool) {
        self.update_runtime(|r| r.gpu_overclock_applied = applied);
    }

    /// The last run never stopped while OpenSense's offsets were in the driver: Windows crashed, froze or lost power,
    /// maybe because of them. Applied again at every start they could keep the laptop from ever staying up, so
    /// overclocking (and the firmware's) is switched off until the user switches it on again.
    pub(super) fn switch_off_gpu_overclock_after_crash(&self) {
        log::warn!("The last run ended without stopping while the GPU was overclocked; overclocking switched off");
        self.update_settings(|s| {
            let clocks = &mut s.profile.gpu_clocks;
            clocks.enabled = false;
            clocks.follow_firmware = false;
            clocks.turned_off_after_crash = true;
        });
        self.flush();
        self.update_runtime(|r| r.gpu_overclock_applied = false);
    }

    pub(super) fn gpu_clock_diagnostics(&self) -> String {
        let Some(clocks) = self.parts().sensors.gpu_clocks.clone() else {
            return "GPU clock offsets: no NVIDIA driver control".to_owned();
        };
        let record = self.known_gpu_clocks();
        let driver = clocks
            .driver_version()
            .or_else(|| record.as_ref().and_then(|r| r.driver.clone()))
            .unwrap_or_else(|| "not asked yet".to_owned());
        let limits = match &record {
            None => "not known yet".to_owned(),
            Some(record) => record.limits.as_ref().map_or("none".to_owned(), limits_text),
        };
        let now = lock(&self.latest)
            .as_ref()
            .and_then(|t| t.gpu_clocks)
            .map_or("-".to_owned(), |c| telemetry_text(&c));
        format!(
            "GPU clock offsets: {}, driver {driver}, limits {limits}, now {now}",
            clocks.device()
        )
    }
}
