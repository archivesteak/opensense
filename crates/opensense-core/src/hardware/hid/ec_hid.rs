//! The embedded controller's HID interface on 2024+ Predators: feature report `A0` with a u16 header, a command, a
//! function or type byte and parameters, answered in the same report (docs/PROTOCOL.md, "Embedded controller HID
//! interface"). Offsets count from the byte after the report id.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use opensense_contract::hardware::{ClockOffsets, EcHidVersion, OperatingMode};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateMutexW, MUTEX_MODIFY_STATE, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS,
    SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::core::HSTRING;

use super::bus::{HidBus, HidDevice, HidDeviceInfo};

/// What the interface is asked (the command's u16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum EcHidCommand {
    /// A system value, chosen by [`EcHidStatus`].
    Status = 0x0000,
    /// The operating mode ("System Usage Mode").
    Mode = 0x0001,
    /// A GPU overclock profile.
    OverclockProfile = 0x0002,
    /// A device's settings; device 2 is the keyboard backlight.
    Device = 0x000A,
}

/// The values [`EcHidCommand::Status`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum EcHidStatus {
    Version = 0,
    /// 1 while the battery can add to the adapter's power (as `GetGamingSysInfo(0x02)` byte 5).
    BatteryBoost = 2,
    /// Bit 0: the barrel adapter is connected (the other bits are the USB-C one's).
    Adapter = 3,
    /// How many GPU overclock profiles the firmware has.
    OverclockProfiles = 4,
    /// Which operating modes there are ([`modes`]).
    ModeCapability = 5,
    /// Non-zero while the controller allows only Quiet and Balanced.
    ModeLimit = 6,
    /// 1 when the USB-C adapter is strong enough for every mode.
    UsbCAdapter = 7,
}

/// An answer: `data` is the report after its id (so the status is at 0 and the command at 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EcHidReply {
    pub status: u16,
    pub command: u16,
    pub data: Vec<u8>,
}

impl EcHidReply {
    pub fn done(&self) -> bool {
        self.status == STATUS_DONE
    }

    /// A final answer: done, or not supported. Anything else is worth asking again.
    pub fn is_final(&self) -> bool {
        self.status == STATUS_DONE || self.status == STATUS_UNSUPPORTED
    }

    pub fn byte(&self, offset: usize) -> u8 {
        self.data.get(offset).copied().unwrap_or(0)
    }

    pub fn word(&self, offset: usize) -> u16 {
        if offset + 1 < self.data.len() {
            u16::from_le_bytes([self.data[offset], self.data[offset + 1]])
        } else {
            0
        }
    }
}

pub const VENDOR_ID: u16 = 0x1025;
pub const PRODUCT_ID: u16 = 0x174B;
pub const USAGE_PAGE: u16 = 0xFF05;
pub const USAGE: u16 = 0x0001;
pub const REPORT_ID: u8 = 0xA0;

/// The report id and 64 bytes.
pub const REPORT_LENGTH: usize = 65;

pub const REQUEST_HEADER: u16 = 0xA000;
pub const STATUS_DONE: u16 = 0xE000;
pub const STATUS_UNSUPPORTED: u16 = 0xE001;

pub const GET: u8 = 2;
pub const SET: u8 = 1;

pub const KEYBOARD_BACKLIGHT: u8 = 2;

/// Profile fields: the core and memory offsets, in MHz.
const CORE_OFFSET_AT: usize = 19;
const MEMORY_OFFSET_AT: usize = 21;

/// Acer Quick Access's order: a mode's value counts down from the number of modes − 1 along it.
const MODE_ORDER: [OperatingMode; 5] = [
    OperatingMode::Eco,
    OperatingMode::Quiet,
    OperatingMode::Balanced,
    OperatingMode::Performance,
    OperatingMode::Turbo,
];

pub fn matches(device: &HidDeviceInfo) -> bool {
    device.vendor_id == VENDOR_ID
        && device.product_id == PRODUCT_ID
        && device.usage_page == USAGE_PAGE
        && device.usage == USAGE
}

/// A whole report: the id, the header, `command`, `function`, then `data`.
pub fn request(command: EcHidCommand, function: u8, data: &[u8]) -> Vec<u8> {
    let mut report = vec![0u8; REPORT_LENGTH];
    report[0] = REPORT_ID;
    report[1..3].copy_from_slice(&REQUEST_HEADER.to_le_bytes());
    report[3..5].copy_from_slice(&(command as u16).to_le_bytes());
    report[5] = function;
    report[6..6 + data.len()].copy_from_slice(data);
    report
}

pub fn status_request(kind: EcHidStatus) -> Vec<u8> {
    request(EcHidCommand::Status, kind as u8, &[])
}

