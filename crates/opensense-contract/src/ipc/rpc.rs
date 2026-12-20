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

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};

use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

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

const MAX_HEADER_LINE: usize = 8 * 1024;
const MAX_HEADER_COUNT: usize = 32;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Initial buffer cap when reading a message body incrementally.
const INITIAL_BODY_CAP: usize = 64 * 1024;

/// Reads one message's body; `None` at the end of the stream before a message starts.
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length: Option<usize> = None;
    let mut any = false;
    let mut headers = 0usize;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take((MAX_HEADER_LINE + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return if any {
                Err(io::ErrorKind::UnexpectedEof.into())
            } else {
                Ok(None)
            };
        }
        if line.len() > MAX_HEADER_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC header line exceeds maximum size",
            ));
        }
        if !line.ends_with(b"\n") {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        any = true;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        headers += 1;
        if headers > MAX_HEADER_COUNT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC message has too many headers",
            ));
        }
        let (name, value) = text
            .split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed IPC header"))?;
        if name.trim().eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate Content-Length header",
                ));
            }
            let parsed: usize = value
                .trim()
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header"))?;
            if parsed > MAX_MESSAGE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Content-Length exceeds maximum message size",
                ));
            }
            length = Some(parsed);
        }
    }
    let length =
        length.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a message without Content-Length"))?;
    let mut body = Vec::with_capacity(length.min(INITIAL_BODY_CAP));
    reader.by_ref().take(length as u64).read_to_end(&mut body)?;
    if body.len() != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

/// Writes one message (header and body together in a single write, so concurrent writers under one lock never
/// interleave and pipes take one kernel write instead of two).
pub fn write_message(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 48];
    let mut cursor = io::Cursor::new(&mut header[..]);
    write!(cursor, "Content-Length: {}\r\n\r\n", body.len())?;
    let header_len = cursor.position() as usize;
    let total = header_len + body.len();
    if total <= 4096 {
        let mut stack = [0u8; 4096];
        stack[..header_len].copy_from_slice(&header[..header_len]);
        stack[header_len..total].copy_from_slice(body);
        writer.write_all(&stack[..total])?;
    } else {
        let mut frame = Vec::with_capacity(total);
        frame.extend_from_slice(&header[..header_len]);
        frame.extend_from_slice(body);
        writer.write_all(&frame)?;
    }
    writer.flush()
}

/// Deserializes a JSON field that is present, preserving JSON `null` as `Some(RawValue("null"))` (while a missing
/// field stays `None` via `#[serde(default)]`).
fn deserialize_present_raw<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RpcErrorObject {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct IncomingMessage<'a> {
    #[serde(default, borrow)]
    id: Option<&'a RawValue>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default, borrow)]
    params: Option<&'a RawValue>,
    #[serde(default)]
    result: Option<Box<RawValue>>,
    #[serde(default)]
    error: Option<RpcErrorObject>,
}

type Pending = HashMap<u64, SyncSender<Result<Option<Box<RawValue>>, ServiceError>>>;

struct ClientShared {
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    pending: Mutex<Pending>,
    closed: Mutex<bool>,
    closed_changed: Condvar,
    events: EventHubRef,
}

