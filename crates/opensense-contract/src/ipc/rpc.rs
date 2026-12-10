//! JSON-RPC 2.0 over any byte stream, as the C# OpenSense speaks it (StreamJsonRpc 2.25 with its header-delimited
//! message handler and System.Text.Json formatter), verified against the running C# service:
//!
//! - every message is `Content-Length: <bytes>\r\n\r\n` followed by that many bytes of UTF-8 JSON;
//! - a call is `{"jsonrpc":"2.0","id":1,"method":"GetSnapshotAsync","params":[...]}`: the .NET method name with its
//!   `Async` suffix (the service also answers to the name without it), arguments by position (by name works too),
//!   the `CancellationToken` never sent;
//! - an answer is `{"jsonrpc":"2.0","id":1,"result":...}` (`null` for a method without a result) or
//!   `{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"..."}}`;
//! - an event is a notification named after it, its argument the only parameter:
//!   `{"jsonrpc":"2.0","method":"TelemetryUpdated","params":[{...}]}`;
//! - values are PascalCase objects, enums by name, nulls written, `byte[]` as base64, dates in ISO 8601.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{EventHandler, EventHub, OpenSenseService, ServiceError, ServiceEvent, ServiceResult, Subscription};
use crate::bios::{BiosAccess, BiosChangeResult, BiosSetting};
use crate::boot::{BootLogoResult, BootLogoState};
use crate::control::{CalibrationResult, ControlProfile, KeyboardSettings, KeyboardState, PowerSettings};
use crate::hardware::{BatteryHealth, CapabilityOverrides, DustDefenderStart, GpuMode};
use crate::lighting::{LightingConfig, LightingSettings};
use crate::wire::base64_bytes;

/// StreamJsonRpc's codes.
pub mod codes {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    /// The method threw (StreamJsonRpc's `InvocationError`).
    pub const INVOCATION_ERROR: i64 = -32000;
}

/// Reads one message's body; `None` at the end of the stream before a message starts.
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length: Option<usize> = None;
    let mut any = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return if any {
                Err(io::ErrorKind::UnexpectedEof.into())
            } else {
                Ok(None)
            };
        }
        any = true;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        if let Some((name, value)) = text.split_once(':')
            && name.trim().eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse().ok();
        }
    }
    let length =
        length.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a message without Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

/// Writes one message (header and body together, so concurrent writers under one lock never interleave).
pub fn write_message(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let mut message = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    message.extend_from_slice(body);
    writer.write_all(&message)?;
    writer.flush()
}

type Pending = HashMap<u64, SyncSender<Result<Value, ServiceError>>>;

struct ClientShared {
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    pending: Mutex<Pending>,
    closed: Mutex<bool>,
    closed_changed: Condvar,
    events: Arc<EventHub>,
}

impl ClientShared {
    fn end(&self) {
        *self.closed.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.closed_changed.notify_all();
        for (_, waiter) in self.pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
            let _ = waiter.send(Err(ServiceError::Disconnected));
        }
        self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// The client end: calls the service and raises its events. Use it as an [`OpenSenseService`].
pub struct RpcClient {
    shared: Arc<ClientShared>,
    next_id: AtomicU64,
}

impl RpcClient {
    /// Starts reading answers and events from `reader` on a thread of its own, and sends calls through `writer`.
    pub fn start<R, W>(reader: R, writer: W) -> Arc<RpcClient>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let shared = Arc::new(ClientShared {
            writer: Mutex::new(Some(Box::new(writer))),
            pending: Mutex::new(HashMap::new()),
            closed: Mutex::new(false),
            closed_changed: Condvar::new(),
            events: EventHub::new(),
        });
        let reading = shared.clone();
        std::thread::Builder::new()
            .name("OpenSense RPC client".into())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(64 * 1024, reader);
                while let Ok(Some(body)) = read_message(&mut reader) {
                    if let Ok(message) = serde_json::from_slice::<Value>(&body) {
                        Self::receive(&reading, message);
                    }
                }
                reading.end();
            })
            .expect("a thread for the RPC client");
        Arc::new(RpcClient {
            shared,
            next_id: AtomicU64::new(0),
        })
    }

    fn receive(shared: &ClientShared, message: Value) {
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            if message.get("id").is_some() {
                return; // the service never calls the client
            }
            let argument = match message.get("params") {
                Some(Value::Array(items)) => items.first().cloned(),
                Some(Value::Object(named)) => named.values().next().cloned(),
                _ => None,
            };
            if let Some(event) = argument.and_then(|arg| parse_event(method, arg)) {
                shared.events.raise(&event);
            }
            return;
        }
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(waiter) = shared.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) else {
            return;
        };
        let outcome = match message.get("error") {
            Some(error) if !error.is_null() => Err(ServiceError::Remote {
                code: error
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or(codes::INVOCATION_ERROR),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }),
            _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = waiter.send(outcome);
    }

    /// The connection ended: the service stopped, the stream broke, or [`RpcClient::close`].
    pub fn is_closed(&self) -> bool {
        *self.shared.closed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Blocks until the connection ends.
    pub fn wait_closed(&self) {
        let mut closed = self.shared.closed.lock().unwrap_or_else(|e| e.into_inner());
        while !*closed {
            closed = self
                .shared
                .closed_changed
                .wait(closed)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Stops sending: the other end sees the stream end, and the reader then ends this side.
    pub fn close(&self) {
        self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Calls `method` with `params` (by position) and waits for the answer.
    pub fn call<T: DeserializeOwned>(&self, method: &str, params: Vec<Value>) -> ServiceResult<T> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (send, receive): (SyncSender<_>, Receiver<_>) = mpsc::sync_channel(1);
        self.shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, send);
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let sent = match self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(writer) => write_message(writer, body.to_string().as_bytes()).is_ok(),
            None => false,
        };
        if !sent || self.is_closed() {
            self.shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(ServiceError::Disconnected);
        }
        let result = receive.recv().unwrap_or(Err(ServiceError::Disconnected))?;
        serde_json::from_value(result).map_err(|e| ServiceError::Protocol(format!("{method}: {e}")))
    }
}

