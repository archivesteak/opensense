//! The OpenSense app (WinUI 3 through windows-reactor): a client of the OpenSense service, or the engine's host in a
//! portable copy (C#'s Program).

#![windows_subsystem = "windows"]

mod app;
mod controls;
mod dialogs;
mod format;
mod localization;
mod notices;
mod pages;
mod pictures;
mod platform;
mod services;
mod session;
mod setup;
mod shell;
mod startup;
mod theme;
mod ui_thread;
mod updates;
mod user_settings;
mod viewmodels;
mod winui;

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use startup::single_instance::{self, SingleInstance};
use startup::{LaunchOptions, MaintenanceCommand};

/// How long `--exit` waits for the running app to quit, and a restart for the old copy to finish.
const EXIT_TIMEOUT: Duration = Duration::from_secs(15);
const RESTART_TIMEOUT: Duration = Duration::from_secs(30);
const SERVICE_START_TIMEOUT: Duration = Duration::from_secs(30);

/// The folder the app runs from.
pub fn app_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The app's pictures and icons (`Assets` next to the exe).
pub fn assets_dir() -> PathBuf {
    app_directory().join("Assets")
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let options = LaunchOptions::parse(&arguments);
    match options.command {
        MaintenanceCommand::Exit => {
            return if single_instance::request_exit(EXIT_TIMEOUT) {
                0
            } else {
                1
            };
        }
        MaintenanceCommand::EnableAutostart => {
            services::autostart::enable();
            return 0;
        }
        MaintenanceCommand::DisableAutostart => {
            services::autostart::disable();
            return 0;
        }
        MaintenanceCommand::StartService => {
            let name = opensense_contract::ipc::SERVICE_NAME;
            return i32::from(platform::start_service(name, SERVICE_START_TIMEOUT).is_err());
        }
        MaintenanceCommand::Setup => {
            start_log();
            apply_language();
            return i32::from(!setup::complete());
        }
        MaintenanceCommand::Uninstall => {
            single_instance::request_exit(EXIT_TIMEOUT);
            setup::uninstall(options.remove_data);
            return 0;
        }
        MaintenanceCommand::ApplyUpdate => return apply_update(&options),
        MaintenanceCommand::None => {}
    }

    // Restarting (to change the language): let the old copy finish handing over first.
    if let Some(pid) = options.wait_for_process {
        platform::wait_for_process(pid, RESTART_TIMEOUT);
    }

    // An installed copy talks to the OpenSense service and needs no rights of its own. The installer opens it elevated
    // when it is done, and that run finishes the installation, then opens the app as the signed-in user. Opened before
    // that ever ran (after a silent install, say), the app first asks for the rights to finish it; declined, it opens
    // anyway and says the service is missing.
    let installed = updates::installer::detect_kind() == updates::installer::InstallKind::Installer;
    if installed && platform::is_elevated() {
        start_log();
        apply_language();
        if !setup::complete() {
            return 1;
        }
        platform::open_as_user(&std::env::current_exe().unwrap_or_default());
        return 0;
    }
    if installed && !setup::is_complete() {
        platform::run_elevated("--setup", true);
    }

    // Already running? Bring it forward.
    if single_instance::signal_existing() {
        return 0;
    }

    // A portable copy (no service) owns the firmware itself, which needs administrator rights.
    if !installed
        && !opensense_contract::ipc::is_service_installed()
        && !platform::is_elevated()
        && platform::run_elevated(&options.to_arguments(), false) == platform::Elevated::Started
    {
        return 0;
    }

    let Some(instance) = SingleInstance::claim() else {
        return 0;
    };

    start_log();
    apply_language();
    // The same identity as the installer's shortcuts, wherever the app is started from (a shortcut, the Run entry, a
    // notification), so its taskbar button and notifications stay one app.
    if installed {
        let id = windows_core::HSTRING::from(setup::APP_USER_MODEL_ID);
        if let Err(error) = unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&id) } {
            log::warn!("Could not set the app's identity: {error}");
        }
    }
    let input = app::AppInput {
        options,
        instance: RefCell::new(Some(instance)),
    };
    if let Err(error) = windows_reactor::App::run_application::<app::OpenSenseApp>(input) {
        log::error!("The app stopped: {error}");
        return 1;
    }
    0
}

pub fn log_directory() -> PathBuf {
    platform::local_app_data().join("OpenSense").join("logs")
}

fn start_log() {
    opensense_core::logging::FileLog::new(log_directory(), "opensense-", log::LevelFilter::Warn).install();
}

/// The user's language choice, before anything loads a string.
fn apply_language() {
    let settings = user_settings::UserSettingsService::load();
    let language = localization::apply(settings.current().ui.language.as_deref());
    localization::language::apply_to_windows(language);
}

/// `--apply-update <folder> --wait <pid>`: the new portable copy replaces the old one, then starts it.
fn apply_update(options: &LaunchOptions) -> i32 {
    apply_language();
    let Some(target) = &options.update_target else { return 1 };
    match updates::installer::apply_portable_update(target, options.wait_for_process) {
        Ok(()) => 0,
        Err(reason) => {
            let log = log_directory().join("update.log");
            let text = localization::format("PortableUpdate_Failed", &[&reason, &log.display()]);
            platform::message_box(
                &text,
                localization::get("PortableUpdate_Caption"),
                localization::is_right_to_left(),
            );
            1
        }
    }
}
