//! The OpenSense Linux daemon: owns the laptop's firmware (via `opensense-wmi` / sysfs / hwmon) and serves desktop
//! clients over a Unix domain socket, so the desktop app needs no root rights.
//!
//! Managed by systemd (`Type=notify`, `opensensed.service`), or run interactively with `--simulate` for development
//! and WSL2 testing.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::mem::zeroed;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{fs, ptr};

use log::{Level, LevelFilter, Log, Metadata, Record};
use opensense_contract::ipc::OpenSenseService;
use opensense_contract::ipc::unix::{UnixServer, socket_path};
use opensense_contract::settings::paths;
use opensense_core::engine::{LinuxMachine, Machine, OpenSenseEngine, SimulatedLinuxMachine, version};
use opensense_core::logging::FileLog;
use zbus::proxy::CacheProperties;

const LOGIN1_SERVICE: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
const NETLINK_UEVENT_GROUP_KERNEL: u32 = 1;
const SOCKET_READY_TIMEOUT: Duration = Duration::from_millis(500);
const SOCKET_READY_POLL: Duration = Duration::from_millis(10);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Default)]
struct CliOptions {
    socket: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    simulate: bool,
    verbose: bool,
    help: bool,
    show_version: bool,
}

impl CliOptions {
    fn parse() -> Result<Self, String> {
        let mut options = CliOptions::default();
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            if bytes == b"--help" || bytes == b"-h" {
                options.help = true;
            } else if bytes == b"--version" || bytes == b"-V" {
                options.show_version = true;
            } else if bytes == b"--simulate" {
                options.simulate = true;
            } else if bytes == b"--verbose" || bytes == b"-v" {
                options.verbose = true;
            } else if bytes == b"--socket" {
                let value = args.next().ok_or_else(|| "missing path after --socket".to_owned())?;
                options.socket = Some(non_empty_path(value, "--socket")?);
            } else if let Some(rest) = bytes.strip_prefix(b"--socket=") {
                if rest.is_empty() {
                    return Err("empty path for --socket=".to_owned());
                }
                options.socket = Some(PathBuf::from(OsStr::from_bytes(rest)));
            } else if bytes == b"--data-dir" {
                let value = args.next().ok_or_else(|| "missing path after --data-dir".to_owned())?;
                options.data_dir = Some(non_empty_path(value, "--data-dir")?);
            } else if let Some(rest) = bytes.strip_prefix(b"--data-dir=") {
                if rest.is_empty() {
                    return Err("empty path for --data-dir=".to_owned());
                }
                options.data_dir = Some(PathBuf::from(OsStr::from_bytes(rest)));
            } else {
                return Err(format!("unknown argument: {}", arg.to_string_lossy()));
            }
        }
        Ok(options)
    }
}

fn non_empty_path(value: std::ffi::OsString, flag: &str) -> Result<PathBuf, String> {
    if value.is_empty() {
        return Err(format!("empty path after {flag}"));
    }
    Ok(PathBuf::from(value))
}

fn print_help() {
    println!(
        "\
Usage: opensense-service [OPTIONS]

Options:
      --socket <PATH>    Unix domain socket path (env: OPENSENSE_SOCKET, default: /run/opensense/opensense.sock)
      --data-dir <PATH>  Data directory for settings and logs (env: OPENSENSE_DATA_DIR, default: /var/lib/opensense)
      --simulate         Use SimulatedLinuxMachine instead of real hardware (for development/WSL2 testing)
  -v, --verbose          Log info and debug messages in addition to warnings and errors
  -h, --help             Print this help text and exit
  -V, --version          Print version and exit"
    );
}

/// Logs to both `<data_dir>/logs/service-YYYYMMDD.log` and stderr (captured by journald under systemd).
struct CombinedLog {
    file: FileLog,
    level: LevelFilter,
}

impl CombinedLog {
    fn install(directory: PathBuf, level: LevelFilter) {
        let logger = CombinedLog {
            file: FileLog::new(directory, "service-", level),
            level,
        };
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(level);
        }
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "ERR",
        Level::Warn => "WRN",
        Level::Info => "INF",
        Level::Debug => "DBG",
        Level::Trace => "VRB",
    }
}

impl Log for CombinedLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        if metadata.level() <= Level::Warn {
            return true;
        }
        metadata.level() <= self.level && metadata.target().starts_with("opensense")
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.file.log(record);
        let mut stderr = io::stderr().lock();
        let _ = writeln!(
            stderr,
            "[{}] {}: {}",
            level_name(record.level()),
            record.target(),
            record.args()
        );
        let _ = stderr.flush();
    }

    fn flush(&self) {
        self.file.flush();
        let _ = io::stderr().flush();
    }
}

