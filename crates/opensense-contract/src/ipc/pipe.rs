//! The named pipe between the OpenSense service and its clients (`\\.\pipe\OpenSense`), carrying [`super::rpc`].
//!
//! The service creates the pipe owned by LocalSystem, which no other program can do without being SYSTEM itself, so a
//! program that created the pipe first cannot pose as OpenSense to the app: clients refuse a pipe with another owner.
//! Signed-in users may talk over it (but not add instances or change it); nobody from the network may.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use std::{fmt, ptr};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, GetAce, GetSecurityDescriptorDacl, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{HRESULT, HSTRING, PCWSTR, PWSTR};

use super::rpc::{self, RpcClient};
use super::{OpenSenseService, PIPE_NAME};

/// The pipe's access rules, in SDDL: owner LocalSystem (what clients check); deny the network everything; LocalSystem
/// and administrators full control; authenticated users read and write (0x12019B: .NET's `PipeAccessRights.ReadWrite |
/// Synchronize`), which leaves out creating instances, changing permissions and taking ownership.
const PIPE_SDDL: &str = "O:SYD:(D;;0x1F019F;;;NU)(A;;0x1F019F;;;SY)(A;;0x1F019F;;;BA)(A;;0x12019B;;;AU)";

fn path_of(name: &str) -> HSTRING {
    HSTRING::from(format!(r"\\.\pipe\{name}"))
}

fn is(error: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    // HRESULT_FROM_WIN32: failure, facility 7 (Win32), the code.
    error.code() == HRESULT::from_components(1, 7, code.0 & 0xFFFF)
}

/// A Windows handle closed on drop.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; the I/O on it is serialized by `Pipe`'s locks.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle is owned and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn event() -> io::Result<Owned> {
    // SAFETY: a manual-reset event, unnamed.
    unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map(Owned)
        .map_err(io::Error::from)
}

struct Pipe {
    handle: Owned,
    read_event: Owned,
    write_event: Owned,
    /// Set by `shutdown`: pending and later I/O ends.
    closed_event: Owned,
    closed: AtomicBool,
    read_lock: Mutex<()>,
    write_lock: Mutex<()>,
}

/// One end of a connected pipe, opened for overlapped I/O so one thread can read while another writes. Clones share the
/// pipe; it closes when the last one goes.
#[derive(Clone)]
pub struct PipeStream(Arc<Pipe>);

impl PipeStream {
    fn new(handle: HANDLE) -> io::Result<Self> {
        let handle = Owned(handle);
        Ok(PipeStream(Arc::new(Pipe {
            handle,
            read_event: event()?,
            write_event: event()?,
            closed_event: event()?,
            closed: AtomicBool::new(false),
            read_lock: Mutex::new(()),
            write_lock: Mutex::new(()),
        })))
    }

    /// Ends every read and write in progress and any to come (a reader sees the end of the stream).
    pub fn shutdown(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        // SAFETY: the event and handle live as long as `self`.
        unsafe {
            let _ = SetEvent(self.0.closed_event.0);
            let _ = CancelIoEx(self.0.handle.0, None);
        }
    }

    fn handle(&self) -> HANDLE {
        self.0.handle.0
    }

