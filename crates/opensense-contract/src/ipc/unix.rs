//! The Unix domain socket between the OpenSense daemon and its clients (`/run/opensense/opensense.sock`), carrying
//! [`super::rpc`].
//!
//! The daemon creates the socket with mode `0o666` so any local desktop user can connect (matching the Windows named
//! pipe's authenticated-users ACL; filesystem sockets are never reachable over the network). Clients verify the peer
//! via `SO_PEERCRED`: on [`DEFAULT_SOCKET_PATH`] the peer must be uid 0 (root), matching the LocalSystem check on
//! Windows; on custom or test socket paths the peer must be uid 0 or the caller's own effective uid.

use std::fs;
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::OpenSenseService;
use super::rpc::{self, RpcClient};

/// Default filesystem path for the OpenSense daemon's Unix domain socket.
pub const DEFAULT_SOCKET_PATH: &str = "/run/opensense/opensense.sock";

/// Returns `$OPENSENSE_SOCKET` when set and non-empty, otherwise [`DEFAULT_SOCKET_PATH`].
pub fn socket_path() -> PathBuf {
    std::env::var_os("OPENSENSE_SOCKET")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH), PathBuf::from)
}

fn set_fd_flags(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open file descriptor owned by the caller.
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) == -1 {
            return Err(io::Error::last_os_error());
        }
        let status_flags = libc::fcntl(fd, libc::F_GETFL);
        if status_flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, status_flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Non-blocking self-pipe used to wake `poll(2)` immediately when [`UnixServer::stop`] is called.
struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakePipe {
    fn new() -> io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` points to two writable `c_int` slots populated on success.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe(2)` succeeded and returned two newly opened unique file descriptors.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: as above.
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_fd_flags(read_fd.as_raw_fd())?;
        set_fd_flags(write_fd.as_raw_fd())?;
        Ok(Self { read_fd, write_fd })
    }

    fn wake(&self) {
        let byte = [1u8; 1];
        // SAFETY: `write_fd` is valid and non-blocking; EAGAIN means a wakeup byte is already queued.
        unsafe {
            let _ = libc::write(self.write_fd.as_raw_fd(), byte.as_ptr().cast::<libc::c_void>(), 1);
        }
    }
}

/// Removes the socket file when [`UnixServer::run`] exits.
struct SocketGuard<'a>(&'a Path);

impl Drop for SocketGuard<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

/// Writer wrapper that shuts down both directions of the underlying socket when dropped (for example via
/// [`RpcClient::close`]), waking the cloned reader thread immediately and signaling EOF to the peer.
struct ShutdownOnDrop(UnixStream);

impl Write for ShutdownOnDrop {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// Serves [`OpenSenseService`] over a Unix domain socket to any number of concurrent local clients.
pub struct UnixServer {
    path: PathBuf,
    wake: WakePipe,
    stopping: AtomicBool,
    clients: Mutex<Vec<Weak<UnixStream>>>,
}

impl UnixServer {
    pub fn new() -> io::Result<Arc<UnixServer>> {
        Self::at(socket_path())
    }

    pub fn at(path: impl Into<PathBuf>) -> io::Result<Arc<UnixServer>> {
        Ok(Arc::new(UnixServer {
            path: path.into(),
            wake: WakePipe::new()?,
            stopping: AtomicBool::new(false),
            clients: Mutex::new(Vec::new()),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accepts clients until [`UnixServer::stop`], then disconnects them and removes the socket file. Fails with
    /// [`io::ErrorKind::AddrInUse`] when another live server already owns the socket; stale socket files are removed
    /// automatically before binding.
    pub fn run(&self, service: Arc<dyn OpenSenseService>) -> io::Result<()> {
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        self.prepare_socket_path()?;
        if self.stopping.load(Ordering::SeqCst) {
            return Ok(());
        }

        let listener = UnixListener::bind(&self.path)?;
        let _socket_guard = SocketGuard(&self.path);
        fs::set_permissions(&self.path, fs::Permissions::from_mode(0o666))?;
        listener.set_nonblocking(true)?;

        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        let mut pollfds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.wake.read_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let mut result = Ok(());
        'accept: while !self.stopping.load(Ordering::SeqCst) {
            pollfds[0].revents = 0;
            pollfds[1].revents = 0;
            // SAFETY: `pollfds` holds two open file descriptors for the lifetime of this loop.
            let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                result = Err(err);
                break;
            }
            if self.stopping.load(Ordering::SeqCst) || (pollfds[1].revents & libc::POLLIN) != 0 {
                break;
            }
            if (pollfds[0].revents & libc::POLLIN) != 0 {
                loop {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            if self.stopping.load(Ordering::SeqCst) {
                                let _ = stream.shutdown(Shutdown::Both);
                                break 'accept;
                            }
                            if let Err(err) = self.spawn_client(stream, &service, &mut workers) {
                                result = Err(err);
                                break 'accept;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
                        Err(e) => {
                            result = Err(e);
                            break 'accept;
                        }
                    }
                }
            } else if (pollfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                result = Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Unix socket listener failed",
                ));
                break;
            }
        }

        for client in self.clients.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            if let Some(stream) = client.upgrade() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        result
    }

