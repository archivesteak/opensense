//! HID devices the tests put on the machine (C#'s FakeHid.cs). Each fake is shared between the test and the handles the
//! engine opens on it, so its state sits behind a lock.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use opensense_contract::hardware::{ClockOffsets, EcHidVersion};
use opensense_core::hardware::hid::bus::{HidBus, HidChanged, HidDevice, HidDeviceInfo, HidInput, HidValueField};
use opensense_core::hardware::hid::ec_hid::{self, EcHidCommand, EcHidStatus};
use opensense_core::hardware::hid::{hotkey_input, kyd100, usb_keyboard_protocol};

use crate::fakes::lock;

/// A fake HID interface, used through `&self` by the handles opened on it.
pub trait SharedHid: Send + Sync {
    fn info(&self) -> HidDeviceInfo;
    fn get_feature(&self, report: &mut [u8]) -> bool;
    fn set_feature(&self, report: &[u8]) -> bool;
    fn write(&self, report: &[u8]) -> bool;
    fn open_input(&self) -> Option<Arc<dyn HidInput>> {
        None
    }
}

/// A handle the engine opened on a fake.
struct Opened {
    device: Arc<dyn SharedHid>,
    info: HidDeviceInfo,
}

impl HidDevice for Opened {
    fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    fn get_feature(&mut self, report: &mut [u8]) -> bool {
        self.device.get_feature(report)
    }

    fn set_feature(&mut self, report: &[u8]) -> bool {
        self.device.set_feature(report)
    }

    fn write(&mut self, report: &[u8]) -> bool {
        self.device.write(report)
    }
}

/// No wait between a request and its answer: the fakes answer at once.
pub fn no_sleep() -> Option<ec_hid::Sleep> {
    Some(Arc::new(|_| {}))
}

/// A handle on `device`, for buses of the tests' own.
pub fn open(device: Arc<dyn SharedHid>) -> Box<dyn HidDevice> {
    Box::new(Opened {
        info: device.info(),
        device,
    })
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn command_kind(value: u16) -> Option<EcHidCommand> {
    [
        EcHidCommand::Status,
        EcHidCommand::Mode,
        EcHidCommand::OverclockProfile,
        EcHidCommand::Device,
    ]
    .into_iter()
    .find(|c| *c as u16 == value)
}

fn status_kind(value: u8) -> Option<EcHidStatus> {
    use EcHidStatus::*;
    [
        Version,
        BatteryBoost,
        Adapter,
        OverclockProfiles,
        ModeCapability,
        ModeLimit,
        UsbCAdapter,
    ]
    .into_iter()
    .find(|s| *s as u8 == value)
}

/// HID devices the test puts on the machine.
#[derive(Default)]
pub struct FakeHidBus {
    devices: Mutex<Vec<Arc<dyn SharedHid>>>,
    handler: Mutex<Option<HidChanged>>,
}

impl FakeHidBus {
    pub fn new() -> Arc<FakeHidBus> {
        Arc::new(FakeHidBus::default())
    }

    /// Puts a device on the bus without saying so (it was there from the start).
    pub fn put(&self, device: Arc<dyn SharedHid>) {
        lock(&self.devices).push(device);
    }

    /// Puts a device on the bus and says so, as Windows does on arrival.
    pub fn arrive(&self, device: Arc<dyn SharedHid>) {
        let path = device.info().path;
        lock(&self.devices).push(device);
        self.changed(&path);
    }

    /// Takes a device away and says so, as Windows does.
    pub fn remove(&self, path: &str) {
        lock(&self.devices).retain(|d| d.info().path != path);
        self.changed(path);
    }

    fn changed(&self, path: &str) {
        let handler = lock(&self.handler).clone();
        if let Some(handler) = handler {
            handler(path);
        }
    }
}

impl HidBus for FakeHidBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        lock(&self.devices).iter().map(|d| d.info()).collect()
    }

    fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        let found = lock(&self.devices).iter().find(|d| d.info() == *device).cloned()?;
        Some(Box::new(Opened {
            info: found.info(),
            device: found,
        }))
    }

    fn open_input(&self, device: &HidDeviceInfo) -> Option<Arc<dyn HidInput>> {
        let found = lock(&self.devices).iter().find(|d| d.info() == *device).cloned()?;
        found.open_input()
    }

    fn watch(&self, handler: Option<HidChanged>) {
        *lock(&self.handler) = handler;
    }
}