    /// Runs one overlapped read or write to completion, or until `shutdown`.
    fn transfer(&self, read: bool, buf: *mut u8, len: usize) -> io::Result<usize> {
        if self.0.closed.load(Ordering::SeqCst) {
            return if read {
                Ok(0)
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            };
        }
        let event = if read { &self.0.read_event } else { &self.0.write_event };
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        let len = len.min(u32::MAX as usize);
        // SAFETY: `buf` is valid for `len` bytes until the operation completes, which this function waits for (also
        // when cancelled), and `overlapped` outlives it.
        let started = unsafe {
            if read {
                ReadFile(
                    self.handle(),
                    Some(std::slice::from_raw_parts_mut(buf, len)),
                    None,
                    Some(&mut overlapped),
                )
            } else {
                WriteFile(
                    self.handle(),
                    Some(std::slice::from_raw_parts(buf, len)),
                    None,
                    Some(&mut overlapped),
                )
            }
        };
        if let Err(error) = &started
            && !is(error, ERROR_IO_PENDING)
        {
            return Err(self.ended(read, error));
        }
        if started.is_err() {
            // Pending: wait for it, or for shutdown, which cancels it.
            let handles = [event.0, self.0.closed_event.0];
            // SAFETY: both handles are valid.
            let woke = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if woke.0 != WAIT_OBJECT_0.0 {
                // SAFETY: cancels only this operation; its completion is still waited for below.
                unsafe {
                    let _ = CancelIoEx(self.handle(), Some(&overlapped));
                }
            }
        }
        let mut transferred = 0u32;
        // SAFETY: waits for the operation started above.
        match unsafe { GetOverlappedResult(self.handle(), &overlapped, &mut transferred, true) } {
            Ok(()) => Ok(transferred as usize),
            Err(error) => Err(self.ended(read, &error)),
        }
    }

