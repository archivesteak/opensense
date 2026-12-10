//! Applies [`KeyboardSettings`] (backlight auto-off, Windows key, Fn lock, LCD overdrive) to the firmware: only what
//! changed, latest request wins, and everything again after resume. The backlight's colours are the lighting
//! service's.

use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use opensense_contract::control::{ControlNotice, KeyboardSettings, KeyboardState, NoticeKind};
use opensense_contract::hardware::KeyboardCapabilities;

use super::dispatcher::DeviceDispatcher;
use crate::error::{Error, Result};
use crate::hardware::acer_device::AcerDevice;
use crate::hardware::hid::usb_keyboard::UsbKeyboardDevice;
use crate::hardware::keyboard_protocol;
use crate::task::{Lifetime, Task};
use crate::time::TimeProvider;

const RESUME_DELAY: Duration = Duration::from_secs(6);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub type NoticeHandler = Arc<dyn Fn(ControlNotice) + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the keyboard reports for its settings right now: the firmware, or the USB keyboard where it keeps the Windows
/// key or auto-off itself.
pub fn read_state(
    device: &AcerDevice,
    caps: &KeyboardCapabilities,
    usb: Option<&UsbKeyboardDevice>,
) -> Result<KeyboardState> {
    let firmware_windows_key = caps.windows_key && !caps.usb_windows_key;
    let profile = if firmware_windows_key || caps.lcd_overdrive {
        device.get_gaming_profile()?
    } else {
        None
    };
    Ok(KeyboardState {
        backlight_auto_off: if caps.usb_backlight_timeout {
            usb.and_then(|u| u.read_auto_off())
        } else {
            device.get_backlight_timeout(caps)?.map(|(_, timeout)| timeout > 0)
        },
        windows_key: if caps.usb_windows_key {
            usb.and_then(|u| u.read_windows_key_enabled())
        } else if firmware_windows_key {
            profile.and_then(keyboard_protocol::windows_key_value)
        } else {
            None
        },
        lcd_overdrive: if caps.lcd_overdrive {
            profile.map(keyboard_protocol::lcd_overdrive_value)
        } else {
            None
        },
        fn_lock: if caps.fn_lock { device.get_fn_lock()? } else { None },
    })
}

#[derive(Default)]
struct Pump {
    current: KeyboardSettings,
    pending: Option<KeyboardSettings>,
    pumping: bool,
    task: Option<Task<()>>,
}

/// What the firmware was last told (only touched on the dispatcher thread).
#[derive(Default)]
struct Applied {
    auto_off: Option<bool>,
    windows_key: Option<bool>,
    overdrive: Option<bool>,
    fn_lock: Option<bool>,
}

pub struct KeyboardService {
    dispatcher: Arc<dyn DeviceDispatcher>,
    caps: KeyboardCapabilities,
    usb: Option<Arc<UsbKeyboardDevice>>,
    time: Arc<dyn TimeProvider>,
    lifetime: Lifetime,
    pump: Mutex<Pump>,
    applied: Mutex<Applied>,
    notice: RwLock<Option<NoticeHandler>>,
}

impl KeyboardService {
    /// `usb`: a USB keyboard that keeps the Windows key or auto-off itself (`KeyboardCapabilities::usb_windows_key`).
    pub fn new(
        dispatcher: Arc<dyn DeviceDispatcher>,
        caps: KeyboardCapabilities,
        usb: Option<Arc<UsbKeyboardDevice>>,
        time: Option<Arc<dyn TimeProvider>>,
    ) -> Arc<KeyboardService> {
        Arc::new(KeyboardService {
            dispatcher,
            caps,
            usb,
            time: time.unwrap_or_else(crate::time::system),
            lifetime: Lifetime::new(),
            pump: Mutex::new(Pump::default()),
            applied: Mutex::new(Applied::default()),
            notice: RwLock::new(None),
        })
    }

    pub fn current(&self) -> KeyboardSettings {
        lock(&self.pump).current.clone()
    }

    /// Who hears (on a worker thread) when the firmware rejects a change.
    pub fn set_notice_handler(&self, handler: Option<NoticeHandler>) {
        *self.notice.write().unwrap_or_else(|p| p.into_inner()) = handler;
    }

    fn notice(&self, notice: ControlNotice) {
        let handler = self.notice.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(handler) = handler {
            handler(notice);
        }
    }

    pub fn read_state(self: &Arc<Self>) -> Task<KeyboardState> {
        let this = self.clone();
        self.lifetime.run_for("OpenSense keyboard read", move |_| {
            let caps = this.caps.clone();
            let usb = this.usb.clone();
            this.dispatcher
                .invoke(move |d| read_state(d, &caps, usb.as_deref()))
                .wait()
        })
    }

    /// Applies the members of `settings` that differ from what was last applied.
    pub fn apply(self: &Arc<Self>, settings: KeyboardSettings) -> Task<()> {
        let mut pump = lock(&self.pump);
        if self.lifetime.stopped() {
            return Task::completed(());
        }
        pump.current = settings.clone();
        pump.pending = Some(settings);
        if !pump.pumping {
            pump.pumping = true;
            let this = self.clone();
            pump.task = Some(self.lifetime.run("OpenSense keyboard", move |_| this.run_pump()));
        }
        pump.task.clone().unwrap_or_else(|| Task::completed(()))
    }