fn arg<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).expect("contract types serialize")
}

fn bytes_arg(bytes: &[u8]) -> Value {
    base64_bytes::serialize(bytes, serde_json::value::Serializer).expect("bytes serialize")
}

fn parse_event(method: &str, argument: Value) -> Option<ServiceEvent> {
    Some(match method {
        "TelemetryUpdated" => ServiceEvent::TelemetryUpdated(serde_json::from_value(argument).ok()?),
        "NoticeRaised" => ServiceEvent::NoticeRaised(serde_json::from_value(argument).ok()?),
        "Rebuilt" => ServiceEvent::Rebuilt(Box::new(serde_json::from_value(argument).ok()?)),
        "SettingsChanged" => ServiceEvent::SettingsChanged(Box::new(serde_json::from_value(argument).ok()?)),
        _ => return None,
    })
}

impl OpenSenseService for RpcClient {
    fn get_snapshot(&self) -> ServiceResult<super::EngineSnapshot> {
        self.call("GetSnapshotAsync", vec![])
    }

    fn set_profile(&self, profile: &ControlProfile) -> ServiceResult<()> {
        self.call("SetProfileAsync", vec![arg(profile)])
    }

    fn set_keyboard(&self, keyboard: &KeyboardSettings) -> ServiceResult<()> {
        self.call("SetKeyboardAsync", vec![arg(keyboard)])
    }

    fn set_lighting(&self, lighting: &LightingConfig) -> ServiceResult<()> {
        self.call("SetLightingAsync", vec![arg(lighting)])
    }

    fn set_overrides(&self, overrides: &CapabilityOverrides) -> ServiceResult<()> {
        self.call("SetOverridesAsync", vec![arg(overrides)])
    }

    fn set_gpu_mode(&self, mode: GpuMode) -> ServiceResult<bool> {
        self.call("SetGpuModeAsync", vec![arg(&mode)])
    }

    fn start_dust_defender(&self) -> ServiceResult<DustDefenderStart> {
        self.call("StartDustDefenderAsync", vec![])
    }

    fn set_power(&self, power: &PowerSettings) -> ServiceResult<()> {
        self.call("SetPowerAsync", vec![arg(power)])
    }

    fn start_battery_calibration(&self) -> ServiceResult<CalibrationResult> {
        self.call("StartBatteryCalibrationAsync", vec![])
    }

    fn stop_battery_calibration(&self) -> ServiceResult<()> {
        self.call("StopBatteryCalibrationAsync", vec![])
    }

    fn read_battery_health(&self) -> ServiceResult<Option<BatteryHealth>> {
        self.call("ReadBatteryHealthAsync", vec![])
    }

    fn set_boot_animation(&self, enabled: bool) -> ServiceResult<bool> {
        self.call("SetBootAnimationAsync", vec![arg(&enabled)])
    }

    fn get_boot_logo(&self) -> ServiceResult<BootLogoState> {
        self.call("GetBootLogoAsync", vec![])
    }

    fn set_boot_logo(&self, image: &[u8]) -> ServiceResult<BootLogoResult> {
        self.call("SetBootLogoAsync", vec![bytes_arg(image)])
    }