    fn prepare_socket_path(&self) -> io::Result<()> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("{} already exists and is not a socket", self.path.display()),
            ));
        }
        match UnixStream::connect(&self.path) {
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another OpenSense daemon is already listening",
            )),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "another OpenSense daemon is already listening",
            )),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(rm_err) if rm_err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(rm_err) => Err(rm_err),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn spawn_client(
        &self,
        stream: UnixStream,
        service: &Arc<dyn OpenSenseService>,
        workers: &mut Vec<JoinHandle<()>>,
    ) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        let shared = Arc::new(stream);
        let reader = shared.try_clone()?;
        let writer = shared.try_clone()?;
        {
            let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            clients.retain(|c| c.strong_count() > 0);
            clients.push(Arc::downgrade(&shared));
        }
        let service = service.clone();
        workers.retain(|w| !w.is_finished());
        workers.push(
            std::thread::Builder::new()
                .name("OpenSense unix client".into())
                .spawn(move || {
                    rpc::serve(service, reader, writer);
                    let _ = shared.shutdown(Shutdown::Both);
                })?,
        );
        Ok(())
    }

    /// Stops accepting clients and disconnects those connected; [`UnixServer::run`] then removes the socket file and
    /// returns.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.wake.wake();
        for client in self.clients.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if let Some(stream) = client.upgrade() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }
}

/// Connects to the running daemon at [`socket_path`], retrying until `timeout` if the socket is still starting up.
pub fn connect(timeout: Duration) -> io::Result<RpcClient> {
    connect_at(&socket_path(), timeout)
}

/// Connects to the Unix domain socket at `path`, verifying peer credentials via `SO_PEERCRED`, and starts an
/// [`RpcClient`] over it.
pub fn connect_at(path: &Path, timeout: Duration) -> io::Result<RpcClient> {
    let deadline = Instant::now().checked_add(timeout);
    let stream = loop {
        match UnixStream::connect(path) {
            Ok(stream) => break stream,
            Err(err) if is_retryable_connect_error(&err) => {
                let remaining = deadline
                    .map(|d| d.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_millis(20));
                if remaining.is_zero() {
                    return Err(err);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(err) => return Err(err),
        }
    };

    verify_peer(path, &stream)?;
    stream.set_nonblocking(false)?;
    let reader = stream.try_clone()?;
    let client = RpcClient::start(reader, ShutdownOnDrop(stream));
    Arc::into_inner(client).ok_or_else(|| io::Error::other("fresh RPC client unexpectedly shared"))
}

fn is_retryable_connect_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
    ) || err.raw_os_error() == Some(libc::EAGAIN)
}