type EventHubRef = Arc<EventHub>;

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
                    if let Ok(message) = serde_json::from_slice::<IncomingMessage<'_>>(&body) {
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

    fn receive(shared: &ClientShared, message: IncomingMessage<'_>) {
        if let Some(method) = message.method.as_deref() {
            if message.id.is_some() {
                return; // the service never calls the client
            }
            if let Some(raw_params) = message.params
                && let Some(event) = parse_event(method, raw_params)
            {
                shared.events.raise(&event);
            }
            return;
        }
        let Some(id) = message.id.and_then(|raw| raw.get().parse::<u64>().ok()) else {
            return;
        };
        let Some(waiter) = shared.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) else {
            return;
        };
        let outcome = match message.error {
            Some(error) => Err(ServiceError::Remote {
                code: error.code.unwrap_or(codes::INVOCATION_ERROR),
                message: error.message.unwrap_or_default(),
            }),
            None => Ok(message.result),
        };
        let _ = waiter.send(outcome);
    }

    /// The connection ended: the service stopped, the stream broke, or [`RpcClient::close`].
    pub fn is_closed(&self) -> bool {
        *self.shared.closed.lock().unwrap_or_else(|e| e.into_inner())
    }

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

    /// Calls `method` with `params` (serialized directly to JSON, e.g. a tuple, slice, or `Vec`) and waits for the answer.
    pub fn call<T: DeserializeOwned>(&self, method: &str, params: impl Serialize) -> ServiceResult<T> {
        #[derive(Serialize)]
        struct Request<'a, P: Serialize> {
            jsonrpc: &'static str,
            id: u64,
            method: &'a str,
            params: P,
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (send, receive): (SyncSender<_>, Receiver<_>) = mpsc::sync_channel(1);
        self.shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, send);
        let body = serde_json::to_vec(&Request {
            jsonrpc: "2.0",
            id,
            method,
            params,
        })
        .expect("contract types serialize");
        let sent = match self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(writer) => write_message(writer, &body).is_ok(),
            None => false,
        };
        if !sent {
            self.shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(ServiceError::Disconnected);
        }
        if self.is_closed() {
            if let Ok(outcome) = receive.try_recv() {
                let raw = outcome?;
                return decode_result(method, raw.as_deref());
            }
            self.shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(ServiceError::Disconnected);
        }
        let raw = receive.recv().unwrap_or(Err(ServiceError::Disconnected))?;
        decode_result(method, raw.as_deref())
    }
}

fn decode_result<T: DeserializeOwned>(method: &str, raw: Option<&RawValue>) -> ServiceResult<T> {
    let json = raw.map_or("null", RawValue::get);
    serde_json::from_str(json).map_err(|e| ServiceError::Protocol(format!("{method}: {e}")))
}

struct Base64Param<'a>(&'a [u8]);

impl Serialize for Base64Param<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        base64_bytes::serialize(self.0, serializer)
    }
}

