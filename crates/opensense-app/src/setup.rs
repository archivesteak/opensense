//! Finishing an installation, and undoing it. The installer (`installer.nsi`, built by cargo-packager) uninstalls any
//! previous C# or Rust version cleanly, copies the files and shortcuts, and runs `OpenSense.exe --setup` ([`complete`])
//! while still elevated to install PawnIO if missing, register and start the service, and on a first install enable
//! starting at sign-in. The uninstaller runs `OpenSense.exe --uninstall` ([`uninstall`]) before deleting the files.

use std::time::{Duration, Instant};

use opensense_contract::ipc::SERVICE_NAME;
use windows::Win32::Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatus, SC_ACTION, SC_ACTION_RESTART,
    SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG,
    SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_START,
    SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS,
};
use windows_core::{HSTRING, Owned, PWSTR, w};

use crate::localization as l10n;
use crate::platform;

/// The app's identity in Windows (taskbar, notifications), the one the installer's shortcuts carry: `identifier` in
/// this crate's `[package.metadata.packager]`.
pub const APP_USER_MODEL_ID: &str = "io.github.archivesteak.opensense";

/// The service's file, next to OpenSense.exe.
const SERVICE_EXE: &str = "OpenSense.Service.exe";
/// PawnIO's own setup, next to OpenSense.exe.
const PAWNIO_SETUP: &str = "PawnIO_setup.exe";
/// PawnIO is shared with other tools (LibreHardwareMonitor, FanControl), so an existing install is used as it is.
const PAWNIO_UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO";
/// `KEY_WOW64_64KEY`: PawnIO registers in the 64-bit view.
const KEY_WOW64_64KEY: u32 = 0x0100;
/// The standard `DELETE` access right.
const DELETE: u32 = 0x0001_0000;
const SERVICE_TIMEOUT: Duration = Duration::from_secs(30);

fn service_command() -> String {
    format!("\"{}\"", crate::app_directory().join(SERVICE_EXE).display())
}

/// The service is registered and runs this folder's service.
pub fn is_complete() -> bool {
    registered_command().is_some_and(|command| command.trim().eq_ignore_ascii_case(&service_command()))
}

fn registered_command() -> Option<String> {
    unsafe {
        let manager = Owned::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT).ok()?);
        let service = Owned::new(OpenServiceW(*manager, &HSTRING::from(SERVICE_NAME), SERVICE_QUERY_CONFIG).ok()?);
        let mut needed = 0u32;
        _ = QueryServiceConfigW(*service, None, 0, &mut needed);
        // u64s keep the buffer aligned for the structure at its start.
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        QueryServiceConfigW(*service, Some(config), (buffer.len() * 8) as u32, &mut needed).ok()?;
        (*config).lpBinaryPathName.to_string().ok()
    }
}

/// Finishes the installation, elevated: PawnIO, then the service, and (when `allow_autostart` and no service was
/// registered yet) starting at sign-in. Unless `silent`, problems are shown to the user; false when the service could
/// not be registered.
pub fn complete(allow_autostart: bool, silent: bool) -> bool {
    let first_install = !opensense_contract::ipc::is_service_installed();
    // Before the service, so its first start finds the driver.
    if !pawnio_installed()
        && let Err(code) = install_pawnio()
    {
        log::error!("PawnIO's setup failed: {code}");
        if !silent {
            show(&l10n::format("Setup_PawnIOFailed", &[&code]));
        }
    }
    if let Err(error) = register_service() {
        log::error!("Could not register the service: {error}");
        if !silent {
            show(&l10n::format(
                "Setup_ServiceRegisterFailed",
                &[&platform::error_code(&error)],
            ));
        }
        return false;
    }
    // A Run entry for the notification area icon (fan control runs from boot regardless); after the service, which
    // makes this an installed copy for autostart. An update keeps the user's choice.
    if allow_autostart && first_install {
        crate::services::autostart::enable();
    }
    if let Err(code) = platform::start_service(SERVICE_NAME, SERVICE_TIMEOUT) {
        log::error!("The service did not start: {code}");
        if !silent {
            show(&l10n::format("Setup_ServiceStartFailed", &[&code]));
        }
    }
    true
}

fn show(text: &str) {
    platform::message_box(text, "OpenSense", l10n::is_right_to_left());
}

fn pawnio_installed() -> bool {
    windows_registry::LOCAL_MACHINE
        .options()
        .read()
        .access(KEY_WOW64_64KEY)
        .open(PAWNIO_UNINSTALL_KEY)
        .and_then(|key| key.get_string("DisplayVersion"))
        .is_ok_and(|version| !version.is_empty())
}

/// Runs PawnIO's setup silently. The error is its exit code, or why it could not run.
fn install_pawnio() -> Result<(), i32> {
    let status = std::process::Command::new(crate::app_directory().join(PAWNIO_SETUP))
        .args(["-install", "-silent"])
        .status()
        .map_err(|error| error.raw_os_error().unwrap_or(-1))?;
    if status.success() {
        Ok(())
    } else {
        Err(status.code().unwrap_or(-1))
    }
}

