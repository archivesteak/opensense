//! Linux HID bus over `/dev/hidraw*`, including a pure-Rust HID report descriptor parser and netlink hotplug watcher.

use std::alloc::{Layout, alloc_zeroed, handle_alloc_error};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::io;
use std::mem::size_of;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::hardware::hid::bus::{HidBus, HidChanged, HidDevice, HidDeviceInfo, HidInput, HidValueField};

const HID_MAX_DESCRIPTOR_SIZE: usize = 4096;
const BUS_USB: u32 = 0x03;

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const IOC_RW: u32 = IOC_READ | IOC_WRITE;

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::Ioctl
}

const fn ior(ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ioc(IOC_READ, ty, nr, size)
}

const fn hidiocsfeature(len: usize) -> libc::Ioctl {
    ioc(IOC_RW, b'H', 0x06, len)
}

const fn hidiocgfeature(len: usize) -> libc::Ioctl {
    ioc(IOC_RW, b'H', 0x07, len)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct HidrawDevInfo {
    bustype: u32,
    vendor: i16,
    product: i16,
}

#[repr(C)]
struct HidrawReportDescriptor {
    size: u32,
    value: [u8; HID_MAX_DESCRIPTOR_SIZE],
}

const HIDIOCGRDESCSIZE: libc::Ioctl = ior(b'H', 0x01, size_of::<u32>());
const HIDIOCGRDESC: libc::Ioctl = ior(b'H', 0x02, size_of::<HidrawReportDescriptor>());
const HIDIOCGRAWINFO: libc::Ioctl = ior(b'H', 0x03, size_of::<HidrawDevInfo>());

fn alloc_descriptor_buf() -> Box<HidrawReportDescriptor> {
    let layout = Layout::new::<HidrawReportDescriptor>();
    // SAFETY: `HidrawReportDescriptor` is `#[repr(C)]` integer + byte array, so all-zeros is valid.
    unsafe {
        let ptr = alloc_zeroed(layout).cast::<HidrawReportDescriptor>();
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        Box::from_raw(ptr)
    }
}

/// One parsed top-level Application collection from a HID report descriptor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedCollection {
    pub usage_page: u16,
    pub usage: u16,
    /// Report lengths in bytes, including the report id byte (0 when the collection has none).
    pub input_length: i32,
    pub output_length: i32,
    pub feature_length: i32,
    pub feature_values: Vec<HidValueField>,
}

#[derive(Clone, Copy, Debug, Default)]
struct GlobalState {
    usage_page: u16,
    report_size: u32,
    report_count: u32,
    report_id: u8,
}

#[derive(Clone, Copy, Debug)]
struct LocalUsage {
    page: u16,
    usage: u16,
}

#[derive(Clone, Copy, Debug)]
enum LocalUsageEntry {
    Single(LocalUsage),
    Range { page: u16, min: u16, max: u16 },
}

#[derive(Default)]
struct LocalState {
    usages: Vec<LocalUsageEntry>,
    pending_min: Option<LocalUsage>,
    pending_max: Option<LocalUsage>,
}

impl LocalState {
    fn clear(&mut self) {
        self.usages.clear();
        self.pending_min = None;
        self.pending_max = None;
    }

    fn flush_range(&mut self) {
        if let (Some(min), Some(max)) = (self.pending_min.take(), self.pending_max.take()) {
            let page = if max.page != 0 { max.page } else { min.page };
            let (lo, hi) = if min.usage <= max.usage {
                (min.usage, max.usage)
            } else {
                (max.usage, min.usage)
            };
            self.usages.push(LocalUsageEntry::Range { page, min: lo, max: hi });
        }
    }

    fn first_usage(&self, fallback_page: u16) -> (u16, u16) {
        if let Some(entry) = self.usages.first() {
            return match *entry {
                LocalUsageEntry::Single(u) => (u.page, u.usage),
                LocalUsageEntry::Range { page, min, .. } => (page, min),
            };
        }
        if let Some(min) = self.pending_min {
            return (min.page, min.usage);
        }
        (fallback_page, 0)
    }
}

