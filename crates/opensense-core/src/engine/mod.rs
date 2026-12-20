//! The engine: everything that talks to the laptop (transport, capability detection, temperature sensors, the fan
//! control loop, the keyboard, the lights, battery and USB power, and the machine settings). Hosted by the OpenSense
//! service, or by the app when it runs as a portable copy; clients use it through [`OpenSenseService`].

mod bios;
mod boot;
mod events;
mod gpu;
mod hid;
mod lighting;
mod modes;
mod power;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use opensense_contract::bios::{BiosAccess, BiosChangeResult, BiosSetting};
use opensense_contract::boot::{BootLogoResult, BootLogoState, PixelSize};
use opensense_contract::control::{
    CalibrationResult, ControlNotice, ControlProfile, KeyboardSettings, KeyboardState, NoticeKind, PowerSettings,
    Telemetry,
};
use opensense_contract::hardware::{
    AcerSmbios, BatteryHealth, CapabilityOverrides, DeviceCapabilities, DustDefenderStart, FirmwareState, GpuMode,
};
use opensense_contract::ipc::{
    EngineSnapshot, EngineState, EventHandler, EventHub, OpenSenseService, ServiceError, ServiceEvent, ServiceResult,
    Subscription, TemperatureSources,
};
use opensense_contract::lighting::{LightingConfig, LightingSettings};
use opensense_contract::monitoring::{SensorProblem, SensorStatus};
use opensense_contract::settings::{MachineSettings, RuntimeState, SettingsStore, paths};

use crate::control::dispatcher::DeviceDispatcher;
use crate::control::fan_control::{FanControlHandlers, FanControlOptions, FanControlService};
use crate::control::keyboard::{self, KeyboardService};
use crate::control::lighting::LightingService;
use crate::control::power::PowerService;
use crate::error::{Error, Result, catch_panic};
use crate::hardware::acer_device::AcerDevice;
use crate::hardware::acpi::AcpiTable;
#[cfg(windows)]
use crate::hardware::boot::BootLogoFolder;
use crate::hardware::boot::BootLogoStore;
#[cfg(windows)]
use crate::hardware::firmware_events::WmiFirmwareEvents;
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEvents};
use crate::hardware::firmware_profile::AcerFirmwareProfile;
#[cfg(windows)]
use crate::hardware::hid::bus::WindowsHidBus;
use crate::hardware::hid::bus::{HidBus, UnavailableHidBus};
use crate::hardware::hid::ec_hid::EcHidDevice;
use crate::hardware::hid::hotkey_input::HidHotkeyWatcher;
use crate::hardware::system_info::PowerSource;
#[cfg(windows)]
use crate::hardware::system_info::SystemPowerSource;
use crate::hardware::system_power::SystemPower;
#[cfg(windows)]
use crate::hardware::system_power::WindowsSystemPower;
#[cfg(windows)]
use crate::hardware::wmi::WindowsWmi;
use crate::hardware::wmi::WmiTransport;
#[cfg(windows)]
use crate::hardware::{battery_health, smbios, system_info};
use crate::hardware::{capabilities, firmware_state};
use crate::lighting::hid::HidLights;
use crate::lighting::worker::LightingWorker;
use crate::lock;
use crate::monitoring::direct::DirectSensors;
#[cfg(windows)]
use crate::monitoring::load::PdhLoadMonitor;
use crate::monitoring::{LoadMonitor, UnavailableLoadMonitor, cpu};
use crate::task::{Task, Timer};

#[cfg(target_os = "linux")]
pub use crate::linux::LinuxMachine;
#[cfg(target_os = "linux")]
pub use crate::linux::simulated::SimulatedLinuxMachine;

const SAVE_DELAY: Duration = Duration::from_millis(400);

/// How long stopping waits for work in flight (a firmware call, a light's write) before it goes on without it.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// The engine's version: `0.3.6`, or `0.3.6+<commit>` when the build sets `OPENSENSE_SOURCE_REVISION`.
pub fn version() -> String {
    match option_env!("OPENSENSE_SOURCE_REVISION") {
        Some(revision) if !revision.is_empty() => format!("{}+{revision}", env!("CARGO_PKG_VERSION")),
        _ => env!("CARGO_PKG_VERSION").to_owned(),
    }
}

/// Everything the engine reads the laptop through, so tests can put a simulated laptop behind it.
pub trait Machine: Send + Sync {
    /// E.g. "Nitro AN515-57"; None when Windows does not say.
    fn model(&self) -> Option<String>;

    fn bios_version(&self) -> Option<String>;

    /// The serial number on the laptop's label; None when Windows does not say.
    fn serial_number(&self) -> Option<String>;

