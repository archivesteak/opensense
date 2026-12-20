//! The machine's HID interfaces, through the OS HID driver.

use std::fmt;
use std::sync::Arc;

/// A value in a report, as the report descriptor declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidValueField {
    pub report_id: u8,
    pub usage_page: u16,
    pub usage: u16,
    /// Bits per value.
    pub bit_size: i32,
    /// How many values of that size.
    pub report_count: i32,
}

/// A HID interface (one top-level collection) and what its report descriptor says about it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version: u16,
    pub usage_page: u16,
    pub usage: u16,
    /// Report lengths in bytes, including the report id byte (0 when there are none).
    pub input_length: i32,
    pub output_length: i32,
    pub feature_length: i32,
    pub feature_values: Vec<HidValueField>,
}

impl HidDeviceInfo {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: &str,
        vendor_id: u16,
        product_id: u16,
        version: u16,
        usage_page: u16,
        usage: u16,
        input_length: i32,
        output_length: i32,
        feature_length: i32,
    ) -> Self {
        HidDeviceInfo {
            path: path.to_owned(),
            vendor_id,
            product_id,
            version,
            usage_page,
            usage,
            input_length,
            output_length,
            feature_length,
            feature_values: Vec::new(),
        }
    }

    /// The declared value `usage` in feature report `report_id`; None when there is none.
    pub fn feature_value(&self, report_id: u8, usage_page: u16, usage: u16) -> Option<&HidValueField> {
        self.feature_values
            .iter()
            .find(|v| v.report_id == report_id && v.usage_page == usage_page && v.usage == usage)
    }
}

impl fmt::Display for HidDeviceInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04X}:{:04X} rev {:04X} usage page {:04X} usage {:04X} reports in {} out {} feature {}",
            self.vendor_id,
            self.product_id,
            self.version,
            self.usage_page,
            self.usage,
            self.input_length,
            self.output_length,
            self.feature_length
        )
    }
}

/// Told the path of a HID interface that arrived or left.
pub type HidChanged = Arc<dyn Fn(&str) + Send + Sync>;

pub trait HidBus: Send + Sync {
    fn enumerate(&self) -> Vec<HidDeviceInfo>;

    /// Opens an interface for reports; None when it is gone or held exclusively.
    fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>>;

    /// Opens an interface for read-only input reports (`FILE_FLAG_OVERLAPPED` on Windows, so a pending read can be
    /// cancelled on shutdown or disconnect); None when it is gone or cannot be opened.
    fn open_input(&self, _device: &HidDeviceInfo) -> Option<Arc<dyn HidInput>> {
        None
    }

    /// Calls `handler` (on a worker thread) when a HID interface arrives or leaves, with its path; None stops it. Buses
    /// that can't tell ignore it.
    fn watch(&self, handler: Option<HidChanged>) {
        let _ = handler;
    }
}

/// An open read-only HID input stream; [`HidInput::cancel`] wakes any blocked [`HidInput::read`].
pub trait HidInput: Send + Sync {
    fn info(&self) -> &HidDeviceInfo;

    /// Blocks until the next input report arrives (`report` must be at least `info().input_length` bytes), returning
    /// the number of bytes read, or None once cancelled or disconnected.
    fn read(&self, report: &mut [u8]) -> Option<usize>;

    /// Cancels any read in progress and any future read on this handle.
    fn cancel(&self);
}

/// An open HID interface. Calls are synchronous; dropping it closes it.
pub trait HidDevice: Send {
    fn info(&self) -> &HidDeviceInfo;

    /// Reads a feature report; `report[0]` is the report id and the rest is filled in.
    fn get_feature(&mut self, report: &mut [u8]) -> bool;

    /// Sends a feature report; `report[0]` is the report id.
    fn set_feature(&mut self, report: &[u8]) -> bool;

    /// Sends an output report on the interrupt pipe; `report[0]` is the report id.
    fn write(&mut self, report: &[u8]) -> bool;
}

/// A bus with no interfaces, for when the real one could not be opened.
pub struct UnavailableHidBus;

