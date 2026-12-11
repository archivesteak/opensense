//! The app's link to the engine (C#'s `DeviceSession`): the OpenSense service over its pipe when OpenSense is installed,
//! or an engine hosted in this process for a portable copy. It lives on the UI thread; every call to the engine runs on
//! a worker thread, and what comes back (answers, the engine's events, the connection dropping) is posted to the UI
//! thread as a [`SessionEvent`] for the app to hand to [`Session::handle`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use opensense_contract::bios::{BiosAccess, BiosChangeResult, BiosSetting};
use opensense_contract::boot::{BootLogoResult, BootLogoState};
use opensense_contract::control::{
    CalibrationResult, ControlNotice, ControlProfile, KeyboardSettings, KeyboardState, PowerSettings, Telemetry,
};
use opensense_contract::hardware::{
    BatteryHealth, CapabilityOverrides, DeviceCapabilities, DustDefenderStart, FirmwareState, GpuMode,
};
use opensense_contract::ipc::pipe::{self, OpenSenseConnection};
use opensense_contract::ipc::{
    self, EngineSnapshot, EngineState, OpenSenseService, ServiceError, ServiceEvent, Subscription, TemperatureSources,
};
use opensense_contract::lighting::{LightingConfig, LightingSettings};
use opensense_contract::settings::{MachineSettings, disk_json, paths};
use opensense_core::engine::{OpenSenseEngine, WindowsMachine};

use crate::localization as l10n;
use crate::ui_thread::{self, SystemEvent};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const STARTUP_WAIT: Duration = Duration::from_secs(30);

/// Settings echoes shortly after a local change are ours; remote ones are reconciled after this.
const LOCAL_CHANGE_SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Starting,
    Ready,
    /// Portable copy (no service) without administrator rights: the user declined the UAC prompt.
    NeedsElevation,
    /// The OpenSense service is installed but not running.
    ServiceUnavailable,
    /// No Acer gaming firmware on this machine.
    Unsupported,
    Failed,
}

/// Why the snapshot was replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionChange {
    /// Capability overrides changed and the service rebuilt the session.
    Rebuilt,
    /// The service restarted and the app reconnected.
    Reconnected,
    /// Another client (another Windows user's OpenSense) changed the settings.
    SettingsChanged,
}

/// What the session tells the app after handling an event.
#[derive(Debug)]
pub enum SessionNews {
    Telemetry,
    Notice(ControlNotice),
    Changed(SessionChange),
    /// The connection to the service dropped (false) or came back (true).
    ConnectionChanged(bool),
}

/// Something that happened off the UI thread, for [`Session::handle`].
pub enum SessionEvent {
    Started(Box<Started>),
    Service {
        generation: u64,
        event: Box<ServiceEvent>,
    },
    Disconnected {
        generation: u64,
    },
    Reconnected {
        connection: Arc<OpenSenseConnection>,
        snapshot: Box<EngineSnapshot>,
    },
    Reconcile {
        generation: u64,
    },
    Reconciled {
        settings: Box<MachineSettings>,
    },
}

/// How [`Session::initialize`] ended.
pub struct Started {
    state: SessionState,
    error: Option<String>,
    link: Option<Link>,
    snapshot: Option<EngineSnapshot>,
}

enum Link {
    Pipe(Arc<OpenSenseConnection>),
    Engine(Arc<OpenSenseEngine>),
}

/// Posts session events to the UI thread (the app routes them back to [`Session::handle`]).
pub type Poster = Arc<dyn Fn(SessionEvent) + Send + Sync>;

type Job = Box<dyn FnOnce() + Send>;

pub struct Session {
    pub state: SessionState,
    pub error: Option<String>,
    /// No service: this process owns the firmware (portable copy).
    pub is_portable: bool,
    pub latest: Option<Telemetry>,
    post: Poster,
    service: Option<Arc<dyn OpenSenseService>>,
    connection: Option<Arc<OpenSenseConnection>>,
    engine: Option<Arc<OpenSenseEngine>>,
    subscription: Option<Subscription>,
    /// Counts connections, so events from one that is gone are ignored.
    generation: u64,
    snapshot: EngineSnapshot,
    last_local_change: Option<Instant>,
    reconcile_generation: u64,
    /// Changes go out in order, one after the other.
    sends: Sender<Job>,
    stopping: Arc<AtomicBool>,
    system_events_hooked: bool,
}

