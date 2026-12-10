//! C#'s RecoveryLifetimeTests: stopping with work in flight, faults in the workers and the machine's factories, and
//! readings that cannot be temperatures. Where C# threw from an API that cannot fail in Rust (a dispatcher, the system
//! power factory, HID enumeration), the fakes drop the work or panic: the engine catches panics where C# caught every
//! exception.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use opensense_contract::boot::PixelSize;
use opensense_contract::control::{
    ControlNotice, ControlProfile, FanControlMode, KeyboardSettings, NoticeKind, PowerSettings, UsbChargingSettings,
};
use opensense_contract::hardware::{AcerSmbios, BatteryHealth, DeviceCapabilities, KeyboardCapabilities};
use opensense_contract::ipc::{EngineState, OpenSenseService, ServiceEvent};
use opensense_contract::lighting::{LightingBackendKind, LightingDeviceInfo, LightingLocation, LightingSettings};
use opensense_contract::monitoring::{
    ChipSensor, SensorProblem, SensorStatus, TemperatureOrigin, ThermalLimits, plausible_temperature,
};
use opensense_core::control::dispatcher::{DeviceDispatcher, DeviceWork};
use opensense_core::control::fan_control::{FanControlOptions, FanControlService};
use opensense_core::control::keyboard::{self, KeyboardService};
use opensense_core::control::lighting::LightingService;
use opensense_core::control::power::PowerService;
use opensense_core::engine::{Machine, OpenSenseEngine};
use opensense_core::hardware::acer_device::AcerDevice;
use opensense_core::hardware::acpi::AcpiTable;
use opensense_core::hardware::boot::BootLogoStore;
use opensense_core::hardware::capabilities::probe;
use opensense_core::hardware::firmware_events::FirmwareEvents;
use opensense_core::hardware::hid::bus::{HidBus, HidChanged, HidDevice, HidDeviceInfo};
use opensense_core::hardware::hid::channel::HidChannel;
use opensense_core::hardware::hid::kyd100::Kyd100Light;
use opensense_core::hardware::system_info::PowerSource;
use opensense_core::hardware::system_power::SystemPower;
use opensense_core::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport};
use opensense_core::lighting::LightingBackend;
use opensense_core::lighting::worker::LightingWorker;
use opensense_core::monitoring::direct::DirectSensors;
use opensense_core::monitoring::{GpuPowerState, LoadMonitor, TemperatureSensor, cpu};
use opensense_core::task::{Completer, Task};
use opensense_core::time::Clock;
use opensense_core::{Error, Result};

use crate::control::ManualClock;
use crate::fake_hid::{self, FakeHidDevice, FakeKyd100, SharedHid};
use crate::fakes::{FakeFirmware, FakeLoad, FakePower, FakeSystemPower, lock};
use crate::simulated::{SharedMachine, SimulatedMachine, SimulatedModel, SimulatedTransport};
use crate::support::{FakeTime, TempDir, events, spin_until, wait_for};

const WAIT: Duration = Duration::from_secs(2);

/// The faults these tests cause panic on purpose: their messages start with this and stay out of the test output.
const FAULT: &str = "Test fault: ";

fn quiet_faults() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = info.payload().downcast_ref::<String>().map(String::as_str);
            let message = message.or_else(|| info.payload().downcast_ref::<&str>().copied());
            if !message.is_some_and(|m| m.starts_with(FAULT)) {
                default(info);
            }
        }));
    });
}

pub fn fault(what: &str) -> ! {
    quiet_faults();
    panic!("{FAULT}{what}");
}

fn controller(
    firmware: &Arc<FakeFirmware>,
    sensors: Option<Arc<DirectSensors>>,
    clock: Option<Clock>,
) -> Arc<FanControlService> {
    let device = AcerDevice::new(firmware.transport());
    let caps = probe(&device, None, None, None).unwrap();
    let options = FanControlOptions {
        direct: sensors,
        clock,
        ..Default::default()
    };
    let profile = ControlProfile {
        mode: FanControlMode::Custom,
        ..Default::default()
    };
    FanControlService::new(device, caps, Arc::new(FakeLoad), FakePower::new(), profile, options)
}

/// A gate a test opens by hand.
#[derive(Default)]
struct Gate(Mutex<bool>, std::sync::Condvar);

impl Gate {
    fn open(&self) {
        *lock(&self.0) = true;
        self.1.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let open = lock(&self.0);
        let (open, _) = self.1.wait_timeout_while(open, timeout, |open| !*open).unwrap();
        *open
    }
}