struct ActiveCollection {
    usage_page: u16,
    usage: u16,
    input_bits: BTreeMap<u8, u64>,
    output_bits: BTreeMap<u8, u64>,
    feature_bits: BTreeMap<u8, u64>,
    feature_values: Vec<HidValueField>,
}

fn read_le_u32(data: &[u8]) -> u32 {
    let mut bytes = [0u8; 4];
    let n = data.len().min(4);
    bytes[..n].copy_from_slice(&data[..n]);
    u32::from_le_bytes(bytes)
}

fn parse_local_usage(raw: u32, size: usize, global_page: u16) -> LocalUsage {
    if size == 4 {
        LocalUsage {
            page: (raw >> 16) as u16,
            usage: (raw & 0xFFFF) as u16,
        }
    } else {
        LocalUsage {
            page: global_page,
            usage: raw as u16,
        }
    }
}

fn record_bits(map: &mut BTreeMap<u8, u64>, report_id: u8, bits: u64) {
    if bits > 0 {
        let entry = map.entry(report_id).or_insert(0);
        *entry = entry.saturating_add(bits);
    }
}

/// Converts per-report-id bit totals into Windows `HIDP_CAPS` report byte length (including the report id byte).
fn max_report_length(map: &BTreeMap<u8, u64>) -> i32 {
    map.values()
        .map(|&bits| bits.div_ceil(8).saturating_add(1))
        .max()
        .unwrap_or(0)
        .min(i32::MAX as u64) as i32
}

fn emit_feature_values(target: &mut Vec<HidValueField>, global: &GlobalState, local: &LocalState, flags: u32) {
    // Skip Constant (padding) items and zero-sized fields.
    if flags & 0x01 != 0 || global.report_size == 0 || global.report_count == 0 {
        return;
    }
    let bit_size = global.report_size.min(i32::MAX as u32) as i32;
    let total_count = global.report_count.min(i32::MAX as u32) as i32;
    if local.usages.is_empty() {
        return;
    }
    if local.usages.len() == 1 {
        match local.usages[0] {
            LocalUsageEntry::Single(u) => target.push(HidValueField {
                report_id: global.report_id,
                usage_page: u.page,
                usage: u.usage,
                bit_size,
                report_count: total_count,
            }),
            LocalUsageEntry::Range { page, min, max } => {
                for usage in min..=max {
                    target.push(HidValueField {
                        report_id: global.report_id,
                        usage_page: page,
                        usage,
                        bit_size,
                        report_count: 1,
                    });
                }
            }
        }
        return;
    }

    let mut remaining = total_count;
    let last_idx = local.usages.len() - 1;
    for (idx, entry) in local.usages.iter().enumerate() {
        if remaining <= 0 {
            break;
        }
        match *entry {
            LocalUsageEntry::Single(u) => {
                let count = if idx == last_idx { remaining } else { 1 };
                target.push(HidValueField {
                    report_id: global.report_id,
                    usage_page: u.page,
                    usage: u.usage,
                    bit_size,
                    report_count: count,
                });
                remaining -= count;
            }
            LocalUsageEntry::Range { page, min, max } => {
                for usage in min..=max {
                    if remaining <= 0 {
                        break;
                    }
                    target.push(HidValueField {
                        report_id: global.report_id,
                        usage_page: page,
                        usage,
                        bit_size,
                        report_count: 1,
                    });
                    remaining -= 1;
                }
            }
        }
    }
}

