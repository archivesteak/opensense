//! What the engine offers its clients ([`OpenSenseService`]), the four events it raises, and how they travel: JSON-RPC
//! ([`rpc`], compatible with the C# OpenSense's StreamJsonRpc) over the service's named pipe ([`pipe`]), or in-process in
//! a portable copy.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde::{Deserialize, Serialize};

use crate::bios::{BiosAccess, BiosChangeResult, BiosSetting};
use crate::boot::{BootLogoResult, BootLogoState};
use crate::control::{
    CalibrationResult, ControlNotice, ControlProfile, KeyboardSettings, KeyboardState, PowerSettings, Telemetry,
};
use crate::hardware::{
    BatteryHealth, CapabilityOverrides, DeviceCapabilities, DustDefenderStart, FirmwareState, GpuMode,
};
use crate::lighting::{LightingConfig, LightingSettings};
use crate::monitoring::{SensorProblem, SensorStatus};
use crate::settings::MachineSettings;
use crate::wire::wire_enum;

pub mod memory;
pub mod pipe;
pub mod rpc;

/// The pipe's name: `\\.\pipe\OpenSense`.
pub const PIPE_NAME: &str = "OpenSense";

/// Windows service name, as registered by the installer.
pub const SERVICE_NAME: &str = "OpenSense";

/// Raised whenever [`OpenSenseService`] changes incompatibly; app and service must agree.
pub const PROTOCOL_VERSION: i32 = 5;

/// The OpenSense service is registered on this machine (an installed, not portable, copy).
pub fn is_service_installed() -> bool {
    windows_registry::LOCAL_MACHINE
        .open(format!(r"SYSTEM\CurrentControlSet\Services\{SERVICE_NAME}"))
        .is_ok()
}

wire_enum! {
    #[derive(Default)]
    pub enum EngineState {
        #[default]
        Starting,
        Ready,
        /// No Acer gaming firmware on this machine.
        Unsupported,
        Failed,
    }
}

/// Where temperatures come from, for the UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TemperatureSources {
    pub cpu: SensorStatus,
    pub gpu: SensorStatus,
}

impl TemperatureSources {
    pub const NONE: TemperatureSources = TemperatureSources {
        cpu: SensorStatus::NOT_USED,
        gpu: SensorStatus::NOT_USED,
    };

    /// The CPU sensor is unavailable because the PawnIO driver is not installed.
    pub fn pawn_io_missing(&self) -> bool {
        self.cpu.problem == SensorProblem::PawnIONotInstalled
    }
}

/// Everything a client needs to show the laptop, taken at one moment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct EngineSnapshot {
    pub protocol_version: i32,
    pub engine_version: String,
    pub state: EngineState,
    pub error: Option<String>,
    /// The laptop's model name, if the firmware reports one.
    pub device_name: Option<String>,
    pub bios_version: Option<String>,
    /// The serial number on the laptop's label.
    pub serial_number: Option<String>,
    pub cpu_name: Option<String>,
    pub gpu_name: Option<String>,
    /// What detection found, before overrides.
    pub detected: DeviceCapabilities,
    /// What is in use (detection + overrides).
    pub capabilities: DeviceCapabilities,
    /// The firmware's state when the engine started; the GPU mode follows later switches.
    pub firmware: Option<FirmwareState>,
    /// The keyboard's state when the engine started.
    pub keyboard: Option<KeyboardState>,
    /// What the lights showed when the engine started, by light id.
    pub lighting: Option<BTreeMap<String, LightingSettings>>,
    pub settings: MachineSettings,
    pub temperature_sources: TemperatureSources,
    pub latest: Option<Telemetry>,
}

impl Default for EngineSnapshot {
    fn default() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            engine_version: String::new(),
            state: EngineState::Starting,
            error: None,
            device_name: None,
            bios_version: None,
            serial_number: None,
            cpu_name: None,
            gpu_name: None,
            detected: DeviceCapabilities::none(),
            capabilities: DeviceCapabilities::none(),
            firmware: None,
            keyboard: None,
            lighting: None,
            settings: MachineSettings::default(),
            temperature_sources: TemperatureSources::NONE,
            latest: None,
        }
    }
}

/// An event the engine raises (C#'s four `IOpenSenseService` events).
#[derive(Clone, Debug, PartialEq)]
pub enum ServiceEvent {
    /// Raised after every sensor sample.
    TelemetryUpdated(Telemetry),
    /// Something the user should know about, e.g. the firmware rejected a change.
    NoticeRaised(ControlNotice),
    /// The device session was rebuilt (capability overrides changed); carries the new state.
    Rebuilt(Box<EngineSnapshot>),
    /// The machine settings changed (from any client), so every client can stay in step.
    SettingsChanged(Box<MachineSettings>),
}

impl ServiceEvent {
    /// The event's name on the wire.
    pub fn name(&self) -> &'static str {
        match self {
            ServiceEvent::TelemetryUpdated(_) => "TelemetryUpdated",
            ServiceEvent::NoticeRaised(_) => "NoticeRaised",
            ServiceEvent::Rebuilt(_) => "Rebuilt",
            ServiceEvent::SettingsChanged(_) => "SettingsChanged",
        }
    }
}

/// Receives events. It runs on the thread that raised the event (the engine's control or lighting thread, or the
/// connection's reader), so it must return quickly: hand the event over to the thread that handles it.
pub type EventHandler = Arc<dyn Fn(&ServiceEvent) + Send + Sync>;

/// Keeps a handler subscribed; dropping it unsubscribes.
#[must_use = "dropping a Subscription unsubscribes its handler"]
pub struct Subscription {
    hub: Weak<EventHub>,
    id: u64,
}