impl HidBus for UnavailableHidBus {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        Vec::new()
    }

    fn open(&self, _device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
        None
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
        CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL,
        CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification,
        CM_Unregister_Notification, CR_BUFFER_SMALL, CR_SUCCESS, HCMNOTIFICATION,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidD_FreePreparsedData, HidD_GetAttributes,
        HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData, HidD_SetFeature, HidP_Feature, HidP_GetCaps,
        HidP_GetValueCaps, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0, WIN32_ERROR,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects};
    use windows::core::{HRESULT, HSTRING, PCWSTR};

    use super::{HidBus, HidChanged, HidDevice, HidDeviceInfo, HidInput, HidValueField};

    struct Handle(HANDLE);

    // SAFETY: a kernel handle may be used from any thread.
    unsafe impl Send for Handle {}
    // SAFETY: handle operations are serialized by callers (`WindowsHidInput::read_lock`) or thread-safe (`SetEvent`,
    // `CancelIoEx`).
    unsafe impl Sync for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: owned, valid handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn open_path(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Option<Handle> {
        let path = HSTRING::from(path);
        // SAFETY: plain call; the handle is owned by the result.
        unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
            .ok()
            .filter(|h| !h.is_invalid())
            .map(Handle)
        }
    }

    fn create_event() -> Option<Handle> {
        // SAFETY: unnamed manual-reset event, owned by the result.
        unsafe { CreateEventW(None, true, false, PCWSTR::null()).ok().map(Handle) }
    }

    fn is_win32_error(error: &windows::core::Error, code: WIN32_ERROR) -> bool {
        error.code() == HRESULT::from_components(1, 7, code.0 & 0xFFFF)
    }

    /// What the configuration manager calls back into.
    struct Watcher {
        handler: Mutex<Option<HidChanged>>,
    }

    pub struct WindowsHidBus {
        watcher: Arc<Watcher>,
        registration: Mutex<Option<HCMNOTIFICATION>>,
    }

    // SAFETY: the registration handle is only used under its lock.
    unsafe impl Send for WindowsHidBus {}
    unsafe impl Sync for WindowsHidBus {}

    impl Default for WindowsHidBus {
        fn default() -> Self {
            WindowsHidBus::new()
        }
    }

    impl WindowsHidBus {
        pub fn new() -> Self {
            WindowsHidBus {
                watcher: Arc::new(Watcher {
                    handler: Mutex::new(None),
                }),
                registration: Mutex::new(None),
            }
        }

        /// Arrivals and removals of HID interfaces, through the configuration manager's notifications (a service gets no
        /// window messages). Registered with the first handler.
        fn register(&self) -> Option<HCMNOTIFICATION> {
            // SAFETY: the filter lives across the call; the context is the watcher, which outlives the registration (it is
            // unregistered in drop, which waits for callbacks in progress).
            unsafe {
                let mut filter = CM_NOTIFY_FILTER {
                    cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
                    FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
                    ..Default::default()
                };
                filter.u.DeviceInterface.ClassGuid = HidD_GetHidGuid();
                let mut registration = HCMNOTIFICATION::default();
                let context = Arc::as_ptr(&self.watcher).cast::<c_void>();
                (CM_Register_Notification(&filter, Some(context), Some(on_notification), &mut registration)
                    == CR_SUCCESS)
                    .then_some(registration)
            }
        }
    }

    /// Hands the news to another thread: the configuration manager's thread must not wait on anything.
    unsafe extern "system" fn on_notification(
        _notification: HCMNOTIFICATION,
        context: *const c_void,
        action: CM_NOTIFY_ACTION,
        data: *const CM_NOTIFY_EVENT_DATA,
        _size: u32,
    ) -> u32 {
        if (action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL)
            && !data.is_null()
        {
            // SAFETY: the context is the registered watcher; the interface's path follows the class GUID, NUL-terminated.
            let (watcher, path) = unsafe {
                let watcher = &*context.cast::<Watcher>();
                let link = std::ptr::addr_of!((*data).u.DeviceInterface.SymbolicLink).cast::<u16>();
                (watcher, PCWSTR(link).to_string().unwrap_or_default())
            };
            if let Some(handler) = watcher.handler.lock().unwrap_or_else(|p| p.into_inner()).clone() {
                let _ = std::thread::Builder::new()
                    .name("OpenSense HID change".to_owned())
                    .spawn(move || handler(&path));
            }
        }
        0
    }

    impl Drop for WindowsHidBus {
        fn drop(&mut self) {
            *self.watcher.handler.lock().unwrap_or_else(|p| p.into_inner()) = None;
            if let Some(registration) = self.registration.lock().unwrap_or_else(|p| p.into_inner()).take() {
                // SAFETY: registered by `register`; this waits for a callback in progress.
                unsafe {
                    CM_Unregister_Notification(registration);
                }
            }
        }
    }

    impl HidBus for WindowsHidBus {
        fn enumerate(&self) -> Vec<HidDeviceInfo> {
            // SAFETY: the buffer is sized by the call before it, and asked again when a device arrived in between.
            let buffer = unsafe {
                let hid_class = HidD_GetHidGuid();
                loop {
                    let mut length = 0u32;
                    if CM_Get_Device_Interface_List_SizeW(
                        &mut length,
                        &hid_class,
                        PCWSTR::null(),
                        CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                    ) != CR_SUCCESS
                    {
                        return Vec::new();
                    }
                    let mut buffer = vec![0u16; length as usize];
                    let result = CM_Get_Device_Interface_ListW(
                        &hid_class,
                        PCWSTR::null(),
                        &mut buffer,
                        CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                    );
                    if result == CR_SUCCESS {
                        break buffer;
                    }
                    if result != CR_BUFFER_SMALL {
                        return Vec::new();
                    }
                }
            };
            String::from_utf16_lossy(&buffer)
                .split('\0')
                .filter(|p| !p.is_empty())
                // No access rights needed to read the attributes, so this works for keyboards Windows holds too.
                .filter_map(|path| open_path(path, 0, FILE_ATTRIBUTE_NORMAL).and_then(|handle| describe(path, &handle)))
                .collect()
        }

        fn open(&self, device: &HidDeviceInfo) -> Option<Box<dyn HidDevice>> {
            let handle = open_path(&device.path, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_ATTRIBUTE_NORMAL)?;
            Some(Box::new(WindowsHidDevice {
                info: device.clone(),
                handle,
            }))
        }

        fn open_input(&self, device: &HidDeviceInfo) -> Option<Arc<dyn HidInput>> {
            // Input-only collections (such as Acer's 0x0088/0x0001 OEM hotkey TLC) have no output or feature reports, so
            // open with GENERIC_READ only and FILE_FLAG_OVERLAPPED so shutdown can cancel a blocked read immediately.
            let handle = open_path(&device.path, GENERIC_READ.0, FILE_FLAG_OVERLAPPED)?;
            let io_event = create_event()?;
            let stop_event = create_event()?;
            Some(Arc::new(WindowsHidInput {
                info: device.clone(),
                handle,
                io_event,
                stop_event,
                cancelled: AtomicBool::new(false),
                read_lock: Mutex::new(()),
            }))
        }

        fn watch(&self, handler: Option<HidChanged>) {
            let registering = handler.is_some();
            *self.watcher.handler.lock().unwrap_or_else(|p| p.into_inner()) = handler;
            let mut registration = self.registration.lock().unwrap_or_else(|p| p.into_inner());
            if registering && registration.is_none() {
                *registration = self.register();
            }
        }
    }

    fn describe(path: &str, handle: &Handle) -> Option<HidDeviceInfo> {
        // SAFETY: the preparsed data is freed on every path after it was got.
        unsafe {
            let mut attributes = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if HidD_GetAttributes(handle.0, &mut attributes) == 0
                || HidD_GetPreparsedData(handle.0, &mut preparsed) == 0
            {
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            let info = (HidP_GetCaps(preparsed, &mut caps) == HIDP_STATUS_SUCCESS).then(|| HidDeviceInfo {
                path: path.to_owned(),
                vendor_id: attributes.VendorID,
                product_id: attributes.ProductID,
                version: attributes.VersionNumber,
                usage_page: caps.UsagePage,
                usage: caps.Usage,
                input_length: caps.InputReportByteLength as i32,
                output_length: caps.OutputReportByteLength as i32,
                feature_length: caps.FeatureReportByteLength as i32,
                feature_values: feature_values(preparsed, caps.NumberFeatureValueCaps),
            });
            HidD_FreePreparsedData(preparsed);
            info
        }
    }

    /// The feature reports' values; a usage range becomes one field per usage.
    unsafe fn feature_values(preparsed: PHIDP_PREPARSED_DATA, count: u16) -> Vec<HidValueField> {
        if count == 0 {
            return Vec::new();
        }
        let mut caps = vec![HIDP_VALUE_CAPS::default(); count as usize];
        let mut count = count;
        // SAFETY: room for `count` caps.
        if unsafe { HidP_GetValueCaps(HidP_Feature, caps.as_mut_ptr(), &mut count, preparsed) } != HIDP_STATUS_SUCCESS {
            return Vec::new();
        }
        let mut fields = Vec::new();
        for cap in &caps[..count as usize] {
            // SAFETY: the union member read is the one IsRange says is there.
            unsafe {
                if cap.IsRange != 0 {
                    let range = cap.Anonymous.Range;
                    for usage in range.UsageMin..=range.UsageMax {
                        fields.push(HidValueField {
                            report_id: cap.ReportID,
                            usage_page: cap.UsagePage,
                            usage,
                            bit_size: cap.BitSize as i32,
                            report_count: 1,
                        });
                    }
                } else {
                    fields.push(HidValueField {
                        report_id: cap.ReportID,
                        usage_page: cap.UsagePage,
                        usage: cap.Anonymous.NotRange.Usage,
                        bit_size: cap.BitSize as i32,
                        report_count: cap.ReportCount as i32,
                    });
                }
            }
        }
        fields
    }

    struct WindowsHidDevice {
        info: HidDeviceInfo,
        handle: Handle,
    }

    impl HidDevice for WindowsHidDevice {
        fn info(&self) -> &HidDeviceInfo {
            &self.info
        }

        fn get_feature(&mut self, report: &mut [u8]) -> bool {
            // SAFETY: the buffer is the report's length.
            unsafe { HidD_GetFeature(self.handle.0, report.as_mut_ptr().cast(), report.len() as u32) != 0 }
        }

        fn set_feature(&mut self, report: &[u8]) -> bool {
            // SAFETY: the buffer is the report's length.
            unsafe { HidD_SetFeature(self.handle.0, report.as_ptr().cast(), report.len() as u32) != 0 }
        }

        fn write(&mut self, report: &[u8]) -> bool {
            let mut written = 0u32;
            // SAFETY: a synchronous write of the whole buffer.
            unsafe {
                WriteFile(self.handle.0, Some(report), Some(&mut written), None).is_ok()
                    && written as usize == report.len()
            }
        }
    }

    struct WindowsHidInput {
        info: HidDeviceInfo,
        handle: Handle,
        io_event: Handle,
        stop_event: Handle,
        cancelled: AtomicBool,
        read_lock: Mutex<()>,
    }

    impl HidInput for WindowsHidInput {
        fn info(&self) -> &HidDeviceInfo {
            &self.info
        }

        fn read(&self, report: &mut [u8]) -> Option<usize> {
            let _guard = self.read_lock.lock().unwrap_or_else(|p| p.into_inner());
            if self.cancelled.load(Ordering::SeqCst) || report.is_empty() {
                return None;
            }
            // SAFETY: manual-reset event owned by `self`, serialized by `read_lock`.
            unsafe {
                let _ = ResetEvent(self.io_event.0);
            }
            let mut overlapped = OVERLAPPED {
                hEvent: self.io_event.0,
                ..Default::default()
            };
            // SAFETY: `report` and `overlapped` stay valid until `GetOverlappedResult(..., true)` returns below.
            let started = unsafe { ReadFile(self.handle.0, Some(report), None, Some(&mut overlapped)) };
            if let Err(error) = &started
                && !is_win32_error(error, ERROR_IO_PENDING)
            {
                return None;
            }
            if started.is_err() {
                let handles = [self.io_event.0, self.stop_event.0];
                // SAFETY: both event handles live as long as `self`.
                let woke = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if woke.0 != WAIT_OBJECT_0.0 {
                    // SAFETY: cancels only this read; its completion is still waited for below before returning.
                    unsafe {
                        let _ = CancelIoEx(self.handle.0, Some(&overlapped));
                    }
                }
            }
            let mut transferred = 0u32;
            // SAFETY: waits for the overlapped operation started above to finish before `report` and `overlapped` drop.
            match unsafe { GetOverlappedResult(self.handle.0, &overlapped, &mut transferred, true) } {
                Ok(()) if !self.cancelled.load(Ordering::SeqCst) => Some(transferred as usize),
                _ => None,
            }
        }

        fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
            // SAFETY: handles live as long as `self`.
            unsafe {
                let _ = SetEvent(self.stop_event.0);
                let _ = CancelIoEx(self.handle.0, None);
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WindowsHidBus;
