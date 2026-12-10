//! Starts the OpenSense window in the notification area when the user signs in (C#'s `AutostartService`). An installed
//! copy uses the per-user Run key; fan control itself does not depend on it, the service runs from boot. A portable copy
//! (no service) runs elevated, which a Run entry would make Windows ask about at every sign-in, so it uses a scheduled
//! task that starts it with full rights instead ([`task`]).

pub mod scheduler;
pub mod task;

use std::path::PathBuf;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "OpenSense";

fn this_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

fn command() -> String {
    format!("\"{}\" --autostart", this_exe().display())
}

/// A portable copy: no service is registered.
fn uses_task() -> bool {
    !opensense_contract::ipc::is_service_installed()
}

/// Task names are machine-wide, so each user gets one of their own.
fn task_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!("OpenSense autostart ({user})")
}

/// Something starts this copy when the user signs in.
pub fn is_enabled() -> bool {
    run_entry_is_this_copy() || (uses_task() && task_is_this_copy())
}

/// Turns it on; a portable copy needs administrator rights to make the task.
pub fn try_enable() -> windows_core::Result<()> {
    if !uses_task() {
        let key = windows_registry::CURRENT_USER.create(RUN_KEY)?;
        return key.set_string(VALUE_NAME, command());
    }
    // The task first: if that fails, nothing has changed.
    let sid = crate::startup::single_instance::current_user_sid().unwrap_or_default();
    scheduler::register(&task_name(), &task::build_xml(&this_exe().to_string_lossy(), &sid))?;
    remove_run_entry();
    Ok(())
}

/// `--enable-autostart` (setup's "start with Windows").
pub fn enable() {
    if let Err(error) = try_enable() {
        log::warn!("Could not set up starting at sign-in: {error}");
    }
}

pub fn try_disable() -> windows_core::Result<()> {
    if uses_task() {
        scheduler::delete(&task_name())?;
    }
    remove_run_entry();
    Ok(())
}

/// `--disable-autostart`.
pub fn disable() {
    if let Err(error) = try_disable() {
        log::warn!("Could not stop starting at sign-in: {error}");
    }
}

/// For a portable copy, at start: keeps the task pointing at this copy, so a copy that was moved takes its task with it
/// and an old Run entry (from versions that had no task) moves into the task. Needs the administrator rights a portable
/// copy has while it runs; a failure is only logged.
pub fn refresh() {
    if !uses_task() || !crate::platform::is_elevated() {
        return;
    }
    let target = match task_target() {
        Ok(target) => target,
        Err(error) => {
            log::warn!("Could not update the sign-in task: {error}");
            return;
        }
    };
    let this = this_exe().to_string_lossy().into_owned();
    if task::needs_write(target.as_deref(), run_entry_is_this_copy(), &this, |path| {
        std::path::Path::new(path).exists()
    }) && let Err(error) = try_enable()
    {
        log::warn!("Could not update the sign-in task: {error}");
    }
}

fn run_entry_is_this_copy() -> bool {
    windows_registry::CURRENT_USER
        .open(RUN_KEY)
        .and_then(|key| key.get_string(VALUE_NAME))
        .is_ok_and(|value| value.eq_ignore_ascii_case(&command()))
}

fn task_is_this_copy() -> bool {
    matches!(task_target(), Ok(Some(target)) if task::same_path(&target, &this_exe().to_string_lossy()))
}

/// What the user's sign-in task starts; `None` when there is none (or it is switched off).
fn task_target() -> windows_core::Result<Option<String>> {
    Ok(scheduler::read_xml(&task_name())?.and_then(|xml| task::read_target(&xml)))
}

fn remove_run_entry() {
    if let Ok(key) = windows_registry::CURRENT_USER.options().read().write().open(RUN_KEY) {
        _ = key.remove_value(VALUE_NAME);
    }
}