impl Subscription {
    /// A subscription to nothing (e.g. for a service that has no events yet).
    pub fn none() -> Self {
        Self {
            hub: Weak::new(),
            id: 0,
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            hub.handlers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(id, _)| *id != self.id);
        }
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).finish()
    }
}

/// The handlers subscribed to a service's events.
#[derive(Default)]
pub struct EventHub {
    handlers: Mutex<Vec<(u64, EventHandler)>>,
    next: AtomicU64,
}

impl EventHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn subscribe(self: &Arc<Self>, handler: EventHandler) -> Subscription {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, handler));
        Subscription {
            hub: Arc::downgrade(self),
            id,
        }
    }

    /// Calls every handler, outside the lock (a handler may subscribe or unsubscribe).
    pub fn raise(&self, event: &ServiceEvent) {
        let handlers: Vec<EventHandler> = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, h)| h.clone())
            .collect();
        for handler in handlers {
            handler(event);
        }
    }

    pub fn has_handlers(&self) -> bool {
        !self.handlers.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }
}

/// Why a call to the service failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceError {
    /// The connection to the service is gone (it stopped, or the pipe broke).
    Disconnected,
    /// The service answered with an error (JSON-RPC's code and message).
    Remote { code: i64, message: String },
    /// A message could not be read or written as JSON.
    Protocol(String),
    /// The engine failed to do it (in-process, or reported back by the service).
    Failed(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServiceError::Disconnected => f.write_str("the connection to the OpenSense service is closed"),
            ServiceError::Remote { code, message } => write!(f, "{message} ({code})"),
            ServiceError::Protocol(message) => write!(f, "malformed message: {message}"),
            ServiceError::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ServiceError {}

pub type ServiceResult<T> = Result<T, ServiceError>;

/// What the OpenSense engine offers its clients. The app reaches it over the service's named pipe
/// ([`pipe::connect`]); a portable copy hosts the engine itself. Every method blocks until the engine has answered;
/// call it from a background thread.
pub trait OpenSenseService: Send + Sync {
    fn get_snapshot(&self) -> ServiceResult<EngineSnapshot>;

    fn set_profile(&self, profile: &ControlProfile) -> ServiceResult<()>;

    fn set_keyboard(&self, keyboard: &KeyboardSettings) -> ServiceResult<()>;

    /// What every light should show (the lights not listed are left as they are).
    fn set_lighting(&self, lighting: &LightingConfig) -> ServiceResult<()>;

    /// Stores new capability overrides and rebuilds the session with them (raises [`ServiceEvent::Rebuilt`]).
    fn set_overrides(&self, overrides: &CapabilityOverrides) -> ServiceResult<()>;

    /// Switches the GPU (MUX) mode, effective after a restart. False if the firmware refused.
    fn set_gpu_mode(&self, mode: GpuMode) -> ServiceResult<bool>;

    /// Has the firmware run the fans backwards for a moment to blow the dust out (Dust Defender).
    fn start_dust_defender(&self) -> ServiceResult<DustDefenderStart>;

    /// Battery charge limit and power-off USB charging.
    fn set_power(&self, power: &PowerSettings) -> ServiceResult<()>;

    /// Starts a battery calibration (hours long; the adapter must stay plugged in).
    fn start_battery_calibration(&self) -> ServiceResult<CalibrationResult>;

    fn stop_battery_calibration(&self) -> ServiceResult<()>;

    /// How worn the battery is, as it reports itself to Windows; `None` without a battery.
    fn read_battery_health(&self) -> ServiceResult<Option<BatteryHealth>>;

    /// Turns the boot animation and sound on or off from the next start. False if the firmware refused.
    fn set_boot_animation(&self, enabled: bool) -> ServiceResult<bool>;

    /// The custom boot logo in use, and the screen a new one must fit.
    fn get_boot_logo(&self) -> ServiceResult<BootLogoState>;

    /// Checks `image` (the file's bytes: the service never opens a path a client names) against Acer's rules and makes
    /// it the boot logo.
    fn set_boot_logo(&self, image: &[u8]) -> ServiceResult<BootLogoResult>;

    /// Removes the custom boot logo, so Acer's shows again.
    fn restore_boot_logo(&self) -> ServiceResult<bool>;

    /// Reads what the keyboard is set to right now.
    fn read_keyboard(&self) -> ServiceResult<Option<KeyboardState>>;

    /// Reads what each light shows right now, by light id (the lights that can be read).
    fn read_lighting(&self) -> ServiceResult<Option<BTreeMap<String, LightingSettings>>>;

    /// Lets BIOS settings be changed, the dangerous ones too or not. The engine keeps and enforces it (machine-wide).
    fn set_bios_access(&self, access: &BiosAccess) -> ServiceResult<()>;

    /// The BIOS settings with their values now; empty when the BIOS lists none.
    fn read_bios_settings(&self) -> ServiceResult<Vec<BiosSetting>>;

    /// Sets a BIOS setting (a password setting takes the new password as `value`). `password` is the BIOS supervisor
    /// password, empty where none is set. Nothing is kept of it.
    fn set_bios_setting(&self, name: &str, value: &str, password: &str) -> ServiceResult<BiosChangeResult>;

    /// Puts every BIOS setting back to Acer's defaults, from the next start.
    fn load_bios_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult>;

    /// Puts every BIOS setting back to the defaults the user saved in the BIOS setup, from the next start.
    fn load_bios_user_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult>;

    /// The capability probe's raw answers and the firmware's recent events, for bug reports.
    fn get_diagnostics(&self) -> ServiceResult<String>;

    /// Calls `handler` with every event until the returned subscription is dropped.
    fn subscribe(&self, handler: EventHandler) -> Subscription;
}