    /// What a failed transfer means: the end of the stream for a read of a pipe that broke or closed.
    fn ended(&self, read: bool, error: &windows::core::Error) -> io::Error {
        let broken = [
            ERROR_BROKEN_PIPE,
            ERROR_PIPE_NOT_CONNECTED,
            ERROR_OPERATION_ABORTED,
            ERROR_NO_DATA,
        ]
        .iter()
        .any(|code| is(error, *code));
        match (broken, read) {
            (true, true) => io::ErrorKind::UnexpectedEof.into(),
            (true, false) => io::ErrorKind::BrokenPipe.into(),
            _ => io::Error::from(error.clone()),
        }
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let _guard = self.0.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        match self.transfer(true, buf.as_mut_ptr(), buf.len()) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
            other => other,
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let _guard = self.0.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.transfer(false, buf.as_ptr().cast_mut(), buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub enum ConnectError {
    /// The pipe exists but was not created by the OpenSense service: another program may be posing as it.
    Untrusted(String),
    Io(io::Error),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Untrusted(name) => write!(
                f,
                r"\\.\pipe\{name} was not created by the OpenSense service. Another program may be posing as it."
            ),
            ConnectError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ConnectError {}

/// A client's open connection to the service.
pub struct OpenSenseConnection {
    client: Arc<RpcClient>,
    pipe: PipeStream,
}

impl OpenSenseConnection {
    /// The service, for as long as the connection lasts (calls fail with `Disconnected` after).
    pub fn service(&self) -> Arc<dyn OpenSenseService> {
        self.client.clone()
    }

    /// The JSON-RPC client itself (for raw calls).
    pub fn rpc(&self) -> &Arc<RpcClient> {
        &self.client
    }

    pub fn wait_closed(&self) {
        self.client.wait_closed();
    }

    pub fn close(&self) {
        self.pipe.shutdown();
        self.client.close();
    }
}

impl Drop for OpenSenseConnection {
    fn drop(&mut self) {
        self.close();
    }
}

/// Connects to the running service. `Ok(None)` when nothing answers within `timeout`.
pub fn connect(timeout: Duration) -> Result<Option<OpenSenseConnection>, ConnectError> {
    connect_to(PIPE_NAME, timeout)
}

/// Connects to the pipe `name` (tests use a name of their own).
pub fn connect_to(name: &str, timeout: Duration) -> Result<Option<OpenSenseConnection>, ConnectError> {
    let Some(pipe) = open(name, timeout).map_err(ConnectError::Io)? else {
        return Ok(None);
    };
    if !owned_by_system(pipe.handle()) {
        return Err(ConnectError::Untrusted(name.to_owned()));
    }
    let client = RpcClient::start(pipe.clone(), pipe.clone());
    Ok(Some(OpenSenseConnection { client, pipe }))
}

/// Opens the pipe, waiting while it is busy or not there yet (the service may be starting), until `timeout`.
fn open(name: &str, timeout: Duration) -> io::Result<Option<PipeStream>> {
    let path = path_of(name);
    let deadline = Instant::now() + timeout;
    loop {
        // Identification only: a pipe that turns out not to be the service's can't act as this user.
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        // SAFETY: opens a named pipe by path.
        let opened = unsafe {
            CreateFileW(
                &path,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match opened {
            Ok(handle) => return PipeStream::new(handle).map(Some),
            Err(e) if is(&e, ERROR_PIPE_BUSY) => {
                if remaining.is_zero() {
                    return Ok(None);
                }
                // SAFETY: waits for an instance of the named pipe.
                let _ = unsafe { WaitNamedPipeW(&path, remaining.as_millis().clamp(1, u32::MAX as u128 - 1) as u32) };
            }
            Err(e) if is(&e, ERROR_FILE_NOT_FOUND) => {
                if remaining.is_zero() {
                    return Ok(None);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// The pipe's owner is LocalSystem.
fn owned_by_system(handle: HANDLE) -> bool {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the owner points into `descriptor`, which is freed after the check.
    unsafe {
        let status = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        );
        let system = status.is_ok() && !owner.is_invalid() && IsWellKnownSid(owner, WinLocalSystemSid).as_bool();
        if !descriptor.is_invalid() {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        system
    }
}

/// The pipe's security descriptor, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new() -> io::Result<Self> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: parses a constant SDDL string into a descriptor LocalFree releases.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(PIPE_SDDL),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }?;
        Ok(Descriptor(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// An access rule on the pipe: whom (a SID string such as `S-1-5-11`), allowed or denied, and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessRule {
    pub sid: String,
    pub allow: bool,
    pub mask: u32,
}

/// The rules the service gives the pipe, read back from its security descriptor.
pub fn access_rules() -> io::Result<Vec<AccessRule>> {
    let descriptor = Descriptor::new()?;
    let mut present = windows::core::BOOL(0);
    let mut defaulted = windows::core::BOOL(0);
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut rules = Vec::new();
    // SAFETY: the ACL and its ACEs point into `descriptor`, alive for the whole block.
    unsafe {
        GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted)?;
        if dacl.is_null() {
            return Ok(rules);
        }
        for index in 0..(*dacl).AceCount as u32 {
            let mut ace: *mut core::ffi::c_void = ptr::null_mut();
            GetAce(dacl, index, &mut ace)?;
            let header = &*(ace as *const ACE_HEADER);
            // Allowed (0) and denied (1) ACEs share the layout: header, mask, SID.
            let body = &*(ace as *const ACCESS_ALLOWED_ACE);
            let sid = PSID(ptr::addr_of!(body.SidStart) as *mut core::ffi::c_void);
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut text)?;
            let sid_text = text.to_string().unwrap_or_default();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            rules.push(AccessRule {
                sid: sid_text,
                allow: header.AceType == 0,
                mask: body.Mask,
            });
        }
    }
    Ok(rules)
}

enum Accept {
    Connected,
    ClientGone,
    Stopping,
}

fn is_client_gone(error: &windows::core::Error) -> bool {
    [ERROR_NO_DATA, ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED]
        .iter()
        .any(|code| is(error, *code))
}

/// Serves [`OpenSenseService`] on the pipe, from the service (LocalSystem), to any number of clients.
pub struct PipeServer {
    name: String,
    stop: Owned,
    stopping: AtomicBool,
    clients: Mutex<Vec<Weak<Pipe>>>,
}

impl PipeServer {
    pub fn new() -> io::Result<Arc<PipeServer>> {
        Self::named(PIPE_NAME)
    }

    pub fn named(name: &str) -> io::Result<Arc<PipeServer>> {
        Ok(Arc::new(PipeServer {
            name: name.to_owned(),
            stop: event()?,
            stopping: AtomicBool::new(false),
            clients: Mutex::new(Vec::new()),
        }))
    }

    /// Accepts clients until [`PipeServer::stop`], then disconnects them. Fails with `PermissionDenied` when another
    /// process already owns the pipe name (the first instance is created as the first: the name is never shared with a
    /// pipe someone else created).
    pub fn run(&self, service: Arc<dyn OpenSenseService>) -> io::Result<()> {
        let descriptor = Descriptor::new()?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: false.into(),
        };
        let path = path_of(&self.name);
        let connect_event = event()?;
        let mut first = true;
        let mut workers = Vec::new();
        while !self.stopping.load(Ordering::SeqCst) {
            let mode: FILE_FLAGS_AND_ATTRIBUTES = PIPE_ACCESS_DUPLEX
                | FILE_FLAG_OVERLAPPED
                | if first {
                    FILE_FLAG_FIRST_PIPE_INSTANCE
                } else {
                    FILE_FLAGS_AND_ATTRIBUTES(0)
                };
            // SAFETY: creates a pipe instance with the descriptor above, alive for the call.
            let instance = unsafe {
                CreateNamedPipeW(
                    &path,
                    mode,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    0,
                    0,
                    Some(&attributes),
                )
            };
            if instance == INVALID_HANDLE_VALUE || instance.is_invalid() {
                let error = io::Error::last_os_error();
                if first && error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "another process owns the pipe name",
                    ));
                }
                return Err(error);
            }
            first = false;
            let stream = PipeStream::new(instance)?;
            match self.wait_for_client(&stream, &connect_event)? {
                Accept::Connected => {}
                Accept::ClientGone => continue,
                Accept::Stopping => break,
            }
            {
                let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
                clients.retain(|c| c.strong_count() > 0);
                clients.push(Arc::downgrade(&stream.0));
            }
            let service = service.clone();
            workers.retain(|w: &std::thread::JoinHandle<()>| !w.is_finished());
            workers.push(
                std::thread::Builder::new()
                    .name("OpenSense pipe client".into())
                    .spawn(move || {
                        rpc::serve(service, stream.clone(), stream.clone());
                        stream.shutdown();
                    })?,
            );
        }
        for client in self.clients.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            if let Some(pipe) = client.upgrade() {
                PipeStream(pipe).shutdown();
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        Ok(())
    }

    fn wait_for_client(&self, stream: &PipeStream, connect_event: &Owned) -> io::Result<Accept> {
        let mut overlapped = OVERLAPPED {
            hEvent: connect_event.0,
            ..Default::default()
        };
        // SAFETY: `overlapped` outlives the operation: it is waited for or cancelled and waited for below.
        unsafe {
            match ConnectNamedPipe(stream.handle(), Some(&mut overlapped)) {
                Ok(()) => return Ok(Accept::Connected),
                Err(e) if is(&e, ERROR_PIPE_CONNECTED) => return Ok(Accept::Connected),
                Err(e) if is_client_gone(&e) => return Ok(Accept::ClientGone),
                Err(e) if is(&e, ERROR_IO_PENDING) => {}
                Err(e) => return Err(e.into()),
            }
            let handles = [connect_event.0, self.stop.0];
            let woke = WaitForMultipleObjects(&handles, false, INFINITE);
            let mut transferred = 0u32;
            if woke.0 != WAIT_OBJECT_0.0 {
                let _ = CancelIoEx(stream.handle(), Some(&overlapped));
                let _ = GetOverlappedResult(stream.handle(), &overlapped, &mut transferred, true);
                return Ok(Accept::Stopping);
            }
            match GetOverlappedResult(stream.handle(), &overlapped, &mut transferred, true) {
                Ok(()) => Ok(Accept::Connected),
                Err(e) if is_client_gone(&e) => Ok(Accept::ClientGone),
                Err(e) => Err(e.into()),
            }
        }
    }

    /// Stops accepting clients and disconnects those connected; [`PipeServer::run`] then returns.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        // SAFETY: the event lives as long as `self`.
        unsafe {
            let _ = SetEvent(self.stop.0);
        }
        for client in self.clients.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if let Some(pipe) = client.upgrade() {
                PipeStream(pipe).shutdown();
            }
        }
    }
}
