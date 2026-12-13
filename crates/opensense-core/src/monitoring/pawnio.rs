//! PawnIO: the signed kernel driver LibreHardwareMonitor and FanControl use to read CPU registers
//! (https://pawnio.eu). It is installed system-wide by its own setup, and only elevated processes may use it. The
//! modules are embedded from PawnIO.Modules (LGPL-2.1, see `pawnio/COPYING.LGPL-2.1`).

use std::ffi::CStr;
use std::sync::{Mutex, OnceLock};

use opensense_contract::monitoring::SensorProblem;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows::core::HSTRING;
use windows_registry::LOCAL_MACHINE;

use super::export;

type Open = unsafe extern "system" fn(*mut isize) -> i32;
type Load = unsafe extern "system" fn(isize, *const u8, usize) -> i32;
type Execute = unsafe extern "system" fn(isize, *const u8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type Close = unsafe extern "system" fn(isize) -> i32;

/// PawnIOLib.dll from the PawnIO install (see PawnIOLib.h).
struct Library {
    open: Open,
    load: Load,
    execute: Execute,
    close: Close,
}

fn install_directory() -> Option<String> {
    let key = LOCAL_MACHINE
        .open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO")
        .ok()?;
    let location = key.get_string("InstallLocation").ok()?;
    std::path::Path::new(&location)
        .join("PawnIOLib.dll")
        .is_file()
        .then_some(location)
}

impl Library {
    fn try_load() -> Option<Library> {
        let path = std::path::Path::new(&install_directory()?).join("PawnIOLib.dll");
        // SAFETY: a full path to the library PawnIO's setup installed; it stays loaded for the process's life.
        let module: HMODULE =
            unsafe { LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH) }.ok()?;
        let loaded = (|| {
            Some(Library {
                open: export!(module, "pawnio_open", Open)?,
                load: export!(module, "pawnio_load", Load)?,
                execute: export!(module, "pawnio_execute", Execute)?,
                close: export!(module, "pawnio_close", Close)?,
            })
        })();
        if loaded.is_none() {
            // SAFETY: loaded above and not kept.
            let _ = unsafe { FreeLibrary(module) };
        }
        loaded
    }
}

fn shared() -> Option<&'static Library> {
    static SHARED: OnceLock<Option<Library>> = OnceLock::new();
    SHARED.get_or_init(Library::try_load).as_ref()
}

/// A PawnIO executor with one official signed module loaded.
pub struct PawnIOModule {
    library: &'static Library,
    handle: Mutex<isize>,
}

pub type Fail<'a> = &'a mut dyn FnMut(SensorProblem, Option<String>);

fn blob(name: &str) -> Option<&'static [u8]> {
    match name {
        "IntelMSR" => Some(include_bytes!("pawnio/IntelMSR.bin")),
        "AMDFamily17" => Some(include_bytes!("pawnio/AMDFamily17.bin")),
        _ => None,
    }
}

impl PawnIOModule {
    /// Opens an executor and loads the embedded module `name` (e.g. "IntelMSR").
    pub fn try_open(name: &str, fail: Fail) -> Option<PawnIOModule> {
        let Some(library) = shared() else {
            fail(SensorProblem::PawnIONotInstalled, None);
            return None;
        };
        let blob = blob(name).unwrap_or_else(|| panic!("PawnIO module {name} is not embedded."));
        let mut handle = 0isize;
        // SAFETY: the driver's own API, as PawnIOLib.h declares it.
        let hr = unsafe { (library.open)(&mut handle) };
        if hr < 0 {
            fail(SensorProblem::PawnIOUnavailable, Some(format!("0x{hr:08X}")));
            return None;
        }
        // SAFETY: the module's bytes outlive the call.
        let hr = unsafe { (library.load)(handle, blob.as_ptr(), blob.len()) };
        if hr < 0 {
            // SAFETY: opened above.
            unsafe { (library.close)(handle) };
            fail(SensorProblem::PawnIOModuleRefused, Some(format!("{name}, 0x{hr:08X}")));
            return None;
        }
        Some(PawnIOModule {
            library,
            handle: Mutex::new(handle),
        })
    }

    /// Runs `function` with one argument and one result; None if the driver refused.
    pub fn call(&self, function: &CStr, argument: u64) -> Option<u64> {
        let handle = crate::lock(&self.handle);
        if *handle == 0 {
            return None;
        }
        let mut output = 0u64;
        let mut written = 0usize;
        // SAFETY: `function` is NUL-terminated; one argument in, room for one result out, as the counts say.
        let hr = unsafe {
            (self.library.execute)(
                *handle,
                function.as_ptr().cast::<u8>(),
                &argument,
                1,
                &mut output,
                1,
                &mut written,
            )
        };
        (hr >= 0 && written == 1).then_some(output)
    }
}

impl Drop for PawnIOModule {
    fn drop(&mut self) {
        let mut handle = self.handle.lock().unwrap_or_else(|p| p.into_inner());
        if *handle != 0 {
            // SAFETY: opened by try_open, closed once.
            unsafe { (self.library.close)(*handle) };
            *handle = 0;
        }
    }
}
