//! The Task Scheduler calls OpenSense needs (C#'s `ScheduledTasks`): tasks in the root folder, described by their XML.

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{BSTR, Result};

/// A connection to the Task Scheduler service and its root folder.
fn root() -> Result<ITaskFolder> {
    unsafe {
        // The UI thread already has COM (WinUI's apartment); a maintenance command (--enable-autostart) has none yet.
        _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )?;
        service.GetFolder(&BSTR::from("\\"))
    }
}

fn is_not_found(error: &windows_core::Error) -> bool {
    error.code() == ERROR_FILE_NOT_FOUND.to_hresult()
}

/// The task's XML, or `None` when there is no such task.
pub fn read_xml(name: &str) -> Result<Option<String>> {
    let folder = root()?;
    match unsafe { folder.GetTask(&BSTR::from(name)) } {
        Ok(task) => Ok(Some(String::from_utf16_lossy(&unsafe { task.Xml()? }))),
        Err(error) if is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Creates the task, or replaces the one of that name. A task that runs with the highest rights needs an elevated caller.
pub fn register(name: &str, xml: &str) -> Result<()> {
    let folder = root()?;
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
}

/// Removes the task; nothing happens when there is none.
pub fn delete(name: &str) -> Result<()> {
    let folder = root()?;
    match unsafe { folder.DeleteTask(&BSTR::from(name), 0) } {
        Err(error) if is_not_found(&error) => Ok(()),
        other => other,
    }
}
