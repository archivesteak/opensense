//! Background session client connecting to `opensensed` over a Unix domain socket via
//! `opensense_contract::ipc::unix`. All socket I/O and RPC commands execute off the GTK main thread;
//! typed [`SessionEvent`] updates are pushed over `async_channel` to the main loop.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opensense_contract::bios::{BiosAccess, BiosChangeResult, BiosSetting};
use opensense_contract::boot::{BootLogoResult, BootLogoState};
use opensense_contract::control::{
    CalibrationResult, ControlNotice, ControlProfile, KeyboardSettings, KeyboardState, PowerSettings, Telemetry,
};
use opensense_contract::hardware::{
    BatteryHealth, CapabilityOverrides, DeviceCapabilities, DustDefenderStart, FirmwareState, GpuMode,
};
use opensense_contract::ipc::rpc::RpcClient;
use opensense_contract::ipc::unix;
use opensense_contract::ipc::{
    self, EngineSnapshot, EngineState, OpenSenseService, ServiceError, ServiceEvent, Subscription, TemperatureSources,
};
use opensense_contract::lighting::{LightingConfig, LightingSettings};
use opensense_contract::settings::MachineSettings;

use crate::localization as l10n;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const STARTUP_WAIT: Duration = Duration::from_secs(30);
const LOCAL_CHANGE_SETTLE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Connecting,
    Ready,
    ServiceUnavailable,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionChange {
    Rebuilt,
    Reconnected,
    SettingsChanged,
}

#[derive(Debug)]
pub enum SessionNews {
    StateChanged,
    Telemetry,
    Notice(ControlNotice),
    Changed(SessionChange),
    ConnectionChanged(bool),
}

pub enum SessionEvent {
    Connected {
        client: Arc<RpcClient>,
        snapshot: Box<EngineSnapshot>,
        reconnected: bool,
    },
    Unavailable {
        error: Option<String>,
    },
    Service {
        generation: u64,
        event: Box<ServiceEvent>,
    },
    Disconnected {
        generation: u64,
    },
    Reconciled {
        settings: Box<MachineSettings>,
    },
    BatteryHealth(Option<BatteryHealth>),
    GpuModeResult {
        mode: GpuMode,
        ok: bool,
    },
    DustDefenderResult(DustDefenderStart),
    CalibrationResult(CalibrationResult),
    BootAnimationResult {
        enabled: bool,
        ok: bool,
    },
    BootLogoState(BootLogoState),
    BootLogoUploadResult {
        bytes: Arc<[u8]>,
        turn_on_animation: bool,
        result: BootLogoResult,
    },
    BootLogoRestoreResult(bool),
    BiosSettings(Vec<BiosSetting>),
    BiosChangeOutcome {
        action: BiosAction,
        password_used: String,
        result: BiosChangeResult,
    },
    Diagnostics(String),
}

#[derive(Clone, Debug)]
pub enum BiosAction {
    SetChoice { name: String, value: String },
    SetPassword { name: String, new_password: String },
    RemovePassword { name: String },
    LoadDefaults { user: bool },
}

type ServiceCall = Box<dyn FnOnce(&dyn OpenSenseService) + Send>;

enum Command {
    Call(ServiceCall),
    Shutdown,
}

pub struct Session {
    pub state: SessionState,
    pub error: Option<String>,
    pub latest: Option<Telemetry>,
    socket_path: PathBuf,
    sender: async_channel::Sender<SessionEvent>,
    commands: Sender<Command>,
    client: Arc<Mutex<Option<Arc<RpcClient>>>>,
    subscription: Option<Subscription>,
    generation: u64,
    snapshot: EngineSnapshot,
    last_local_change: Option<Instant>,
    stopping: Arc<AtomicBool>,
    ever_connected: bool,
    reconnecting: Arc<AtomicBool>,
}