impl Session {
    pub fn new(post: Poster) -> Self {
        let (sends, jobs) = channel::<Job>();
        std::thread::Builder::new()
            .name("OpenSense session".into())
            .spawn(move || {
                for job in jobs {
                    job();
                }
            })
            .expect("a thread for the session");
        Session {
            state: SessionState::Starting,
            error: None,
            is_portable: false,
            latest: None,
            post,
            service: None,
            connection: None,
            engine: None,
            subscription: None,
            generation: 0,
            snapshot: EngineSnapshot::default(),
            last_local_change: None,
            reconcile_generation: 0,
            sends,
            stopping: Arc::new(AtomicBool::new(false)),
            system_events_hooked: false,
        }
    }

    // ----- What the snapshot says -----

    pub fn device_name(&self) -> Option<&str> {
        self.snapshot.device_name.as_deref()
    }

    pub fn bios_version(&self) -> Option<&str> {
        self.snapshot.bios_version.as_deref()
    }

    pub fn serial_number(&self) -> Option<&str> {
        self.snapshot.serial_number.as_deref()
    }

    pub fn cpu_name(&self) -> Option<&str> {
        self.snapshot.cpu_name.as_deref()
    }

    pub fn gpu_name(&self) -> Option<&str> {
        self.snapshot.gpu_name.as_deref()
    }

    /// What detection found, before user overrides.
    pub fn detected(&self) -> &DeviceCapabilities {
        &self.snapshot.detected
    }

    /// What is in use (detection + overrides).
    pub fn capabilities(&self) -> &DeviceCapabilities {
        &self.snapshot.capabilities
    }

    /// The firmware's state when the engine started (the GPU mode follows later switches).
    pub fn firmware(&self) -> Option<&FirmwareState> {
        self.snapshot.firmware.as_ref()
    }

    /// The keyboard's state when the engine started.
    pub fn initial_keyboard(&self) -> Option<&KeyboardState> {
        self.snapshot.keyboard.as_ref()
    }

    /// What the lights showed when the engine started, by light.
    pub fn initial_lighting(&self) -> Option<&std::collections::BTreeMap<String, LightingSettings>> {
        self.snapshot.lighting.as_ref()
    }

    pub fn temperature_sources(&self) -> &TemperatureSources {
        &self.snapshot.temperature_sources
    }

    /// The machine settings, including changes this app just made.
    pub fn settings(&self) -> &MachineSettings {
        &self.snapshot.settings
    }

    /// Connected to the OpenSense service.
    pub fn uses_service(&self) -> bool {
        self.connection.is_some()
    }

    #[cfg(test)]
    pub(crate) fn set_snapshot_for_test(&mut self, snapshot: EngineSnapshot) {
        self.snapshot = snapshot;
    }

    // ----- Starting -----

    /// Connects to the service (waiting for it while it starts) or, in a portable copy, hosts the engine. Ends with
    /// [`SessionEvent::Started`].
    pub fn initialize(&mut self) {
        self.state = SessionState::Starting;
        self.error = None;
        let post = self.post.clone();
        let stopping = self.stopping.clone();
        std::thread::spawn(move || {
            let started = start(&stopping);
            post(SessionEvent::Started(Box::new(started)));
        });
    }

    fn adopt(&mut self, link: Link) {
        self.generation += 1;
        let service: Arc<dyn OpenSenseService> = match &link {
            Link::Pipe(connection) => connection.service(),
            Link::Engine(engine) => engine.clone(),
        };
        let post = self.post.clone();
        let generation = self.generation;
        self.subscription = Some(service.subscribe(Arc::new(move |event: &ServiceEvent| {
            post(SessionEvent::Service {
                generation,
                event: Box::new(event.clone()),
            });
        })));
        self.service = Some(service);
        match link {
            Link::Pipe(connection) => {
                self.watch(connection.clone(), generation);
                self.connection = Some(connection);
            }
            Link::Engine(engine) => {
                self.engine = Some(engine);
                self.is_portable = true;
                self.hook_system_events();
            }
        }
    }

    /// When the service stops (update, crash, restart), keep trying to reconnect.
    fn watch(&self, connection: Arc<OpenSenseConnection>, generation: u64) {
        let post = self.post.clone();
        std::thread::spawn(move || {
            connection.wait_closed();
            post(SessionEvent::Disconnected { generation });
        });
    }