/// Extracts the first argument of a JSON-RPC notification's `params` (array `[arg]` or object `{"x": arg}`).
fn first_param(raw: &RawValue) -> Option<&RawValue> {
    struct FirstParam;

    impl<'de> Visitor<'de> for FirstParam {
        type Value = Option<&'de RawValue>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("JSON-RPC notification params")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let first = seq.next_element::<&'de RawValue>()?;
            while seq.next_element::<de::IgnoredAny>()?.is_some() {}
            Ok(first)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let first = if map.next_key::<de::IgnoredAny>()?.is_some() {
                Some(map.next_value::<&'de RawValue>()?)
            } else {
                None
            };
            while map.next_entry::<de::IgnoredAny, de::IgnoredAny>()?.is_some() {}
            Ok(first)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw.get());
    de.deserialize_any(FirstParam).ok().flatten()
}

fn parse_event(method: &str, raw_params: &RawValue) -> Option<ServiceEvent> {
    let arg = first_param(raw_params)?.get();
    Some(match method {
        "TelemetryUpdated" => ServiceEvent::TelemetryUpdated(serde_json::from_str(arg).ok()?),
        "NoticeRaised" => ServiceEvent::NoticeRaised(serde_json::from_str(arg).ok()?),
        "Rebuilt" => ServiceEvent::Rebuilt(Box::new(serde_json::from_str(arg).ok()?)),
        "SettingsChanged" => ServiceEvent::SettingsChanged(Box::new(serde_json::from_str(arg).ok()?)),
        _ => return None,
    })
}

const NO_PARAMS: &[(); 0] = &[];

impl OpenSenseService for RpcClient {
    fn get_snapshot(&self) -> ServiceResult<super::EngineSnapshot> {
        self.call("GetSnapshotAsync", NO_PARAMS)
    }

    fn set_profile(&self, profile: &ControlProfile) -> ServiceResult<()> {
        self.call("SetProfileAsync", (profile,))
    }

    fn set_keyboard(&self, keyboard: &KeyboardSettings) -> ServiceResult<()> {
        self.call("SetKeyboardAsync", (keyboard,))
    }

    fn set_lighting(&self, lighting: &LightingConfig) -> ServiceResult<()> {
        self.call("SetLightingAsync", (lighting,))
    }

    fn set_overrides(&self, overrides: &CapabilityOverrides) -> ServiceResult<()> {
        self.call("SetOverridesAsync", (overrides,))
    }

    fn set_gpu_mode(&self, mode: GpuMode) -> ServiceResult<bool> {
        self.call("SetGpuModeAsync", (mode,))
    }

    fn start_dust_defender(&self) -> ServiceResult<DustDefenderStart> {
        self.call("StartDustDefenderAsync", NO_PARAMS)
    }

    fn set_power(&self, power: &PowerSettings) -> ServiceResult<()> {
        self.call("SetPowerAsync", (power,))
    }

    fn start_battery_calibration(&self) -> ServiceResult<CalibrationResult> {
        self.call("StartBatteryCalibrationAsync", NO_PARAMS)
    }

    fn stop_battery_calibration(&self) -> ServiceResult<()> {
        self.call("StopBatteryCalibrationAsync", NO_PARAMS)
    }

    fn read_battery_health(&self) -> ServiceResult<Option<BatteryHealth>> {
        self.call("ReadBatteryHealthAsync", NO_PARAMS)
    }

    fn set_boot_animation(&self, enabled: bool) -> ServiceResult<bool> {
        self.call("SetBootAnimationAsync", (enabled,))
    }

    fn get_boot_logo(&self) -> ServiceResult<BootLogoState> {
        self.call("GetBootLogoAsync", NO_PARAMS)
    }

    fn set_boot_logo(&self, image: &[u8]) -> ServiceResult<BootLogoResult> {
        self.call("SetBootLogoAsync", (Base64Param(image),))
    }

    fn restore_boot_logo(&self) -> ServiceResult<bool> {
        self.call("RestoreBootLogoAsync", NO_PARAMS)
    }

    fn read_keyboard(&self) -> ServiceResult<Option<KeyboardState>> {
        self.call("ReadKeyboardAsync", NO_PARAMS)
    }

    fn read_lighting(&self) -> ServiceResult<Option<BTreeMap<String, LightingSettings>>> {
        self.call("ReadLightingAsync", NO_PARAMS)
    }

    fn set_bios_access(&self, access: &BiosAccess) -> ServiceResult<()> {
        self.call("SetBiosAccessAsync", (access,))
    }

    fn read_bios_settings(&self) -> ServiceResult<Vec<BiosSetting>> {
        self.call("ReadBiosSettingsAsync", NO_PARAMS)
    }

    fn set_bios_setting(&self, name: &str, value: &str, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("SetBiosSettingAsync", (name, value, password))
    }

    fn load_bios_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("LoadBiosDefaultsAsync", (password,))
    }

    fn load_bios_user_defaults(&self, password: &str) -> ServiceResult<BiosChangeResult> {
        self.call("LoadBiosUserDefaultsAsync", (password,))
    }

    fn get_diagnostics(&self) -> ServiceResult<String> {
        self.call("GetDiagnosticsAsync", NO_PARAMS)
    }

    fn subscribe(&self, handler: EventHandler) -> Subscription {
        self.shared.events.subscribe(handler)
    }
}

/// How many messages may wait for a slow client before its events are dropped (answers always wait their turn).
const OUTGOING_LIMIT: usize = 1024;

/// Maximum number of RPC calls running concurrently for one client connection.
const MAX_CONCURRENT_CALLS: usize = 16;

