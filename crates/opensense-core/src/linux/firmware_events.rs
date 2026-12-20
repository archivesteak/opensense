//! Linux firmware event stream (`APGeEvent`) read from `/dev/opensense-wmi`.

use std::ffi::CString;
use std::io;
use std::mem::size_of;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use super::wmi::{OPENSENSE_WMI_EVENT_MAX, WmiEventRecord, default_device_path};
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEventHandler, FirmwareEvents};

const RESTART_DELAY_MS: i32 = 5000;

struct Running {
    cancel_write: OwnedFd,
    thread: JoinHandle<()>,
}

/// Watches Acer firmware events from the `opensense-wmi` character device using non-blocking `read` and `poll`.
pub struct LinuxFirmwareEvents {
    device_path: PathBuf,
    stopping: Arc<AtomicBool>,
    running: Mutex<Option<Running>>,
}

impl Default for LinuxFirmwareEvents {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxFirmwareEvents {
    pub fn new() -> Self {
        Self::at(default_device_path())
    }

    pub fn at(device_path: PathBuf) -> Self {
        LinuxFirmwareEvents {
            device_path,
            stopping: Arc::new(AtomicBool::new(false)),
            running: Mutex::new(None),
        }
    }
}

fn open_nonblock_readonly(path: &Path) -> Option<OwnedFd> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated string; a non-negative fd is exclusively owned by `OwnedFd`.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        None
    } else {
        // SAFETY: `fd` was just returned by `open`.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn create_cancel_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` holds two writable ints; on success both fds are newly created and owned here.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if rc < 0 {
        return None;
    }
    // SAFETY: both fds were just returned by `pipe2`.
    unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn wake_pipe(fd: RawFd) {
    let byte: u8 = 1;
    // SAFETY: writing one byte to a valid pipe write end; ignoring EAGAIN/EPIPE on shutdown.
    unsafe {
        let _ = libc::write(fd, (&raw const byte).cast(), 1);
    }
}

