//! A USB keyboard Acer's software knows ([`super::usb_keyboard_protocol`]): its settings (backlight auto-off, the
//! Windows key) through the interface with 9-byte feature reports, its lights through FF02 or, on legacy Darfon, that
//! same FF01 command interface. Used from the firmware's thread (settings) and the lighting thread (lights), so calls
//! take turns.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use opensense_contract::hardware::RgbColor;

use super::bus::{HidBus, HidDeviceInfo};
use super::channel::HidChannel;
use super::darfon_keyboard;
use super::ec_hid::Sleep;
use super::usb_keyboard_leds;
use super::usb_keyboard_protocol::{self as protocol, UsbKeyboardGeneration, UsbKeyboardModel};

struct Channels {
    commands: HidChannel,
    /// None without a lighting interface; `shared` when the command interface is it.
    lighting: Option<HidChannel>,
    shared: bool,
}

impl Channels {
    fn lighting(&mut self) -> Option<&mut HidChannel> {
        if self.shared {
            Some(&mut self.commands)
        } else {
            self.lighting.as_mut()
        }
    }
}

pub struct UsbKeyboardDevice {
    model: UsbKeyboardModel,
    leds: Option<BTreeMap<String, i32>>,
    info: HidDeviceInfo,
    sleep: Sleep,
    channels: Mutex<Channels>,
}

impl UsbKeyboardDevice {
    /// Opens the first keyboard Acer's software knows; None when there is none. `sleep` waits between reports (tests
    /// pass a no-op).
    pub fn open(bus: Arc<dyn HidBus>, sleep: Option<Sleep>) -> Option<UsbKeyboardDevice> {
        let devices = bus.enumerate();
        Self::open_from(bus, &devices, sleep)
    }

    /// Opens the first keyboard Acer's software knows from a pre-enumerated HID snapshot.
    pub fn open_from(
        bus: Arc<dyn HidBus>,
        devices: &[HidDeviceInfo],
        sleep: Option<Sleep>,
    ) -> Option<UsbKeyboardDevice> {
        for info in devices.iter().filter(|d| protocol::is_command_interface(d)) {
            let model =
                protocol::find(info.vendor_id, info.product_id).expect("a command interface is a known keyboard");
            let same = move |d: &HidDeviceInfo| d.vendor_id == model.vendor_id && d.product_id == model.product_id;
            let Some(commands) = HidChannel::open_info(
                bus.clone(),
                info,
                Arc::new(move |d: &HidDeviceInfo| same(d) && protocol::is_command_interface(d)),
            ) else {
                continue;
            };
            let mut shared = false;
            let mut lighting = None;
            if model.lighting() {
                if protocol::is_lighting_interface(commands.info()) {
                    shared = true;
                } else {
                    lighting = HidChannel::open_from(
                        bus.clone(),
                        devices,
                        Arc::new(move |d: &HidDeviceInfo| same(d) && protocol::is_lighting_interface(d)),
                    );
                }
            }
            return Some(UsbKeyboardDevice {
                model,
                leds: if model.lighting() {
                    usb_keyboard_leds::for_keyboard(model.vendor_id, model.product_id)
                } else {
                    None
                },
                info: commands.info().clone(),
                sleep: sleep.unwrap_or_else(|| Arc::new(std::thread::sleep)),
                channels: Mutex::new(Channels {
                    commands,
                    lighting,
                    shared,
                }),
            });
        }
        None
    }

