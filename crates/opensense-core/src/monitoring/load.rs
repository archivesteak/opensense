//! CPU load from "% Processor Utility" (matches Task Manager), GPU load from "GPU Engine" 3D counters.

use std::collections::HashMap;
use std::sync::Mutex;

use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::core::{HSTRING, PCWSTR};
use windows_registry::LOCAL_MACHINE;

use super::LoadMonitor;
use super::adapters::{self, GpuAdapter};

/// One Performance Data Helper query holding any number of counters. Values are formatted as doubles and capped at
/// 100 %, which is what is displayed.
struct PdhQuery {
    query: PDH_HQUERY,
}

// SAFETY: PDH handles may be used from any thread; LoadMonitor serialises every use behind its mutex.
unsafe impl Send for PdhQuery {}

impl PdhQuery {
    fn open() -> Option<PdhQuery> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: an out-pointer to a local.
        (unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } == 0).then_some(PdhQuery { query })
    }

    fn add(&self, english_path: &str) -> Option<PDH_HCOUNTER> {
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: an open query and an out-pointer to a local.
        (unsafe { PdhAddEnglishCounterW(self.query, &HSTRING::from(english_path), 0, &mut counter) } == 0)
            .then_some(counter)
    }

    fn collect(&self) -> bool {
        // SAFETY: an open query.
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    fn value(counter: PDH_HCOUNTER) -> Option<f64> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: a counter of this query and an out-pointer to a local.
        let result = unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut value) };
        // SAFETY: PDH_FMT_DOUBLE fills the double.
        (result == 0 && is_valid(value.CStatus)).then_some(unsafe { value.Anonymous.doubleValue })
    }

    /// All instances of a wildcard counter, e.g. `\GPU Engine(*)\Utilization Percentage`.
    fn values(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        let mut result = Vec::new();
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: the size query, then a buffer of that size; the items point into the buffer.
        unsafe {
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None) != PDH_MORE_DATA
                || size == 0
            {
                return result;
            }
            // u64 elements keep the items aligned.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return result;
            }
            for i in 0..count as usize {
                let item = &*items.add(i);
                if is_valid(item.FmtValue.CStatus) {
                    result.push((
                        item.szName.to_string().unwrap_or_default(),
                        item.FmtValue.Anonymous.doubleValue,
                    ));
                }
            }
        }
        result
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        // SAFETY: opened by open(), closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// PDH_CSTATUS_VALID_DATA (0) or PDH_CSTATUS_NEW_DATA (1).
fn is_valid(status: u32) -> bool {
    status <= 1
}

/// The `luid_0x00000000_0x0000D1A2` part of a "GPU Engine" instance name.
fn luid(instance: &str) -> Option<&str> {
    let bytes = instance.as_bytes();
    let mut from = 0;
    while let Some(at) = instance[from..].find("luid_0x").map(|i| i + from) {
        let candidate = bytes.get(at..at + 26)?;
        let hex = |range: std::ops::Range<usize>| candidate[range].iter().all(u8::is_ascii_hexdigit);
        if hex(7..15) && &candidate[15..18] == b"_0x" && hex(18..26) {
            return Some(&instance[at..at + 26]);
        }
        from = at + 1;
    }
    None
}

struct Counters {
    query: PdhQuery,
    cpu: Option<PDH_HCOUNTER>,
    gpu_3d: Option<PDH_HCOUNTER>,
}

// SAFETY: see PdhQuery; the counters belong to the query.
unsafe impl Send for Counters {}

pub struct PdhLoadMonitor {
    counters: Mutex<Counters>,
    discrete: Option<GpuAdapter>,
    cpu_name: Option<String>,
}

impl PdhLoadMonitor {
    pub fn open() -> Option<PdhLoadMonitor> {
        let query = PdhQuery::open()?;
        let cpu = query
            .add(r"\Processor Information(_Total)\% Processor Utility")
            .or_else(|| query.add(r"\Processor(_Total)\% Processor Time"));
        let gpu_3d = query.add(r"\GPU Engine(*engtype_3D)\Utilization Percentage");
        let discrete = adapters::find_discrete(&adapters::enumerate()).cloned();
        let cpu_name = LOCAL_MACHINE
            .open(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
            .and_then(|key| key.get_string("ProcessorNameString"))
            .ok()
            .map(|name| name.trim().to_owned());
        query.collect(); // rate counters need a baseline sample
        Some(PdhLoadMonitor {
            counters: Mutex::new(Counters { query, cpu, gpu_3d }),
            discrete,
            cpu_name,
        })
    }

    fn sample_gpu(&self, counter: Option<PDH_HCOUNTER>) -> Option<f64> {
        let counter = counter?;
        let mut per_adapter: HashMap<String, f64> = HashMap::new();
        for (instance, value) in PdhQuery::values(counter) {
            if let Some(luid) = luid(&instance) {
                *per_adapter.entry(luid.to_owned()).or_default() += value;
            }
        }
        if per_adapter.is_empty() {
            return Some(0.0);
        }
        let load = match &self.discrete {
            Some(gpu) => per_adapter.get(&gpu.counter_luid()).copied().unwrap_or(0.0),
            None => per_adapter.values().copied().fold(f64::MIN, f64::max),
        };
        Some(load.clamp(0.0, 100.0))
    }
}

impl LoadMonitor for PdhLoadMonitor {
    fn cpu_name(&self) -> Option<String> {
        self.cpu_name.clone()
    }

    fn gpu_name(&self) -> Option<String> {
        self.discrete.as_ref().map(|gpu| gpu.name.clone())
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        let counters = self.counters.lock().unwrap_or_else(|p| p.into_inner());
        if !counters.query.collect() {
            return (None, None);
        }
        let cpu = counters.cpu.and_then(PdhQuery::value).map(|v| v.clamp(0.0, 100.0));
        (cpu, self.sample_gpu(counters.gpu_3d))
    }
}