/// Parses a raw HID report descriptor into one [`ParsedCollection`] per top-level Application collection.
pub fn parse_report_descriptor(desc: &[u8]) -> Vec<ParsedCollection> {
    const MAX_STACK: usize = 32;

    let mut collections = Vec::new();
    let mut global = GlobalState::default();
    let mut stack: Vec<GlobalState> = Vec::new();
    let mut local = LocalState::default();
    let mut depth: usize = 0;
    let mut active: Option<ActiveCollection> = None;

    let mut pos = 0usize;
    while pos < desc.len() {
        let prefix = desc[pos];
        pos += 1;

        // Long item (HID 1.11 section 6.2.2.3).
        if prefix == 0xFE {
            if pos + 2 > desc.len() {
                break;
            }
            let data_size = desc[pos] as usize;
            pos += 2;
            if pos.checked_add(data_size).is_none_or(|end| end > desc.len()) {
                break;
            }
            pos += data_size;
            continue;
        }

        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let item_type = (prefix >> 2) & 0x03;
        let tag = (prefix >> 4) & 0x0F;

        if pos.checked_add(size).is_none_or(|end| end > desc.len()) {
            break;
        }
        let data_slice = &desc[pos..pos + size];
        let value = read_le_u32(data_slice);
        pos += size;

        match item_type {
            // Main items
            0 => {
                local.flush_range();
                match tag {
                    0x08 | 0x09 | 0x0B => {
                        if let Some(col) = active.as_mut() {
                            let bits = (global.report_size as u64).saturating_mul(global.report_count as u64);
                            match tag {
                                0x08 => record_bits(&mut col.input_bits, global.report_id, bits),
                                0x09 => record_bits(&mut col.output_bits, global.report_id, bits),
                                0x0B => {
                                    record_bits(&mut col.feature_bits, global.report_id, bits);
                                    emit_feature_values(&mut col.feature_values, &global, &local, value);
                                }
                                _ => {}
                            }
                        }
                    }
                    0x0A => {
                        if depth == 0 {
                            if value == 0x01 {
                                let (usage_page, usage) = local.first_usage(global.usage_page);
                                active = Some(ActiveCollection {
                                    usage_page,
                                    usage,
                                    input_bits: BTreeMap::new(),
                                    output_bits: BTreeMap::new(),
                                    feature_bits: BTreeMap::new(),
                                    feature_values: Vec::new(),
                                });
                            } else {
                                active = None;
                            }
                        }
                        depth += 1;
                    }
                    0x0C if depth > 0 => {
                        depth -= 1;
                        if depth == 0
                            && let Some(col) = active.take()
                        {
                            collections.push(ParsedCollection {
                                usage_page: col.usage_page,
                                usage: col.usage,
                                input_length: max_report_length(&col.input_bits),
                                output_length: max_report_length(&col.output_bits),
                                feature_length: max_report_length(&col.feature_bits),
                                feature_values: col.feature_values,
                            });
                        }
                    }
                    _ => {}
                }
                local.clear();
            }
            // Global items
            1 => match tag {
                0x00 => global.usage_page = value as u16,
                0x07 => global.report_size = value,
                0x08 => global.report_id = value as u8,
                0x09 => global.report_count = value,
                0x0A => {
                    if stack.len() < MAX_STACK {
                        stack.push(global);
                    }
                }
                0x0B => {
                    if let Some(saved) = stack.pop() {
                        global = saved;
                    }
                }
                _ => {}
            },
            // Local items
            2 => match tag {
                0x00 => {
                    let usage = parse_local_usage(value, size, global.usage_page);
                    local.usages.push(LocalUsageEntry::Single(usage));
                }
                0x01 => {
                    local.pending_min = Some(parse_local_usage(value, size, global.usage_page));
                    if local.pending_max.is_some() {
                        local.flush_range();
                    }
                }
                0x02 => {
                    local.pending_max = Some(parse_local_usage(value, size, global.usage_page));
                    if local.pending_min.is_some() {
                        local.flush_range();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    collections
}

fn device_node_path(path: &str) -> &str {
    path.split_once('#').map_or(path, |(node, _)| node)
}

fn open_raw(path: &str, flags: libc::c_int) -> Option<OwnedFd> {
    let c_path = CString::new(device_node_path(path).as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated string.
    let fd = unsafe { libc::open(c_path.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        None
    } else {
        // SAFETY: `fd` was just opened and is exclusively owned by `OwnedFd`.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn create_cancel_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for 2 ints; on success both fds are owned here.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if rc < 0 {
        return None;
    }
    // SAFETY: both fds were just returned by `pipe2`.
    unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn wake_pipe(fd: RawFd) {
    let byte: u8 = 1;
    // SAFETY: writes one byte to a valid pipe write end.
    unsafe {
        let _ = libc::write(fd, (&raw const byte).cast(), 1);
    }
}

fn is_again(errno: Option<i32>) -> bool {
    errno == Some(libc::EAGAIN) || errno == Some(libc::EWOULDBLOCK)
}

fn read_hidraw_version(dev_name: &str, bustype: u32) -> u16 {
    if bustype != BUS_USB {
        return 0;
    }
    let start = Path::new("/sys/class/hidraw").join(dev_name).join("device");
    let mut current = fs::canonicalize(start).ok();
    for _ in 0..4 {
        let Some(dir) = current.take() else {
            break;
        };
        if let Ok(text) = fs::read_to_string(dir.join("bcdDevice"))
            && let Ok(ver) = u16::from_str_radix(text.trim(), 16)
        {
            return ver;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    0
}

fn describe_hidraw(dev_name: &str) -> Vec<HidDeviceInfo> {
    let node_path = format!("/dev/{dev_name}");
    let Some(fd) = open_raw(&node_path, libc::O_RDONLY | libc::O_NONBLOCK) else {
        return Vec::new();
    };
    let mut raw_info = HidrawDevInfo::default();
    // SAFETY: `raw_info` matches `HIDIOCGRAWINFO`.
    if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRAWINFO, &mut raw_info) } < 0 {
        return Vec::new();
    }
    let mut desc_size: u32 = 0;
    // SAFETY: `desc_size` matches `HIDIOCGRDESCSIZE`.
    if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESCSIZE, &mut desc_size) } < 0 || desc_size == 0 {
        return Vec::new();
    }
    let mut desc = alloc_descriptor_buf();
    desc.size = desc_size.min(HID_MAX_DESCRIPTOR_SIZE as u32);
    // SAFETY: `desc` is heap-allocated and matches `HIDIOCGRDESC`.
    if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESC, &mut *desc) } < 0 {
        return Vec::new();
    }
    let used = (desc.size as usize).min(HID_MAX_DESCRIPTOR_SIZE);
    let collections = parse_report_descriptor(&desc.value[..used]);
    let vendor_id = raw_info.vendor as u16;
    let product_id = raw_info.product as u16;
    let version = read_hidraw_version(dev_name, raw_info.bustype);
    let multiple = collections.len() > 1;
    collections
        .into_iter()
        .enumerate()
        .map(|(index, col)| HidDeviceInfo {
            path: if multiple {
                format!("{node_path}#{index}")
            } else {
                node_path.clone()
            },
            vendor_id,
            product_id,
            version,
            usage_page: col.usage_page,
            usage: col.usage,
            input_length: col.input_length,
            output_length: col.output_length,
            feature_length: col.feature_length,
            feature_values: col.feature_values,
        })
        .collect()
}

fn hidraw_index(name: &str) -> Option<u32> {
    name.strip_prefix("hidraw")?.parse().ok()
}

fn parse_uevent_hidraw_path(payload: &[u8]) -> Option<String> {
    let mut action = None;
    let mut subsystem = None;
    let mut devname = None;
    let mut devpath = None;
    for part in payload.split(|&b| b == 0) {
        let Ok(line) = std::str::from_utf8(part) else {
            continue;
        };
        if let Some(v) = line.strip_prefix("ACTION=") {
            action = Some(v);
        } else if let Some(v) = line.strip_prefix("SUBSYSTEM=") {
            subsystem = Some(v);
        } else if let Some(v) = line.strip_prefix("DEVNAME=") {
            devname = Some(v);
        } else if let Some(v) = line.strip_prefix("DEVPATH=") {
            devpath = Some(v);
        }
    }
    if subsystem != Some("hidraw") || !matches!(action, Some("add" | "remove")) {
        return None;
    }
    if let Some(name) = devname {
        return Some(format!("/dev/{}", name.trim_start_matches("/dev/")));
    }
    let name = devpath?.rsplit('/').next()?;
    name.starts_with("hidraw").then(|| format!("/dev/{name}"))
}

fn open_netlink_uevent() -> Option<OwnedFd> {
    // SAFETY: standard Linux netlink uevent datagram socket.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` was just returned by `socket`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let rcvbuf: libc::c_int = 256 * 1024;
    // SAFETY: optional receive buffer bump; failure is harmless.
    unsafe {
        let _ = libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const rcvbuf).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
    // SAFETY: `sockaddr_nl` is plain old data; all-zeros is valid (including `nl_pad`).
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0;
    addr.nl_groups = 1;
    // SAFETY: `addr` is properly initialized and sized for `AF_NETLINK`.
    let bound = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    (bound == 0).then_some(fd)
}

struct Watcher {
    stopping: Arc<AtomicBool>,
    cancel_write: OwnedFd,
    thread: JoinHandle<()>,
}

impl Watcher {
    fn stop(self) {
        self.stopping.store(true, Ordering::SeqCst);
        wake_pipe(self.cancel_write.as_raw_fd());
        let _ = self.thread.join();
    }
}

/// Linux implementation of [`HidBus`] backed by `/dev/hidraw*` and `NETLINK_KOBJECT_UEVENT`.
pub struct LinuxHidBus {
    watcher: Mutex<Option<Watcher>>,
}

impl Default for LinuxHidBus {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxHidBus {
    pub fn new() -> Self {
        LinuxHidBus {
            watcher: Mutex::new(None),
        }
    }
}

impl Drop for LinuxHidBus {
    fn drop(&mut self) {
        if let Some(watcher) = crate::lock(&self.watcher).take() {
            watcher.stop();
        }
    }
}

impl HidBus for LinuxHidBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        let Ok(entries) = fs::read_dir("/dev") else {
            return Vec::new();
        };
        let mut names: Vec<(u32, String)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let index = hidraw_index(&name)?;
                Some((index, name))
            })
            .collect();
        names.sort_by_key(|(index, _)| *index);
        names.into_iter().flat_map(|(_, name)| describe_hidraw(&name)).collect()
    }

    fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        let fd = open_raw(&device.path, libc::O_RDWR | libc::O_NONBLOCK)?;
        Some(Box::new(LinuxHidDevice {
            info: device.clone(),
            fd,
        }))
    }

    fn open_input(&self, device: &HidDeviceInfo) -> Option<Arc<dyn HidInput>> {
        let fd = open_raw(&device.path, libc::O_RDONLY | libc::O_NONBLOCK)?;
        let (cancel_read, cancel_write) = create_cancel_pipe()?;
        Some(Arc::new(LinuxHidInput {
            info: device.clone(),
            fd,
            cancel_read,
            cancel_write,
            cancelled: AtomicBool::new(false),
            read_lock: Mutex::new(()),
        }))
    }

    fn watch(&self, handler: Option<HidChanged>) {
        let previous = crate::lock(&self.watcher).take();
        if let Some(watcher) = previous {
            watcher.stop();
        }
        let Some(handler) = handler else {
            return;
        };
        let Some(netlink) = open_netlink_uevent() else {
            log::warn!("Could not open NETLINK_KOBJECT_UEVENT socket for HID hotplug.");
            return;
        };
        let Some((cancel_read, cancel_write)) = create_cancel_pipe() else {
            return;
        };
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = stopping.clone();
        let spawned = thread::Builder::new()
            .name("OpenSense HID uevent".into())
            .spawn(move || {
                let mut buffer = [0u8; 4096];
                while !thread_stopping.load(Ordering::SeqCst) {
                    let mut fds = [
                        libc::pollfd {
                            fd: netlink.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: cancel_read.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    // SAFETY: both fds remain valid for the duration of `poll`.
                    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
                    if rc < 0 {
                        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        break;
                    }
                    if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
                        || thread_stopping.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    if fds[0].revents & libc::POLLIN != 0 {
                        loop {
                            // SAFETY: `buffer` is valid writable memory.
                            let n =
                                unsafe { libc::recv(netlink.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };
                            if n > 0 {
                                if let Some(path) = parse_uevent_hidraw_path(&buffer[..n as usize]) {
                                    let cb = handler.clone();
                                    let _ = thread::Builder::new()
                                        .name("OpenSense HID change".into())
                                        .spawn(move || cb(&path));
                                }
                                continue;
                            }
                            if n < 0 {
                                let errno = io::Error::last_os_error().raw_os_error();
                                if is_again(errno) {
                                    break;
                                }
                                if errno == Some(libc::EINTR) {
                                    continue;
                                }
                            }
                            break;
                        }
                    }
                    if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        break;
                    }
                }
            });
        if let Ok(thread) = spawned {
            *crate::lock(&self.watcher) = Some(Watcher {
                stopping,
                cancel_write,
                thread,
            });
        }
    }
}

struct LinuxHidDevice {
    info: HidDeviceInfo,
    fd: OwnedFd,
}

impl HidDevice for LinuxHidDevice {
    fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    fn get_feature(&mut self, report: &mut [u8]) -> bool {
        if report.is_empty() || report.len() > 0x3FFF {
            return false;
        }
        let req = hidiocgfeature(report.len());
        // SAFETY: `report` is a valid mutable buffer matching the length encoded in `req`.
        let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), req, report.as_mut_ptr()) };
        rc > 0
    }

    fn set_feature(&mut self, report: &[u8]) -> bool {
        if report.is_empty() || report.len() > 0x3FFF {
            return false;
        }
        let req = hidiocsfeature(report.len());
        // SAFETY: `report` is a valid buffer matching the length encoded in `req`.
        let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), req, report.as_ptr()) };
        rc >= 0
    }

    fn write(&mut self, report: &[u8]) -> bool {
        if report.is_empty() {
            return false;
        }
        let mut written = 0usize;
        while written < report.len() {
            // SAFETY: `report[written..]` is valid readable memory.
            let n = unsafe {
                libc::write(
                    self.fd.as_raw_fd(),
                    report[written..].as_ptr().cast(),
                    report.len() - written,
                )
            };
            if n > 0 {
                written += n as usize;
                continue;
            }
            if n < 0 {
                let errno = io::Error::last_os_error().raw_os_error();
                if errno == Some(libc::EINTR) {
                    continue;
                }
                if is_again(errno) {
                    let mut pfd = libc::pollfd {
                        fd: self.fd.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    // SAFETY: single valid pollfd entry.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 500) };
                    if rc > 0 && pfd.revents & libc::POLLOUT != 0 {
                        continue;
                    }
                }
            }
            return false;
        }
        true
    }
}