    /// Acer's gaming WMI interface.
    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>>;

    /// The firmware's events (Mode key, adapter, battery).
    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents>;

    /// AC adapter and battery, as Windows reports them.
    fn open_power_source(&self) -> Arc<dyn PowerSource>;

    /// Windows' power management (keeping it awake, power plan settings).
    fn open_system_power(&self) -> Arc<dyn SystemPower>;

    /// The battery's wear, as it reports it to Windows; None without a battery.
    fn read_battery_health(&self) -> Option<BatteryHealth>;

    /// HID devices: Acer's embedded-controller interface on newer models, USB lighting devices.
    fn open_hid(&self) -> Result<Arc<dyn HidBus>>;

    fn read_smbios(&self) -> AcerSmbios;

    /// The firmware's ACPI tables; empty where Windows doesn't give them.
    fn read_acpi_tables(&self) -> Vec<AcpiTable>;

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>>;

    /// The CPU's and GPU's own temperature sensors, where available.
    fn open_sensors(&self) -> Result<DirectSensors>;

    /// Where the firmware finds a custom boot logo; None without an EFI system partition.
    fn open_boot_logo(&self, log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>>;

    /// The built-in screen's native resolution, when Windows lists it.
    fn read_internal_screen(&self) -> Option<PixelSize>;
}

/// This PC.
#[cfg(windows)]
#[derive(Default)]
pub struct WindowsMachine;

#[cfg(windows)]
impl WindowsMachine {
    pub fn new() -> Self {
        WindowsMachine
    }
}

#[cfg(windows)]
impl Machine for WindowsMachine {
    fn model(&self) -> Option<String> {
        system_info::read_model()
    }

    fn bios_version(&self) -> Option<String> {
        system_info::read_bios_version()
    }

    fn serial_number(&self) -> Option<String> {
        system_info::read_serial_number()
    }

    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>> {
        Ok(Arc::new(WindowsWmi::new()))
    }

    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents> {
        Arc::new(WmiFirmwareEvents::new())
    }

    fn open_power_source(&self) -> Arc<dyn PowerSource> {
        Arc::new(SystemPowerSource)
    }

    fn open_system_power(&self) -> Arc<dyn SystemPower> {
        Arc::new(WindowsSystemPower::new())
    }

    fn read_battery_health(&self) -> Option<BatteryHealth> {
        battery_health::read()
    }

    fn open_hid(&self) -> Result<Arc<dyn HidBus>> {
        Ok(Arc::new(WindowsHidBus::new()))
    }

    fn read_smbios(&self) -> AcerSmbios {
        smbios::read()
    }

    fn read_acpi_tables(&self) -> Vec<AcpiTable> {
        AcpiTable::read_all()
    }

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>> {
        Ok(match PdhLoadMonitor::open() {
            Some(monitor) => Arc::new(monitor),
            None => Arc::new(UnavailableLoadMonitor),
        })
    }

    fn open_sensors(&self) -> Result<DirectSensors> {
        Ok(DirectSensors::open())
    }

    fn open_boot_logo(&self, log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
        BootLogoFolder::open_system_partition(log).map(|f| Arc::new(f) as Arc<dyn BootLogoStore>)
    }

