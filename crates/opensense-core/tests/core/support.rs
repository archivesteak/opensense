//! What the engine-level tests share: a temporary folder, the engine behind the real JSON-RPC stack over an in-memory
//! stream (C#'s `IpcTests.Serve`), and waiting for its events.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use opensense_contract::ipc::memory::duplex;
use opensense_contract::ipc::rpc::{RpcClient, serve};
use opensense_contract::ipc::{OpenSenseService, ServiceEvent, Subscription};
use opensense_core::engine::OpenSenseEngine;
use opensense_core::time::{Delay, TimeProvider};

use crate::fakes::lock;
use crate::simulated::SimulatedMachine;

pub const TIMEOUT: Duration = Duration::from_secs(10);

/// A folder of its own under the temporary folder, deleted when dropped.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = format!(
            "{nanos:x}-{}-{:x}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join("OpenSense.Tests").join(name);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Serves `engine` over an in-memory stream and connects a client to it.
pub fn serve_engine(engine: &Arc<OpenSenseEngine>) -> (Arc<RpcClient>, JoinHandle<()>) {
    let ((server_reader, server_writer), (client_reader, client_writer)) = duplex();
    let service: Arc<dyn OpenSenseService> = engine.clone();
    let server = std::thread::spawn(move || serve(service, server_reader, server_writer));
    (RpcClient::start(client_reader, client_writer), server)
}

/// A simulated laptop's engine, started, and a client talking to it over the real JSON-RPC stack.
pub struct Harness {
    pub machine: Arc<SimulatedMachine>,
    pub engine: Arc<OpenSenseEngine>,
    pub client: Arc<RpcClient>,
    server: Option<JoinHandle<()>>,
    pub dir: TempDir,
}

impl Harness {
    pub fn start(machine: SimulatedMachine) -> Harness {
        let dir = TempDir::new();
        Harness::start_in(machine, dir)
    }

    /// With the settings in `dir` (which a test may have filled first).
    pub fn start_in(machine: SimulatedMachine, dir: TempDir) -> Harness {
        let machine = machine.share();
        let engine = OpenSenseEngine::new(machine.boxed(), dir.join("settings.json"));
        engine.start();
        let (client, server) = serve_engine(&engine);
        Harness {
            machine,
            engine,
            client,
            server: Some(server),
            dir,
        }
    }

    pub fn service(&self) -> &dyn OpenSenseService {
        &*self.client
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.client.close();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        self.engine.shutdown();
    }
}

/// The events `service` raises from now on.
pub fn events(service: &dyn OpenSenseService) -> (Subscription, Receiver<ServiceEvent>) {
    let (sender, receiver) = mpsc::channel();
    let sender = Mutex::new(sender);
    let subscription = service.subscribe(Arc::new(move |event: &ServiceEvent| {
        let _ = lock(&sender).send(event.clone());
    }));
    (subscription, receiver)
}

/// The first event `pick` takes within [`TIMEOUT`].
pub fn wait_for<T>(events: &Receiver<ServiceEvent>, mut pick: impl FnMut(&ServiceEvent) -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let event = events.recv_timeout(left).ok()?;
        if let Some(value) = pick(&event) {
            return Some(value);
        }
    }
}

/// Waits up to `timeout` for `condition`.
pub fn spin_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if condition() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A clock for the services' delays that only moves when the test moves it (C#'s `FakeTimeProvider`).
pub struct FakeTime {
    elapsed: Arc<Mutex<Duration>>,
}

impl FakeTime {
    pub fn new() -> Arc<FakeTime> {
        Arc::new(FakeTime {
            elapsed: Arc::new(Mutex::new(Duration::ZERO)),
        })
    }

    pub fn advance(&self, by: Duration) {
        *lock(&self.elapsed) += by;
    }

    pub fn provider(self: &Arc<Self>) -> Arc<dyn TimeProvider> {
        self.clone()
    }
}