impl Session {
    pub fn new(socket_override: Option<PathBuf>, sender: async_channel::Sender<SessionEvent>) -> Self {
        let socket_path = socket_override.unwrap_or_else(unix::socket_path);
        let (commands, rx) = channel::<Command>();
        let client_slot: Arc<Mutex<Option<Arc<RpcClient>>>> = Arc::new(Mutex::new(None));
        let worker_client = Arc::clone(&client_slot);
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_stopping = Arc::clone(&stopping);

        std::thread::Builder::new()
            .name("opensense-cmd".into())
            .spawn(move || {
                for cmd in rx {
                    if worker_stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    match cmd {
                        Command::Call(f) => {
                            let service = worker_client.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            if let Some(svc) = service {
                                f(&*svc);
                            }
                        }
                        Command::Shutdown => break,
                    }
                }
            })
            .expect("spawn command worker thread");

        Self {
            state: SessionState::Connecting,
            error: None,
            latest: None,
            socket_path,
            sender,
            commands,
            client: client_slot,
            subscription: None,
            generation: 0,
            snapshot: EngineSnapshot::default(),
            last_local_change: None,
            stopping,
            ever_connected: false,
            reconnecting: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    pub fn connected(&self) -> bool {
        self.client.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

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

    pub fn engine_version(&self) -> &str {
        &self.snapshot.engine_version
    }

    pub fn detected(&self) -> &DeviceCapabilities {
        &self.snapshot.detected
    }

    pub fn capabilities(&self) -> &DeviceCapabilities {
        &self.snapshot.capabilities
    }

    pub fn firmware(&self) -> Option<&FirmwareState> {
        self.snapshot.firmware.as_ref()
    }

    pub fn initial_keyboard(&self) -> Option<&KeyboardState> {
        self.snapshot.keyboard.as_ref()
    }

    pub fn initial_lighting(&self) -> Option<&std::collections::BTreeMap<String, LightingSettings>> {
        self.snapshot.lighting.as_ref()
    }

    pub fn temperature_sources(&self) -> &TemperatureSources {
        &self.snapshot.temperature_sources
    }

    pub fn settings(&self) -> &MachineSettings {
        &self.snapshot.settings
    }

    pub fn start(&self) {
        self.spawn_connect_loop(false);
    }

    fn spawn_connect_loop(&self, reconnected: bool) {
        if self.reconnecting.swap(true, Ordering::SeqCst) {
            return;
        }
        let socket_path = self.socket_path.clone();
        let sender = self.sender.clone();
        let stopping = Arc::clone(&self.stopping);
        let reconnecting = Arc::clone(&self.reconnecting);

        std::thread::Builder::new()
            .name("opensense-connect".into())
            .spawn(move || {
                let mut first = true;
                while !stopping.load(Ordering::SeqCst) {
                    if !first {
                        std::thread::sleep(RETRY_DELAY);
                        if stopping.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                    first = false;

                    match unix::connect_at(&socket_path, CONNECT_TIMEOUT) {
                        Ok(client) => {
                            let client = Arc::new(client);
                            match wait_until_started(client.as_ref(), &stopping) {
                                Ok(snapshot) => {
                                    if stopping.load(Ordering::SeqCst) {
                                        client.close();
                                        break;
                                    }
                                    if let Err(msg) = check_protocol(&snapshot) {
                                        log::warn!("{msg}");
                                        client.close();
                                        let _ = sender.send_blocking(SessionEvent::Unavailable { error: Some(msg) });
                                        continue;
                                    }
                                    reconnecting.store(false, Ordering::SeqCst);
                                    let _ = sender.send_blocking(SessionEvent::Connected {
                                        client,
                                        snapshot: Box::new(snapshot),
                                        reconnected,
                                    });
                                    return;
                                }
                                Err(err) => {
                                    log::warn!("Daemon snapshot error: {err}");
                                    client.close();
                                    let _ = sender.send_blocking(SessionEvent::Unavailable {
                                        error: Some(err.to_string()),
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            log::debug!("Could not connect to {}: {err}", socket_path.display());
                            let _ = sender.send_blocking(SessionEvent::Unavailable { error: None });
                        }
                    }
                }
                reconnecting.store(false, Ordering::SeqCst);
            })
            .expect("spawn connect worker thread");
    }

    fn adopt(&mut self, client: Arc<RpcClient>) {
        self.generation += 1;
        let generation = self.generation;
        let sender = self.sender.clone();
        self.subscription = Some(client.subscribe(Arc::new(move |event: &ServiceEvent| {
            let _ = sender.send_blocking(SessionEvent::Service {
                generation,
                event: Box::new(event.clone()),
            });
        })));
        *self.client.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&client));

        let watch_sender = self.sender.clone();
        std::thread::Builder::new()
            .name("opensense-watch".into())
            .spawn(move || {
                client.wait_closed();
                let _ = watch_sender.send_blocking(SessionEvent::Disconnected { generation });
            })
            .expect("spawn disconnect watcher thread");
    }

    pub fn handle(&mut self, event: SessionEvent) -> Vec<SessionNews> {
        match event {
            SessionEvent::Connected {
                client,
                snapshot,
                reconnected,
            } => {
                if self.stopping.load(Ordering::SeqCst) {
                    client.close();
                    return Vec::new();
                }
                self.adopt(client);
                let new_state = match snapshot.state {
                    EngineState::Ready => SessionState::Ready,
                    EngineState::Unsupported => SessionState::Unsupported,
                    _ => SessionState::Failed,
                };
                self.state = new_state;
                self.error = snapshot.error.clone();
                self.latest = snapshot.latest.clone();
                self.snapshot = *snapshot;
                let was_ever = self.ever_connected;
                self.ever_connected = true;

                let mut news = vec![SessionNews::StateChanged];
                if reconnected || was_ever {
                    news.push(SessionNews::ConnectionChanged(true));
                    news.push(SessionNews::Changed(SessionChange::Reconnected));
                }
                news
            }
            SessionEvent::Unavailable { error } => {
                if self.connected() {
                    return Vec::new();
                }
                let prev = self.state;
                let next = if error.is_some() {
                    SessionState::Failed
                } else {
                    SessionState::ServiceUnavailable
                };
                self.state = next;
                self.error = error;
                if prev != next {
                    vec![SessionNews::StateChanged]
                } else {
                    Vec::new()
                }
            }
            SessionEvent::Service { generation, event } if generation == self.generation => {
                self.on_service(*event)
            }
            SessionEvent::Service { .. } => Vec::new(),
            SessionEvent::Disconnected { generation } if generation == self.generation => {
                if self.stopping.load(Ordering::SeqCst) {
                    return Vec::new();
                }
                log::warn!("Lost connection to OpenSense daemon");
                self.subscription = None;
                self.client.lock().unwrap_or_else(|e| e.into_inner()).take();
                self.state = SessionState::ServiceUnavailable;
                self.spawn_connect_loop(true);
                vec![SessionNews::ConnectionChanged(false), SessionNews::StateChanged]
            }
            SessionEvent::Disconnected { .. } => Vec::new(),
            SessionEvent::Reconciled { settings } => {
                if self.recently_changed() || *settings == self.snapshot.settings {
                    return Vec::new();
                }
                self.snapshot.settings = *settings;
                vec![SessionNews::Changed(SessionChange::SettingsChanged)]
            }
            // Typed RPC responses are routed directly by WindowController.
            _ => Vec::new(),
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
                if let Err(msg) = check_protocol(&snapshot) {
                    log::error!("{msg}");
                    return Vec::new();
                }
                self.state = match snapshot.state {
                    EngineState::Ready => SessionState::Ready,
                    EngineState::Unsupported => SessionState::Unsupported,
                    _ => SessionState::Failed,
                };
                self.error = snapshot.error.clone();
                self.latest = snapshot.latest.clone();
                self.snapshot = *snapshot;
                vec![SessionNews::Changed(SessionChange::Rebuilt), SessionNews::StateChanged]
            }
            ServiceEvent::SettingsChanged(settings) => {
                if self.recently_changed() {
                    let sender = self.sender.clone();
                    let client = self.client.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if let Some(svc) = client {
                        std::thread::spawn(move || {
                            std::thread::sleep(LOCAL_CHANGE_SETTLE);
                            if let Ok(snap) = svc.get_snapshot() {
                                let _ = sender.send_blocking(SessionEvent::Reconciled {
                                    settings: Box::new(snap.settings),
                                });
                            }
                        });
                    }
                    return Vec::new();
                }
                if *settings == self.snapshot.settings {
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

    fn enqueue(&self, f: impl FnOnce(&dyn OpenSenseService) + Send + 'static) {
        let _ = self.commands.send(Command::Call(Box::new(f)));
    }

    fn change(
        &mut self,
        mutate: impl FnOnce(&mut MachineSettings),
        send: impl FnOnce(&dyn OpenSenseService) -> Result<(), ServiceError> + Send + 'static,
    ) {
        mutate(&mut self.snapshot.settings);
        self.last_local_change = Some(Instant::now());
        self.enqueue(move |svc| {
            if let Err(err) = send(svc) {
                log::warn!("Daemon call failed: {err}");
            }
        });
    }

    pub fn set_profile(&mut self, profile: ControlProfile) {
        let sent = profile.clone();
        self.change(move |s| s.profile = profile, move |svc| svc.set_profile(&sent));
    }

    pub fn set_keyboard(&mut self, keyboard: KeyboardSettings) {
        let sent = keyboard.clone();
        self.change(move |s| s.keyboard = keyboard, move |svc| svc.set_keyboard(&sent));
    }

    pub fn set_lighting(&mut self, lighting: LightingConfig) {
        let sent = lighting.clone();
        self.change(move |s| s.lighting = lighting, move |svc| svc.set_lighting(&sent));
    }

    pub fn set_power(&mut self, power: PowerSettings) {
        self.change(move |s| s.power = power, move |svc| svc.set_power(&power));
    }

    pub fn set_overrides(&mut self, overrides: CapabilityOverrides) {
        self.change(
            move |s| s.overrides = overrides,
            move |svc| svc.set_overrides(&overrides),
        );
    }

    pub fn set_bios_access(&mut self, access: BiosAccess) {
        let kept = BiosAccess {
            dangerous: access.enabled && access.dangerous,
            ..access
        };
        self.change(move |s| s.bios = kept, move |svc| svc.set_bios_access(&access));
    }

    pub fn gpu_mode_switched(&mut self, mode: GpuMode) {
        if let Some(fw) = &mut self.snapshot.firmware {
            fw.gpu_mode = Some(mode);
        }
    }

    pub fn boot_animation_switched(&mut self, enabled: bool) {
        if let Some(fw) = &mut self.snapshot.firmware {
            fw.boot_animation = Some(enabled);
        }
    }

    pub fn read_battery_health(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let health = svc.read_battery_health().ok().flatten();
            let _ = sender.send_blocking(SessionEvent::BatteryHealth(health));
        });
    }

    pub fn set_gpu_mode(&self, mode: GpuMode) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let ok = svc.set_gpu_mode(mode).unwrap_or(false);
            let _ = sender.send_blocking(SessionEvent::GpuModeResult { mode, ok });
        });
    }

    pub fn start_dust_defender(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let result = svc.start_dust_defender().unwrap_or(DustDefenderStart::Failed);
            let _ = sender.send_blocking(SessionEvent::DustDefenderResult(result));
        });
    }

    pub fn start_battery_calibration(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let result = svc
                .start_battery_calibration()
                .unwrap_or(CalibrationResult::Rejected);
            let _ = sender.send_blocking(SessionEvent::CalibrationResult(result));
        });
    }