pub fn mode_request() -> Vec<u8> {
    request(EcHidCommand::Mode, GET, &[])
}

pub fn set_mode_request(value: u8) -> Vec<u8> {
    request(EcHidCommand::Mode, SET, &[value])
}

pub fn overclock_profile_request(index: u8) -> Vec<u8> {
    request(EcHidCommand::OverclockProfile, GET, &[index])
}

pub fn backlight_timeout_request() -> Vec<u8> {
    request(EcHidCommand::Device, GET, &[KEYBOARD_BACKLIGHT])
}

pub fn set_backlight_timeout_request(brightness: i32, timeout_seconds: i32) -> Vec<u8> {
    let mut data = [0u8; 7];
    data[0] = KEYBOARD_BACKLIGHT;
    data[1..3].copy_from_slice(&1u16.to_le_bytes());
    data[3..5].copy_from_slice(&(brightness.clamp(0, 100) as u16).to_le_bytes());
    data[5..7].copy_from_slice(&(timeout_seconds.clamp(0, u16::MAX as i32) as u16).to_le_bytes());
    request(EcHidCommand::Device, SET, &data)
}

/// The answer in `report` (a whole report, id first); None when it isn't one.
pub fn decode(report: &[u8]) -> Option<EcHidReply> {
    if report.len() < 6 || report[0] != REPORT_ID {
        return None;
    }
    let data = report[1..].to_vec();
    Some(EcHidReply {
        status: u16::from_le_bytes([data[0], data[1]]),
        command: u16::from_le_bytes([data[2], data[3]]),
        data,
    })
}

/// Older firmware answers with the bytes at 4 and 5 and leaves `FFFF` at 6; newer repeats the type (0) at 4 and answers
/// at 6 and 7.
pub fn decode_version(reply: &EcHidReply) -> Option<EcHidVersion> {
    if !reply.done() || reply.command != EcHidCommand::Status as u16 {
        return None;
    }
    if reply.word(6) == 0xFFFF {
        return Some(EcHidVersion {
            first: reply.byte(4),
            second: reply.byte(5),
        });
    }
    (reply.byte(4) == EcHidStatus::Version as u8).then(|| EcHidVersion {
        first: reply.byte(6),
        second: reply.byte(7),
    })
}

/// A status value: u16 at 6 after the repeated type from 0.6, else u16 at 4.
pub fn decode_status(reply: &EcHidReply, kind: EcHidStatus, version: EcHidVersion) -> Option<u16> {
    if !reply.done() || reply.command != EcHidCommand::Status as u16 {
        return None;
    }
    if !version.echoes_status_type() {
        return Some(reply.word(4));
    }
    (reply.byte(4) == kind as u8).then(|| reply.word(6))
}

/// The mode value (byte 4).
pub fn decode_mode(reply: &EcHidReply) -> Option<u8> {
    (reply.done() && reply.command == EcHidCommand::Mode as u16).then(|| reply.byte(4))
}

pub fn accepted(reply: &EcHidReply, command: EcHidCommand) -> bool {
    reply.done() && reply.command == command as u16
}

/// A profile's core and memory offsets (MHz; the firmware has only positive ones).
pub fn decode_overclock_profile(reply: &EcHidReply) -> Option<ClockOffsets> {
    (reply.done() && reply.command == EcHidCommand::OverclockProfile as u16)
        .then(|| ClockOffsets::new(reply.word(CORE_OFFSET_AT) as i32, reply.word(MEMORY_OFFSET_AT) as i32))
}

/// The keyboard backlight's brightness (%) and timeout (s; 0 = never off).
pub fn decode_backlight_timeout(reply: &EcHidReply) -> Option<(i32, i32)> {
    (reply.done() && reply.command == EcHidCommand::Device as u16 && reply.byte(5) == KEYBOARD_BACKLIGHT)
        .then(|| (reply.word(8) as i32, reply.word(10) as i32))
}

/// The operating modes a mode capability stands for, in Acer Quick Access's order (Eco, Quiet, Balanced, Performance,
/// Turbo); empty for values it doesn't know.
pub fn modes(capability: u16) -> Vec<OperatingMode> {
    match capability {
        1 | 2 => vec![OperatingMode::Balanced],
        3 => vec![
            OperatingMode::Quiet,
            OperatingMode::Balanced,
            OperatingMode::Performance,
        ],
        4 => vec![
            OperatingMode::Quiet,
            OperatingMode::Balanced,
            OperatingMode::Performance,
            OperatingMode::Turbo,
        ],
        5 => MODE_ORDER.to_vec(),
        _ => Vec::new(),
    }
}