#[test]
fn stop_rejects_pending_requests_and_retains_the_running_owner_until_completion() {
    let firmware = FakeFirmware::new();
    let controller = controller(&firmware, None, None);
    controller.start().unwrap();
    let dispatcher: &dyn DeviceDispatcher = &*controller;
    let (entered, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let running = {
        let (entered, release) = (entered.clone(), release.clone());
        dispatcher.invoke(move |_| {
            entered.open();
            release.wait(Duration::from_secs(30));
            Ok(7)
        })
    };
    assert!(entered.wait(WAIT));
    let pending = dispatcher.invoke::<i32>(|_| panic!("Queued work must not execute."));
    let stopped = controller.stop();
    assert!(!stopped.is_completed());
    assert_eq!(Err(Error::Stopped), pending.wait_timeout(WAIT).expect("rejected"));
    assert_eq!(
        Err(Error::Stopped),
        dispatcher.invoke(|_| Ok(1)).wait_timeout(WAIT).expect("rejected")
    );
    release.open();
    assert_eq!(Ok(7), running.wait_timeout(WAIT).expect("finished"));
    assert!(stopped.wait_done(WAIT));
    controller.update(ControlProfile::default()); // Late wake requests cannot touch a stopped loop.
    controller.on_resume();
    let _ = controller.dispose();
    assert!(controller.stop().wait_done(WAIT));
}

#[test]
fn lighting_worker_drains_in_flight_and_queued_work_before_completing_stop() {
    let worker = LightingWorker::new();
    let (entered, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let first = {
        let (entered, release) = (entered.clone(), release.clone());
        worker.invoke(move || {
            entered.open();
            release.wait(Duration::from_secs(30));
            Ok(1)
        })
    };
    assert!(entered.wait(WAIT));
    let second = worker.invoke(|| Ok(2));
    let stopped = worker.stop();
    assert!(!stopped.is_completed());
    assert_eq!(
        Err(Error::Stopped),
        worker.invoke(|| Ok(3)).wait_timeout(WAIT).expect("rejected")
    );
    release.open();
    assert_eq!(Ok(1), first.wait_timeout(WAIT).expect("finished"));
    assert_eq!(Ok(2), second.wait_timeout(WAIT).expect("finished"));
    assert!(stopped.wait_done(WAIT));
    worker.dispose().unwrap();
}

/// Drops the first work it is given, as a dispatcher whose thread failed would (C#'s threw from `InvokeAsync`).
struct FailOnceDispatcher {
    device: AcerDevice,
    failed: AtomicBool,
}

impl FailOnceDispatcher {
    fn new(device: AcerDevice) -> Arc<FailOnceDispatcher> {
        Arc::new(FailOnceDispatcher {
            device,
            failed: AtomicBool::new(false),
        })
    }
}

impl DeviceDispatcher for FailOnceDispatcher {
    fn post(&self, work: DeviceWork) {
        if self.failed.swap(true, Ordering::SeqCst) {
            work(&self.device);
        }
    }
}

fn notice_kinds() -> (Arc<Mutex<Vec<NoticeKind>>>, keyboard::NoticeHandler) {
    let kinds = Arc::new(Mutex::new(Vec::new()));
    let sink = kinds.clone();
    (kinds, Arc::new(move |n: ControlNotice| lock(&sink).push(n.kind)))
}

#[test]
fn a_dispatcher_fault_does_not_wedge_keyboard_or_power_pumps() {
    let laptop = SimulatedTransport::new(SimulatedModel::Nitro2021, 1, None);
    let keyboard_device = AcerDevice::new(laptop.clone());
    let caps = KeyboardCapabilities {
        windows_key: true,
        ..Default::default()
    };
    let keyboard = KeyboardService::new(
        FailOnceDispatcher::new(keyboard_device.clone()),
        caps.clone(),
        None,
        None,
    );
    let (keyboard_notices, handler) = notice_kinds();
    keyboard.set_notice_handler(Some(handler));
    let settings = KeyboardSettings {
        windows_key: Some(false),
        ..Default::default()
    };
    let _ = keyboard.apply(settings.clone()).wait_timeout(WAIT);
    let _ = keyboard.apply(settings).wait_timeout(WAIT);
    assert!(lock(&keyboard_notices).contains(&NoticeKind::ControlLoopError));
    assert_eq!(
        Some(false),
        keyboard::read_state(&keyboard_device, &caps, None).unwrap().windows_key
    );
    assert!(keyboard.stop().wait_done(WAIT));

    let firmware = FakeFirmware::with(|s| s.supports_usb_charging = true);
    let caps = DeviceCapabilities {
        usb_charging: true,
        ..DeviceCapabilities::none()
    };
    let power = PowerService::new(
        FailOnceDispatcher::new(AcerDevice::new(firmware.transport())),
        &caps,
        FakePower::new(),
        FakeSystemPower::new(),
        None,
        Arc::new(|_| {}),
        None,
    );
    let (power_notices, handler) = notice_kinds();
    power.set_notice_handler(Some(handler));
    let settings = PowerSettings {
        usb_charging: Some(UsbChargingSettings::new(true, 20)),
        ..Default::default()
    };
    let _ = power.apply(settings).wait_timeout(WAIT);
    let _ = power.apply(settings).wait_timeout(WAIT);
    assert!(lock(&power_notices).contains(&NoticeKind::ControlLoopError));
    assert_eq!(0x140F00, firmware.state().usb_charging);
    let _ = power.dispose();
}

/// Counts the work it is given.
struct CountingDispatcher {
    device: AcerDevice,
    calls: AtomicUsize,
}

impl DeviceDispatcher for CountingDispatcher {
    fn post(&self, work: DeviceWork) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        work(&self.device);
    }
}

/// A light whose reads wait until the test releases them.
struct BlockingReadBackend {
    device: LightingDeviceInfo,
    entered: Arc<Gate>,
    release: Mutex<Option<Completer<Option<LightingSettings>>>>,
    read: Task<Option<LightingSettings>>,
    applies: AtomicUsize,
}

impl BlockingReadBackend {
    fn new() -> Arc<BlockingReadBackend> {
        let (read, release) = Task::new();
        Arc::new(BlockingReadBackend {
            device: LightingDeviceInfo::new("test", LightingLocation::Keyboard, LightingBackendKind::Kyd100),
            entered: Arc::new(Gate::default()),
            release: Mutex::new(Some(release)),
            read,
            applies: AtomicUsize::new(0),
        })
    }

    fn release(&self, settings: LightingSettings) {
        if let Some(release) = lock(&self.release).take() {
            release.complete(Ok(Some(settings)));
        }
    }
}

impl LightingBackend for BlockingReadBackend {
    fn device(&self) -> &LightingDeviceInfo {
        &self.device
    }

    fn apply(&self, _settings: &LightingSettings) -> Task<bool> {
        self.applies.fetch_add(1, Ordering::SeqCst);
        Task::completed(true)
    }

    fn read(&self) -> Task<Option<LightingSettings>> {
        self.entered.open();
        self.read.clone()
    }
}

#[test]
fn stop_cancels_old_resume_delays_and_does_not_reapply_later() {
    let time = FakeTime::new();
    let laptop = SimulatedTransport::new(SimulatedModel::Nitro2021, 1, None);
    let dispatcher = Arc::new(CountingDispatcher {
        device: AcerDevice::new(laptop.clone()),
        calls: AtomicUsize::new(0),
    });
    let caps = KeyboardCapabilities {
        windows_key: true,
        ..Default::default()
    };
    let keyboard = KeyboardService::new(dispatcher.clone(), caps, None, Some(time.provider()));
    let backend = BlockingReadBackend::new();
    let lighting = LightingService::new(vec![backend.clone()], Some(time.provider()));
    let power = PowerService::new(
        dispatcher.clone(),
        &DeviceCapabilities::none(),
        FakePower::new(),
        FakeSystemPower::new(),
        None,
        Arc::new(|_| {}),
        Some(time.provider()),
    );
    let resumed = [keyboard.on_resume(), lighting.on_resume(), power.on_resume()];
    let stopped = Task::when_all(vec![keyboard.stop(), lighting.stop(), power.stop()]);
    assert!(stopped.wait_done(WAIT));
    time.advance(Duration::from_secs(30));
    for resume in resumed {
        assert_eq!(Err(Error::Cancelled), resume.wait_timeout(WAIT).expect("cancelled"));
    }
    assert_eq!(0, dispatcher.calls.load(Ordering::SeqCst));
    assert_eq!(0, backend.applies.load(Ordering::SeqCst));
}

#[test]
fn lighting_stop_waits_for_reads_before_their_devices_can_be_replaced() {
    let backend = BlockingReadBackend::new();
    let lighting = LightingService::new(vec![backend.clone()], None);
    let read = lighting.read();
    assert!(backend.entered.wait(WAIT));
    let stopped = lighting.stop();
    assert!(!stopped.is_completed());
    backend.release(LightingSettings::default());
    assert_eq!(1, read.wait_timeout(WAIT).expect("read").unwrap().len());
    assert!(stopped.wait_done(WAIT));
    assert_eq!(
        Err(Error::Stopped),
        lighting.read().wait_timeout(WAIT).expect("rejected")
    );
}

struct TestSensor(Box<dyn Fn() -> Result<Option<f64>> + Send + Sync>);

impl TemperatureSensor for TestSensor {
    fn status(&self) -> SensorStatus {
        SensorStatus::new(ChipSensor::AmdTctl, None)
    }

    fn read(&self) -> Result<Option<f64>> {
        (self.0)()
    }
}

/// Windows can't tell whether the GPU is on (C#'s threw from `IsOn`).
struct UnknownGpuPower;

impl GpuPowerState for UnknownGpuPower {
    fn is_on(&self) -> Option<bool> {
        None
    }
}

#[test]
fn invalid_direct_temperatures_fall_back_without_aborting_control() {
    for bad in [207.0, f64::NAN, f64::INFINITY, -1.0] {
        let sensors = Arc::new(DirectSensors::new(
            Some(Arc::new(TestSensor(Box::new(move || Ok(Some(bad)))))),
            Some(Arc::new(TestSensor(Box::new(|| Err(Error::other("GPU read failed")))))),
            Some(Arc::new(UnknownGpuPower)),
            SensorStatus::new(ChipSensor::AmdTctl, None),
            SensorStatus::new(ChipSensor::GraphicsDriver, None),
            None,
            ThermalLimits::INTEL_CPU_DEFAULT,
        ));
        let firmware = FakeFirmware::new();
        let controller = controller(&firmware, Some(sensors.clone()), None);
        controller.tick().unwrap();
        let latest = controller.latest().unwrap();
        assert_eq!(Some(60.0), latest.cpu_temperature, "{bad}");
        assert_eq!(Some(55.0), latest.gpu_temperature, "{bad}");
        assert_eq!(TemperatureOrigin::Firmware, latest.cpu_temperature_origin);
        assert_eq!(TemperatureOrigin::Firmware, latest.gpu_temperature_origin);
        assert_eq!(SensorProblem::NoReading, sensors.cpu_status().problem, "{bad}");
        assert_eq!(SensorProblem::NoReading, sensors.gpu_status().problem, "{bad}");
        assert!(!latest.failsafe);
        let _ = controller.dispose();
    }
}

#[test]
fn a_register_read_of_all_ones_is_the_207_degrees_the_gate_discards() {
    // What the AMD sensor made of a failed read: the spikes to 207 °C that sent the fans to the top of their curve
    // (issue 3).
    assert_eq!(206.875, cpu::decode(0xFFFF_FFFF));
    assert_eq!(None, plausible_temperature(Some(cpu::decode(0xFFFF_FFFF))));
    assert_eq!(66.5, cpu::decode(532 << 21)); // 532 eighths of a degree, no offset bits
}

#[test]
fn invalid_firmware_cpu_temperature_still_enters_the_existing_auto_failsafe() {
    let clock = ManualClock::at("2026-12-09T12:00:00Z");
    let firmware = FakeFirmware::with(|s| {
        s.cpu_temp = Some(207);
        s.gpu_temp = 207;
    });
    let controller = controller(&firmware, None, Some(clock.clock()));
    for _ in 0..3 {
        controller.tick().unwrap();
        clock.advance(Duration::from_secs(1));
    }
    let latest = controller.latest().unwrap();
    assert_eq!(None, latest.cpu_temperature);
    assert_eq!(None, latest.gpu_temperature);
    assert!(latest.failsafe);
    assert_eq!(FanControlMode::Auto, latest.effective_mode);
    assert!(!latest.gpu_asleep); // Invalid GPU data is not evidence of a sleeping GPU.
    let _ = controller.dispose();
}

/// Counts the handles opened on its one device.
struct CountingHidBus {
    device: Arc<FakeHidDevice>,
    opens: AtomicUsize,
}

impl HidBus for CountingHidBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        vec![self.device.info()]
    }

    fn open(&self, _device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Some(fake_hid::open(self.device.clone()))
    }
}