    fn read_internal_screen(&self) -> Option<PixelSize> {
        crate::hardware::boot::read_internal_screen()
    }
}

/// What a session holds. Only ever locked for a moment (to read or swap a part), never while waiting on a part: the
/// control and lighting threads read it from their callbacks.
struct Parts {
    state: EngineState,
    error: Option<String>,
    device_name: Option<String>,
    bios_version: Option<String>,
    serial_number: Option<String>,
    transport: Option<Arc<dyn WmiTransport>>,
    ec_hid: Option<Arc<EcHidDevice>>,
    hid: Option<Arc<dyn HidBus>>,
    hid_lights: Arc<HidLights>,
    lighting_worker: Option<Arc<LightingWorker>>,
    /// What the firmware probe found, before the HID lights were added (they are merged in again after a rescan).
    probed: DeviceCapabilities,
    detected: DeviceCapabilities,
    capabilities: DeviceCapabilities,
    firmware: Option<FirmwareState>,
    keyboard_at_start: Option<KeyboardState>,
    lighting_at_start: Option<BTreeMap<String, LightingSettings>>,
    load: Option<Arc<dyn LoadMonitor>>,
    power: Option<Arc<dyn PowerSource>>,
    system_power: Option<Arc<dyn SystemPower>>,
    sensors: Arc<DirectSensors>,
    controller: Option<Arc<FanControlService>>,
    keyboard: Option<Arc<KeyboardService>>,
    lighting: Option<Arc<LightingService>>,
    power_service: Option<Arc<PowerService>>,
    firmware_events: Option<Arc<dyn FirmwareEvents>>,
    hid_hotkeys: Option<Arc<HidHotkeyWatcher>>,
    boot_logo: Option<Arc<dyn BootLogoStore>>,
    /// The old lights and keyboard settings still stopping after a HID change; a later rescan waits for the same ones.
    hid_drain: Option<Task<()>>,
}

impl Default for Parts {
    fn default() -> Self {
        Parts {
            state: EngineState::Starting,
            error: None,
            device_name: None,
            bios_version: None,
            serial_number: None,
            transport: None,
            ec_hid: None,
            hid: None,
            hid_lights: Arc::new(HidLights::none()),
            lighting_worker: None,
            probed: DeviceCapabilities::none(),
            detected: DeviceCapabilities::none(),
            capabilities: DeviceCapabilities::none(),
            firmware: None,
            keyboard_at_start: None,
            lighting_at_start: None,
            load: None,
            power: None,
            system_power: None,
            sensors: Arc::new(DirectSensors::none()),
            controller: None,
            keyboard: None,
            lighting: None,
            power_service: None,
            firmware_events: None,
            hid_hotkeys: None,
            boot_logo: None,
            hid_drain: None,
        }
    }
}

/// HID interfaces that came or went since the last rescan, by lower-case path, and the timer that waits for them to
/// settle.
#[derive(Default)]
struct HidChanges {
    paths: BTreeSet<String>,
    timer: Option<Timer>,
}

/// Which path delivered a Mode key press, used to ignore a duplicate if firmware emits both.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModeKeySource {
    Wmi,
    Hid,
}

/// The engine (see the module's docs).
pub struct OpenSenseEngine {
    me: Weak<OpenSenseEngine>,
    machine: Box<dyn Machine>,
    store: SettingsStore<MachineSettings>,
    runtime_store: SettingsStore<RuntimeState>,
    settings: Mutex<MachineSettings>,
    runtime: Mutex<RuntimeState>,
    save_lock: Mutex<()>,
    save_timer: Timer,
    events: Arc<EventHub>,
    /// One session change at a time: start, rebuild, HID rescan, snapshot, shutdown.
    session: Mutex<()>,
    parts: Mutex<Parts>,
    latest: Mutex<Option<Telemetry>>,
    recent_events: Mutex<VecDeque<(String, FirmwareEvent)>>,
    recent_hid_hotkeys: Mutex<VecDeque<(String, String)>>,
    last_mode_key: Mutex<Option<(ModeKeySource, Instant)>>,
    recent_sensor_notes: Mutex<VecDeque<(String, String)>>,
    hid_changes: Mutex<HidChanges>,
    boot_logo_gate: Mutex<()>,
    disposed: AtomicBool,
}

impl OpenSenseEngine {
    /// An engine for `machine` whose settings live at `settings_path` (`paths::machine()` in the product); `state.json`
    /// goes next to them. Nothing is touched until [`OpenSenseEngine::start`].
    pub fn new(machine: Box<dyn Machine>, settings_path: impl Into<PathBuf>) -> Arc<Self> {
        let settings_path = settings_path.into();
        let store = SettingsStore::<MachineSettings>::new(&settings_path);
        let settings = store.load().upgrade();
        let runtime_store = SettingsStore::<RuntimeState>::new(paths::state_next_to(&settings_path));
        let runtime = runtime_store.load();
        Arc::new_cyclic(|me: &Weak<OpenSenseEngine>| {
            let weak = me.clone();
            OpenSenseEngine {
                me: me.clone(),
                machine,
                store,
                runtime_store,
                settings: Mutex::new(settings),
                runtime: Mutex::new(runtime),
                save_lock: Mutex::new(()),
                save_timer: Timer::new("OpenSense settings save", move || {
                    if let Some(engine) = weak.upgrade() {
                        engine.flush();
                    }
                }),
                events: EventHub::new(),
                session: Mutex::new(()),
                parts: Mutex::new(Parts::default()),
                latest: Mutex::new(None),
                recent_events: Mutex::new(VecDeque::new()),
                recent_hid_hotkeys: Mutex::new(VecDeque::new()),
                last_mode_key: Mutex::new(None),
                recent_sensor_notes: Mutex::new(VecDeque::new()),
                hid_changes: Mutex::new(HidChanges::default()),
                boot_logo_gate: Mutex::new(()),
                disposed: AtomicBool::new(false),
            }
        })
    }

    pub fn state(&self) -> EngineState {
        self.parts().state
    }