/// The value `mode` has among `modes` (from [`modes`]).
pub fn mode_value(modes: &[OperatingMode], mode: OperatingMode) -> Option<u8> {
    modes
        .iter()
        .position(|&m| m == mode)
        .map(|index| (modes.len() - 1 - index) as u8)
}

pub fn mode_from_value(modes: &[OperatingMode], value: u8) -> Option<OperatingMode> {
    ((value as usize) < modes.len()).then(|| modes[modes.len() - 1 - value as usize])
}

/// The overclock profile `mode` uses: its value, when there are that many profiles.
pub fn overclock_profile_for(modes: &[OperatingMode], mode: OperatingMode, profiles: i32) -> Option<u8> {
    mode_value(modes, mode).filter(|&value| (value as i32) < profiles)
}

pub fn barrel_adapter(adapter: u16) -> bool {
    adapter & 1 != 0
}

const ATTEMPTS: usize = 5;
const VERSION_ATTEMPTS: usize = 5;

/// How long the controller is given to answer (Acer's services wait this long).
const ANSWER_DELAY: Duration = Duration::from_millis(20);
const RETRY_DELAY: Duration = Duration::from_millis(20);
const VERSION_RETRY_DELAY: Duration = Duration::from_secs(1);

/// After this, go ahead without the lock, as Acer's services do.
const LOCK_TIMEOUT_MS: u32 = 1000;

/// The mutex Acer's services take around each exchange.
pub fn mutex_name() -> String {
    format!("Global\\ECHIDFeatureVID_{VENDOR_ID:04X}&PID_{PRODUCT_ID:04X}")
}

pub type Sleep = Arc<dyn Fn(Duration) + Send + Sync>;

struct MachineLock(HANDLE);

// SAFETY: a mutex handle may be used from any thread (ownership follows the thread that waited, which also releases).
unsafe impl Send for MachineLock {}
unsafe impl Sync for MachineLock {}

impl Drop for MachineLock {
    fn drop(&mut self) {
        // SAFETY: owned handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl MachineLock {
    /// Acer's services create it (or open it) under this name; None when neither is allowed.
    fn open() -> Option<MachineLock> {
        let name = HSTRING::from(mutex_name());
        // SAFETY: plain calls; the handle is owned by the result.
        unsafe {
            OpenMutexW(
                SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZATION_SYNCHRONIZE.0 | MUTEX_MODIFY_STATE.0),
                false,
                &name,
            )
            .or_else(|_| CreateMutexW(None, false, &name))
            .ok()
            .filter(|h| !h.is_invalid())
            .map(MachineLock)
        }
    }

    /// Whether the lock is held (and must be released).
    fn take(&self) -> bool {
        // SAFETY: valid handle.
        let result = unsafe { WaitForSingleObject(self.0, LOCK_TIMEOUT_MS) };
        // An abandoned mutex: its owner died mid-exchange; the lock is ours now.
        result == WAIT_OBJECT_0 || result == WAIT_ABANDONED
    }

    fn release(&self) {
        // SAFETY: held by this thread.
        unsafe {
            let _ = ReleaseMutex(self.0);
        }
    }
}

struct State {
    device: Option<Box<dyn HidDevice>>,
    info: HidDeviceInfo,
    version: Option<EcHidVersion>,
    /// The keyboard brightness last written, and what the controller reported for it right after.
    brightness: Option<(i32, i32)>,
    disposed: bool,
}

/// The interface (see the module's docs). Reads return None and writes false when it doesn't answer. One exchange at a
/// time across the machine: PredatorSense's services lock a named mutex around theirs, and this does too.
pub struct EcHidDevice {
    bus: Arc<dyn HidBus>,
    machine_lock: Option<MachineLock>,
    sleep: Sleep,
    state: Mutex<State>,
}