    fn restore_boot_logo(&self) -> ServiceResult<bool> {
        self.call("RestoreBootLogoAsync", vec![])
    }

    fn read_keyboard(&self) -> ServiceResult<Option<KeyboardState>> {
        self.call("ReadKeyboardAsync", vec![])
    }

    fn read_lighting(&self) -> ServiceResult<Option<BTreeMap<String, LightingSettings>>> {
        self.call("ReadLightingAsync", vec![])
    }

    fn set_bios_access(&self, access: &BiosAccess) -> ServiceResult<()> {
        self.call("SetBiosAccessAsync", vec![arg(access)])
    }

    fn read_bios_settings(&self) -> ServiceResult<Vec<BiosSetting>> {
        self.call("ReadBiosSettingsAsync", vec![])
    }

    fn set_bios_setting(&self, name: &str, value: &str, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("SetBiosSettingAsync", vec![arg(name), arg(value), arg(password)])
    }

    fn load_bios_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("LoadBiosDefaultsAsync", vec![arg(password)])
    }

    fn load_bios_user_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("LoadBiosUserDefaultsAsync", vec![arg(password)])
    }

    fn get_diagnostics(&self) -> ServiceResult<String> {
        self.call("GetDiagnosticsAsync", vec![])
    }

    fn subscribe(&self, handler: EventHandler) -> Subscription {
        self.shared.events.subscribe(handler)
    }
}

/// How many messages may wait for a slow client before its events are dropped (answers always wait their turn).
const OUTGOING_LIMIT: usize = 1024;

/// Serves `service` to one client until the client goes (its stream ends) or the stream breaks. Calls run on threads
/// of their own, as StreamJsonRpc runs them concurrently, so a slow call never holds up events; answers and events go
/// out through one writer thread, so a client that stops reading never blocks the engine's threads.
pub fn serve<R, W>(service: Arc<dyn OpenSenseService>, reader: R, writer: W)
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (outgoing, queue) = mpsc::sync_channel::<Vec<u8>>(OUTGOING_LIMIT);
    let writing = std::thread::Builder::new()
        .name("OpenSense RPC writer".into())
        .spawn(move || {
            let mut writer = writer;
            for body in queue {
                if write_message(&mut writer, &body).is_err() {
                    break;
                }
            }
        });
    if writing.is_err() {
        return;
    }

    let events = outgoing.clone();
    let subscription = service.subscribe(Arc::new(move |event: &ServiceEvent| {
        let argument = match event {
            ServiceEvent::TelemetryUpdated(t) => arg(t),
            ServiceEvent::NoticeRaised(n) => arg(n),
            ServiceEvent::Rebuilt(s) => arg(s),
            ServiceEvent::SettingsChanged(s) => arg(s),
        };
        let body = json!({ "jsonrpc": "2.0", "method": event.name(), "params": [argument] }).to_string();
        match events.try_send(body.into_bytes()) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }));

    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    while let Ok(Some(body)) = read_message(&mut reader) {
        let request: Value = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                let error = json!({ "jsonrpc": "2.0", "id": null,
                    "error": { "code": codes::PARSE_ERROR, "message": e.to_string() } });
                let _ = outgoing.send(error.to_string().into_bytes());
                continue;
            }
        };
        let service = service.clone();
        let answer = outgoing.clone();
        let spawned = std::thread::Builder::new()
            .name("OpenSense RPC call".into())
            .spawn(move || {
                if let Some(response) = respond(service.as_ref(), &request) {
                    let _ = answer.send(response.to_string().into_bytes());
                }
            });
        if spawned.is_err() {
            break;
        }
    }
    drop(subscription);
}

/// The answer to one message; `None` for a notification (such as StreamJsonRpc's `$/cancelRequest`, which needs none).
fn respond(service: &dyn OpenSenseService, request: &Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str);
    let Some(method) = method else {
        return id.map(|id| {
            json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": codes::INVALID_REQUEST, "message": "A request without a method." } })
        });
    };
    let id = id?;
    let params = Params(request.get("params").cloned().unwrap_or(Value::Null));
    let outcome = dispatch(service, method, &params);
    Some(match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    })
}

/// A call's arguments, by position or by name (the C# parameter names).
struct Params(Value);

impl Params {
    fn count(&self) -> usize {
        match &self.0 {
            Value::Array(items) => items.len(),
            Value::Object(named) => named.len(),
            _ => 0,
        }
    }

    fn get<T: DeserializeOwned>(&self, index: usize, name: &str) -> Result<T, (i64, String)> {
        let value = match &self.0 {
            Value::Array(items) => items.get(index),
            Value::Object(named) => named.get(name).or_else(|| {
                named
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value)
            }),
            _ => None,
        };
        let value = value.ok_or_else(|| (codes::INVALID_PARAMS, format!("The argument '{name}' is missing.")))?;
        serde_json::from_value(value.clone())
            .map_err(|e| (codes::INVALID_PARAMS, format!("The argument '{name}': {e}")))
    }
}