/// Bounded reusable worker pool for one connection: spawns workers lazily up to `MAX_CONCURRENT_CALLS` and reuses
/// idle threads across calls instead of creating an OS thread per RPC request.
struct CallPool {
    shared: Arc<PoolShared>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

struct PoolShared {
    state: Mutex<PoolState>,
    changed: Condvar,
    service: Arc<dyn OpenSenseService>,
    outgoing: SyncSender<Vec<u8>>,
}

struct PoolState {
    queue: VecDeque<RequestEnvelope>,
    in_flight: usize,
    workers: usize,
    idle: usize,
    closed: bool,
}

impl CallPool {
    fn new(service: Arc<dyn OpenSenseService>, outgoing: SyncSender<Vec<u8>>) -> Self {
        Self {
            shared: Arc::new(PoolShared {
                state: Mutex::new(PoolState {
                    queue: VecDeque::new(),
                    in_flight: 0,
                    workers: 0,
                    idle: 0,
                    closed: false,
                }),
                changed: Condvar::new(),
                service,
                outgoing,
            }),
            handles: Vec::new(),
        }
    }

    fn submit(&mut self, request: RequestEnvelope) -> bool {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.in_flight >= MAX_CONCURRENT_CALLS {
            state = self.shared.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.in_flight += 1;
        state.queue.push_back(request);
        let need_worker = state.idle == 0 && state.workers < MAX_CONCURRENT_CALLS;
        if need_worker {
            state.workers += 1;
        }
        self.shared.changed.notify_one();
        drop(state);

        if need_worker {
            let shared = self.shared.clone();
            match std::thread::Builder::new()
                .name("OpenSense RPC call".into())
                .spawn(move || Self::worker_loop(shared))
            {
                Ok(handle) => self.handles.push(handle),
                Err(_) => {
                    let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.workers -= 1;
                    return false;
                }
            }
        }
        true
    }

    fn worker_loop(shared: Arc<PoolShared>) {
        loop {
            let request = {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(req) = state.queue.pop_front() {
                        break req;
                    }
                    if state.closed {
                        return;
                    }
                    state.idle += 1;
                    state = shared.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                    state.idle -= 1;
                }
            };
            if let Some(response) = respond(shared.service.as_ref(), &request) {
                let _ = shared.outgoing.send(response);
            }
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.in_flight -= 1;
            shared.changed.notify_all();
        }
    }

    fn shutdown(self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            self.shared.changed.notify_all();
        }
        for handle in self.handles {
            let _ = handle.join();
        }
    }
}

fn encode_notification<T: Serialize>(method: &'static str, payload: &T) -> Vec<u8> {
    #[derive(Serialize)]
    struct Notification<'a, P: Serialize> {
        jsonrpc: &'static str,
        method: &'static str,
        params: (&'a P,),
    }
    serde_json::to_vec(&Notification {
        jsonrpc: "2.0",
        method,
        params: (payload,),
    })
    .expect("contract types serialize")
}

#[derive(Deserialize)]
struct RequestEnvelope {
    #[serde(default, deserialize_with = "deserialize_present_raw")]
    id: Option<Box<RawValue>>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Box<RawValue>>,
}

#[derive(Serialize)]
struct SuccessResponse<'a, T: Serialize> {
    jsonrpc: &'static str,
    id: &'a RawValue,
    result: T,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: i64,
    message: &'a str,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    jsonrpc: &'static str,
    id: Option<&'a RawValue>,
    error: ErrorBody<'a>,
}

fn encode_error(id: Option<&RawValue>, code: i64, message: &str) -> Vec<u8> {
    serde_json::to_vec(&ErrorResponse {
        jsonrpc: "2.0",
        id,
        error: ErrorBody { code, message },
    })
    .expect("error response serializes")
}

