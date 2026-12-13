//! An open HID interface that finds itself again.

use std::sync::Arc;

use super::bus::{HidBus, HidDevice, HidDeviceInfo};

pub type HidMatcher = Arc<dyn Fn(&HidDeviceInfo) -> bool + Send + Sync>;

/// An open HID interface that finds itself again: USB devices are enumerated anew after sleep, which leaves the old
/// handle dead. A failed call drops the handle; the next call opens the interface again (same kind of device, same
/// product), and a call that failed on a stale handle is tried once more on the new one.
pub struct HidChannel {
    bus: Arc<dyn HidBus>,
    matches: HidMatcher,
    device: Option<Box<dyn HidDevice>>,
    info: HidDeviceInfo,
    disposed: bool,
}

impl HidChannel {
    /// Opens the first interface `matches` accepts; None when none opens.
    pub fn open(bus: Arc<dyn HidBus>, matches: HidMatcher) -> Option<HidChannel> {
        let devices = bus.enumerate();
        Self::open_from(bus, &devices, matches)
    }

    /// Opens the first interface in `devices` that `matches` accepts; None when none opens.
    pub fn open_from(bus: Arc<dyn HidBus>, devices: &[HidDeviceInfo], matches: HidMatcher) -> Option<HidChannel> {
        for info in devices.iter().filter(|d| matches(d)) {
            if let Some(device) = bus.open(info) {
                let info = device.info().clone();
                return Some(HidChannel {
                    bus,
                    matches,
                    device: Some(device),
                    info,
                    disposed: false,
                });
            }
        }
        None
    }

    /// Opens `info`, found again by `matches` later; None when it doesn't open.
    pub fn open_info(bus: Arc<dyn HidBus>, info: &HidDeviceInfo, matches: HidMatcher) -> Option<HidChannel> {
        let device = bus.open(info)?;
        let info = device.info().clone();
        Some(HidChannel {
            bus,
            matches,
            device: Some(device),
            info,
            disposed: false,
        })
    }

    pub fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    /// Reads a feature report into `report` (`report[0]` is the report id).
    pub fn get_feature(&mut self, report: &mut [u8]) -> bool {
        let Some(&id) = report.first() else {
            return false;
        };
        self.call(|device| {
            report[0] = id;
            device.get_feature(report)
        })
    }

    pub fn set_feature(&mut self, report: &[u8]) -> bool {
        self.call(|device| device.set_feature(report))
    }

    /// Sends an output report, padded with zeros to the interface's output length.
    pub fn write(&mut self, report: &[u8]) -> bool {
        self.call(|device| {
            let length = device.info().output_length.max(0) as usize;
            if length <= report.len() {
                return device.write(report);
            }
            let mut padded = vec![0u8; length];
            padded[..report.len()].copy_from_slice(report);
            device.write(&padded)
        })
    }

    fn call(&mut self, mut call: impl FnMut(&mut dyn HidDevice) -> bool) -> bool {
        if self.disposed {
            return false;
        }
        let mut fresh = false;
        if self.device.is_none() {
            if !self.reopen() {
                return false;
            }
            fresh = true;
        }
        if call(self.device.as_deref_mut().expect("open")) {
            return true;
        }
        self.device = None;
        // The handle may have been stale: once more on a new one (a device that refuses the call refuses it again).
        !fresh && self.reopen() && call(self.device.as_deref_mut().expect("open"))
    }

    fn reopen(&mut self) -> bool {
        if self.disposed {
            return false;
        }
        self.device = None;
        // The same interface where it is still listed, else another of its kind (a new path after re-enumeration).
        let mut candidates: Vec<HidDeviceInfo> =
            self.bus.enumerate().into_iter().filter(|d| (self.matches)(d)).collect();
        candidates.sort_by_key(|d| (d.path != self.info.path, d.product_id != self.info.product_id));
        for info in candidates {
            if let Some(device) = self.bus.open(&info) {
                self.device = Some(device);
                self.info = info;
                return true;
            }
        }
        false
    }

    /// Closes it for good.
    pub fn close(&mut self) {
        self.disposed = true;
        self.device = None;
    }
}