    fn parts(&self) -> MutexGuard<'_, Parts> {
        lock(&self.parts)
    }

    /// Detects the laptop and starts controlling it. Never fails; see [`OpenSenseEngine::state`]. The HID devices, the
    /// load counters and the chips' own sensors are optional: without them the firmware's readings stand in. A start
    /// that fails at any other step closes at once what it had opened.
    pub fn start(&self) {
        let _session = lock(&self.session);
        if self.disposed.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = catch_panic(|| self.start_session()) {
            log::error!("Engine failed to start: {error}");
            {
                let mut parts = self.parts();
                parts.error = Some(error.to_string());
                parts.state = EngineState::Failed;
            }
            self.close_session();
        }
    }

    fn start_session(&self) -> Result<()> {
        let device_name = self.machine.model();
        let bios_version = self.machine.bios_version();
        {
            let mut parts = self.parts();
            parts.device_name = device_name.clone();
            parts.bios_version = bios_version;
            parts.serial_number = self.machine.serial_number();
        }
        let transport = self.machine.open_firmware()?;
        self.parts().transport = Some(transport.clone());
        if !AcerDevice::new(transport).is_present()? {
            self.parts().state = EngineState::Unsupported;
            log::warn!("No Acer gaming firmware (AcerGamingFunction) on this machine");
            return Ok(());
        }
        let hid = match self.machine.open_hid() {
            Ok(hid) => hid,
            Err(error @ Error::AccessDenied(_)) => return Err(error),
            Err(error) => {
                optional_failed("HID devices", &error);
                Arc::new(UnavailableHidBus)
            }
        };
        self.parts().hid = Some(hid.clone());
        let ec_hid = EcHidDevice::open(hid, None, true).map(Arc::new);
        self.parts().ec_hid = ec_hid;
        let device = self.device();

        let probed = capabilities::probe(
            &device,
            Some(&self.machine.read_smbios()),
            device_name.as_deref(),
            Some(&self.machine.read_acpi_tables()),
        )?;
        let probed = DeviceCapabilities {
            mode_key: self.runtime().mode_key_seen,
            ..self.detect_boot_logo(probed)
        };
        let detected = self.detect_hid_lights(&probed);
        log::info!(
            "{}: capability probe\r\n{}",
            device_name.as_deref().unwrap_or("Unknown model"),
            detected.diagnostics
        );
        let capabilities = self.current().overrides.apply(&detected);
        {
            let mut parts = self.parts();
            parts.probed = probed;
            parts.detected = detected;
            parts.capabilities = capabilities.clone();
        }

        let firmware = firmware_state::read(&device, &capabilities)?;
        let hid_lights = self.parts().hid_lights.clone();
        let usb_keyboard = if hid_lights.keyboard_settings() {
            hid_lights.keyboard.as_deref()
        } else {
            None
        };
        let keyboard_at_start = keyboard::read_state(&device, &capabilities.keyboard, usb_keyboard)?;
        let load = match self.machine.open_load_monitor() {
            Ok(load) => load,
            Err(error @ Error::AccessDenied(_)) => return Err(error),
            Err(error) => {
                optional_failed("load counters", &error);
                Arc::new(UnavailableLoadMonitor)
            }
        };
        let sensors = match self.machine.open_sensors() {
            Ok(sensors) => sensors,
            Err(error @ Error::AccessDenied(_)) => return Err(error),
            Err(error) => {
                optional_failed("the chips' temperature sensors", &error);
                let failed = SensorStatus::failed(SensorProblem::NoReading, Some(error.to_string()));
                DirectSensors::new(None, None, None, failed.clone(), failed, None, cpu::default_limit())
            }
        };
        log::info!(
            "Temperature sources: CPU {:?}; GPU {:?}",
            sensors.cpu_status(),
            sensors.gpu_status()
        );
        {
            let mut parts = self.parts();
            parts.firmware = Some(firmware.clone());
            parts.keyboard_at_start = Some(keyboard_at_start);
            parts.load = Some(load);
            parts.sensors = Arc::new(sensors);
            parts.power = Some(self.machine.open_power_source());
        }

        // First start on this machine: keep whatever NitroSense (or the firmware) is set to.
        if !self.store.exists() {
            self.adopt_firmware_state(&firmware, &keyboard_at_start);
        }

        self.start_control(device)?;
        self.start_firmware_events();
        self.watch_hid();
        self.parts().state = EngineState::Ready;
        Ok(())
    }

    /// The machine is going to sleep. (Services get no window messages; the host forwards power events.)
    pub fn notify_suspend(&self) {
        let power = self.parts().power_service.clone();
        if let Some(power) = power {
            power.on_suspend();
        }
    }

    /// The machine woke from sleep.
    pub fn notify_resume(&self) {
        let (controller, keyboard, lighting, power) = {
            let parts = self.parts();
            (
                parts.controller.clone(),
                parts.keyboard.clone(),
                parts.lighting.clone(),
                parts.power_service.clone(),
            )
        };
        if let Some(controller) = controller {
            controller.on_resume();
        }
        if let Some(keyboard) = keyboard {
            Self::observe_work(&keyboard.on_resume(), "keyboard resume");
        }
        if let Some(lighting) = lighting {
            Self::observe_work(&lighting.on_resume(), "lighting resume");
        }
        if let Some(power) = power {
            Self::observe_work(&power.on_resume(), "power resume");
        }
        // Re-open any HID hotkey handle torn down across sleep (I2C-HID can reset without a PnP arrival).
        let me = self.me.clone();
        let work = Task::spawn("OpenSense HID hotkey resume", move || {
            if let Some(engine) = me.upgrade() {
                engine.sync_hid_hotkeys();
            }
            Ok(())
        });
        Self::observe_work(&work, "HID hotkey resume");
    }

    /// AC power was connected or removed.
    pub fn notify_power_source_changed(&self) {
        if let Some(controller) = self.controller() {
            controller.on_power_source_changed();
        }
    }

    fn controller(&self) -> Option<Arc<FanControlService>> {
        self.parts().controller.clone()
    }

    fn capabilities(&self) -> DeviceCapabilities {
        self.parts().capabilities.clone()
    }

    fn current(&self) -> MachineSettings {
        lock(&self.settings).clone()
    }

    fn runtime(&self) -> RuntimeState {
        lock(&self.runtime).clone()
    }

    /// The firmware through both of its interfaces (WMI, and the embedded controller's HID one where there is one),
    /// with what the model's reviewed BIOS is known to do.
    fn device(&self) -> AcerDevice {
        let parts = self.parts();
        let transport = parts.transport.clone().expect("the firmware is open");
        AcerDevice {
            ec_hid: parts.ec_hid.clone(),
            firmware_profile: AcerFirmwareProfile::for_model(
                parts.device_name.as_deref(),
                parts.bios_version.as_deref(),
                parts.ec_hid.is_some(),
            ),
            ..AcerDevice::new(transport)
        }
    }

    /// Work that goes on after the call that started it: a failure is logged rather than lost.
    fn observe_work(work: &Task<()>, what: &'static str) {
        let observed = work.clone();
        work.on_completed(move || match observed.error() {
            None | Some(Error::Cancelled) => {}
            Some(error) => log::warn!("Background work failed: {what}: {error}"),
        });
    }

    /// Changes the runtime state and saves it at once: it has to survive a crash.
    fn update_runtime(&self, change: impl FnOnce(&mut RuntimeState)) {
        let mut runtime = lock(&self.runtime);
        change(&mut runtime);
        if let Err(error) = self.runtime_store.save(&runtime) {
            log::error!(
                "Could not save settings to {}: {error}",
                self.runtime_store.path().display()
            );
        }
    }

    fn snapshot(&self) -> EngineSnapshot {
        let parts = self.parts();
        EngineSnapshot {
            engine_version: version(),
            state: parts.state,
            error: parts.error.clone(),
            device_name: parts.device_name.clone(),
            bios_version: parts.bios_version.clone(),
            serial_number: parts.serial_number.clone(),
            cpu_name: parts.load.as_ref().and_then(|l| l.cpu_name()),
            gpu_name: parts.load.as_ref().and_then(|l| l.gpu_name()),
            detected: parts.detected.clone(),
            capabilities: parts.capabilities.clone(),
            firmware: parts.firmware.clone(),
            keyboard: parts.keyboard_at_start,
            lighting: parts.lighting_at_start.clone(),
            settings: self.current(),
            temperature_sources: TemperatureSources {
                cpu: parts.sensors.cpu_status(),
                gpu: parts.sensors.gpu_status(),
            },
            latest: lock(&self.latest).clone(),
            ..EngineSnapshot::default()
        }
    }

    fn start_control(&self, device: AcerDevice) -> Result<()> {
        if self.runtime().gpu_overclock_applied {
            self.switch_off_gpu_overclock_after_crash();
        }
        let settings = self.current();
        let (caps, load, power, sensors) = {
            let parts = self.parts();
            (
                parts.capabilities.clone(),
                parts.load.clone().unwrap_or_else(|| Arc::new(UnavailableLoadMonitor)),
                #[cfg(windows)]
                parts.power.clone().unwrap_or_else(|| Arc::new(SystemPowerSource)),
                #[cfg(target_os = "linux")]
                parts
                    .power
                    .clone()
                    .unwrap_or_else(|| Arc::new(crate::linux::system::LinuxPowerSource::new())),
                parts.sensors.clone(),
            )
        };
        let controller = FanControlService::new(
            device,
            caps,
            load,
            power,
            settings.profile.clone(),
            FanControlOptions {
                direct: Some(sensors),
                known_gpu_clocks: self.known_gpu_clocks(),
                battery_boost_seen: self.runtime().battery_boost_seen,
                ..FanControlOptions::default()
            },
        );
        controller.set_handlers(self.control_handlers(true));
        self.parts().controller = Some(controller.clone());
        controller.start()?;

        let dispatcher: Arc<dyn DeviceDispatcher> = controller;
        self.start_keyboard(dispatcher.clone(), settings.keyboard.clone());
        self.start_lighting(dispatcher, settings.lighting.clone())?;
        self.start_power(&settings);
        Ok(())
    }

    /// What the control loop tells the engine. `all`: false leaves out what is detached before the loop stops (its
    /// telemetry, notices and the driver's clock limits).
    fn control_handlers(&self, all: bool) -> FanControlHandlers {
        let engine = {
            let me = self.me.clone();
            move || me.upgrade()
        };
        let overclock = {
            let engine = engine.clone();
            Arc::new(move |applied: bool| {
                if let Some(e) = engine() {
                    e.on_gpu_overclock_applied(applied);
                }
            })
        };
        let boost_seen = {
            let engine = engine.clone();
            Arc::new(move |()| {
                if let Some(e) = engine() {
                    e.on_battery_boost_seen();
                }
            })
        };
        let mut handlers = FanControlHandlers {
            gpu_overclock_applied: Some(overclock),
            battery_boost_seen: Some(boost_seen),
            ..FanControlHandlers::default()
        };
        if all {
            let telemetry = engine.clone();
            handlers.telemetry = Some(Arc::new(move |t: &Telemetry| {
                if let Some(e) = telemetry() {
                    e.on_telemetry(t);
                }
            }));
            let notice = engine.clone();
            handlers.notice = Some(Arc::new(move |n: ControlNotice| {
                if let Some(e) = notice() {
                    e.on_notice(n);
                }
            }));
            handlers.gpu_clock_limits = Some(Arc::new(move |limits| {
                if let Some(e) = engine() {
                    e.on_gpu_clock_limits(limits);
                }
            }));
        }
        handlers
    }

    fn stop_control(&self) -> Result<()> {
        if let Err(error) = self.stop_power() {
            stop_failed(&error);
        }
        // The lights and the keyboard finish their work while the control thread they use still runs.
        let lighting = self.stop_lighting();
        let keyboard = self.stop_keyboard();
        if !drain_hid_services(lighting, keyboard).wait_done(STOP_WAIT) {
            stop_failed(&Error::Timeout(
                "The lights and the keyboard settings did not stop in time.".to_owned(),
            ));
        }
        let Some(controller) = self.parts().controller.take() else {
            return Ok(());
        };
        controller.set_handlers(self.control_handlers(false));
        // Hands the fans back to the firmware if configured, and resets the GPU's clocks.
        let stopped = controller.dispose();
        // After: resetting the clocks clears the overclock in state.json.
        controller.set_handlers(FanControlHandlers::default());
        stopped
    }

    fn on_telemetry(&self, telemetry: &Telemetry) {
        let power = self.parts().power_service.clone();
        let latest = Telemetry {
            battery: power.and_then(|p| p.telemetry()),
            ..telemetry.clone()
        };
        *lock(&self.latest) = Some(latest.clone());
        self.note_sensor_glitch();
        self.events.raise(&ServiceEvent::TelemetryUpdated(latest));
    }

    fn on_notice(&self, notice: ControlNotice) {
        let mode = notice.operating_mode.map_or("(null)".to_owned(), |m| m.to_string());
        if matches!(
            notice.kind,
            NoticeKind::OperatingModeChangedByPower | NoticeKind::CalibrationFinished
        ) {
            let power = notice.power_limit.map_or("(null)".to_owned(), |p| p.to_string());
            log::info!("Notice {} {mode} {power}", notice.kind);
        } else {
            log::warn!(
                "Notice {} {mode} {}",
                notice.kind,
                notice.detail.as_deref().unwrap_or("(null)")
            );
        }
        self.events.raise(&ServiceEvent::NoticeRaised(notice));
    }

    fn notice_handler(&self) -> keyboard::NoticeHandler {
        let me = self.me.clone();
        Arc::new(move |notice| {
            if let Some(engine) = me.upgrade() {
                engine.on_notice(notice);
            }
        })
    }

    fn adopt_firmware_state(&self, firmware: &FirmwareState, keyboard: &KeyboardState) {
        self.update_settings(|s| {
            s.profile = firmware.to_profile(&s.profile);
            s.keyboard.backlight_auto_off = keyboard.backlight_auto_off;
            s.keyboard.windows_key = keyboard.windows_key;
            s.keyboard.lcd_overdrive = keyboard.lcd_overdrive;
            s.keyboard.fn_lock = keyboard.fn_lock;
        });
        self.flush();
    }

    fn update_settings(&self, change: impl FnOnce(&mut MachineSettings)) {
        let updated = {
            let mut settings = lock(&self.settings);
            let mut updated = settings.clone();
            change(&mut updated);
            if updated == *settings {
                return;
            }
            *settings = updated.clone();
            self.save_timer.change(Some(SAVE_DELAY));
            updated
        };
        self.events.raise(&ServiceEvent::SettingsChanged(Box::new(updated)));
    }

    fn flush(&self) {
        let _save = lock(&self.save_lock);
        let snapshot = self.current();
        if let Err(error) = self.store.save(&snapshot) {
            log::error!("Could not save settings to {}: {error}", self.store.path().display());
        }
    }

    /// Stops controlling the laptop: hands the fans back to the firmware (if configured), resets the GPU's clocks, closes
    /// every device and saves the settings. Idempotent; also done on drop.
    pub fn shutdown(&self) {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _session = lock(&self.session);
        self.close_session();
        self.save_timer.dispose();
        self.flush();
    }

    /// Stops what [`OpenSenseEngine::start`] began and closes what it opened, last first. Each step runs whatever the
    /// one before did, and leaves nothing to close twice, so a failed start can run it at once and
    /// [`OpenSenseEngine::shutdown`] again later.
    fn close_session(&self) {
        self.stop_firmware_events();
        if let Err(error) = self.stop_control() {
            stop_failed(&error);
        }
        if let Err(error) = self.stop_hid() {
            stop_failed(&error);
        }
        let (sensors, load, ec_hid, transport) = {
            let mut parts = self.parts();
            (
                std::mem::replace(&mut parts.sensors, Arc::new(DirectSensors::none())),
                parts.load.take(),
                parts.ec_hid.take(),
                parts.transport.take(),
            )
        };
        drop(sensors);
        drop(load);
        if let Some(ec_hid) = ec_hid {
            ec_hid.close();
        }
        drop(transport);
    }
}

