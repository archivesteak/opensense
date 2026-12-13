//! Acer's OEM HID hotkey collection (usage page `0x0088`, usage `0x0001`).
//!
//! Newer Acer laptops — including the Predator PHN16-I71 (I2C-HID keyboard `1025:1825`) and the PHN16-73 (EC HID
//! `1025:174B`) — deliver physical hotkey presses over this separate top-level HID collection instead of WMI
//! `APGeEvent` event 7. Each input report carries the report id in byte 0 (`0x04` on those models), the OEM key code
//! in byte 1 (`0x85` for the Mode button), and the key state in byte 2 (`0xFF` on press, `0x7F` on release).
//!
//! Because this collection is separate from the standard keyboard (`0x0001/0x0006`), Windows does not hold it
//! exclusively and a Session 0 service can read it directly alongside Acer's own software.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use super::bus::{HidBus, HidDeviceInfo, HidInput};

/// Acer's OEM System Usage Key top-level collection.
pub const USAGE_PAGE: u16 = 0x0088;
pub const USAGE: u16 = 0x0001;

/// Mode / Operation Mode Switch key code (byte 1 of the input report).
pub const MODE_KEY_CODE: u8 = 0x85;

/// Key-down marker (byte 2 of the input report; release sends `0x7F`).
pub const KEY_PRESSED: u8 = 0xFF;

/// Receives every input report delivered on a watched `0x0088/0x0001` collection.
pub type HidHotkeyHandler = Arc<dyn Fn(&HidDeviceInfo, &[u8]) + Send + Sync>;

/// True for an Acer OEM hotkey input collection capable of carrying the 3-byte key reports.
pub fn matches(device: &HidDeviceInfo) -> bool {
    device.usage_page == USAGE_PAGE && device.usage == USAGE && device.input_length >= 3
}

/// True when an input report from a `0x0088/0x0001` collection is a Mode key press (`[_, 0x85, 0xFF, ...]`).
pub fn is_mode_key_press(report: &[u8]) -> bool {
    report.len() >= 3 && report[1] == MODE_KEY_CODE && report[2] == KEY_PRESSED
}

struct Watched {
    info: HidDeviceInfo,
    input: Arc<dyn HidInput>,
    alive: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watched {
    fn stop(&mut self) {
        self.input.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Watches every present `0x0088/0x0001` HID interface on a [`HidBus`], re-opening on hotplug or after a device reset.
pub struct HidHotkeyWatcher {
    bus: Arc<dyn HidBus>,
    handler: HidHotkeyHandler,
    stopping: Arc<AtomicBool>,
    sync_lock: Mutex<()>,
    watched: Mutex<BTreeMap<String, Watched>>,
}

impl HidHotkeyWatcher {
    /// Starts watching all matching interfaces currently present on `bus`.
    pub fn start(bus: Arc<dyn HidBus>, handler: HidHotkeyHandler) -> Arc<Self> {
        let watcher = Arc::new(HidHotkeyWatcher {
            bus: bus.clone(),
            handler,
            stopping: Arc::new(AtomicBool::new(false)),
            sync_lock: Mutex::new(()),
            watched: Mutex::new(BTreeMap::new()),
        });
        let devices = bus.enumerate();
        watcher.sync(&devices);
        watcher
    }

    /// Reconciles the open readers against `devices`: closes removed or dead handles, and opens any newly arrived
    /// matching `0x0088/0x0001` interface.
    pub fn sync(&self, devices: &[HidDeviceInfo]) {
        let _sync = crate::lock(&self.sync_lock);
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let present: BTreeMap<String, HidDeviceInfo> = devices
            .iter()
            .filter(|d| matches(d))
            .map(|d| (d.path.to_lowercase(), d.clone()))
            .collect();

        let (removed, to_open) = {
            let mut watched = self.watched.lock().unwrap_or_else(|p| p.into_inner());
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            let stale_keys: Vec<String> = watched
                .iter()
                .filter(|(key, entry)| !entry.alive.load(Ordering::SeqCst) || present.get(*key) != Some(&entry.info))
                .map(|(key, _)| key.clone())
                .collect();
            let mut removed = Vec::with_capacity(stale_keys.len());
            for key in stale_keys {
                if let Some(entry) = watched.remove(&key) {
                    removed.push(entry);
                }
            }
            let to_open: Vec<(String, HidDeviceInfo)> = present
                .into_iter()
                .filter(|(key, _)| !watched.contains_key(key))
                .collect();
            (removed, to_open)
        };

        for mut old in removed {
            old.stop();
        }

        for (key, info) in to_open {
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            let Some(input) = self.bus.open_input(&info) else {
                log::warn!("Could not open HID hotkey interface: {info}");
                continue;
            };
            let alive = Arc::new(AtomicBool::new(true));
            let reader_alive = alive.clone();
            let reader_input = input.clone();
            let reader_stopping = self.stopping.clone();
            let reader_handler = self.handler.clone();
            let reader_info = info.clone();
            let Ok(thread) = thread::Builder::new()
                .name("OpenSense HID hotkeys".into())
                .spawn(move || {
                    let mut report = vec![0u8; reader_info.input_length.max(3) as usize];
                    while !reader_stopping.load(Ordering::SeqCst) {
                        match reader_input.read(&mut report) {
                            Some(length) if length > 0 => {
                                if !reader_stopping.load(Ordering::SeqCst) {
                                    reader_handler(&reader_info, &report[..length]);
                                }
                            }
                            _ => break,
                        }
                    }
                    reader_alive.store(false, Ordering::SeqCst);
                })
            else {
                input.cancel();
                continue;
            };

            let entry = Watched {
                info: info.clone(),
                input,
                alive,
                thread: Some(thread),
            };
            let replaced = {
                let mut watched = self.watched.lock().unwrap_or_else(|p| p.into_inner());
                if self.stopping.load(Ordering::SeqCst) {
                    Some(entry)
                } else {
                    log::info!("Watching HID hotkey interface: {info}");
                    watched.insert(key, entry)
                }
            };
            if let Some(mut old) = replaced {
                old.stop();
            }
        }
    }

    /// The live interfaces currently being read, for diagnostics.
    pub fn watched(&self) -> Vec<HidDeviceInfo> {
        let watched = self.watched.lock().unwrap_or_else(|p| p.into_inner());
        watched
            .values()
            .filter(|entry| entry.alive.load(Ordering::SeqCst))
            .map(|entry| entry.info.clone())
            .collect()
    }

    /// Cancels every reader and waits for its thread to finish. Idempotent.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let mut entries: Vec<Watched> = {
            let mut watched = self.watched.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *watched).into_values().collect()
        };
        for entry in &entries {
            entry.input.cancel();
        }
        for entry in &mut entries {
            if let Some(thread) = entry.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for HidHotkeyWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