fn verify_peer(path: &Path, stream: &UnixStream) -> io::Result<()> {
    let uid = peer_uid(stream)?;
    let is_default_path = path.components().eq(Path::new(DEFAULT_SOCKET_PATH).components());
    if is_default_path {
        if uid != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} peer uid {uid} is not root (uid 0); another program may be posing as OpenSense",
                    path.display()
                ),
            ));
        }
        return Ok(());
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if uid != 0 && uid != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} peer uid {uid} is neither root nor current user (uid {euid})",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` is initialized and `len` holds its byte size; `stream` keeps the fd open for the call.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if (len as usize) < size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short SO_PEERCRED response",
        ));
    }
    Ok(cred.uid)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn peer_uid(_stream: &UnixStream) -> io::Result<libc::uid_t> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SO_PEERCRED is not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::bios::{BiosAccess, BiosChangeResult, BiosSetting};
    use crate::boot::{BootLogoResult, BootLogoState};
    use crate::control::{
        CalibrationResult, ControlProfile, KeyboardSettings, KeyboardState, PowerSettings,
    };
    use crate::hardware::{BatteryHealth, CapabilityOverrides, DustDefenderStart, GpuMode};
    use crate::ipc::{EngineSnapshot, EventHandler, EventHub, ServiceError, ServiceEvent, ServiceResult, Subscription};
    use crate::lighting::{LightingConfig, LightingSettings};
    use crate::settings::MachineSettings;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempSocket {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempSocket {
        fn new() -> Self {
            let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            // Keep path short to stay well under the ~108-byte sun_path limit.
            let dir = std::env::temp_dir().join(format!("os-{}-{id}-{unique}", std::process::id()));
            let path = dir.join("s.sock");
            Self { dir, path }
        }
    }

    impl Drop for TempSocket {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    struct MockService {
        events: Arc<EventHub>,
        snapshot: Mutex<EngineSnapshot>,
    }

    impl MockService {
        fn new(engine_version: &str) -> Arc<Self> {
            Arc::new(Self {
                events: EventHub::new(),
                snapshot: Mutex::new(EngineSnapshot {
                    engine_version: engine_version.to_owned(),
                    ..Default::default()
                }),
            })
        }

        fn emit(&self, event: &ServiceEvent) {
            self.events.raise(event);
        }
    }

    impl OpenSenseService for MockService {
        fn get_snapshot(&self) -> ServiceResult<EngineSnapshot> {
            Ok(self.snapshot.lock().unwrap().clone())
        }

        fn set_profile(&self, profile: &ControlProfile) -> ServiceResult<()> {
            let mut snap = self.snapshot.lock().unwrap();
            snap.settings.profile = profile.clone();
            Ok(())
        }

        fn set_keyboard(&self, _keyboard: &KeyboardSettings) -> ServiceResult<()> {
            Ok(())
        }

        fn set_lighting(&self, _lighting: &LightingConfig) -> ServiceResult<()> {
            Ok(())
        }

        fn set_overrides(&self, _overrides: &CapabilityOverrides) -> ServiceResult<()> {
            Ok(())
        }

        fn set_gpu_mode(&self, _mode: GpuMode) -> ServiceResult<bool> {
            Ok(true)
        }

        fn start_dust_defender(&self) -> ServiceResult<DustDefenderStart> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn set_power(&self, _power: &PowerSettings) -> ServiceResult<()> {
            Ok(())
        }

        fn start_battery_calibration(&self) -> ServiceResult<CalibrationResult> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn stop_battery_calibration(&self) -> ServiceResult<()> {
            Ok(())
        }

        fn read_battery_health(&self) -> ServiceResult<Option<BatteryHealth>> {
            Ok(None)
        }

        fn set_boot_animation(&self, enabled: bool) -> ServiceResult<bool> {
            Ok(enabled)
        }

        fn get_boot_logo(&self) -> ServiceResult<BootLogoState> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn set_boot_logo(&self, _image: &[u8]) -> ServiceResult<BootLogoResult> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn restore_boot_logo(&self) -> ServiceResult<bool> {
            Ok(false)
        }

        fn read_keyboard(&self) -> ServiceResult<Option<KeyboardState>> {
            Ok(None)
        }

        fn read_lighting(&self) -> ServiceResult<Option<BTreeMap<String, LightingSettings>>> {
            Ok(None)
        }

        fn set_bios_access(&self, _access: &BiosAccess) -> ServiceResult<()> {
            Ok(())
        }

        fn read_bios_settings(&self) -> ServiceResult<Vec<BiosSetting>> {
            Ok(Vec::new())
        }

        fn set_bios_setting(&self, _name: &str, _value: &str, _password: &str) -> ServiceResult<BiosChangeResult> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn load_bios_defaults(&self, _password: &str) -> ServiceResult<BiosChangeResult> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn load_bios_user_defaults(&self, _password: &str) -> ServiceResult<BiosChangeResult> {
            Err(ServiceError::Failed("not implemented".into()))
        }

        fn get_diagnostics(&self) -> ServiceResult<String> {
            Ok("diag-ok".to_owned())
        }

        fn subscribe(&self, handler: EventHandler) -> Subscription {
            self.events.subscribe(handler)
        }
    }

    fn start_server(path: &Path, service: Arc<MockService>) -> (Arc<UnixServer>, JoinHandle<io::Result<()>>) {
        let server = UnixServer::at(path).unwrap();
        assert_eq!(server.path(), path);
        let run_server = server.clone();
        let handle = std::thread::spawn(move || run_server.run(service));
        (server, handle)
    }

    #[test]
    fn round_trip_calls_and_event_streaming() {
        let sock = TempSocket::new();
        let service = MockService::new("1.2.3-test");
        let (server, thread) = start_server(&sock.path, service.clone());

        let client = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        let mode = fs::metadata(&sock.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o666);

        let (tx, rx) = mpsc::channel();
        let _sub = client.subscribe(Arc::new(move |ev: &ServiceEvent| {
            let _ = tx.send(ev.clone());
        }));

        let snap = client.get_snapshot().unwrap();
        assert_eq!(snap.engine_version, "1.2.3-test");
        assert!(client.set_boot_animation(true).unwrap());
        assert!(!client.set_boot_animation(false).unwrap());
        assert_eq!(client.get_diagnostics().unwrap(), "diag-ok");

        let profile = ControlProfile {
            auto_boost: !ControlProfile::default().auto_boost,
            ..Default::default()
        };
        client.set_profile(&profile).unwrap();
        assert_eq!(client.get_snapshot().unwrap().settings.profile.auto_boost, profile.auto_boost);

        let event = ServiceEvent::SettingsChanged(Box::new(MachineSettings {
            profile,
            ..Default::default()
        }));
        service.emit(&event);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), event);

        let rebuilt = ServiceEvent::Rebuilt(Box::new(EngineSnapshot {
            engine_version: "rebuilt".to_owned(),
            ..Default::default()
        }));
        service.emit(&rebuilt);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), rebuilt);

        client.close();
        client.wait_closed();
        server.stop();
        thread.join().unwrap().unwrap();
        assert!(!sock.path.exists());
    }

    #[test]
    fn multiple_concurrent_clients_receive_events() {
        let sock = TempSocket::new();
        let service = MockService::new("multi");
        let (server, thread) = start_server(&sock.path, service.clone());

        let c1 = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        let c2 = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        let c3 = connect_at(&sock.path, Duration::from_secs(2)).unwrap();

        let (tx1, rx1) = mpsc::channel();
        let (tx2, rx2) = mpsc::channel();
        let (tx3, rx3) = mpsc::channel();
        let _s1 = c1.subscribe(Arc::new(move |ev: &ServiceEvent| {
            let _ = tx1.send(ev.clone());
        }));
        let _s2 = c2.subscribe(Arc::new(move |ev: &ServiceEvent| {
            let _ = tx2.send(ev.clone());
        }));
        let _s3 = c3.subscribe(Arc::new(move |ev: &ServiceEvent| {
            let _ = tx3.send(ev.clone());
        }));

        // Ensure all three server-side RPC threads have subscribed before emitting.
        assert_eq!(c1.get_snapshot().unwrap().engine_version, "multi");
        assert_eq!(c2.get_snapshot().unwrap().engine_version, "multi");
        assert_eq!(c3.get_snapshot().unwrap().engine_version, "multi");

        let ev = ServiceEvent::SettingsChanged(Box::default());
        service.emit(&ev);
        assert_eq!(rx1.recv_timeout(Duration::from_secs(2)).unwrap(), ev);
        assert_eq!(rx2.recv_timeout(Duration::from_secs(2)).unwrap(), ev);
        assert_eq!(rx3.recv_timeout(Duration::from_secs(2)).unwrap(), ev);

        server.stop();
        c1.wait_closed();
        c2.wait_closed();
        c3.wait_closed();
        thread.join().unwrap().unwrap();
    }

    #[test]
    fn stop_disconnects_clients_and_removes_socket() {
        let sock = TempSocket::new();
        let service = MockService::new("stop-test");
        let (server, thread) = start_server(&sock.path, service);

        let client = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        assert_eq!(client.get_snapshot().unwrap().engine_version, "stop-test");
        assert!(sock.path.exists());

        server.stop();
        thread.join().unwrap().unwrap();
        client.wait_closed();

        assert!(client.is_closed());
        assert_eq!(client.get_snapshot().unwrap_err(), ServiceError::Disconnected);
        assert!(!sock.path.exists());
    }

    #[test]
    fn second_server_on_live_socket_fails_with_addr_in_use() {
        let sock = TempSocket::new();
        let service = MockService::new("first");
        let (server1, thread1) = start_server(&sock.path, service.clone());

        let client = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        assert_eq!(client.get_snapshot().unwrap().engine_version, "first");

        let server2 = UnixServer::at(&sock.path).unwrap();
        let err = server2.run(service).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);

        // Original server and its socket file remain alive and usable.
        assert_eq!(client.get_snapshot().unwrap().engine_version, "first");

        client.close();
        client.wait_closed();
        server1.stop();
        thread1.join().unwrap().unwrap();
        assert!(!sock.path.exists());
    }

    #[test]
    fn stale_socket_file_is_recovered() {
        let sock = TempSocket::new();
        fs::create_dir_all(&sock.dir).unwrap();
        {
            // Bind then drop without unlinking to simulate a crashed daemon leaving a stale socket file.
            let _stale = UnixListener::bind(&sock.path).unwrap();
        }
        assert!(sock.path.exists());

        let service = MockService::new("recovered");
        let (server, thread) = start_server(&sock.path, service);

        let client = connect_at(&sock.path, Duration::from_secs(2)).unwrap();
        assert_eq!(client.get_snapshot().unwrap().engine_version, "recovered");

        client.close();
        client.wait_closed();
        server.stop();
        thread.join().unwrap().unwrap();
        assert!(!sock.path.exists());
    }
}