impl Drop for OpenSenseEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn optional_failed(what: &str, error: &Error) {
    log::warn!("Could not open {what}; going on without it: {error}");
}

fn stop_failed(error: &Error) {
    log::warn!("A step of stopping failed; the others went on: {error}");
}

/// Done when both have stopped, even if one rejected a queued request while stopping (that is logged).
fn drain_hid_services(lighting_stopped: Task<()>, keyboard_stopped: Task<()>) -> Task<()> {
    let all = Task::when_all(vec![lighting_stopped, keyboard_stopped]);
    let (drained, completer) = Task::new();
    let observed = all.clone();
    all.on_completed(move || {
        if let Some(error) = observed.error().filter(|e| !matches!(e, Error::Cancelled)) {
            stop_failed(&error);
        }
        completer.complete(Ok(()));
    });
    drained
}

fn service_error(error: Error) -> ServiceError {
    ServiceError::Failed(error.to_string())
}

/// As .NET writes a bool.
fn cs_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Now on the local clock, as the diagnostics show times.
fn local_time() -> String {
    jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string()
}

impl OpenSenseService for OpenSenseEngine {
    fn get_snapshot(&self) -> ServiceResult<EngineSnapshot> {
        let _session = lock(&self.session);
        Ok(self.snapshot())
    }