/// Registers the service, or points the registered one at this folder. It owns the laptop's firmware as LocalSystem
/// from boot, so the app needs no administrator rights.
fn register_service() -> windows_core::Result<()> {
    let name = HSTRING::from(SERVICE_NAME);
    let display = w!("OpenSense");
    let command = HSTRING::from(service_command());
    // After WMI, which the engine reads the firmware through; the list ends with two NULs.
    let dependencies = w!("Winmgmt\0");
    // SERVICE_START: needed to set restart actions.
    let access = SERVICE_CHANGE_CONFIG | SERVICE_START;
    unsafe {
        let manager = Owned::new(OpenSCManagerW(
            None,
            None,
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        )?);
        // Right after an older uninstaller runs `sc delete`, SCM may still be releasing the service record for a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        let service = loop {
            let created = CreateServiceW(
                *manager,
                &name,
                display,
                access,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                &command,
                None,
                None,
                dependencies,
                None,
                None,
            );
            match created {
                Ok(service) => break Owned::new(service),
                Err(error) if error.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult() => {
                    if Instant::now() >= deadline {
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(error) if error.code() == ERROR_SERVICE_EXISTS.to_hresult() => {
                    let service = Owned::new(OpenServiceW(*manager, &name, access)?);
                    ChangeServiceConfigW(
                        *service,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        &command,
                        None,
                        None,
                        dependencies,
                        None,
                        None,
                        display,
                    )?;
                    break service;
                }
                Err(error) => return Err(error),
            }
        };

        let description = HSTRING::from(l10n::get("Setup_ServiceDescription"));
        let description = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(description.as_ptr().cast_mut()),
        };
        ChangeServiceConfig2W(
            *service,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&raw const description).cast()),
        )?;

        // Restart after a crash: 5 s, 10 s, then every minute; the count resets after a day.
        let restart = |delay| SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: delay,
        };
        let mut actions = [restart(5_000), restart(10_000), restart(60_000)];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
            ..Default::default()
        };
        ChangeServiceConfig2W(
            *service,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some((&raw const failure).cast()),
        )?;
    }
    Ok(())
}

/// `--uninstall [--remove-data]`, run elevated by the uninstaller before it deletes the files (the window has been
/// asked to close): stops starting at sign-in, stops the service (which hands the fans back to the firmware) and
/// removes it, and removes this user's notification registration. `remove_data` also removes the machine settings and
/// the service's logs (%ProgramData%\OpenSense); the uninstaller removes the user's own folders.
pub fn uninstall(remove_data: bool) {
    // While the service is still registered, which makes this an installed copy for autostart.
    crate::services::autostart::disable();
    _ = remove_service();
    remove_notification_registration();
    let machine = opensense_contract::settings::paths::machine_directory();
    if remove_data && machine.is_absolute() && machine.exists() {
        _ = std::fs::remove_dir_all(machine);
    }
}

fn remove_service() -> windows_core::Result<()> {
    unsafe {
        let manager = Owned::new(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        let service = match OpenServiceW(
            *manager,
            &HSTRING::from(SERVICE_NAME),
            SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE,
        ) {
            Ok(service) => Owned::new(service),
            Err(error) if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut status = SERVICE_STATUS::default();
        if ControlService(*service, SERVICE_CONTROL_STOP, &mut status).is_ok() {
            let deadline = Instant::now() + SERVICE_TIMEOUT;
            while status.dwCurrentState != SERVICE_STOPPED && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(250));
                QueryServiceStatus(*service, &mut status)?;
            }
        }
        DeleteService(*service)
    }
}

/// Windows App SDK registers an unpackaged app for notifications per user, under the process's explicit app id
/// ([`APP_USER_MODEL_ID`]) or, without one, under an id it makes up and keeps in a key named after the exe's path ("\"
/// written as "."). The id names the app's key (with a random COM class for clicks) and the keys Windows keeps for its
/// notifications. Only keys named by these ids are touched.
fn remove_notification_registration() {
    const APP_IDS: &str = r"Software\Classes\AppUserModelId";
    let user = windows_registry::CURRENT_USER;
    let exe = std::env::current_exe().unwrap_or_default();
    let path_key = format!(r"{APP_IDS}\{}", exe.to_string_lossy().replace('\\', "."));
    let made_up = user
        .open(&path_key)
        .and_then(|key| key.get_string("NotificationGUID"))
        .ok()
        .filter(|id| is_guid(id));
    for id in [Some(APP_USER_MODEL_ID.to_owned()), made_up].into_iter().flatten() {
        let app_key = format!(r"{APP_IDS}\{id}");
        if let Ok(activator) = user.open(&app_key).and_then(|key| key.get_string("CustomActivator"))
            && is_guid(&activator)
        {
            _ = user.remove_tree(format!(r"Software\Classes\CLSID\{activator}"));
        }
        _ = user.remove_tree(&app_key);
        _ = user.remove_tree(format!(
            r"Software\Microsoft\Windows\CurrentVersion\PushNotifications\Backup\{id}"
        ));
        _ = user.remove_tree(format!(
            r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\{id}"
        ));
    }
    _ = user.remove_tree(&path_key);
}

/// `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`.
fn is_guid(text: &str) -> bool {
    text.len() == 38 && text.starts_with('{') && text.ends_with('}')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shortcuts the installer makes carry its identifier; a different one in the app splits the taskbar button
    /// from the pinned shortcut.
    #[test]
    fn app_id_is_the_installers() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        assert!(manifest.contains(&format!("identifier = \"{APP_USER_MODEL_ID}\"")));
    }

    /// Upgrading from the C# releases relies on our custom NSIS template falling back to Uninstall\OpenSense's
    /// InstallLocation, uninstalling the legacy copy silently, finishing `--setup` inside the installer, and honoring
    /// C#'s `/Relaunch` switch.
    #[test]
    fn installer_template_supports_legacy_csharp_upgrade() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        assert!(manifest.contains("template = \"installer.nsi\""));
        let template = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/installer.nsi")).unwrap();
        for required in [
            r#""InstallLocation""#,
            r#""/Relaunch""#,
            r#""/Update""#,
            r#"--setup"#,
            r#"--no-autostart"#,
            r#"--silent"#,
            r#"--uninstall"#,
        ] {
            assert!(
                template.contains(required),
                "installer.nsi is missing required upgrade support: {required}"
            );
        }
    }
}
