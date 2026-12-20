//! GPU temperature as the graphics driver reports it to Windows, the reading Task Manager shows: for GPUs without a
//! vendor library of ours (AMD, or NVIDIA without NVML). As with NVML, read only while the GPU is on. The driver
//! answers in tenths of a degree, and 0 when it has no reading.

#[cfg(windows)]
mod windows_impl {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use opensense_contract::monitoring::{ChipSensor, SensorProblem, SensorStatus};
    use windows::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTER_PERFDATA, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO,
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo, KMTQAITYPE_ADAPTERPERFDATA,
    };
    use windows::Win32::Foundation::{LUID, NTSTATUS};

    use crate::error::Result;
    use crate::monitoring::TemperatureSensor;
    use crate::monitoring::adapters::{self, GpuAdapter};
    use crate::monitoring::pawnio::Fail;

    /// A restarted driver gives the GPU a new adapter and LUID: look it up again, now and then.
    const REOPEN_INTERVAL: Duration = Duration::from_secs(30);

    struct Adapter {
        handle: u32,
        next_reopen: Option<Instant>,
    }

    pub struct WindowsGpuSensor {
        hardware_id: String,
        adapter: Mutex<Adapter>,
    }

    impl WindowsGpuSensor {
        /// Opens the GPU's adapter in Windows' graphics kernel, without asking the GPU anything.
        pub fn try_open(gpu: &GpuAdapter, fail: Fail) -> Option<WindowsGpuSensor> {
            let mut adapter = Adapter {
                handle: 0,
                next_reopen: None,
            };
            let status = open(gpu, &mut adapter);
            if status.0 >= 0 {
                return Some(WindowsGpuSensor {
                    hardware_id: gpu.pnp_hardware_id(),
                    adapter: Mutex::new(adapter),
                });
            }
            fail(
                SensorProblem::GpuAdapterUnavailable,
                Some(format!("0x{:08X}", status.0)),
            );
            None
        }

        fn reopen(&self, adapter: &mut Adapter) -> bool {
            let now = Instant::now();
            if adapter.next_reopen.is_some_and(|next| now < next) {
                return false;
            }
            adapter.next_reopen = Some(now + REOPEN_INTERVAL);
            adapters::enumerate()
                .iter()
                .find(|a| a.pnp_hardware_id() == self.hardware_id)
                .is_some_and(|gpu| open(gpu, adapter).0 >= 0)
        }
    }

    fn open(gpu: &GpuAdapter, adapter: &mut Adapter) -> NTSTATUS {
        let mut open = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: LUID {
                LowPart: gpu.luid_low,
                HighPart: gpu.luid_high,
            },
            hAdapter: 0,
        };
        // SAFETY: a filled-in request.
        let status = unsafe { D3DKMTOpenAdapterFromLuid(&mut open) };
        if status.0 >= 0 {
            adapter.handle = open.hAdapter;
        }
        status
    }

    fn close(adapter: &mut Adapter) {
        if adapter.handle == 0 {
            return;
        }
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: adapter.handle,
        };
        // SAFETY: an adapter this sensor opened.
        let _ = unsafe { D3DKMTCloseAdapter(&close) };
        adapter.handle = 0;
    }

    impl TemperatureSensor for WindowsGpuSensor {
        fn status(&self) -> SensorStatus {
            SensorStatus::new(ChipSensor::GraphicsDriver, None)
        }

        fn read(&self) -> Result<Option<f64>> {
            let mut adapter = self.adapter.lock().unwrap_or_else(|p| p.into_inner());
            if adapter.handle == 0 && !self.reopen(&mut adapter) {
                return Ok(None);
            }
            let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
            let mut query = D3DKMT_QUERYADAPTERINFO {
                hAdapter: adapter.handle,
                Type: KMTQAITYPE_ADAPTERPERFDATA,
                pPrivateDriverData: (&raw mut perf).cast(),
                PrivateDriverDataSize: size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
            };
            // SAFETY: the query points at a buffer of the size it states.
            if unsafe { D3DKMTQueryAdapterInfo(&mut query) }.0 < 0 {
                close(&mut adapter); // the adapter may have gone, e.g. with a driver update
                return Ok(None);
            }
            Ok((perf.Temperature > 0).then(|| perf.Temperature as f64 / 10.0))
        }
    }

    impl Drop for WindowsGpuSensor {
        fn drop(&mut self) {
            close(self.adapter.get_mut().unwrap_or_else(|p| p.into_inner()));
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WindowsGpuSensor;