/// Sends a systemd readiness/status notification to `$NOTIFY_SOCKET`; no-op when unset.
fn sd_notify(state: &str) {
    let Some(socket_os) = std::env::var_os("NOTIFY_SOCKET") else {
        return;
    };
    let bytes = socket_os.as_bytes();
    if bytes.is_empty() {
        return;
    }
    let addr = if let Some(name) = bytes.strip_prefix(b"@") {
        SocketAddr::from_abstract_name(name)
    } else if bytes.starts_with(b"/") {
        SocketAddr::from_pathname(Path::new(OsStr::from_bytes(bytes)))
    } else {
        log::warn!(
            "Ignoring unsupported NOTIFY_SOCKET address: {}",
            socket_os.to_string_lossy()
        );
        return;
    };
    let result = addr.and_then(|addr| {
        let sock = UnixDatagram::unbound()?;
        sock.send_to_addr(state.as_bytes(), &addr)?;
        Ok(())
    });
    if let Err(error) = result {
        log::warn!("Could not notify systemd via NOTIFY_SOCKET: {error}");
    }
}

/// Non-blocking `O_CLOEXEC` self-pipe for waking `poll(2)` loops on shutdown.
struct WakePipe {
    read_fd: OwnedFd,
    write_fd: OwnedFd,
}

impl WakePipe {
    fn new() -> io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` points to two writable `c_int` slots populated on success.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded and returned two newly opened unique descriptors.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: as above.
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        Ok(Self { read_fd, write_fd })
    }

    fn wake(&self) {
        let byte: u8 = 1;
        // SAFETY: `write_fd` is valid and non-blocking; EAGAIN means a wakeup byte is already queued.
        unsafe {
            let _ = libc::write(
                self.write_fd.as_raw_fd(),
                ptr::from_ref(&byte).cast::<libc::c_void>(),
                1,
            );
        }
    }
}

static SIGNAL_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_shutdown_signal(_signal: libc::c_int) {
    // SAFETY: `__errno_location` is thread-local and async-signal-safe on Linux.
    let saved_errno = unsafe { *libc::__errno_location() };
    let fd = SIGNAL_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write(2)` is async-signal-safe; EAGAIN means a shutdown byte is already queued.
        unsafe {
            let _ = libc::write(fd, ptr::from_ref(&byte).cast::<libc::c_void>(), 1);
        }
    }
    // SAFETY: restores the interrupted thread's errno.
    unsafe {
        *libc::__errno_location() = saved_errno;
    }
}

struct SignalWaiter {
    pipe: WakePipe,
    prev_term: libc::sigaction,
    prev_int: libc::sigaction,
}

impl SignalWaiter {
    fn install() -> io::Result<Self> {
        let pipe = WakePipe::new()?;
        SIGNAL_WRITE_FD.store(pipe.write_fd.as_raw_fd(), Ordering::SeqCst);

        // SAFETY: `sigaction` is plain old data; all fields are valid when zero-initialized.
        let mut action: libc::sigaction = unsafe { zeroed() };
        action.sa_sigaction = handle_shutdown_signal as *const () as libc::sighandler_t;
        // SAFETY: initializes `sa_mask` to empty.
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        action.sa_flags = libc::SA_RESTART;

        // SAFETY: output structs are valid writable memory for `sigaction`.
        let mut prev_term: libc::sigaction = unsafe { zeroed() };
        let mut prev_int: libc::sigaction = unsafe { zeroed() };
        // SAFETY: `action` and `prev_term` are valid; handler only touches async-signal-safe APIs.
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut prev_term) } != 0 {
            let err = io::Error::last_os_error();
            SIGNAL_WRITE_FD.store(-1, Ordering::SeqCst);
            return Err(err);
        }
        // SAFETY: `action` and `prev_int` are valid; handler only touches async-signal-safe APIs.
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut prev_int) } != 0 {
            let err = io::Error::last_os_error();
            // SAFETY: restores previous SIGTERM handler.
            unsafe {
                let _ = libc::sigaction(libc::SIGTERM, &prev_term, ptr::null_mut());
            }
            SIGNAL_WRITE_FD.store(-1, Ordering::SeqCst);
            return Err(err);
        }

        Ok(Self {
            pipe,
            prev_term,
            prev_int,
        })
    }

    fn wait(&self) {
        let mut pfd = libc::pollfd {
            fd: self.pipe.read_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            pfd.revents = 0;
            // SAFETY: `pfd` points to one valid open descriptor for the duration of `poll`.
            let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                log::warn!("Signal wait poll failed: {}", io::Error::last_os_error());
                return;
            }
            if (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                return;
            }
        }
    }
}