    /// Forgets what was applied and sends every configured setting again.
    pub fn reapply(self: &Arc<Self>) -> Task<()> {
        if self.lifetime.stopped() {
            return Task::completed(());
        }
        let this = self.clone();
        let reset = self.dispatcher.invoke(move |_| {
            *lock(&this.applied) = Applied::default();
            Ok(())
        });
        let (task, completer) = Task::new();
        let this = self.clone();
        reset.on_completed(move || {
            let pump = this.apply(this.current());
            let done = pump.clone();
            pump.on_completed(move || completer.complete(done.join()));
        });
        task
    }

    fn run_pump(self: &Arc<Self>) -> Result<()> {
        loop {
            let next = {
                let mut pump = lock(&self.pump);
                match pump.pending.take() {
                    Some(next) if !self.lifetime.stopped() => next,
                    _ => {
                        pump.pumping = false;
                        return Ok(());
                    }
                }
            };
            let this = self.clone();
            let result = self
                .dispatcher
                .invoke(move |d| {
                    if this.lifetime.stopped() {
                        Ok(Vec::new())
                    } else {
                        this.apply_changes(d, &next)
                    }
                })
                .wait();
            match result {
                Ok(failures) => failures
                    .into_iter()
                    .for_each(|kind| self.notice(ControlNotice::new(kind))),
                Err(error) if !self.lifetime.stopped() => {
                    let kind = if matches!(error, Error::AccessDenied(_)) {
                        NoticeKind::FirmwareAccessDenied
                    } else {
                        NoticeKind::ControlLoopError
                    };
                    self.notice(ControlNotice::with_detail(kind, error.to_string()));
                }
                Err(_) => {}
            }
        }
    }

    fn apply_changes(&self, device: &AcerDevice, settings: &KeyboardSettings) -> Result<Vec<NoticeKind>> {
        let caps = &self.caps;
        let mut failures = Vec::new();
        let mut applied = lock(&self.applied);

        if caps.backlight_auto_off()
            && let Some(auto_off) = settings.backlight_auto_off
            && Some(auto_off) != applied.auto_off
        {
            let ok = if caps.usb_backlight_timeout {
                self.usb.as_ref().is_some_and(|u| u.write_auto_off(auto_off))
            } else {
                // Only the timeout changes: the brightness goes back as it is.
                let brightness = device
                    .get_backlight_timeout(caps)?
                    .map_or(100, |(brightness, _)| brightness);
                let timeout = if auto_off {
                    keyboard_protocol::AUTO_OFF_SECONDS
                } else {
                    0
                };
                device.set_backlight_timeout(caps, brightness, timeout)?
            };
            if ok {
                applied.auto_off = Some(auto_off);
            } else {
                failures.push(NoticeKind::BacklightTimeoutRejected);
            }
        }

        if caps.windows_key
            && let Some(windows_key) = settings.windows_key
            && Some(windows_key) != applied.windows_key
        {
            let ok = if caps.usb_windows_key {
                self.usb
                    .as_ref()
                    .is_some_and(|u| u.write_windows_key_enabled(windows_key))
            } else {
                device.set_windows_key_enabled(windows_key)?
            };
            if ok {
                applied.windows_key = Some(windows_key);
            } else {
                failures.push(NoticeKind::WindowsKeyRejected);
            }
        }

        if caps.lcd_overdrive
            && let Some(overdrive) = settings.lcd_overdrive
            && Some(overdrive) != applied.overdrive
        {
            if device.set_lcd_overdrive(overdrive)? {
                applied.overdrive = Some(overdrive);
            } else {
                failures.push(NoticeKind::LcdOverdriveRejected);
            }
        }

        if caps.fn_lock
            && let Some(fn_lock) = settings.fn_lock
            && Some(fn_lock) != applied.fn_lock
        {
            if device.set_fn_lock(fn_lock)? {
                applied.fn_lock = Some(fn_lock);
            } else {
                failures.push(NoticeKind::FnLockRejected);
            }
        }

        Ok(failures)
    }

    /// The machine woke up: Acer's agent restores its own settings, so send ours again after it. Done once they are
    /// sent (the engine doesn't wait).
    pub fn on_resume(self: &Arc<Self>) -> Task<()> {
        let this = self.clone();
        let delay = self.time.delay(RESUME_DELAY);
        self.lifetime.run("OpenSense keyboard resume", move |token| {
            if !delay.wait(&token) {
                return Err(Error::Cancelled);
            }
            this.reapply().join()
        })
    }

    pub fn stop(&self) -> Task<()> {
        self.lifetime.stop()
    }

    pub fn dispose(&self) -> Result<()> {
        let stopped = self.stop();
        if !stopped.wait_done(STOP_TIMEOUT) {
            return Err(Error::Timeout(
                "Device work is still stopping; its cancellation source remains in use.".to_owned(),
            ));
        }
        stopped.join()
    }
}