fn wait_for_cancel(cancel_fd: RawFd, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd {
        fd: cancel_fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: single valid pollfd entry.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    rc > 0 && pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
}

fn is_again(errno: Option<i32>) -> bool {
    // On Linux EAGAIN == EWOULDBLOCK, so compare dynamically rather than repeating match arms.
    errno == Some(libc::EAGAIN) || errno == Some(libc::EWOULDBLOCK)
}

fn decode_record(bytes: &[u8; size_of::<WmiEventRecord>()]) -> Option<FirmwareEvent> {
    // SAFETY: `WmiEventRecord` is `#[repr(C)]` plain integers and bytes; `read_unaligned` handles any alignment.
    let record = unsafe { bytes.as_ptr().cast::<WmiEventRecord>().read_unaligned() };
    let len = (record.data_len as usize).min(OPENSENSE_WMI_EVENT_MAX);
    FirmwareEvent::decode(Some(&record.data[..len]))
}

/// Drains available event records until cancelled (`true`) or the device fd must be reopened (`false`).
fn pump_device(device_fd: RawFd, cancel_fd: RawFd, stopping: &AtomicBool, handler: &FirmwareEventHandler) -> bool {
    let mut buffer = [0u8; size_of::<WmiEventRecord>()];
    let mut filled = 0usize;

    while !stopping.load(Ordering::SeqCst) {
        let mut fds = [
            libc::pollfd {
                fd: device_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` contains two valid fds for the duration of this call.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 || stopping.load(Ordering::SeqCst) {
            return true;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            loop {
                let remaining = buffer.len() - filled;
                // SAFETY: `buffer[filled..]` is valid writable memory of length `remaining`.
                let n = unsafe { libc::read(device_fd, buffer[filled..].as_mut_ptr().cast(), remaining) };
                if n > 0 {
                    filled += n as usize;
                    if filled == buffer.len() {
                        filled = 0;
                        if !stopping.load(Ordering::SeqCst)
                            && let Some(event) = decode_record(&buffer)
                        {
                            handler(&event);
                        }
                    }
                    continue;
                }
                if n == 0 {
                    return false;
                }
                let errno = io::Error::last_os_error().raw_os_error();
                if is_again(errno) {
                    break;
                }
                if errno == Some(libc::EINTR) {
                    continue;
                }
                return false;
            }
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return false;
        }
    }
    true
}

impl FirmwareEvents for LinuxFirmwareEvents {
    fn start(&self, handler: FirmwareEventHandler) -> bool {
        let mut running = crate::lock(&self.running);
        if self.stopping.load(Ordering::SeqCst) || running.is_some() {
            return false;
        }
        let Some(first_device) = open_nonblock_readonly(&self.device_path) else {
            return false;
        };
        let Some((cancel_read, cancel_write)) = create_cancel_pipe() else {
            return false;
        };
        let device_path = self.device_path.clone();
        let stopping = self.stopping.clone();
        let spawned = thread::Builder::new()
            .name("OpenSense firmware events".into())
            .spawn(move || {
                let mut current = Some(first_device);
                while !stopping.load(Ordering::SeqCst) {
                    let device = match current.take() {
                        Some(fd) => Some(fd),
                        None => open_nonblock_readonly(&device_path),
                    };
                    if let Some(device) = device
                        && pump_device(device.as_raw_fd(), cancel_read.as_raw_fd(), &stopping, &handler)
                    {
                        return;
                    }
                    if stopping.load(Ordering::SeqCst) || wait_for_cancel(cancel_read.as_raw_fd(), RESTART_DELAY_MS) {
                        return;
                    }
                }
            });
        let Ok(thread) = spawned else {
            return false;
        };
        *running = Some(Running { cancel_write, thread });
        true
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let running = crate::lock(&self.running).take();
        if let Some(running) = running {
            wake_pipe(running.cancel_write.as_raw_fd());
            let _ = running.thread.join();
        }
    }
}

impl Drop for LinuxFirmwareEvents {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::firmware_events::FirmwareEventKind;

    fn record_bytes(record: &WmiEventRecord) -> [u8; size_of::<WmiEventRecord>()] {
        let mut bytes = [0u8; size_of::<WmiEventRecord>()];
        // SAFETY: `WmiEventRecord` is `#[repr(C)]` with no padding bytes.
        let raw = unsafe { std::slice::from_raw_parts((record as *const WmiEventRecord).cast::<u8>(), bytes.len()) };
        bytes.copy_from_slice(raw);
        bytes
    }

    #[test]
    fn decodes_wmi_event_record_and_clamps_length() {
        let mut record = WmiEventRecord {
            timestamp_ns: 1234,
            sequence: 7,
            data_len: 3,
            data: [0; OPENSENSE_WMI_EVENT_MAX],
        };
        record.data[..3].copy_from_slice(&[0x07, 0x04, 0x01]);
        let event = decode_record(&record_bytes(&record)).unwrap();
        assert_eq!(event.kind, FirmwareEventKind::MODE_KEY);
        assert_eq!(event.value, 4);
        assert!(event.mode_key_pressed());
        assert_eq!(event.detail, [0x07, 0x04, 0x01]);

        record.data_len = 0;
        assert!(decode_record(&record_bytes(&record)).is_none());

        record.data_len = 999;
        let clamped = decode_record(&record_bytes(&record)).unwrap();
        assert_eq!(clamped.detail.len(), OPENSENSE_WMI_EVENT_MAX);
    }

    #[test]
    fn pump_reads_split_record_and_exits_on_cancel() {
        let (dev_read, dev_write) = create_cancel_pipe().unwrap();
        let (cancel_read, cancel_write) = create_cancel_pipe().unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        let handler: FirmwareEventHandler = Arc::new(move |event| {
            crate::lock(&sink).push(event.clone());
        });

        let stop_flag = stopping.clone();
        let worker =
            thread::spawn(move || pump_device(dev_read.as_raw_fd(), cancel_read.as_raw_fd(), &stop_flag, &handler));

        let mut record = WmiEventRecord {
            timestamp_ns: 99,
            sequence: 1,
            data_len: 2,
            data: [0; OPENSENSE_WMI_EVENT_MAX],
        };
        record.data[..2].copy_from_slice(&[0x08, 0x01]);
        let raw = record_bytes(&record);
        // Write in two chunks to verify partial-read assembly.
        // SAFETY: valid pipe write end and initialized slices.
        unsafe {
            assert_eq!(libc::write(dev_write.as_raw_fd(), raw[..20].as_ptr().cast(), 20), 20);
            thread::sleep(std::time::Duration::from_millis(10));
            assert_eq!(
                libc::write(dev_write.as_raw_fd(), raw[20..].as_ptr().cast(), raw.len() - 20),
                (raw.len() - 20) as isize
            );
        }
        thread::sleep(std::time::Duration::from_millis(20));
        stopping.store(true, Ordering::SeqCst);
        wake_pipe(cancel_write.as_raw_fd());
        assert!(worker.join().unwrap());

        let events = crate::lock(&received);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, FirmwareEventKind::AC_ADAPTER);
        assert_eq!(events[0].value, 1);
    }
}