#[test]
fn a_closed_hid_channel_cannot_reopen_even_if_the_interface_is_present() {
    let bus = Arc::new(CountingHidBus {
        device: FakeHidDevice::new(FakeKyd100::descriptor()),
        opens: AtomicUsize::new(0),
    });
    let mut channel = HidChannel::open(bus.clone(), Arc::new(|_| true)).unwrap();
    assert_eq!(1, bus.opens.load(Ordering::SeqCst));
    channel.close();
    assert!(!channel.set_feature(&[1, 2]));
    assert!(!channel.get_feature(&mut [1, 0]));
    assert_eq!(1, bus.opens.load(Ordering::SeqCst));
    channel.close();
}

/// A simulated Nitro whose factories fail as a test asks, and that says when what it opened is closed.
#[derive(Default)]
struct Faults {
    optional_factories: bool,
    system_power: bool,
}

struct RecoveryMachine {
    inner: SharedMachine,
    faults: Faults,
    hid: Option<Arc<dyn HidBus>>,
    firmware_closed: Arc<AtomicBool>,
    load_closed: Arc<AtomicBool>,
    hid_closed: Arc<AtomicBool>,
}

impl RecoveryMachine {
    fn new(faults: Faults, hid: Option<Arc<dyn HidBus>>) -> RecoveryMachine {
        let mut inner = SimulatedMachine::new(SimulatedModel::Nitro2021);
        inner.model_name = Some("Nitro ANV16-41".to_owned());
        RecoveryMachine {
            inner: SharedMachine(inner.share()),
            faults,
            hid,
            firmware_closed: Arc::default(),
            load_closed: Arc::default(),
            hid_closed: Arc::default(),
        }
    }
}