/// Serves `service` to one client until the client goes (its stream ends) or the stream breaks. Calls run on reusable
/// worker threads, as StreamJsonRpc runs them concurrently, so a slow call never holds up events; answers and events go
/// out through one writer thread, so a client that stops reading never blocks the engine's threads.
pub fn serve<R, W>(service: Arc<dyn OpenSenseService>, reader: R, writer: W)
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (outgoing, queue) = mpsc::sync_channel::<Vec<u8>>(OUTGOING_LIMIT);
    let Ok(writing) = std::thread::Builder::new()
        .name("OpenSense RPC writer".into())
        .spawn(move || {
            let mut writer = writer;
            for body in queue {
                if write_message(&mut writer, &body).is_err() {
                    break;
                }
            }
        })
    else {
        return;
    };

    let events = outgoing.clone();
    let subscription = service.subscribe(Arc::new(move |event: &ServiceEvent| {
        let body = match event {
            ServiceEvent::TelemetryUpdated(t) => encode_notification(event.name(), t),
            ServiceEvent::NoticeRaised(n) => encode_notification(event.name(), n),
            ServiceEvent::Rebuilt(s) => encode_notification(event.name(), s.as_ref()),
            ServiceEvent::SettingsChanged(s) => encode_notification(event.name(), s.as_ref()),
        };
        match events.try_send(body) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }));

    let mut pool = CallPool::new(service, outgoing.clone());
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    while let Ok(Some(body)) = read_message(&mut reader) {
        let request: RequestEnvelope = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                let error = encode_error(None, codes::PARSE_ERROR, &e.to_string());
                if outgoing.try_send(error).is_err() {
                    break;
                }
                continue;
            }
        };
        if !pool.submit(request) {
            break;
        }
    }
    pool.shutdown();
    drop(subscription);
    drop(outgoing);
    let _ = writing.join();
}

/// The answer to one message; `None` for a notification (such as StreamJsonRpc's `$/cancelRequest`, which needs none).
fn respond(service: &dyn OpenSenseService, request: &RequestEnvelope) -> Option<Vec<u8>> {
    let id = request.id.as_deref();
    let Some(method) = request.method.as_deref() else {
        return id.map(|id| encode_error(Some(id), codes::INVALID_REQUEST, "A request without a method."));
    };
    let id = id?;
    let params = RawParams::parse(request.params.as_deref());
    Some(match dispatch(service, id, method, &params) {
        Ok(encoded) => encoded,
        Err((code, message)) => encode_error(Some(id), code, &message),
    })
}

/// A call's arguments, by position or by name (the C# parameter names), borrowed directly from the raw JSON.
enum RawParams<'a> {
    Empty,
    Positional(Vec<&'a RawValue>),
    Named(Vec<(String, &'a RawValue)>),
}

impl<'a> RawParams<'a> {
    fn parse(raw: Option<&'a RawValue>) -> Self {
        let Some(raw) = raw else {
            return Self::Empty;
        };
        struct ParamsVisitor;

        impl<'de> Visitor<'de> for ParamsVisitor {
            type Value = RawParams<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON-RPC params array or object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(RawParams::Empty)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(v) = seq.next_element::<&'de RawValue>()? {
                    items.push(v);
                }
                Ok(if items.is_empty() {
                    RawParams::Empty
                } else {
                    RawParams::Positional(items)
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((k, v)) = map.next_entry::<String, &'de RawValue>()? {
                    entries.push((k, v));
                }
                Ok(if entries.is_empty() {
                    RawParams::Empty
                } else {
                    RawParams::Named(entries)
                })
            }
        }

        let mut de = serde_json::Deserializer::from_str(raw.get());
        de.deserialize_any(ParamsVisitor).unwrap_or(Self::Empty)
    }

    fn count(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Positional(items) => items.len(),
            Self::Named(named) => named.len(),
        }
    }

    fn get<T: DeserializeOwned>(&self, index: usize, name: &str) -> Result<T, (i64, String)> {
        let raw = match self {
            Self::Empty => None,
            Self::Positional(items) => items.get(index).copied(),
            Self::Named(named) => named
                .iter()
                .find(|(key, _)| key == name)
                .or_else(|| named.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)))
                .map(|(_, value)| *value),
        };
        let raw = raw.ok_or_else(|| (codes::INVALID_PARAMS, format!("The argument '{name}' is missing.")))?;
        serde_json::from_str(raw.get()).map_err(|e| (codes::INVALID_PARAMS, format!("The argument '{name}': {e}")))
    }
}

