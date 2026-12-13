//! The Task Scheduler calls OpenSense needs: tasks in the root folder, described by their XML.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{BSTR, Result};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // The UI thread already has COM (WinUI's apartment); a maintenance command (--enable-autostart) has none yet.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// A connection to the Task Scheduler service and its root folder, with COM uninitialized only after all COM pointers drop.
fn with_root<T>(f: impl FnOnce(&ITaskFolder) -> Result<T>) -> Result<T> {
    let _com = ComGuard::init();
    let folder = unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )?;
        service.GetFolder(&BSTR::from("\\"))?
    };
    let result = f(&folder);
    drop(folder);
    result
}

fn is_not_found(error: &windows_core::Error) -> bool {
    error.code() == ERROR_FILE_NOT_FOUND.to_hresult()
}

/// The task's XML, or `None` when there is no such task.
pub fn read_xml(name: &str) -> Result<Option<String>> {
    with_root(|folder| match unsafe { folder.GetTask(&BSTR::from(name)) } {
        Ok(task) => Ok(Some(String::from_utf16_lossy(&unsafe { task.Xml()? }))),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    })
}

/// Creates the task, or replaces the one of that name. A task that runs with the highest rights needs an elevated caller.
pub fn register(name: &str, xml: &str) -> Result<()> {
    with_root(|folder| {
        unsafe {
            folder.RegisterTask(
                &BSTR::from(name),
                &BSTR::from(xml),
                TASK_CREATE_OR_UPDATE.0,
                &VARIANT::default(),
                &VARIANT::default(),
                TASK_LOGON_INTERACTIVE_TOKEN,
                &VARIANT::default(),
            )?;
        }
        Ok(())
    })
}

/// Removes the task; nothing happens when there is none.
pub fn delete(name: &str) -> Result<()> {
    with_root(|folder| match unsafe { folder.DeleteTask(&BSTR::from(name), 0) } {
        Err(error) if is_not_found(&error) => Ok(()),
        other => other,
    })
}