/// What the embedded controller's HID interface answers; see [`FakeEcHid`].
pub struct EcHidState {
    answer: Option<Vec<u8>>,
    pub version: EcHidVersion,
    /// The status values it answers; types left out are "not supported".
    pub status: BTreeMap<EcHidStatus, u16>,
    /// The mode value (2 = Balanced among five modes).
    pub mode: u8,
    pub modes_set: Vec<u8>,
    /// Profiles 0 (Turbo), 1 (Performance) and 2 (Balanced) with five modes.
    pub profiles: Vec<ClockOffsets>,
    /// Brightness and timeout in seconds.
    pub backlight: (i32, i32),
    /// Reports the backlight's level as the ANV15-51 ZYQ's controller does: 25 % as 50, 50–100 % as 100.
    pub reports_levels: bool,
    /// Answers this many requests with status 0 (neither done nor refused) first.
    pub busy: i32,
    /// Fails this many SetFeature calls first, as a handle gone stale does.
    pub broken: i32,
    pub requests: i32,
}

/// The embedded controller's HID interface as Acer's software describes it (docs/PROTOCOL.md): each SetFeature is
/// answered on the next GetFeature. By default a 2024 Predator's: version 0.7, all five modes (Balanced set), three
/// overclock profiles, the barrel adapter in.
pub struct FakeEcHid {
    state: Mutex<EcHidState>,
}

impl FakeEcHid {
    pub fn descriptor() -> HidDeviceInfo {
        HidDeviceInfo::new(
            r"\\?\hid#vid_1025&pid_174b&col02#simulated",
            ec_hid::VENDOR_ID,
            ec_hid::PRODUCT_ID,
            0x0100,
            ec_hid::USAGE_PAGE,
            ec_hid::USAGE,
            0,
            0,
            ec_hid::REPORT_LENGTH as i32,
        )
    }

    pub fn new() -> Arc<FakeEcHid> {
        FakeEcHid::with(|_| {})
    }