fn dispatch(service: &dyn OpenSenseService, method: &str, params: &Params) -> Result<Value, (i64, String)> {
    fn done<T: Serialize>(result: ServiceResult<T>) -> Result<Value, (i64, String)> {
        match result {
            Ok(value) => Ok(arg(&value)),
            Err(ServiceError::Remote { code, message }) => Err((code, message)),
            Err(e) => Err((codes::INVOCATION_ERROR, e.to_string())),
        }
    }
    let name = method.strip_suffix("Async").unwrap_or(method);
    let expected = match name {
        "SetProfile"
        | "SetKeyboard"
        | "SetLighting"
        | "SetOverrides"
        | "SetGpuMode"
        | "SetPower"
        | "SetBootAnimation"
        | "SetBootLogo"
        | "SetBiosAccess"
        | "LoadBiosDefaults"
        | "LoadBiosUserDefaults" => 1,
        "SetBiosSetting" => 3,
        _ => 0,
    };
    let known = matches!(
        name,
        "GetSnapshot"
            | "SetProfile"
            | "SetKeyboard"
            | "SetLighting"
            | "SetOverrides"
            | "SetGpuMode"
            | "StartDustDefender"
            | "SetPower"
            | "StartBatteryCalibration"
            | "StopBatteryCalibration"
            | "ReadBatteryHealth"
            | "SetBootAnimation"
            | "GetBootLogo"
            | "SetBootLogo"
            | "RestoreBootLogo"
            | "ReadKeyboard"
            | "ReadLighting"
            | "SetBiosAccess"
            | "ReadBiosSettings"
            | "SetBiosSetting"
            | "LoadBiosDefaults"
            | "LoadBiosUserDefaults"
            | "GetDiagnostics"
    );
    if !known {
        return Err((
            codes::METHOD_NOT_FOUND,
            format!("No method by the name '{method}' is found."),
        ));
    }
    if params.count() != expected {
        return Err((
            codes::INVALID_PARAMS,
            format!(
                "{method} takes {expected} argument(s), but the request supplies {}.",
                params.count()
            ),
        ));
    }
    match name {
        "GetSnapshot" => done(service.get_snapshot()),
        "SetProfile" => done(service.set_profile(&params.get(0, "profile")?)),
        "SetKeyboard" => done(service.set_keyboard(&params.get(0, "keyboard")?)),
        "SetLighting" => done(service.set_lighting(&params.get(0, "lighting")?)),
        "SetOverrides" => done(service.set_overrides(&params.get(0, "capabilityOverrides")?)),
        "SetGpuMode" => done(service.set_gpu_mode(params.get(0, "mode")?)),
        "StartDustDefender" => done(service.start_dust_defender()),
        "SetPower" => done(service.set_power(&params.get(0, "power")?)),
        "StartBatteryCalibration" => done(service.start_battery_calibration()),
        "StopBatteryCalibration" => done(service.stop_battery_calibration()),
        "ReadBatteryHealth" => done(service.read_battery_health()),
        "SetBootAnimation" => done(service.set_boot_animation(params.get(0, "enabled")?)),
        "GetBootLogo" => done(service.get_boot_logo()),
        "SetBootLogo" => {
            let text: String = params.get(0, "image")?;
            let image = base64_bytes::deserialize(Value::String(text))
                .map_err(|e: serde_json::Error| (codes::INVALID_PARAMS, e.to_string()))?;
            done(service.set_boot_logo(&image))
        }
        "RestoreBootLogo" => done(service.restore_boot_logo()),
        "ReadKeyboard" => done(service.read_keyboard()),
        "ReadLighting" => done(service.read_lighting()),
        "SetBiosAccess" => done(service.set_bios_access(&params.get(0, "access")?)),
        "ReadBiosSettings" => done(service.read_bios_settings()),
        "SetBiosSetting" => {
            let name: String = params.get(0, "name")?;
            let value: String = params.get(1, "value")?;
            let password: String = params.get(2, "password")?;
            done(service.set_bios_setting(&name, &value, &password))
        }
        "LoadBiosDefaults" => done(service.load_bios_defaults(&params.get::<String>(0, "password")?)),
        "LoadBiosUserDefaults" => done(service.load_bios_user_defaults(&params.get::<String>(0, "password")?)),
        "GetDiagnostics" => done(service.get_diagnostics()),
        _ => unreachable!("checked above"),
    }
}