    /// A portable copy's engine gets the power broadcasts the service would get from Windows.
    fn hook_system_events(&mut self) {
        if self.system_events_hooked {
            return;
        }
        self.system_events_hooked = true;
        let engine = self.engine.clone();
        ui_thread::on_system_event(move |event| {
            let Some(engine) = &engine else { return };
            match event {
                SystemEvent::Suspend => engine.notify_suspend(),
                SystemEvent::Resume => engine.notify_resume(),
                SystemEvent::PowerSourceChanged => engine.notify_power_source_changed(),
                // Windows ends this process next: stop the engine as quitting does, so the GPU's offsets are reset and
                // the next start doesn't take this for a crash while overclocked.
                SystemEvent::SessionEnded => engine.shutdown(),
            }
        });
    }

    /// Hands an event from another thread to the session; what the app should do about it comes back.
    pub fn handle(&mut self, event: SessionEvent) -> Vec<SessionNews> {
        match event {
            SessionEvent::Started(started) => {
                let Started {
                    state,
                    error,
                    link,
                    snapshot,
                } = *started;
                if let Some(link) = link {
                    self.adopt(link);
                }
                self.state = state;
                self.error = error;
                if let Some(snapshot) = snapshot {
                    self.latest = snapshot.latest.clone();
                    self.snapshot = snapshot;
                }
                Vec::new()
            }
            SessionEvent::Service { generation, event } if generation == self.generation => self.on_service(*event),
            SessionEvent::Service { .. } => Vec::new(),
            SessionEvent::Disconnected { generation } if generation == self.generation => {
                if self.stopping.load(Ordering::SeqCst) {
                    return Vec::new();
                }
                log::warn!("Lost the connection to the OpenSense service");
                self.service = None;
                self.subscription = None;
                self.connection = None;
                self.reconnect();
                vec![SessionNews::ConnectionChanged(false)]
            }
            SessionEvent::Disconnected { .. } => Vec::new(),
            SessionEvent::Reconnected { connection, snapshot } => {
                if self.stopping.load(Ordering::SeqCst) {
                    connection.close();
                    return Vec::new();
                }
                if let Err(message) = check_protocol(&snapshot) {
                    // Another version of the service came back: say so, and keep trying (an update may follow).
                    log::warn!("{message}");
                    connection.close();
                    self.reconnect();
                    return Vec::new();
                }
                log::info!("Reconnected to the OpenSense service");
                self.adopt(Link::Pipe(connection));
                self.latest = snapshot.latest.clone();
                self.snapshot = *snapshot;
                vec![
                    SessionNews::ConnectionChanged(true),
                    SessionNews::Changed(SessionChange::Reconnected),
                ]
            }
            SessionEvent::Reconcile { generation } if generation == self.reconcile_generation => {
                if self.recently_changed() {
                    return Vec::new();
                }
                let post = self.post.clone();
                self.spawn_call(move |service| {
                    if let Ok(snapshot) = service.get_snapshot() {
                        post(SessionEvent::Reconciled {
                            settings: Box::new(snapshot.settings),
                        });
                    }
                });
                Vec::new()
            }
            SessionEvent::Reconcile { .. } => Vec::new(),
            SessionEvent::Reconciled { settings } => {
                if self.recently_changed() || same_settings(&settings, &self.snapshot.settings) {
                    return Vec::new();
                }
                self.snapshot.settings = *settings;
                vec![SessionNews::Changed(SessionChange::SettingsChanged)]
            }
        }
    }