/// Sets its flag when dropped.
struct Tracked<T> {
    inner: T,
    closed: Arc<AtomicBool>,
}

impl<T> Drop for Tracked<T> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl WmiTransport for Tracked<Arc<dyn WmiTransport>> {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        self.inner.is_class_available(class)
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        self.inner.invoke(class, method, input)
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        self.inner.invoke_array(class, method, input)
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        self.inner.invoke_named(class, method, inputs)
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        self.inner.read_strings(class, property)
    }

    fn has_array_input(&self, class: &str, method: &str) -> Result<bool> {
        self.inner.has_array_input(class, method)
    }
}

impl LoadMonitor for Tracked<()> {
    fn cpu_name(&self) -> Option<String> {
        Some("simulated".to_owned())
    }

    fn gpu_name(&self) -> Option<String> {
        Some("simulated".to_owned())
    }

    fn sample(&self) -> (Option<f64>, Option<f64>) {
        (Some(10.0), Some(5.0))
    }
}

impl HidBus for Tracked<()> {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        Vec::new()
    }

    fn open(&self, _device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        None
    }
}

impl Machine for RecoveryMachine {
    fn model(&self) -> Option<String> {
        self.inner.model()
    }

    fn bios_version(&self) -> Option<String> {
        self.inner.bios_version()
    }