    pub fn with(setup: impl FnOnce(&mut EcHidState)) -> Arc<FakeEcHid> {
        let mut state = EcHidState {
            answer: None,
            version: EcHidVersion::new(0, 7),
            status: [
                (EcHidStatus::ModeCapability, 5),
                (EcHidStatus::BatteryBoost, 1),
                (EcHidStatus::Adapter, 1),
                (EcHidStatus::ModeLimit, 0),
                (EcHidStatus::UsbCAdapter, 1),
                (EcHidStatus::OverclockProfiles, 3),
            ]
            .into(),
            mode: 2,
            modes_set: Vec::new(),
            profiles: vec![
                ClockOffsets::new(150, 200),
                ClockOffsets::new(100, 100),
                ClockOffsets::new(50, 0),
            ],
            backlight: (100, 30),
            reports_levels: false,
            busy: 0,
            broken: 0,
            requests: 0,
        };
        setup(&mut state);
        Arc::new(FakeEcHid {
            state: Mutex::new(state),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, EcHidState> {
        lock(&self.state)
    }

    /// The answer to `request`; offsets past the report id as in docs/PROTOCOL.md.
    fn answer(s: &mut EcHidState, request: &[u8]) -> Vec<u8> {
        let mut answer = vec![0u8; ec_hid::REPORT_LENGTH];
        answer[0] = ec_hid::REPORT_ID;
        let data = &mut answer[1..];
        let command = le16(request, 3);
        let function = request[5];
        put16(data, 2, command);
        let mut status = ec_hid::STATUS_DONE;
        if s.busy > 0 {
            s.busy -= 1;
            status = 0;
        } else {
            let status_kind = status_kind(function);
            match command_kind(command) {
                Some(EcHidCommand::Status) if status_kind == Some(EcHidStatus::Version) => {
                    if s.version.echoes_status_type() {
                        data[6] = s.version.first;
                        data[7] = s.version.second;
                    } else {
                        data[4] = s.version.first;
                        data[5] = s.version.second;
                        data[6] = 0xFF;
                        data[7] = 0xFF;
                    }
                }
                Some(EcHidCommand::Status) if status_kind.is_some_and(|k| s.status.contains_key(&k)) => {
                    let value = s.status[&status_kind.unwrap()];
                    if s.version.echoes_status_type() {
                        data[4] = function;
                        put16(data, 6, value);
                    } else {
                        put16(data, 4, value);
                    }
                }
                Some(EcHidCommand::Mode) if function == ec_hid::GET => data[4] = s.mode,
                Some(EcHidCommand::Mode) if function == ec_hid::SET => {
                    s.mode = request[6];
                    s.modes_set.push(s.mode);
                }
                Some(EcHidCommand::OverclockProfile) if (request[6] as usize) < s.profiles.len() => {
                    let profile = s.profiles[request[6] as usize];
                    put16(data, 19, profile.core_mhz as u16);
                    put16(data, 21, profile.memory_mhz as u16);
                }
                Some(EcHidCommand::Device)
                    if request[6] == ec_hid::KEYBOARD_BACKLIGHT && s.version.has_backlight_timeout() =>
                {
                    data[5] = ec_hid::KEYBOARD_BACKLIGHT;
                    if function == ec_hid::SET {
                        s.backlight = (le16(request, 9) as i32, le16(request, 11) as i32);
                    }
                    let brightness = if !s.reports_levels {
                        s.backlight.0
                    } else {
                        match s.backlight.0 {
                            0 => 0,
                            ..=25 => 50,
                            _ => 100,
                        }
                    };
                    put16(data, 8, brightness as u16);
                    put16(data, 10, s.backlight.1 as u16);
                }
                _ => status = ec_hid::STATUS_UNSUPPORTED,
            }
        }
        put16(data, 0, status);
        answer
    }
}

impl SharedHid for FakeEcHid {
    fn info(&self) -> HidDeviceInfo {
        FakeEcHid::descriptor()
    }

    fn get_feature(&self, report: &mut [u8]) -> bool {
        let Some(answer) = self.state().answer.take() else {
            return false;
        };
        let length = answer.len().min(report.len());
        report[..length].copy_from_slice(&answer[..length]);
        true
    }

    fn set_feature(&self, report: &[u8]) -> bool {
        let mut s = self.state();
        if s.broken > 0 {
            s.broken -= 1;
            return false;
        }
        s.requests += 1;
        let answer = FakeEcHid::answer(&mut s, report);
        s.answer = Some(answer);
        true
    }

    fn write(&self, _report: &[u8]) -> bool {
        false
    }
}

/// What the lighting interface holds; see [`FakeKyd100`].
#[derive(Default)]
pub struct Kyd100State {
    selected: u8,
    /// Its lights: id → (LEDs, attribute bits).
    pub lights: BTreeMap<u8, (i32, u32)>,
    /// Update reports as sent (light id first, then the values).
    pub updates: Vec<Vec<u8>>,
}

/// The embedded controller's lighting HID interface (docs/PROTOCOL.md): lists its lights, answers each one's info after
/// it is selected, and records the updates it is sent.
pub struct FakeKyd100 {
    state: Mutex<Kyd100State>,
}

impl FakeKyd100 {
    pub const REPORT_LENGTH: usize = 32;

    fn field(report_id: u8, usage: u16, bit_size: i32) -> HidValueField {
        HidValueField {
            report_id,
            usage_page: kyd100::USAGE_PAGE,
            usage,
            bit_size,
            report_count: 1,
        }
    }

    pub fn descriptor() -> HidDeviceInfo {
        let mut info = HidDeviceInfo::new(
            r"\\?\hid#vid_1025&pid_1765&col05#simulated",
            0x1025,
            0x1765,
            0x0100,
            kyd100::USAGE_PAGE,
            1,
            0,
            0,
            FakeKyd100::REPORT_LENGTH as i32,
        );
        let (info_report, update) = (kyd100::INFO_REPORT, kyd100::UPDATE_REPORT);
        info.feature_values = vec![
            Self::field(info_report, 0x34, 8),
            Self::field(info_report, 0x32, 8),
            Self::field(info_report, 0x35, 8),
            Self::field(info_report, 0x33, 8),
            Self::field(info_report, 0x31, 32),
            Self::field(update, 0x41, 8),
            Self::field(update, 0x43, 8),
            Self::field(update, 0x42, 8),
            Self::field(update, 0x44, 8),
            Self::field(update, 0x45, 8),
            Self::field(update, 0x46, 8),
            Self::field(update, 0x47, 8),
            Self::field(update, 0x48, 16),
        ];
        info
    }

    pub fn new(lights: &[(u8, (i32, u32))]) -> Arc<FakeKyd100> {
        Arc::new(FakeKyd100 {
            state: Mutex::new(Kyd100State {
                lights: lights.iter().copied().collect(),
                ..Default::default()
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, Kyd100State> {
        lock(&self.state)
    }
}

impl SharedHid for FakeKyd100 {
    fn info(&self) -> HidDeviceInfo {
        FakeKyd100::descriptor()
    }

    fn get_feature(&self, report: &mut [u8]) -> bool {
        let s = self.state();
        report[1..].fill(0);
        match report[0] {
            kyd100::LIST_REPORT => {
                report[1] = s.lights.len() as u8;
                for (i, id) in s.lights.keys().enumerate() {
                    report[2 + i] = *id;
                }
                true
            }
            kyd100::INFO_REPORT if s.lights.contains_key(&s.selected) => {
                let (leds, attributes) = s.lights[&s.selected];
                report[1] = s.selected;
                report[4] = leds as u8;
                report[6..10].copy_from_slice(&attributes.to_le_bytes());
                true
            }
            _ => false,
        }
    }

    fn set_feature(&self, report: &[u8]) -> bool {
        if report.len() != FakeKyd100::REPORT_LENGTH {
            return false;
        }
        let mut s = self.state();
        match report[0] {
            kyd100::SELECT_REPORT => {
                s.selected = report[1];
                true
            }
            kyd100::UPDATE_REPORT => {
                s.updates.push(report[1..11].to_vec());
                true
            }
            _ => false,
        }
    }

    fn write(&self, _report: &[u8]) -> bool {
        false
    }
}

/// What a per-key USB keyboard holds; see [`FakeUsbKeyboard`].
pub struct UsbKeyboardState {
    asked: u8,
    /// The commands' eight bytes, in order.
    pub commands: Vec<Vec<u8>>,
    /// The output reports' 64 bytes, in order.
    pub data: Vec<Vec<u8>>,
    pub windows_key_locked: bool,
    pub auto_off: bool,
    pub brightness: i32,
    pub bad_checksums: i32,
}

/// A per-key USB keyboard (docs/PROTOCOL.md): records its commands (checking their checksums) and per-key data,
/// answers the Windows-key, auto-off and state reads.
pub struct FakeUsbKeyboard {
    info: HidDeviceInfo,
    state: Mutex<UsbKeyboardState>,
}

impl FakeUsbKeyboard {
    pub fn new(vendor_id: u16, product_id: u16) -> Arc<FakeUsbKeyboard> {
        let info = HidDeviceInfo::new(
            &format!(r"\\?\hid#vid_{vendor_id:04x}&pid_{product_id:04x}&mi_03#simulated"),
            vendor_id,
            product_id,
            0x0100,
            usb_keyboard_protocol::LIGHTING_USAGE_PAGE,
            1,
            0,
            65,
            usb_keyboard_protocol::COMMAND_LENGTH as i32,
        );
        Arc::new(FakeUsbKeyboard {
            info,
            state: Mutex::new(UsbKeyboardState {
                asked: 0,
                commands: Vec::new(),
                data: Vec::new(),
                windows_key_locked: false,
                auto_off: false,
                brightness: 50,
                bad_checksums: 0,
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, UsbKeyboardState> {
        lock(&self.state)
    }
}

impl SharedHid for FakeUsbKeyboard {
    fn info(&self) -> HidDeviceInfo {
        self.info.clone()
    }

    fn get_feature(&self, report: &mut [u8]) -> bool {
        if report.len() != usb_keyboard_protocol::COMMAND_LENGTH {
            return false;
        }
        let s = self.state();
        report[1..].fill(0);
        report[1] = s.asked;
        match s.asked {
            0x83 => {
                report[2] = s.windows_key_locked as u8;
                true
            }
            0xB0 => {
                report[3] = s.auto_off as u8;
                true
            }
            0x88 => {
                report[5] = s.brightness as u8;
                true
            }
            _ => false,
        }
    }

    fn set_feature(&self, report: &[u8]) -> bool {
        if report.len() != usb_keyboard_protocol::COMMAND_LENGTH || report[0] != 0 {
            return false;
        }
        let mut s = self.state();
        let command = report[1..].to_vec();
        let sum: i32 = command[..7].iter().map(|b| *b as i32).sum();
        if (0xFF - sum) as u8 != command[7] {
            s.bad_checksums += 1;
        }
        s.asked = command[0];
        if command[0] == 0x03 {
            s.windows_key_locked = command[1] == 3;
        }
        if command[0] == 0x30 {
            s.auto_off = command[2] == 1;
        }
        s.commands.push(command);
        true
    }

    fn write(&self, report: &[u8]) -> bool {
        if report.len() != self.info.output_length as usize || report[0] != 0 {
            return false;
        }
        self.state().data.push(report[1..].to_vec());
        true
    }
}

/// The reports a [`FakeHidDevice`] was sent.
#[derive(Default)]
pub struct HidDeviceState {
    pub features: Vec<Vec<u8>>,
    pub writes: Vec<Vec<u8>>,
}

/// Records the reports sent to it; answers no feature reads.
pub struct FakeHidDevice {
    info: HidDeviceInfo,
    state: Mutex<HidDeviceState>,
}

impl FakeHidDevice {
    pub fn new(info: HidDeviceInfo) -> Arc<FakeHidDevice> {
        Arc::new(FakeHidDevice {
            info,
            state: Mutex::default(),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, HidDeviceState> {
        lock(&self.state)
    }
}

impl SharedHid for FakeHidDevice {
    fn info(&self) -> HidDeviceInfo {
        self.info.clone()
    }

    fn get_feature(&self, _report: &mut [u8]) -> bool {
        false
    }

    fn set_feature(&self, report: &[u8]) -> bool {
        self.state().features.push(report.to_vec());
        true
    }

    fn write(&self, report: &[u8]) -> bool {
        self.state().writes.push(report.to_vec());
        true
    }
}

struct FakeHidInputState {
    reports: VecDeque<Vec<u8>>,
    generation: u64,
    opens: usize,
}

/// An input-only HID interface (such as Acer's `0x0088/0x0001` OEM hotkey TLC) that delivers pushed input reports to
/// its open [`HidInput`] handles.
pub struct FakeHidInput {
    info: HidDeviceInfo,
    shared: Arc<(Mutex<FakeHidInputState>, Condvar)>,
}

impl FakeHidInput {
    pub fn new(info: HidDeviceInfo) -> Arc<FakeHidInput> {
        Arc::new(FakeHidInput {
            info,
            shared: Arc::new((
                Mutex::new(FakeHidInputState {
                    reports: VecDeque::new(),
                    generation: 0,
                    opens: 0,
                }),
                Condvar::new(),
            )),
        })
    }

    /// The Predator PHN16-I71's I2C-HID keyboard hotkey collection (`HKB0`, `1025:1825`, `0x0088/0x0001`).
    pub fn for_phn16_i71() -> Arc<FakeHidInput> {
        Self::new(HidDeviceInfo::new(
            r"\\?\hid#vid_1025&pid_1825&col02#simulated",
            0x1025,
            0x1825,
            0x0100,
            hotkey_input::USAGE_PAGE,
            hotkey_input::USAGE,
            3,
            0,
            0,
        ))
    }

    /// The Predator PHN16-73's EC I2C-HID hotkey collection (`EHD0`, `1025:174B`, `0x0088/0x0001`).
    pub fn for_phn16_73() -> Arc<FakeHidInput> {
        Self::new(HidDeviceInfo::new(
            r"\\?\hid#vid_1025&pid_174b&col04#simulated",
            0x1025,
            0x174B,
            0x0100,
            hotkey_input::USAGE_PAGE,
            hotkey_input::USAGE,
            3,
            0,
            0,
        ))
    }

    pub fn push(&self, report: &[u8]) {
        let (mutex, condvar) = &*self.shared;
        lock(mutex).reports.push_back(report.to_vec());
        condvar.notify_all();
    }

    /// Simulates a device reset/disconnect: every currently open handle sees EOF, while a newly opened handle reads
    /// subsequent reports.
    pub fn disconnect(&self) {
        let (mutex, condvar) = &*self.shared;
        lock(mutex).generation += 1;
        condvar.notify_all();
    }

    pub fn open_count(&self) -> usize {
        lock(&self.shared.0).opens
    }
}

struct FakeHidInputHandle {
    info: HidDeviceInfo,
    generation: u64,
    cancelled: AtomicBool,
    shared: Arc<(Mutex<FakeHidInputState>, Condvar)>,
}

impl HidInput for FakeHidInputHandle {
    fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    fn read(&self, report: &mut [u8]) -> Option<usize> {
        let (mutex, condvar) = &*self.shared;
        let mut state = lock(mutex);
        while !self.cancelled.load(Ordering::SeqCst) && state.generation == self.generation && state.reports.is_empty()
        {
            state = condvar.wait(state).unwrap_or_else(|p| p.into_inner());
        }
        if self.cancelled.load(Ordering::SeqCst) || state.generation != self.generation {
            return None;
        }
        let next = state.reports.pop_front()?;
        let length = next.len().min(report.len());
        report[..length].copy_from_slice(&next[..length]);
        Some(length)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let (mutex, condvar) = &*self.shared;
        let _guard = lock(mutex);
        condvar.notify_all();
    }
}

impl SharedHid for FakeHidInput {
    fn info(&self) -> HidDeviceInfo {
        self.info.clone()
    }

    fn get_feature(&self, _report: &mut [u8]) -> bool {
        false
    }

    fn set_feature(&self, _report: &[u8]) -> bool {
        false
    }

    fn write(&self, _report: &[u8]) -> bool {
        false
    }

    fn open_input(&self) -> Option<Arc<dyn HidInput>> {
        let mut state = lock(&self.shared.0);
        state.opens += 1;
        let generation = state.generation;
        Some(Arc::new(FakeHidInputHandle {
            info: self.info.clone(),
            generation,
            cancelled: AtomicBool::new(false),
            shared: self.shared.clone(),
        }))
    }
}