    fn set_profile(&self, profile: &ControlProfile) -> ServiceResult<()> {
        self.update_settings(|s| s.profile = profile.clone());
        if let Some(controller) = self.controller() {
            controller.update(profile.clone());
        }
        Ok(())
    }

    fn set_keyboard(&self, keyboard: &KeyboardSettings) -> ServiceResult<()> {
        self.update_settings(|s| s.keyboard = keyboard.clone());
        let service = self.parts().keyboard.clone();
        match service {
            Some(service) => service.apply(keyboard.clone()).join().map_err(service_error),
            None => Ok(()),
        }
    }

    fn set_lighting(&self, lighting: &LightingConfig) -> ServiceResult<()> {
        self.set_lighting_config(lighting)
    }

    fn set_overrides(&self, overrides: &CapabilityOverrides) -> ServiceResult<()> {
        self.update_settings(|s| s.overrides = *overrides);
        let rebuilt = {
            let _session = lock(&self.session);
            if self.disposed.load(Ordering::SeqCst) {
                return Ok(());
            }
            {
                let parts = self.parts();
                if parts.state != EngineState::Ready || parts.transport.is_none() {
                    return Ok(());
                }
            }
            // Restarting the loop hands the fans back to Auto briefly (if configured), then re-applies the profile.
            self.stop_control().map_err(service_error)?;
            let active = self.current().overrides;
            {
                let mut parts = self.parts();
                parts.capabilities = active.apply(&parts.detected);
            }
            if let Err(error) = self.start_control(self.device()) {
                let _ = self.stop_control();
                return Err(service_error(error));
            }
            self.snapshot()
        };
        log::info!("Rebuilt the session with new capability overrides");
        self.events.raise(&ServiceEvent::Rebuilt(Box::new(rebuilt)));
        Ok(())
    }