impl Drop for SignalWaiter {
    fn drop(&mut self) {
        // Restore prior handlers before clearing and closing the pipe fd.
        // SAFETY: `prev_term` and `prev_int` were returned by `sigaction`.
        unsafe {
            let _ = libc::sigaction(libc::SIGTERM, &self.prev_term, ptr::null_mut());
            let _ = libc::sigaction(libc::SIGINT, &self.prev_int, ptr::null_mut());
        }
        SIGNAL_WRITE_FD.store(-1, Ordering::SeqCst);
    }
}

/// Watches kernel `power_supply` uevents over `NETLINK_KOBJECT_UEVENT`.
struct PowerMonitor {
    wake: Arc<WakePipe>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl PowerMonitor {
    fn start(engine: Arc<OpenSenseEngine>) -> Option<Self> {
        let wake = match WakePipe::new() {
            Ok(wake) => Arc::new(wake),
            Err(error) => {
                log::warn!("Could not create power monitor wakeup pipe: {error}");
                return None;
            }
        };
        let thread_wake = wake.clone();
        match std::thread::Builder::new()
            .name("OpenSense power monitor".to_owned())
            .spawn(move || run_power_monitor(&engine, &thread_wake))
        {
            Ok(handle) => Some(Self {
                wake,
                thread: Mutex::new(Some(handle)),
            }),
            Err(error) => {
                log::warn!("Could not start power monitor thread: {error}");
                None
            }
        }
    }

    fn stop(&self) {
        self.wake.wake();
        let handle = lock(&self.thread).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn open_uevent_socket() -> io::Result<OwnedFd> {
    // SAFETY: creates a non-blocking close-on-exec netlink kobject uevent socket.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a newly opened unique descriptor owned by `fd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    // SAFETY: `sockaddr_nl` is plain old data; zero-initialization is valid.
    let mut addr: libc::sockaddr_nl = unsafe { zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0; // Let the kernel assign a unique netlink port ID.
    addr.nl_groups = NETLINK_UEVENT_GROUP_KERNEL;

    // SAFETY: `fd` is valid and `addr` has the exact length `size_of::<sockaddr_nl>()`.
    let rc = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            ptr::from_ref(&addr).cast::<libc::sockaddr>(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn run_power_monitor(engine: &OpenSenseEngine, wake: &WakePipe) {
    let nl_fd = match open_uevent_socket() {
        Ok(fd) => fd,
        Err(error) => {
            log::info!("Power supply uevent monitor unavailable: {error}");
            return;
        }
    };
    log::debug!("Power supply uevent monitor listening");

    let mut pollfds = [
        libc::pollfd {
            fd: nl_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake.read_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buf = [0u8; 8192];

    loop {
        pollfds[0].revents = 0;
        pollfds[1].revents = 0;
        // SAFETY: `pollfds` holds two open file descriptors for the lifetime of this loop.
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            log::warn!("Power supply uevent monitor poll failed: {error}");
            return;
        }
        if (pollfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            return;
        }
        if (pollfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            log::warn!("Power supply uevent socket closed unexpectedly");
            return;
        }
        if (pollfds[0].revents & libc::POLLIN) == 0 {
            continue;
        }

        let mut changed = false;
        loop {
            // SAFETY: `nl_fd` is valid and `buf` is writable for `buf.len()` bytes.
            let n = unsafe { libc::recv(nl_fd.as_raw_fd(), buf.as_mut_ptr().cast::<libc::c_void>(), buf.len(), 0) };
            if n < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => break,
                    Some(libc::EINTR) => continue,
                    Some(libc::ENOBUFS) => {
                        log::debug!("Netlink uevent buffer overflowed; refreshing power source state");
                        changed = true;
                        continue;
                    }
                    _ => {
                        log::warn!("Power supply uevent recv failed: {error}");
                        return;
                    }
                }
            }
            if n == 0 {
                break;
            }
            let packet = &buf[..n as usize];
            if packet
                .split(|&b| b == 0)
                .any(|field| field == b"SUBSYSTEM=power_supply")
            {
                changed = true;
            }
        }
        if changed {
            log::debug!("Power supply uevent received");
            engine.notify_power_source_changed();
        }
    }
}

/// Watches `org.freedesktop.login1.Manager` `PrepareForSleep(bool)` over the system D-Bus.
struct SleepMonitor {
    stopping: Arc<AtomicBool>,
    conn: Arc<Mutex<Option<zbus::blocking::Connection>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl SleepMonitor {
    fn start(engine: Arc<OpenSenseEngine>) -> Option<Self> {
        let stopping = Arc::new(AtomicBool::new(false));
        let conn = Arc::new(Mutex::new(None));
        let thread_stopping = stopping.clone();
        let thread_conn = conn.clone();
        match std::thread::Builder::new()
            .name("OpenSense sleep monitor".to_owned())
            .spawn(move || run_sleep_monitor(&engine, &thread_stopping, &thread_conn))
        {
            Ok(handle) => Some(Self {
                stopping,
                conn,
                thread: Mutex::new(Some(handle)),
            }),
            Err(error) => {
                log::warn!("Could not start sleep monitor thread: {error}");
                None
            }
        }
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let conn = lock(&self.conn).take();
        if let Some(conn) = conn {
            let _ = conn.close();
        }
        let handle = lock(&self.thread).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn run_sleep_monitor(
    engine: &OpenSenseEngine,
    stopping: &AtomicBool,
    slot: &Mutex<Option<zbus::blocking::Connection>>,
) {
    let conn = match zbus::blocking::Connection::system() {
        Ok(conn) => conn,
        Err(error) => {
            log::info!("System D-Bus unavailable; sleep/resume events disabled: {error}");
            return;
        }
    };
    if stopping.load(Ordering::SeqCst) {
        let _ = conn.close();
        return;
    }
    *lock(slot) = Some(conn.clone());
    // Re-check in case `stop()` ran right before storing `conn`.
    if stopping.load(Ordering::SeqCst) {
        let stale = lock(slot).take();
        if let Some(stale) = stale {
            let _ = stale.close();
        }
        return;
    }

    let proxy: zbus::blocking::Proxy<'_> = match zbus::blocking::proxy::Builder::new(&conn)
        .destination(LOGIN1_SERVICE)
        .and_then(|b| b.path(LOGIN1_PATH))
        .and_then(|b| b.interface(LOGIN1_MANAGER_INTERFACE))
        .map(|b| b.cache_properties(CacheProperties::No))
        .and_then(|b| b.build())
    {
        Ok(proxy) => proxy,
        Err(error) => {
            if !stopping.load(Ordering::SeqCst) {
                log::info!("Could not create login1 proxy; sleep/resume events disabled: {error}");
            }
            let _ = lock(slot).take();
            return;
        }
    };

    let signals = match proxy.receive_signal("PrepareForSleep") {
        Ok(signals) => signals,
        Err(error) => {
            if !stopping.load(Ordering::SeqCst) {
                log::info!("Could not subscribe to login1 PrepareForSleep; sleep/resume events disabled: {error}");
            }
            let _ = lock(slot).take();
            return;
        }
    };

    log::debug!("Subscribed to {LOGIN1_MANAGER_INTERFACE}.PrepareForSleep");
    for signal in signals {
        if stopping.load(Ordering::SeqCst) {
            break;
        }
        match signal.body().deserialize::<bool>() {
            Ok(true) => {
                log::info!("System preparing for sleep");
                engine.notify_suspend();
            }
            Ok(false) => {
                log::info!("System resumed from sleep");
                engine.notify_resume();
            }
            Err(error) => {
                log::warn!("Ignoring malformed PrepareForSleep signal: {error}");
            }
        }
    }
    let _ = lock(slot).take();
}

/// Hosts the engine, Unix socket server, and power/sleep monitors for the daemon's lifetime.
struct DaemonHost {
    engine: Arc<OpenSenseEngine>,
    server: Mutex<Option<Arc<UnixServer>>>,
    server_failed: Arc<AtomicBool>,
    power_monitor: Mutex<Option<PowerMonitor>>,
    sleep_monitor: Mutex<Option<SleepMonitor>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl DaemonHost {
    fn start(&self, target_socket: &Path) {
        match UnixServer::at(target_socket) {
            Ok(server) => {
                *lock(&self.server) = Some(server.clone());
                let engine = self.engine.clone();
                let server_failed = self.server_failed.clone();
                let serving = std::thread::Builder::new()
                    .name("OpenSense unix server".to_owned())
                    .spawn(move || {
                        let service: Arc<dyn OpenSenseService> = engine.clone();
                        if let Err(error) = server.run(service) {
                            server_failed.store(true, Ordering::SeqCst);
                            socket_unavailable(&engine, server.path(), &error);
                        }
                    });
                match serving {
                    Ok(thread) => lock(&self.threads).push(thread),
                    Err(error) => {
                        self.server_failed.store(true, Ordering::SeqCst);
                        socket_unavailable(&self.engine, target_socket, &error);
                    }
                }
            }
            Err(error) => {
                self.server_failed.store(true, Ordering::SeqCst);
                socket_unavailable(&self.engine, target_socket, &error);
            }
        }

        let engine = self.engine.clone();
        let starting = std::thread::Builder::new()
            .name("OpenSense engine start".to_owned())
            .spawn(move || {
                engine.start();
                log::info!("Engine started: {}", engine.state());
            });
        match starting {
            Ok(thread) => lock(&self.threads).push(thread),
            Err(error) => log::error!("Could not start the engine: {error}"),
        }

        *lock(&self.power_monitor) = PowerMonitor::start(self.engine.clone());
        *lock(&self.sleep_monitor) = SleepMonitor::start(self.engine.clone());

        wait_for_socket(target_socket, &self.server_failed);
        if !self.server_failed.load(Ordering::SeqCst) {
            sd_notify("READY=1\nSTATUS=Running\n");
            log::info!("Listening on {}", target_socket.display());
        }
    }

    fn stop(&self) {
        sd_notify("STOPPING=1\n");
        if let Some(monitor) = lock(&self.power_monitor).take() {
            monitor.stop();
        }
        if let Some(monitor) = lock(&self.sleep_monitor).take() {
            monitor.stop();
        }
        if let Some(server) = lock(&self.server).take() {
            server.stop();
        }
        for thread in lock(&self.threads).drain(..) {
            let _ = thread.join();
        }
        // Restores firmware fan control if configured, saves settings.
        self.engine.shutdown();
        log::info!("Daemon stopped");
        log::logger().flush();
    }
}

fn wait_for_socket(path: &Path, failed: &AtomicBool) {
    let deadline = Instant::now() + SOCKET_READY_TIMEOUT;
    while !failed.load(Ordering::SeqCst) && Instant::now() < deadline {
        if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket()) {
            return;
        }
        std::thread::sleep(SOCKET_READY_POLL);
    }
}

fn socket_unavailable(engine: &OpenSenseEngine, path: &Path, error: &io::Error) {
    log::error!(
        "Cannot serve the OpenSense socket at {}; another process may own it: {error}",
        path.display()
    );
    engine.shutdown();
    log::logger().flush();
    std::process::exit(1);
}

pub(crate) fn run() {
    let options = match CliOptions::parse() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("opensense-service: {error}");
            eprintln!("Run with --help for usage.");
            std::process::exit(2);
        }
    };
    if options.help {
        print_help();
        return;
    }
    if options.show_version {
        println!("opensense-service {}", version());
        return;
    }

    if let Some(data_dir) = &options.data_dir {
        // SAFETY: no threads have been spawned yet at this point in `run()`.
        unsafe {
            std::env::set_var("OPENSENSE_DATA_DIR", data_dir);
        }
    }

    let data_dir = options.data_dir.unwrap_or_else(paths::machine_directory);
    let target_socket = options.socket.unwrap_or_else(socket_path);
    let log_level = if options.verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Warn
    };

    let secured = opensense_core::settings::secure_machine_directory();
    CombinedLog::install(data_dir.join("logs"), log_level);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}");
        log::logger().flush();
        default_hook(info);
    }));

    if let Err(error) = secured {
        log::error!("Cannot secure {}: {error}", data_dir.display());
        log::logger().flush();
        std::process::exit(1);
    }

    let signals = match SignalWaiter::install() {
        Ok(signals) => signals,
        Err(error) => {
            log::error!("Cannot install signal handlers: {error}");
            log::logger().flush();
            std::process::exit(1);
        }
    };

    let machine: Box<dyn Machine> = if options.simulate {
        log::info!("Starting in simulation mode (SimulatedLinuxMachine)");
        Box::new(SimulatedLinuxMachine::new())
    } else {
        Box::new(LinuxMachine::new())
    };

    let host = DaemonHost {
        engine: OpenSenseEngine::new(machine, paths::machine()),
        server: Mutex::new(None),
        server_failed: Arc::new(AtomicBool::new(false)),
        power_monitor: Mutex::new(None),
        sleep_monitor: Mutex::new(None),
        threads: Mutex::new(Vec::new()),
    };

    host.start(&target_socket);
    signals.wait();
    host.stop();
}
