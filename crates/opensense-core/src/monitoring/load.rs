//! CPU load from "% Processor Utility" (matches Task Manager), GPU load from "GPU Engine" 3D counters.

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use windows::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhGetFormattedCounterValue, PdhOpenQueryW,
    };
    use windows::core::{HSTRING, PCWSTR};
    use windows_registry::LOCAL_MACHINE;

    use crate::monitoring::LoadMonitor;
    use crate::monitoring::adapters::{self, GpuAdapter};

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

        /// Reads all instances of a wildcard counter into `scratch` (reusing the buffer across ticks) and calls `visit`
        /// with each valid item's wide instance name and formatted double value.
        fn visit_values(counter: PDH_HCOUNTER, scratch: &mut Vec<u64>, mut visit: impl FnMut(&[u16], f64)) {
            // SAFETY: `scratch` provides 8-byte-aligned storage for PDH_FMT_COUNTERVALUE_ITEM_W items and their trailing
            // wide names; we retry up to 4 times if PDH grows the required buffer size.
            unsafe {
                let mut size = (scratch.len() * size_of::<u64>()).min(u32::MAX as usize) as u32;
                let mut count = 0u32;
                for _ in 0..4 {
                    let items = if size == 0 {
                        None
                    } else {
                        Some(scratch.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>())
                    };
                    let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items);
                    if status == 0 {
                        let max_items = (scratch.len() * size_of::<u64>()) / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                        if items.is_none() || (count as usize) > max_items {
                            return;
                        }
                        let items = scratch.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                        for i in 0..count as usize {
                            let item = &*items.add(i);
                            if is_valid(item.FmtValue.CStatus) && !item.szName.is_null() {
                                visit(item.szName.as_wide(), item.FmtValue.Anonymous.doubleValue);
                            }
                        }
                        return;
                    }
                    if status != PDH_MORE_DATA || size == 0 {
                        return;
                    }
                    let words = (size as usize).div_ceil(size_of::<u64>());
                    if scratch.len() < words {
                        scratch.resize(words, 0);
                    }
                    size = (scratch.len() * size_of::<u64>()).min(u32::MAX as usize) as u32;
                }
            }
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

    fn ascii_lower_u16(c: u16) -> u16 {
        if (b'A' as u16..=b'Z' as u16).contains(&c) {
            c + 32
        } else {
            c
        }
    }

    fn contains_ascii_ignore_case_u16(haystack: &[u16], needle_lower: &[u16]) -> bool {
        if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
            return false;
        }
        haystack
            .windows(needle_lower.len())
            .any(|w| w.iter().zip(needle_lower).all(|(&a, &b)| ascii_lower_u16(a) == b))
    }

    /// The `luid_0x00000000_0x0000D1A2` part of a "GPU Engine" instance name (ASCII case-insensitive).
    fn luid(instance: &str) -> Option<&str> {
        let bytes = instance.as_bytes();
        if bytes.len() < 26 {
            return None;
        }
        for at in 0..=bytes.len() - 26 {
            let candidate = &bytes[at..at + 26];
            let hex = |range: std::ops::Range<usize>| candidate[range].iter().all(u8::is_ascii_hexdigit);
            if candidate[..7].eq_ignore_ascii_case(b"luid_0x")
                && hex(7..15)
                && candidate[15..18].eq_ignore_ascii_case(b"_0x")
                && hex(18..26)
            {
                return instance.get(at..at + 26);
            }
        }
        None
    }

    struct Counters {
        query: PdhQuery,
        cpu: Option<PDH_HCOUNTER>,
        gpu_3d: Option<PDH_HCOUNTER>,
        scratch: Vec<u64>,
    }

    // SAFETY: see PdhQuery; the counters belong to the query.
    unsafe impl Send for Counters {}

    pub struct PdhLoadMonitor {
        counters: Mutex<Counters>,
        discrete: Option<GpuAdapter>,
        /// Precomputed ASCII-lowercased UTF-16 LUID pattern for zero-allocation matching on every tick.
        discrete_luid_utf16: Option<Vec<u16>>,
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
            let discrete_luid_utf16 = discrete
                .as_ref()
                .map(|gpu| gpu.counter_luid().encode_utf16().map(ascii_lower_u16).collect());
            let cpu_name = LOCAL_MACHINE
                .open(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
                .and_then(|key| key.get_string("ProcessorNameString"))
                .ok()
                .map(|name| name.trim().to_owned());
            query.collect(); // rate counters need a baseline sample
            Some(PdhLoadMonitor {
                counters: Mutex::new(Counters {
                    query,
                    cpu,
                    gpu_3d,
                    scratch: Vec::new(),
                }),
                discrete,
                discrete_luid_utf16,
                cpu_name,
            })
        }

        fn sample_gpu(&self, counter: Option<PDH_HCOUNTER>, scratch: &mut Vec<u64>) -> Option<f64> {
            let counter = counter?;
            if let Some(pattern) = self.discrete_luid_utf16.as_deref() {
                let mut load = 0.0;
                PdhQuery::visit_values(counter, scratch, |name, value| {
                    if contains_ascii_ignore_case_u16(name, pattern) {
                        load += value;
                    }
                });
                return Some(load.clamp(0.0, 100.0));
            }
            let mut per_adapter: HashMap<String, f64> = HashMap::new();
            PdhQuery::visit_values(counter, scratch, |name, value| {
                let instance = String::from_utf16_lossy(name);
                if let Some(luid) = luid(&instance) {
                    *per_adapter.entry(luid.to_ascii_lowercase()).or_default() += value;
                }
            });
            if per_adapter.is_empty() {
                return Some(0.0);
            }
            let load = per_adapter.values().copied().fold(f64::MIN, f64::max);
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
            let mut counters = crate::lock(&self.counters);
            if !counters.query.collect() {
                return (None, None);
            }
            let cpu = counters.cpu.and_then(PdhQuery::value).map(|v| v.clamp(0.0, 100.0));
            let gpu = self.sample_gpu(counters.gpu_3d, &mut counters.scratch);
            (cpu, gpu)
        }
    }
}

#[cfg(windows)]
pub use windows_impl::PdhLoadMonitor;