    fn on_service(&mut self, event: ServiceEvent) -> Vec<SessionNews> {
        match event {
            ServiceEvent::TelemetryUpdated(telemetry) => {
                self.latest = Some(telemetry);
                vec![SessionNews::Telemetry]
            }
            ServiceEvent::NoticeRaised(notice) => vec![SessionNews::Notice(notice)],
            ServiceEvent::Rebuilt(snapshot) => {
                if let Err(message) = check_protocol(&snapshot) {
                    log::error!("{message}");
                    return Vec::new();
                }
                self.latest = snapshot.latest.clone();
                self.snapshot = *snapshot;
                vec![SessionNews::Changed(SessionChange::Rebuilt)]
            }
            ServiceEvent::SettingsChanged(settings) => {
                if self.recently_changed() {
                    // Most likely the echo of our own change; check again once the user's edits settle.
                    self.reconcile_generation += 1;
                    let generation = self.reconcile_generation;
                    let post = self.post.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(LOCAL_CHANGE_SETTLE);
                        post(SessionEvent::Reconcile { generation });
                    });
                    return Vec::new();
                }
                if same_settings(&settings, &self.snapshot.settings) {
                    return Vec::new();
                }
                self.snapshot.settings = *settings;
                vec![SessionNews::Changed(SessionChange::SettingsChanged)]
            }
        }
    }

    fn recently_changed(&self) -> bool {
        self.last_local_change
            .is_some_and(|at| at.elapsed() < LOCAL_CHANGE_SETTLE)
    }

    fn reconnect(&self) {
        let post = self.post.clone();
        let stopping = self.stopping.clone();
        std::thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                std::thread::sleep(RETRY_DELAY);
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                match pipe::connect(CONNECT_TIMEOUT) {
                    Ok(Some(connection)) => {
                        let connection = Arc::new(connection);
                        match wait_until_started(&*connection.service(), &stopping) {
                            Ok(snapshot) => {
                                post(SessionEvent::Reconnected {
                                    connection,
                                    snapshot: Box::new(snapshot),
                                });
                                return;
                            }
                            Err(error) => log::warn!("OpenSense service connection error: {error}"),
                        }
                    }
                    Ok(None) => {}
                    Err(error) => log::warn!("OpenSense service connection error: {error}"),
                }
            }
        });
    }

    // ----- Calls -----

    /// Runs `call` on a thread of its own with the service; nothing happens without one.
    fn spawn_call(&self, call: impl FnOnce(&dyn OpenSenseService) + Send + 'static) {
        if let Some(service) = self.service.clone() {
            std::thread::spawn(move || call(&*service));
        }
    }

    /// Asks the engine on a worker thread and hands the answer (or `fallback` when it can't be reached) to `done` on the
    /// UI thread.
    pub fn call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn OpenSenseService) -> Result<T, ServiceError> + Send + 'static,
        fallback: T,
        done: impl FnOnce(T) + Send + 'static,
    ) {
        let Some(service) = self.service.clone() else {
            ui_thread::post(move || done(fallback));
            return;
        };
        std::thread::spawn(move || {
            let result = match call(&*service) {
                Ok(value) => value,
                Err(error) => {
                    log::warn!("Call to the OpenSense service failed: {error}");
                    fallback
                }
            };
            ui_thread::post(move || done(result));
        });
    }

    /// Like [`Self::call`], for a call that changes something.
    fn write<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn OpenSenseService) -> Result<T, ServiceError> + Send + 'static,
        fallback: T,
        done: impl FnOnce(T) + Send + 'static,
    ) {
        if read_only() {
            ui_thread::post(move || done(fallback));
            return;
        }
        self.call(call, fallback, done);
    }

    /// Keeps the change in the settings at once (the view shows it) and sends it, in order with the others.
    fn change(
        &mut self,
        change: impl FnOnce(&mut MachineSettings),
        send: impl FnOnce(&dyn OpenSenseService) -> Result<(), ServiceError> + Send + 'static,
    ) {
        change(&mut self.snapshot.settings);
        self.last_local_change = Some(Instant::now());
        if read_only() {
            return;
        }
        let Some(service) = self.service.clone() else { return };
        let _ = self.sends.send(Box::new(move || {
            if let Err(error) = send(&*service) {
                // Reconnecting; the view keeps the change and it is re-sent with the next one.
                log::warn!("Call to the OpenSense service failed: {error}");
            }
        }));
    }

    pub fn set_profile(&mut self, profile: ControlProfile) {
        let sent = profile.clone();
        self.change(move |s| s.profile = profile, move |service| service.set_profile(&sent));
    }

    pub fn set_keyboard(&mut self, keyboard: KeyboardSettings) {
        let sent = keyboard.clone();
        self.change(
            move |s| s.keyboard = keyboard,
            move |service| service.set_keyboard(&sent),
        );
    }

    pub fn set_lighting(&mut self, lighting: LightingConfig) {
        let sent = lighting.clone();
        self.change(
            move |s| s.lighting = lighting,
            move |service| service.set_lighting(&sent),
        );
    }

    pub fn set_power(&mut self, power: PowerSettings) {
        let sent = power;
        self.change(move |s| s.power = power, move |service| service.set_power(&sent));
    }

    /// Rebuilds the session with new overrides; [`SessionChange::Rebuilt`] follows.
    pub fn set_overrides(&mut self, overrides: CapabilityOverrides) {
        let sent = overrides;
        self.change(
            move |s| s.overrides = overrides,
            move |service| service.set_overrides(&sent),
        );
    }

    /// Lets the engine change BIOS settings (the dangerous ones too, or not); it enforces this, whoever asks.
    pub fn set_bios_access(&mut self, access: BiosAccess) {
        let kept = BiosAccess {
            dangerous: access.enabled && access.dangerous,
            ..access
        };
        self.change(move |s| s.bios = kept, move |service| service.set_bios_access(&access));
    }

    pub fn start_battery_calibration(&self, done: impl FnOnce(CalibrationResult) + Send + 'static) {
        self.write(|s| s.start_battery_calibration(), CalibrationResult::Rejected, done);
    }

    pub fn stop_battery_calibration(&self) {
        self.write(|s| s.stop_battery_calibration(), (), |()| {});
    }

    /// How worn the battery is; `None` without one, or when the engine can't be reached.
    pub fn read_battery_health(&self, done: impl FnOnce(Option<BatteryHealth>) + Send + 'static) {
        self.call(|s| s.read_battery_health(), None, done);
    }

    /// Switches the GPU mode; `done` gets false if the firmware refused. The snapshot follows a switch that worked.
    pub fn set_gpu_mode(&self, mode: GpuMode, done: impl FnOnce(bool) + Send + 'static) {
        self.write(move |s| s.set_gpu_mode(mode), false, done);
    }

    /// Records a GPU mode switch the firmware took (from `set_gpu_mode`'s answer).
    pub fn gpu_mode_switched(&mut self, mode: GpuMode) {
        if let Some(firmware) = &mut self.snapshot.firmware {
            firmware.gpu_mode = Some(mode);
        }
    }

    pub fn set_boot_animation(&self, enabled: bool, done: impl FnOnce(bool) + Send + 'static) {
        self.write(move |s| s.set_boot_animation(enabled), false, done);
    }

    /// Records a boot animation switch the firmware took.
    pub fn boot_animation_switched(&mut self, enabled: bool) {
        if let Some(firmware) = &mut self.snapshot.firmware {
            firmware.boot_animation = Some(enabled);
        }
    }

    pub fn get_boot_logo(&self, done: impl FnOnce(BootLogoState) + Send + 'static) {
        self.call(|s| s.get_boot_logo(), BootLogoState::default(), done);
    }

    pub fn set_boot_logo(&self, image: Vec<u8>, done: impl FnOnce(BootLogoResult) + Send + 'static) {
        self.write(move |s| s.set_boot_logo(&image), BootLogoResult::WriteFailed, done);
    }

    pub fn restore_boot_logo(&self, done: impl FnOnce(bool) + Send + 'static) {
        self.write(|s| s.restore_boot_logo(), false, done);
    }

    pub fn start_dust_defender(&self, done: impl FnOnce(DustDefenderStart) + Send + 'static) {
        self.write(|s| s.start_dust_defender(), DustDefenderStart::Failed, done);
    }

    /// The BIOS settings with their values now; none when the BIOS lists none or the engine can't be reached.
    pub fn read_bios_settings(&self, done: impl FnOnce(Vec<BiosSetting>) + Send + 'static) {
        self.call(|s| s.read_bios_settings(), Vec::new(), done);
    }

    /// Sets a BIOS setting; `password` is the BIOS supervisor password (empty where none is set).
    pub fn set_bios_setting(
        &self,
        name: String,
        value: String,
        password: String,
        done: impl FnOnce(BiosChangeResult) + Send + 'static,
    ) {
        self.write(
            move |s| s.set_bios_setting(&name, &value, &password),
            BiosChangeResult::Failed,
            done,
        );
    }

    pub fn load_bios_defaults(&self, password: String, done: impl FnOnce(BiosChangeResult) + Send + 'static) {
        self.write(move |s| s.load_bios_defaults(&password), BiosChangeResult::Failed, done);
    }

    pub fn load_bios_user_defaults(&self, password: String, done: impl FnOnce(BiosChangeResult) + Send + 'static) {
        self.write(
            move |s| s.load_bios_user_defaults(&password),
            BiosChangeResult::Failed,
            done,
        );
    }

    /// The engine's diagnostics (probe answers, recent firmware events); what detection found if it can't be asked.
    pub fn get_diagnostics(&self, done: impl FnOnce(String) + Send + 'static) {
        let fallback = self.snapshot.detected.diagnostics.clone();
        self.call(|s| s.get_diagnostics(), fallback, done);
    }

    /// Closes the connection (the service keeps control) or stops the hosted engine (it hands the fans back).
    pub fn shutdown(&mut self) {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        self.subscription = None;
        self.service = None;
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
        if let Some(engine) = self.engine.take() {
            engine.shutdown();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn check_protocol(snapshot: &EngineSnapshot) -> Result<(), String> {
    if snapshot.protocol_version == ipc::PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(l10n::format("Session_VersionMismatch", &[&snapshot.engine_version]))
    }
}

/// Records holding dictionaries compare as JSON, as the C# app compared them.
fn same_settings(a: &MachineSettings, b: &MachineSettings) -> bool {
    a == b || disk_json::to_string(a).ok() == disk_json::to_string(b).ok()
}

/// C#'s `InitializeAsync`, off the UI thread.
fn start(stopping: &AtomicBool) -> Started {
    let failed = |error: String| {
        log::error!("Could not start the device session: {error}");
        Started {
            state: SessionState::Failed,
            error: Some(error),
            link: None,
            snapshot: None,
        }
    };
    let link = if ipc::is_service_installed() {
        match connect_while_service_starts(stopping) {
            Ok(Some(connection)) => Link::Pipe(Arc::new(connection)),
            Ok(None) => {
                return Started {
                    state: SessionState::ServiceUnavailable,
                    error: None,
                    link: None,
                    snapshot: None,
                };
            }
            Err(error) => return failed(error),
        }
    } else if crate::platform::is_elevated() {
        // Portable copy: no service, so this (elevated) process owns the firmware while it runs.
        if let Err(error) = opensense_core::settings::secure_machine_directory() {
            return failed(error.to_string());
        }
        let engine = OpenSenseEngine::new(Box::new(WindowsMachine::new()), paths::machine());
        engine.start();
        Link::Engine(engine)
    } else {
        // Program offered elevation at startup and it was declined.
        return Started {
            state: SessionState::NeedsElevation,
            error: None,
            link: None,
            snapshot: None,
        };
    };

    let service: Arc<dyn OpenSenseService> = match &link {
        Link::Pipe(connection) => connection.service(),
        Link::Engine(engine) => engine.clone(),
    };
    let snapshot = match wait_until_started(&*service, stopping) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let mut started = failed(error.to_string());
            started.link = Some(link);
            return started;
        }
    };
    if let Err(message) = check_protocol(&snapshot) {
        let mut started = failed(message);
        started.link = Some(link);
        return started;
    }
    let state = match snapshot.state {
        EngineState::Ready => SessionState::Ready,
        EngineState::Unsupported => SessionState::Unsupported,
        _ => SessionState::Failed,
    };
    Started {
        state,
        error: snapshot.error.clone(),
        link: Some(link),
        snapshot: Some(snapshot),
    }
}