    pub fn stop_battery_calibration(&self) {
        self.enqueue(move |svc| {
            if let Err(err) = svc.stop_battery_calibration() {
                log::warn!("Stop battery calibration failed: {err}");
            }
        });
    }

    pub fn set_boot_animation(&self, enabled: bool) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let ok = svc.set_boot_animation(enabled).unwrap_or(false);
            let _ = sender.send_blocking(SessionEvent::BootAnimationResult { enabled, ok });
        });
    }

    pub fn get_boot_logo(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let state = svc.get_boot_logo().unwrap_or_default();
            let _ = sender.send_blocking(SessionEvent::BootLogoState(state));
        });
    }

    pub fn set_boot_logo(&self, bytes: Arc<[u8]>, turn_on_animation: bool) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let result = svc.set_boot_logo(&bytes).unwrap_or(BootLogoResult::WriteFailed);
            let _ = sender.send_blocking(SessionEvent::BootLogoUploadResult {
                bytes,
                turn_on_animation,
                result,
            });
        });
    }

    pub fn restore_boot_logo(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let ok = svc.restore_boot_logo().unwrap_or(false);
            let _ = sender.send_blocking(SessionEvent::BootLogoRestoreResult(ok));
        });
    }

    pub fn read_bios_settings(&self) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let settings = svc.read_bios_settings().unwrap_or_default();
            let _ = sender.send_blocking(SessionEvent::BiosSettings(settings));
        });
    }

    pub fn execute_bios_action(&self, action: BiosAction, password: String) {
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let result = match &action {
                BiosAction::SetChoice { name, value } => svc
                    .set_bios_setting(name, value, &password)
                    .unwrap_or(BiosChangeResult::Failed),
                BiosAction::SetPassword { name, new_password } => svc
                    .set_bios_setting(name, new_password, &password)
                    .unwrap_or(BiosChangeResult::Failed),
                BiosAction::RemovePassword { name } => svc
                    .set_bios_setting(name, "", &password)
                    .unwrap_or(BiosChangeResult::Failed),
                BiosAction::LoadDefaults { user: false } => {
                    svc.load_bios_defaults(&password).unwrap_or(BiosChangeResult::Failed)
                }
                BiosAction::LoadDefaults { user: true } => svc
                    .load_bios_user_defaults(&password)
                    .unwrap_or(BiosChangeResult::Failed),
            };
            let _ = sender.send_blocking(SessionEvent::BiosChangeOutcome {
                action,
                password_used: password,
                result,
            });
        });
    }

    pub fn get_diagnostics(&self) {
        let fallback = self.snapshot.detected.diagnostics.clone();
        let sender = self.sender.clone();
        self.enqueue(move |svc| {
            let text = svc.get_diagnostics().unwrap_or(fallback);
            let _ = sender.send_blocking(SessionEvent::Diagnostics(text));
        });
    }

    pub fn shutdown(&mut self) {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        self.subscription = None;
        if let Some(client) = self.client.lock().unwrap_or_else(|e| e.into_inner()).take() {
            client.close();
        }
        let _ = self.commands.send(Command::Shutdown);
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