struct LinuxHidInput {
    info: HidDeviceInfo,
    fd: OwnedFd,
    cancel_read: OwnedFd,
    cancel_write: OwnedFd,
    cancelled: AtomicBool,
    read_lock: Mutex<()>,
}

impl HidInput for LinuxHidInput {
    fn info(&self) -> &HidDeviceInfo {
        &self.info
    }

    fn read(&self, report: &mut [u8]) -> Option<usize> {
        let _guard = crate::lock(&self.read_lock);
        if self.cancelled.load(Ordering::SeqCst) || report.is_empty() {
            return None;
        }
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.cancel_read.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: both fds live as long as `self`.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return None;
            }
            if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
                || self.cancelled.load(Ordering::SeqCst)
            {
                return None;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                // SAFETY: `report` is valid writable memory of length `report.len()`.
                let n = unsafe { libc::read(self.fd.as_raw_fd(), report.as_mut_ptr().cast(), report.len()) };
                if n > 0 {
                    return (!self.cancelled.load(Ordering::SeqCst)).then_some(n as usize);
                }
                if n == 0 {
                    return None;
                }
                let errno = io::Error::last_os_error().raw_os_error();
                if is_again(errno) || errno == Some(libc::EINTR) {
                    continue;
                }
                return None;
            }
            if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return None;
            }
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        wake_pipe(self.cancel_write.as_raw_fd());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::hid::{darfon_keyboard, ec_hid, hotkey_input, kyd100, usb_keyboard_protocol};

    fn to_device_info(path: &str, vid: u16, pid: u16, col: &ParsedCollection) -> HidDeviceInfo {
        HidDeviceInfo {
            path: path.to_owned(),
            vendor_id: vid,
            product_id: pid,
            version: 0,
            usage_page: col.usage_page,
            usage: col.usage,
            input_length: col.input_length,
            output_length: col.output_length,
            feature_length: col.feature_length,
            feature_values: col.feature_values.clone(),
        }
    }

    #[test]
    fn parses_kyd100_ff5a_descriptor() {
        let desc: &[u8] = &[
            0x06, 0x5A, 0xFF, // Usage Page (0xFF5A)
            0x09, 0x01, // Usage (0x01)
            0xA1, 0x01, // Collection (Application)
            // Report 0xA1: light list (0x11 u8 count, 0x21 u8[3] ids)
            0x85, 0xA1, //   Report ID (0xA1)
            0x09, 0x11, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x21, 0x75, 0x08, 0x95, 0x03, 0xB1, 0x02,
            // Report 0xA2: select light (0x21 u8 id)
            0x85, 0xA2, //   Report ID (0xA2)
            0x09, 0x21, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02,
            // Report 0xA3: info (0x21 u8, 0x34 u8, 0x32 u8, 0x35 u8 leds, 0x31 u32 attrs)
            0x85, 0xA3, //   Report ID (0xA3)
            0x09, 0x21, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x34, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x32,
            0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x35, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x31, 0x75, 0x20,
            0x95, 0x01, 0xB1, 0x02,
            // Report 0xA4: update (0x21, 0x41, 0x43, 0x42, 0x44, 0x45, 0x46, 0x47 u8 each; 0x48 u16 zones)
            0x85, 0xA4, //   Report ID (0xA4)
            0x09, 0x21, 0x09, 0x41, 0x09, 0x43, 0x09, 0x42, 0x09, 0x44, 0x09, 0x45, 0x09, 0x46, 0x09, 0x47, 0x75, 0x08,
            0x95, 0x08, 0xB1, 0x02, 0x09, 0x48, 0x75, 0x10, 0x95, 0x01, 0xB1, 0x02, 0xC0, // End Collection
        ];
        let cols = parse_report_descriptor(desc);
        assert_eq!(cols.len(), 1);
        let info = to_device_info("/dev/hidraw0", 0x0CF2, 0x5130, &cols[0]);
        assert!(kyd100::matches(&info));
        assert_eq!((info.usage_page, info.usage), (0xFF5A, 0x01));
        // Report 0xA4 has 8 + 2 = 10 data bytes + 1 report id = 11 bytes.
        assert_eq!(info.feature_length, 11);
        assert_eq!(info.input_length, 0);
        assert_eq!(info.output_length, 0);
        assert_eq!(kyd100::width(&info, 0xA3, kyd100::LEDS_USAGE), 1);
        assert_eq!(kyd100::width(&info, 0xA3, kyd100::ATTRIBUTES_USAGE), 4);
        assert_eq!(kyd100::width(&info, 0xA4, 0x41), 1);
        assert_eq!(kyd100::width(&info, 0xA4, 0x48), 2);
        assert_eq!(info.feature_value(0xA1, 0xFF5A, 0x21).unwrap().report_count, 3);
    }

    #[test]
    fn parses_ec_hid_ff05_descriptor() {
        let desc: &[u8] = &[
            0x06, 0x05, 0xFF, // Usage Page (0xFF05)
            0x09, 0x01, // Usage (0x01)
            0xA1, 0x01, // Collection (Application)
            0x85, 0xA0, //   Report ID (0xA0)
            0x09, 0x02, //   Usage (0x02)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x40, //   Report Count (64)
            0xB1, 0x02, //   Feature (Data,Var,Abs)
            0xC0, // End Collection
        ];
        let cols = parse_report_descriptor(desc);
        assert_eq!(cols.len(), 1);
        let info = to_device_info("/dev/hidraw1", 0x1025, 0x174B, &cols[0]);
        assert!(ec_hid::matches(&info));
        assert_eq!(info.feature_length, 65);
        assert_eq!(info.input_length, 0);
        assert_eq!(info.output_length, 0);
    }

    #[test]
    fn parses_per_key_usb_ff02_descriptor() {
        let desc: &[u8] = &[
            0x06, 0x02, 0xFF, // Usage Page (0xFF02)
            0x09, 0x01, // Usage (0x01)
            0xA1, 0x01, // Collection (Application)
            0x09, 0x02, //   Usage (0x02)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x08, //   Report Count (8)
            0xB1, 0x02, //   Feature (Data,Var,Abs)
            0x09, 0x03, //   Usage (0x03)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x40, //   Report Count (64)
            0x91, 0x02, //   Output (Data,Var,Abs)
            0xC0, // End Collection
        ];
        let cols = parse_report_descriptor(desc);
        assert_eq!(cols.len(), 1);
        let info = to_device_info("/dev/hidraw2", 0x04F2, 0x0117, &cols[0]);
        assert!(usb_keyboard_protocol::is_command_interface(&info));
        assert!(usb_keyboard_protocol::is_lighting_interface(&info));
        assert_eq!(info.feature_length, 9);
        assert_eq!(info.output_length, 65);
        assert_eq!(info.input_length, 0);
    }

    #[test]
    fn parses_darfon_ff01_descriptor() {
        let desc: &[u8] = &[
            0x06, 0x01, 0xFF, // Usage Page (0xFF01)
            0x09, 0x01, // Usage (0x01)
            0xA1, 0x01, // Collection (Application)
            0x09, 0x01, //   Usage (0x01)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x08, //   Report Count (8)
            0xB1, 0x02, //   Feature (Data,Var,Abs)
            0x09, 0x02, //   Usage (0x02)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x40, //   Report Count (64)
            0x91, 0x02, //   Output (Data,Var,Abs)
            0xC0, // End Collection
        ];
        let cols = parse_report_descriptor(desc);
        assert_eq!(cols.len(), 1);
        let info = to_device_info("/dev/hidraw3", 0x0D62, 0x9A1A, &cols[0]);
        assert!(darfon_keyboard::matches(&info));
        assert!(usb_keyboard_protocol::is_command_interface(&info));
        assert!(usb_keyboard_protocol::is_lighting_interface(&info));
        assert_eq!(info.feature_length, 9);
        assert_eq!(info.output_length, 65);
    }

    #[test]
    fn parses_oem_hotkey_0088_0001_descriptor_and_composite_split() {
        let desc: &[u8] = &[
            // TLC 1: standard keyboard (0x0001 / 0x0006)
            0x05, 0x01, // Usage Page (Generic Desktop)
            0x09, 0x06, // Usage (Keyboard)
            0xA1, 0x01, // Collection (Application)
            0x85, 0x01, //   Report ID (1)
            0x75, 0x08, //   Report Size (8)
            0x95, 0x08, //   Report Count (8)
            0x81, 0x02, //   Input (Data,Var,Abs)
            0xC0, // End Collection
            // TLC 2: Acer OEM hotkey (0x0088 / 0x0001)
            0x05, 0x88, // Usage Page (0x0088)
            0x09, 0x01, // Usage (0x0001)
            0xA1, 0x01, // Collection (Application)
            0x85, 0x04, //   Report ID (4)
            0xA4, //   Push
            0x75, 0x08, //   Report Size (8)
            0x95, 0x02, //   Report Count (2)
            0x81, 0x02, //   Input (Data,Var,Abs)
            0xB4, //   Pop
            0xC0, // End Collection
        ];
        let cols = parse_report_descriptor(desc);
        assert_eq!(cols.len(), 2);
        let kb = to_device_info("/dev/hidraw4#0", 0x1025, 0x174B, &cols[0]);
        let hotkey = to_device_info("/dev/hidraw4#1", 0x1025, 0x174B, &cols[1]);
        assert!(!hotkey_input::matches(&kb));
        assert!(hotkey_input::matches(&hotkey));
        assert_eq!(hotkey.input_length, 3);
        assert_eq!(hotkey.output_length, 0);
        assert_eq!(hotkey.feature_length, 0);
    }

    #[test]
    fn parses_uevent_hidraw_messages() {
        let add = b"add@/devices/pci/hidraw/hidraw3\0ACTION=add\0SUBSYSTEM=hidraw\0DEVNAME=hidraw3\0";
        assert_eq!(parse_uevent_hidraw_path(add).as_deref(), Some("/dev/hidraw3"));
        let ignored = b"add@/devices/pci/input/input4\0ACTION=add\0SUBSYSTEM=input\0DEVNAME=input/event4\0";
        assert_eq!(parse_uevent_hidraw_path(ignored), None);
        let change = b"change@/devices/pci/hidraw/hidraw3\0ACTION=change\0SUBSYSTEM=hidraw\0DEVNAME=hidraw3\0";
        assert_eq!(parse_uevent_hidraw_path(change), None);
    }
}