/// Right after boot the service may still be starting; wait for it rather than report it stopped.
fn connect_while_service_starts(stopping: &AtomicBool) -> Result<Option<OpenSenseConnection>, String> {
    let deadline = Instant::now() + STARTUP_WAIT;
    loop {
        match pipe::connect(CONNECT_TIMEOUT) {
            Ok(Some(connection)) => return Ok(Some(connection)),
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
        if stopping.load(Ordering::SeqCst)
            || !crate::platform::service_running_or_starting(ipc::SERVICE_NAME)
            || Instant::now() > deadline
        {
            return Ok(None);
        }
    }
}

/// Development runs against the installed service (debug builds with `OPENSENSE_READ_ONLY` set) keep every change in the
/// window and send none.
fn read_only() -> bool {
    let read_only = cfg!(debug_assertions) && std::env::var_os("OPENSENSE_READ_ONLY").is_some();
    if read_only {
        log::warn!("Read-only run: a change was not sent");
    }
    read_only
}

fn wait_until_started(service: &dyn OpenSenseService, stopping: &AtomicBool) -> Result<EngineSnapshot, ServiceError> {
    let deadline = Instant::now() + STARTUP_WAIT;
    loop {
        let snapshot = service.get_snapshot()?;
        if snapshot.state != EngineState::Starting || Instant::now() > deadline || stopping.load(Ordering::SeqCst) {
            return Ok(snapshot);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