impl TimeProvider for FakeTime {
    fn delay(&self, duration: Duration) -> Delay {
        let until = *lock(&self.elapsed) + duration;
        let elapsed = self.elapsed.clone();
        Delay::new(move |token| {
            loop {
                if token.is_cancelled() {
                    return false;
                }
                if *lock(&elapsed) >= until {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    }

    fn now(&self) -> opensense_contract::DateTime {
        let start: opensense_contract::DateTime = "2000-01-01T00:00:00Z".parse().unwrap();
        opensense_core::time::add(start, *lock(&self.elapsed))
    }
}

/// Made-up pictures with just the headers the boot logo checks read (C#'s `Pictures`).
pub mod pictures {
    pub fn gif(width: u16, height: u16) -> Vec<u8> {
        gif_version(width, height, "GIF89a")
    }

    pub fn gif_version(width: u16, height: u16, version: &str) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        data[..6].copy_from_slice(version.as_bytes());
        data[6..8].copy_from_slice(&width.to_le_bytes());
        data[8..10].copy_from_slice(&height.to_le_bytes());
        data[10] = 0xF7; // global colour table of 256 entries
        data
    }

    /// The parts of a JPEG [`jpeg_with`] lets a test change.
    pub struct Jpeg {
        pub components: u8,
        pub frame: u8,
        pub precision: u8,
        pub sampling: u8,
        /// The quantization table's precision and number.
        pub table: u8,
        /// Adds this to the components' ids in the scan (1, 2, 3).
        pub scan_ids: u8,
        /// Bytes after EOI.
        pub after: Vec<u8>,
    }

    impl Default for Jpeg {
        fn default() -> Self {
            Jpeg {
                components: 3,
                frame: 0xC0,
                precision: 8,
                sampling: 0x11,
                table: 0,
                scan_ids: 0,
                after: Vec::new(),
            }
        }
    }

    pub fn jpeg(width: u16, height: u16) -> Vec<u8> {
        jpeg_with(width, height, Jpeg::default())
    }

    /// SOI, a JFIF APP0 segment, a quantization table, a frame header of kind `frame`, a Huffman table, a scan of all
    /// components with a few bytes of data (a stuffed FF and a restart among them), and EOI.
    pub fn jpeg_with(width: u16, height: u16, j: Jpeg) -> Vec<u8> {
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        data.extend_from_slice(b"JFIF\0");
        data.extend_from_slice(&[0; 9]);
        data.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, j.table]);
        data.extend_from_slice(&[1; 64]);
        let length = 8 + 3 * j.components as u16;
        data.extend_from_slice(&[0xFF, j.frame, (length >> 8) as u8, length as u8, j.precision]);
        data.extend_from_slice(&[
            (height >> 8) as u8,
            height as u8,
            (width >> 8) as u8,
            width as u8,
            j.components,
        ]);
        for c in 1..=j.components {
            data.extend_from_slice(&[c, j.sampling, 0x00]);
        }
        data.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x00, 1]); // DC table 0: one code of one bit
        data.extend_from_slice(&[0; 15]);
        data.push(0);
        let length = 6 + 2 * j.components as u16;
        data.extend_from_slice(&[0xFF, 0xDA, (length >> 8) as u8, length as u8, j.components]);
        for c in 1..=j.components {
            data.extend_from_slice(&[c + j.scan_ids, 0x00]);
        }
        data.extend_from_slice(&[0, 63, 0]);
        data.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, 0xFF, 0xD9]);
        data.extend_from_slice(&j.after);
        data
    }
}

/// A simulated laptop's engine, started, used directly as a portable app uses it.
pub struct Started {
    pub machine: Arc<SimulatedMachine>,
    pub engine: Arc<OpenSenseEngine>,
    /// Removed after the engine has stopped (fields drop after `Drop::drop`).
    _dir: TempDir,
}

impl Started {
    pub fn new(machine: SimulatedMachine) -> Started {
        Started::new_in(machine, TempDir::new())
    }

    pub fn new_in(machine: SimulatedMachine, dir: TempDir) -> Started {
        let machine = machine.share();
        let engine = OpenSenseEngine::new(machine.boxed(), dir.join("settings.json"));
        engine.start();
        Started {
            machine,
            engine,
            _dir: dir,
        }
    }

    pub fn service(&self) -> &dyn OpenSenseService {
        &*self.engine
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}
