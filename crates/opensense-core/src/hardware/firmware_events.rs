//! The firmware's events (`APGeEvent`): hotkeys, the Mode key, power and battery changes, Dust Defender runs.

use std::fmt;
use std::sync::Arc;

use super::wmi::hex;

/// What an `APGeEvent` is about: byte 0 of its detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FirmwareEventKind(pub u8);

impl FirmwareEventKind {
    /// A hotkey: the value is the key's id, bytes 2-3 what the firmware adds about it (AN515-57: the touchpad key 0x83
    /// has bit 1 of byte 2 set when the touchpad is on).
    pub const HOTKEY: Self = Self(1);
    /// A hotkey let go, probably (the value is the key's id, as for `HOTKEY`).
    pub const HOTKEY_RELEASED: Self = Self(2);
    /// A brightness key (Fn+Left/Right on the AN515-57, after its `HOTKEY` event); nothing more in it.
    pub const BRIGHTNESS: Self = Self(4);
    /// Value 1: Dust Defender started or ended (see [`FirmwareEvent::dust_defender_running`]).
    pub const THERMAL: Self = Self(6);
    /// The Mode (Turbo) key when the value is 4 or 5 (see [`FirmwareEvent::mode_key_pressed`]); the firmware leaves
    /// switching the mode to software. Other keyboard keys use other values (PH717-71: 1 the lighting profile key, 2
    /// others).
    pub const MODE_KEY: Self = Self(7);
    /// Power source changed: 0 unplugged, 1 adapter, 4 another source class on newer firmware. Preserve the raw code.
    pub const AC_ADAPTER: Self = Self(8);
    /// The battery-boost flag changed. The value is meant to be the new flag, but the AN515-57 (V1.17) always sends 0,
    /// so the flag is read again (see `acer_protocol::battery_boost_value`).
    pub const BATTERY_BOOST: Self = Self(9);
    pub const SIM_CARD: Self = Self(10);
    pub const BATTERY_CALIBRATION: Self = Self(11);
    pub const BATTERY_CHARGING: Self = Self(16);

    /// The event kind's name, or its decimal number when unknown.
    pub fn name(self) -> String {
        match self.0 {
            1 => "Hotkey".into(),
            2 => "HotkeyReleased".into(),
            4 => "Brightness".into(),
            6 => "Thermal".into(),
            7 => "ModeKey".into(),
            8 => "AcAdapter".into(),
            9 => "BatteryBoost".into(),
            10 => "SimCard".into(),
            11 => "BatteryCalibration".into(),
            16 => "BatteryCharging".into(),
            other => other.to_string(),
        }
    }
}

/// An event the firmware raised. `detail` is the whole `EventDetail`: byte 0 is the kind, byte 1 the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareEvent {
    pub kind: FirmwareEventKind,
    pub value: u8,
    pub detail: Vec<u8>,
}

impl FirmwareEvent {
    /// Decodes an `APGeEvent`'s `EventDetail`; None when it is empty.
    pub fn decode(detail: Option<&[u8]>) -> Option<FirmwareEvent> {
        let detail = detail.filter(|d| !d.is_empty())?;
        Some(FirmwareEvent {
            kind: FirmwareEventKind(detail[0]),
            value: detail.get(1).copied().unwrap_or(0),
            detail: detail.to_vec(),
        })
    }

    /// A thermal event with value 1 is about Dust Defender: byte 2 is 1 when a run starts and 0 when it ends. None for
    /// any other event.
    pub fn dust_defender_running(&self) -> Option<bool> {
        (self.kind == FirmwareEventKind::THERMAL && self.value == 1 && self.detail.len() > 2)
            .then(|| self.detail[2] == 1)
    }

    /// The Mode or Turbo key: event 7 with value 4 or 5 (the AN515-57 sends `07 04 01`, the PH717-71's Turbo key
    /// `07 04 01` too). The PH717-71 sends `07 01` for its lighting profile key and `07 02` for other keys.
    pub fn mode_key_pressed(&self) -> bool {
        self.kind == FirmwareEventKind::MODE_KEY && matches!(self.value, 4 | 5)
    }
}

impl fmt::Display for FirmwareEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind.name(), hex(&self.detail))
    }
}

/// Receives the firmware's events, on a worker thread.
pub type FirmwareEventHandler = Arc<dyn Fn(&FirmwareEvent) + Send + Sync>;