    fn serial_number(&self) -> Option<String> {
        self.inner.serial_number()
    }

    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>> {
        Ok(Arc::new(Tracked {
            inner: self.inner.open_firmware()?,
            closed: self.firmware_closed.clone(),
        }))
    }

    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents> {
        self.inner.open_firmware_events()
    }

    fn open_power_source(&self) -> Arc<dyn PowerSource> {
        self.inner.open_power_source()
    }

    fn open_system_power(&self) -> Arc<dyn SystemPower> {
        if self.faults.system_power {
            fault("System power failed.");
        }
        self.inner.open_system_power()
    }

    fn read_battery_health(&self) -> Option<BatteryHealth> {
        self.inner.read_battery_health()
    }

    fn open_hid(&self) -> Result<Arc<dyn HidBus>> {
        if self.faults.optional_factories {
            return Err(Error::other("HID failed."));
        }
        Ok(self.hid.clone().unwrap_or_else(|| {
            Arc::new(Tracked {
                inner: (),
                closed: self.hid_closed.clone(),
            })
        }))
    }

    fn read_smbios(&self) -> AcerSmbios {
        self.inner.read_smbios()
    }

    fn read_acpi_tables(&self) -> Vec<AcpiTable> {
        self.inner.read_acpi_tables()
    }

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>> {
        if self.faults.optional_factories {
            return Err(Error::other("Counters failed."));
        }
        Ok(Arc::new(Tracked {
            inner: (),
            closed: self.load_closed.clone(),
        }))
    }