    fn channels(&self) -> MutexGuard<'_, Channels> {
        crate::lock(&self.channels)
    }

    pub fn model(&self) -> &UsbKeyboardModel {
        &self.model
    }

    /// Which LED each key has; None when OpenSense has no table for the keyboard.
    pub fn leds(&self) -> Option<&BTreeMap<String, i32>> {
        self.leds.as_ref()
    }

    pub fn has_lighting(&self) -> bool {
        let channels = self.channels();
        channels.shared || channels.lighting.is_some()
    }

    pub fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    /// The HID paths of all live channels on this keyboard (command interface and, when separate, lighting interface).
    pub fn paths(&self) -> Vec<String> {
        let channels = self.channels();
        let mut paths = vec![channels.commands.info().path.clone()];
        if let Some(lighting) = &channels.lighting {
            let path = lighting.info().path.clone();
            if !paths.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                paths.push(path);
            }
        }
        paths
    }

    /// Whether the backlight goes off after 30 s; None without an answer.
    pub fn read_auto_off(&self) -> Option<bool> {
        self.ask(&protocol::read_auto_off())
            .map(|a| protocol::decode_auto_off(&a))
    }

    pub fn write_auto_off(&self, on: bool) -> bool {
        self.channels().commands.set_feature(&protocol::auto_off(on))
    }

    /// Whether the Windows and Menu keys work; None without an answer.
    pub fn read_windows_key_enabled(&self) -> Option<bool> {
        self.ask(&protocol::read_windows_keys())
            .map(|a| !protocol::decode_windows_keys_locked(&a))
    }

    pub fn write_windows_key_enabled(&self, enabled: bool) -> bool {
        self.channels().commands.set_feature(&protocol::windows_keys(!enabled))
    }

    /// Sends lighting commands 15 ms apart, or the verified 50 ms for the legacy Darfon keyboard.
    pub fn send(&self, commands: &[Vec<u8>]) -> bool {
        let mut channels = self.channels();
        let Some(lighting) = channels.lighting() else {
            return false;
        };
        let delay = if self.model.generation == UsbKeyboardGeneration::DarfonLegacy {
            darfon_keyboard::COMMAND_DELAY
        } else {
            protocol::COMMAND_DELAY
        };
        let mut ok = true;
        for (i, command) in commands.iter().enumerate() {
            if i > 0 {
                (self.sleep)(delay);
            }
            ok &= lighting.set_feature(command);
        }
        ok
    }

    /// Per-key colours, or legacy Darfon regions: start, wait, upload, wait, show. Each protocol keeps its own pacing.
    pub fn upload(&self, leds: &BTreeMap<i32, RgbColor>, brightness: i32) -> bool {
        self.upload_reports(
            &protocol::upload_start(false),
            &protocol::upload_data(&self.model, leds),
            &protocol::show_upload(brightness, false),
        )
    }

    /// The MagForce keys' colours (W, A, S, D).
    pub fn upload_mag_keys(&self, keys: &[RgbColor], brightness: i32) -> bool {
        self.upload_reports(
            &protocol::upload_start(true),
            &[protocol::mag_key_data(keys)],
            &protocol::show_upload(brightness, true),
        )
    }

    fn upload_reports(&self, start: &[u8], data: &[Vec<u8>], show: &[u8]) -> bool {
        let mut channels = self.channels();
        let Some(lighting) = channels.lighting() else {
            return false;
        };
        let legacy = self.model.generation == UsbKeyboardGeneration::DarfonLegacy;
        if !lighting.set_feature(start) {
            return false;
        }
        (self.sleep)(if legacy {
            darfon_keyboard::COMMAND_DELAY + darfon_keyboard::UPLOAD_DELAY
        } else {
            protocol::UPLOAD_DELAY
        });
        let mut ok = true;
        for (i, report) in data.iter().enumerate() {
            if !legacy && i > 0 {
                (self.sleep)(protocol::DATA_DELAY);
            }
            ok &= lighting.write(report);
            if legacy {
                if !ok {
                    return false;
                }
                (self.sleep)(darfon_keyboard::DATA_DELAY);
            }
        }
        (self.sleep)(if legacy {
            darfon_keyboard::UPLOAD_DELAY
        } else {
            protocol::UPLOAD_DELAY
        });
        lighting.set_feature(show) && ok
    }

    /// Sends a request, then reads the answer 20 ms later.
    fn ask(&self, request: &[u8]) -> Option<Vec<u8>> {
        let mut channels = self.channels();
        if !channels.commands.set_feature(request) {
            return None;
        }
        (self.sleep)(protocol::UPLOAD_DELAY);
        let mut answer = vec![0u8; protocol::COMMAND_LENGTH];
        channels.commands.get_feature(&mut answer).then_some(answer)
    }

    pub fn close(&self) {
        let mut channels = self.channels();
        if let Some(lighting) = channels.lighting.as_mut() {
            lighting.close();
        }
        channels.commands.close();
    }
}

impl Drop for UsbKeyboardDevice {
    fn drop(&mut self) {
        self.close();
    }
}