#[derive(Deserialize)]
struct Base64Bytes(#[serde(with = "base64_bytes")] Vec<u8>);

fn dispatch(
    service: &dyn OpenSenseService,
    id: &RawValue,
    method: &str,
    params: &RawParams<'_>,
) -> Result<Vec<u8>, (i64, String)> {
    fn done<T: Serialize>(id: &RawValue, result: ServiceResult<T>) -> Result<Vec<u8>, (i64, String)> {
        match result {
            Ok(value) => Ok(serde_json::to_vec(&SuccessResponse {
                jsonrpc: "2.0",
                id,
                result: value,
            })
            .expect("contract types serialize")),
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
        "GetSnapshot" => done(id, service.get_snapshot()),
        "SetProfile" => done(id, service.set_profile(&params.get(0, "profile")?)),
        "SetKeyboard" => done(id, service.set_keyboard(&params.get(0, "keyboard")?)),
        "SetLighting" => done(id, service.set_lighting(&params.get(0, "lighting")?)),
        "SetOverrides" => done(id, service.set_overrides(&params.get(0, "capabilityOverrides")?)),
        "SetGpuMode" => done(id, service.set_gpu_mode(params.get(0, "mode")?)),
        "StartDustDefender" => done(id, service.start_dust_defender()),
        "SetPower" => done(id, service.set_power(&params.get(0, "power")?)),
        "StartBatteryCalibration" => done(id, service.start_battery_calibration()),
        "StopBatteryCalibration" => done(id, service.stop_battery_calibration()),
        "ReadBatteryHealth" => done(id, service.read_battery_health()),
        "SetBootAnimation" => done(id, service.set_boot_animation(params.get(0, "enabled")?)),
        "GetBootLogo" => done(id, service.get_boot_logo()),
        "SetBootLogo" => {
            let image: Base64Bytes = params.get(0, "image")?;
            done(id, service.set_boot_logo(&image.0))
        }
        "RestoreBootLogo" => done(id, service.restore_boot_logo()),
        "ReadKeyboard" => done(id, service.read_keyboard()),
        "ReadLighting" => done(id, service.read_lighting()),
        "SetBiosAccess" => done(id, service.set_bios_access(&params.get(0, "access")?)),
        "ReadBiosSettings" => done(id, service.read_bios_settings()),
        "SetBiosSetting" => {
            let name: String = params.get(0, "name")?;
            let value: String = params.get(1, "value")?;
            let password: String = params.get(2, "password")?;
            done(id, service.set_bios_setting(&name, &value, &password))
        }
        "LoadBiosDefaults" => done(id, service.load_bios_defaults(&params.get::<String>(0, "password")?)),
        "LoadBiosUserDefaults" => done(
            id,
            service.load_bios_user_defaults(&params.get::<String>(0, "password")?),
        ),
        "GetDiagnostics" => done(id, service.get_diagnostics()),
        _ => unreachable!("checked above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn read_message_rejects_oversized_header_line() {
        let oversized = format!(
            "X-Pad: {}\r\nContent-Length: 2\r\n\r\n{{}}",
            "a".repeat(MAX_HEADER_LINE)
        );
        let mut cursor = Cursor::new(oversized.into_bytes());
        let err = read_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_message_rejects_too_many_headers() {
        let mut raw = String::new();
        for i in 0..=MAX_HEADER_COUNT {
            raw.push_str(&format!("X-H{i}: v\r\n"));
        }
        raw.push_str("Content-Length: 2\r\n\r\n{}");
        let mut cursor = Cursor::new(raw.into_bytes());
        let err = read_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_message_rejects_duplicate_content_length() {
        let raw = b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}";
        let mut cursor = Cursor::new(&raw[..]);
        let err = read_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_message_rejects_malformed_and_non_numeric_headers() {
        let mut cursor = Cursor::new(&b"Content-Length: nope\r\n\r\n{}"[..]);
        assert_eq!(
            read_message(&mut cursor).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut cursor = Cursor::new(&b"MalformedHeaderWithoutColon\r\nContent-Length: 2\r\n\r\n{}"[..]);
        assert_eq!(
            read_message(&mut cursor).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn read_message_rejects_oversized_content_length() {
        let raw = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
        let mut cursor = Cursor::new(raw.into_bytes());
        let err = read_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_message_returns_unexpected_eof_on_truncated_body() {
        let raw = b"Content-Length: 100000\r\n\r\n{}";
        let mut cursor = Cursor::new(&raw[..]);
        let err = read_message(&mut cursor).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
}