    fn open_sensors(&self) -> Result<DirectSensors> {
        if self.faults.optional_factories {
            return Err(Error::other("Direct sensors failed."));
        }
        Ok(DirectSensors::none())
    }

    fn open_boot_logo(&self, _log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
        None
    }

    fn read_internal_screen(&self) -> Option<PixelSize> {
        self.inner.read_internal_screen()
    }
}

/// An engine on `machine`, with what it shares with the test.
fn engine(machine: RecoveryMachine, dir: &TempDir) -> (Arc<OpenSenseEngine>, [Arc<AtomicBool>; 3]) {
    let closed = [
        machine.firmware_closed.clone(),
        machine.load_closed.clone(),
        machine.hid_closed.clone(),
    ];
    (
        OpenSenseEngine::new(Box::new(machine), dir.join("settings.json")),
        closed,
    )
}

#[test]
fn optional_monitoring_and_hid_factory_failures_keep_the_engine_ready_with_firmware_fallback() {
    let dir = TempDir::new();
    let (engine, _) = engine(
        RecoveryMachine::new(
            Faults {
                optional_factories: true,
                ..Default::default()
            },
            None,
        ),
        &dir,
    );
    engine.start();
    let snapshot = (&*engine as &dyn OpenSenseService).get_snapshot().unwrap();
    assert_eq!(EngineState::Ready, snapshot.state);
    assert_eq!(SensorProblem::NoReading, snapshot.temperature_sources.cpu.problem);
    assert_eq!(None, snapshot.cpu_name);
    assert!(!snapshot.capabilities.controllable_fans().is_empty());
    engine.shutdown();
}

#[test]
fn failed_start_after_control_begins_rolls_back_opened_resources_without_waiting_for_shutdown() {
    let dir = TempDir::new();
    let (engine, [firmware, load, hid]) = engine(
        RecoveryMachine::new(
            Faults {
                system_power: true,
                ..Default::default()
            },
            None,
        ),
        &dir,
    );
    engine.start();
    assert_eq!(EngineState::Failed, engine.state());
    assert!(spin_until(Duration::from_secs(3), || firmware.load(Ordering::SeqCst)));
    assert!(load.load(Ordering::SeqCst));
    assert!(hid.load(Ordering::SeqCst));
    engine.shutdown();
}

/// A lighting interface whose next enumeration fails when the test says so.
struct RetryingHidBus {
    device: Arc<FakeKyd100>,
    fail_next: AtomicBool,
    failed: AtomicBool,
    handler: Mutex<Option<HidChanged>>,
}

impl RetryingHidBus {
    fn new() -> Arc<RetryingHidBus> {
        Arc::new(RetryingHidBus {
            device: FakeKyd100::new(&[(Kyd100Light::Keyboard as u8, (4, 0))]),
            fail_next: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            handler: Mutex::new(None),
        })
    }

    fn raise_with_next_enumeration_failure(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
        let handler = lock(&self.handler).clone();
        if let Some(handler) = handler {
            handler(&self.device.info().path);
        }
    }
}

impl HidBus for RetryingHidBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            self.failed.store(true, Ordering::SeqCst);
            fault("Transient enumeration failure.");
        }
        vec![self.device.info()]
    }

    fn open(&self, _device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        Some(fake_hid::open(self.device.clone()))
    }

    fn watch(&self, handler: Option<HidChanged>) {
        *lock(&self.handler) = handler;
    }
}

#[test]
fn hid_enumeration_failure_keeps_the_arrival_pending_and_retries_without_another_event() {
    let dir = TempDir::new();
    let hid = RetryingHidBus::new();
    let (engine, _) = engine(RecoveryMachine::new(Faults::default(), Some(hid.clone())), &dir);
    let (_subscription, received) = events(&*engine);
    engine.start();
    assert_eq!(EngineState::Ready, engine.state());
    hid.raise_with_next_enumeration_failure();
    assert!(spin_until(Duration::from_secs(4), || hid.failed.load(Ordering::SeqCst)));
    let recovered = wait_for(&received, |e| match e {
        ServiceEvent::Rebuilt(snapshot) => Some(snapshot.clone()),
        _ => None,
    })
    .expect("rebuilt");
    assert_eq!(EngineState::Ready, recovered.state);
    assert_eq!(
        1,
        recovered
            .capabilities
            .lights
            .iter()
            .filter(|l| l.source.is_some())
            .count()
    );
    engine.shutdown();
}