    fn set_gpu_mode(&self, mode: GpuMode) -> ServiceResult<bool> {
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.gpu_mode_switch) else {
            return Ok(false);
        };
        // A value the BIOS didn't list is not sent.
        if mode == GpuMode::Automatic && !caps.gpu_mode_automatic {
            return Ok(false);
        }
        let dispatcher: &dyn DeviceDispatcher = controller.as_ref();
        let ok = dispatcher
            .invoke(move |d| d.set_gpu_mode(mode))
            .wait()
            .map_err(service_error)?;
        if ok && let Some(firmware) = self.parts().firmware.as_mut() {
            firmware.gpu_mode = Some(mode);
        }
        log::info!("GPU mode {mode} requested, accepted: {}", cs_bool(ok));
        Ok(ok)
    }

    fn start_dust_defender(&self) -> ServiceResult<DustDefenderStart> {
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.dust_defender) else {
            return Ok(DustDefenderStart::Failed);
        };
        let result = controller.start_dust_defender().wait().map_err(service_error)?;
        log::info!("Dust Defender requested: {result}");
        Ok(result)
    }

    fn set_power(&self, power: &PowerSettings) -> ServiceResult<()> {
        self.set_power_settings(*power)
    }

    fn start_battery_calibration(&self) -> ServiceResult<CalibrationResult> {
        let power = self.parts().power_service.clone();
        match power {
            Some(power) => power.start_calibration().wait().map_err(service_error),
            None => Ok(CalibrationResult::Unsupported),
        }
    }

    fn stop_battery_calibration(&self) -> ServiceResult<()> {
        let power = self.parts().power_service.clone();
        match power {
            Some(power) => power.stop_calibration().join().map_err(service_error),
            None => Ok(()),
        }
    }

    fn read_battery_health(&self) -> ServiceResult<Option<BatteryHealth>> {
        Ok(self.machine.read_battery_health())
    }

    fn set_boot_animation(&self, enabled: bool) -> ServiceResult<bool> {
        self.set_boot_animation_core(enabled).map_err(service_error)
    }

    fn get_boot_logo(&self) -> ServiceResult<BootLogoState> {
        Ok(self.get_boot_logo_core())
    }

    fn set_boot_logo(&self, image: &[u8]) -> ServiceResult<BootLogoResult> {
        self.set_boot_logo_core(image).map_err(service_error)
    }

    fn restore_boot_logo(&self) -> ServiceResult<bool> {
        Ok(self.restore_boot_logo_core())
    }

    fn read_keyboard(&self) -> ServiceResult<Option<KeyboardState>> {
        let service = self.parts().keyboard.clone();
        match service {
            Some(service) => service.read_state().wait().map(Some).map_err(service_error),
            None => Ok(None),
        }
    }

    fn read_lighting(&self) -> ServiceResult<Option<BTreeMap<String, LightingSettings>>> {
        let service = self.parts().lighting.clone();
        match service {
            Some(service) => service.read().wait().map(Some).map_err(service_error),
            None => Ok(None),
        }
    }

    fn set_bios_access(&self, access: &BiosAccess) -> ServiceResult<()> {
        self.set_bios_access_core(access);
        Ok(())
    }

    fn read_bios_settings(&self) -> ServiceResult<Vec<BiosSetting>> {
        self.read_bios_settings_core().map_err(service_error)
    }

    fn set_bios_setting(&self, name: &str, value: &str, password: &str) -> ServiceResult<BiosChangeResult> {
        self.set_bios_setting_core(name, value, password).map_err(service_error)
    }

    fn load_bios_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.load_bios_defaults_core(password, false).map_err(service_error)
    }

    fn load_bios_user_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.load_bios_defaults_core(password, true).map_err(service_error)
    }

    fn get_diagnostics(&self) -> ServiceResult<String> {
        Ok(self.diagnostics())
    }

    fn subscribe(&self, handler: EventHandler) -> Subscription {
        self.events.subscribe(handler)
    }
}