pub trait FirmwareEvents: Send + Sync {
    /// Starts listening, raising `handler` on a worker thread; false when the firmware has no event class (or it cannot
    /// be watched).
    fn start(&self, handler: FirmwareEventHandler) -> bool;

    fn stop(&self);
}

#[cfg(windows)]
mod windows_impl {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use windows::Win32::System::Wmi::{
        IEnumWbemClassObject, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE,
        WBEM_S_TIMEDOUT,
    };
    use windows::core::BSTR;

    use super::{FirmwareEvent, FirmwareEventHandler, FirmwareEvents};
    use crate::hardware::acer_protocol::EVENT_CLASS;
    use crate::wmi_query;

    /// Watches the firmware's `APGeEvent` class in root\WMI (administrators only). If WMI ends the subscription (e.g. its
    /// service restarts), it subscribes again.
    #[derive(Default)]
    pub struct WmiFirmwareEvents {
        stopping: Arc<AtomicBool>,
        thread: Mutex<Option<JoinHandle<()>>>,
    }

    const RESTART_DELAY: Duration = Duration::from_secs(5);

    /// How long one wait for an event lasts, so a stop is noticed.
    const POLL_MS: i32 = 500;

    impl WmiFirmwareEvents {
        pub fn new() -> Self {
            WmiFirmwareEvents::default()
        }
    }

    fn subscribe() -> windows::core::Result<IEnumWbemClassObject> {
        let services = wmi_query::connect("ROOT\\WMI")?;
        // SAFETY: plain COM call; the semi-synchronous query is read with timeouts on this thread.
        unsafe {
            services.ExecNotificationQuery(
                &BSTR::from("WQL"),
                &BSTR::from(format!("SELECT * FROM {EVENT_CLASS}")),
                WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
                None,
            )
        }
    }

    /// Delivers events until the subscription ends (false) or a stop is asked for (true).
    fn pump(events: &IEnumWbemClassObject, stopping: &AtomicBool, handler: &FirmwareEventHandler) -> bool {
        while !stopping.load(Ordering::SeqCst) {
            match wmi_query::next_status(events, POLL_MS) {
                Ok((Some(object), _)) => {
                    if let Ok(read) = wmi_query::read_object(&object)
                        && let Some(event) = FirmwareEvent::decode(read.bytes("EventDetail"))
                    {
                        handler(&event);
                    }
                }
                Ok((None, status)) if status.0 == WBEM_S_TIMEDOUT.0 => {}
                // The subscription ended.
                _ => return false,
            }
        }
        true
    }

    impl FirmwareEvents for WmiFirmwareEvents {
        fn start(&self, handler: FirmwareEventHandler) -> bool {
            let mut thread = self.thread.lock().unwrap_or_else(|p| p.into_inner());
            if self.stopping.load(Ordering::SeqCst) || thread.is_some() {
                return false;
            }
            let (started, first) = mpsc::channel();
            let stopping = self.stopping.clone();
            let spawned = thread::Builder::new()
                .name("OpenSense firmware events".into())
                .spawn(move || {
                    crate::com::in_mta(move || {
                        let mut first_try = Some(started);
                        loop {
                            let subscription = subscribe();
                            if let Some(started) = first_try.take() {
                                let ok = subscription.is_ok();
                                let _ = started.send(ok);
                                if !ok {
                                    return;
                                }
                            }
                            if let Ok(events) = subscription
                                && pump(&events, &stopping, &handler)
                            {
                                return;
                            }
                            // Resubscribe after a pause, unless stopping meanwhile.
                            let mut waited = Duration::ZERO;
                            while waited < RESTART_DELAY {
                                if stopping.load(Ordering::SeqCst) {
                                    return;
                                }
                                thread::sleep(Duration::from_millis(100));
                                waited += Duration::from_millis(100);
                            }
                        }
                    })
                });
            let Ok(handle) = spawned else {
                return false;
            };
            if first.recv().unwrap_or(false) {
                *thread = Some(handle);
                true
            } else {
                let _ = handle.join();
                false
            }
        }

        fn stop(&self) {
            self.stopping.store(true, Ordering::SeqCst);
            let handle = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(handle) = handle {
                let _ = handle.join();
            }
        }
    }

    impl Drop for WmiFirmwareEvents {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WmiFirmwareEvents;