impl EcHidDevice {
    /// Opens the interface; None when the laptop has none. `sleep` waits between request and answer, and between tries
    /// (tests pass a no-op); `machine_lock` takes the mutex Acer's services share (tests leave it out).
    pub fn open(bus: Arc<dyn HidBus>, sleep: Option<Sleep>, machine_lock: bool) -> Option<EcHidDevice> {
        let info = bus.enumerate().into_iter().find(matches)?;
        let device = bus.open(&info)?;
        let info = device.info().clone();
        Some(EcHidDevice {
            bus,
            machine_lock: if machine_lock { MachineLock::open() } else { None },
            sleep: sleep.unwrap_or_else(|| Arc::new(std::thread::sleep)),
            state: Mutex::new(State {
                device: Some(device),
                info,
                version: None,
                brightness: None,
                disposed: false,
            }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn info(&self) -> HidDeviceInfo {
        self.state().info.clone()
    }

    /// Known once [`EcHidDevice::read_version`] has had an answer; status values can't be read before.
    pub fn version(&self) -> Option<EcHidVersion> {
        self.state().version
    }

    /// Reads the version: up to five times a second apart, as Acer's service does at start.
    pub fn read_version(&self) -> Option<EcHidVersion> {
        for attempt in 0..VERSION_ATTEMPTS {
            if attempt > 0 {
                (self.sleep)(VERSION_RETRY_DELAY);
            }
            if let Some(version) = self
                .exchange(&status_request(EcHidStatus::Version))
                .and_then(|r| decode_version(&r))
            {
                self.state().version = Some(version);
                return Some(version);
            }
        }
        None
    }

    pub fn read_status(&self, kind: EcHidStatus) -> Option<u16> {
        let version = self.version()?;
        self.exchange(&status_request(kind))
            .and_then(|reply| decode_status(&reply, kind, version))
    }

    pub fn read_mode(&self) -> Option<u8> {
        self.exchange(&mode_request()).and_then(|r| decode_mode(&r))
    }

    pub fn write_mode(&self, value: u8) -> bool {
        self.exchange(&set_mode_request(value))
            .is_some_and(|r| accepted(&r, EcHidCommand::Mode))
    }

    pub fn read_overclock_profile(&self, index: u8) -> Option<ClockOffsets> {
        self.exchange(&overclock_profile_request(index))
            .and_then(|r| decode_overclock_profile(&r))
    }

    /// The keyboard brightness and auto-off. The controller may report its level rather than the brightness written
    /// (the ANV15-51 ZYQ's reports 25 % as 50 % and 50–75 % as 100 %): while it reports what it did right after the last
    /// write, that brightness still holds; anything else is a change made with the Fn keys.
    pub fn read_backlight_timeout(&self) -> Option<(i32, i32)> {
        let (brightness, timeout) = self
            .exchange(&backlight_timeout_request())
            .and_then(|r| decode_backlight_timeout(&r))?;
        Some(match self.state().brightness {
            Some((written, reported)) if reported == brightness => (written, timeout),
            _ => (brightness, timeout),
        })
    }

    pub fn write_backlight_timeout(&self, brightness: i32, timeout_seconds: i32) -> bool {
        if !self
            .exchange(&set_backlight_timeout_request(brightness, timeout_seconds))
            .is_some_and(|r| accepted(&r, EcHidCommand::Device))
        {
            return false;
        }
        let after = self
            .exchange(&backlight_timeout_request())
            .and_then(|r| decode_backlight_timeout(&r));
        self.state().brightness = after.map(|(reported, _)| (brightness, reported));
        true
    }

    /// Sends `request` and reads the answer 20 ms later; asks again (up to five times) while there is none, or one that
    /// is neither done nor refused. None when none came.
    pub fn exchange(&self, request: &[u8]) -> Option<EcHidReply> {
        if self.state().disposed {
            return None;
        }
        let command = u16::from_le_bytes([request[3], request[4]]);
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                (self.sleep)(RETRY_DELAY);
            }
            let locked = self.machine_lock.as_ref().is_some_and(MachineLock::take);
            let reply = self.once(request);
            if locked {
                self.machine_lock.as_ref().expect("held").release();
            }
            if let Some(reply) = reply.filter(|r| r.is_final() && r.command == command) {
                return Some(reply);
            }
        }
        None
    }

    fn once(&self, request: &[u8]) -> Option<EcHidReply> {
        let mut state = self.state();
        if state.device.is_none() && !self.reopen(&mut state) {
            return None;
        }
        let length = (state.info.feature_length.max(0) as usize).max(REPORT_LENGTH);
        let mut report = vec![0u8; length];
        let n = request.len().min(length);
        report[..n].copy_from_slice(&request[..n]);
        if !state.device.as_mut().expect("open").set_feature(&report) {
            // The handle may have gone stale (the device is enumerated again after a resume): open it anew.
            self.reopen(&mut state);
            return None;
        }
        drop(state);
        (self.sleep)(ANSWER_DELAY);
        let mut state = self.state();
        let mut answer = vec![0u8; length];
        answer[0] = REPORT_ID;
        let device = state.device.as_mut()?;
        if !device.get_feature(&mut answer) {
            self.reopen(&mut state);
            return None;
        }
        decode(&answer)
    }

    fn reopen(&self, state: &mut State) -> bool {
        state.device = None;
        if state.disposed {
            return false;
        }
        let Some(info) = self.bus.enumerate().into_iter().find(matches) else {
            return false;
        };
        let Some(device) = self.bus.open(&info) else {
            return false;
        };
        state.device = Some(device);
        state.info = info;
        true
    }

    /// Closes it for good (C#'s `Dispose`).
    pub fn close(&self) {
        let mut state = self.state();
        state.disposed = true;
        state.device = None;
    }
}
