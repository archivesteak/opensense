//! Command-line switches.

use std::path::PathBuf;

/// Installer/maintenance commands that run without UI and exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaintenanceCommand {
    #[default]
    None,
    /// Ask the running OpenSense window to quit and wait until it has.
    Exit,
    EnableAutostart,
    DisableAutostart,
    /// Start the OpenSense service (run elevated by the app when the service is stopped).
    StartService,
    /// Finish the installation (run elevated by an installed app whose service isn't set up): see [`crate::setup`].
    Setup,
    /// Undo what the installation set up, for the uninstaller: see [`crate::setup::uninstall`].
    Uninstall,
    /// Portable update, second step: copy this (new) version over [`LaunchOptions::update_target`].
    ApplyUpdate,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Started at sign-in: stay in the notification area.
    pub autostart: bool,
    /// Open on this page (dashboard, fans, lighting, system, settings).
    pub page: Option<String>,
    pub command: MaintenanceCommand,
    /// The portable folder [`MaintenanceCommand::ApplyUpdate`] updates.
    pub update_target: Option<PathBuf>,
    /// A process to wait for before starting: the old copy, when updating or restarting.
    pub wait_for_process: Option<u32>,
    /// With [`MaintenanceCommand::Uninstall`]: the user chose to remove the settings too.
    pub remove_data: bool,
    /// With [`MaintenanceCommand::Setup`]: do not enable starting at sign-in (preserving an upgrade's choice).
    pub no_autostart: bool,
    /// With [`MaintenanceCommand::Setup`]: log problems without showing blocking message boxes (`/S`).
    pub silent: bool,
}

impl LaunchOptions {
    pub fn parse<S: AsRef<str>>(args: &[S]) -> Self {
        let mut options = LaunchOptions::default();
        let mut i = 0;
        while i < args.len() {
            let has_value = i + 1 < args.len();
            match args[i].as_ref().to_lowercase().as_str() {
                "--autostart" => options.autostart = true,
                "--page" if has_value => {
                    i += 1;
                    options.page = Some(args[i].as_ref().to_owned());
                }
                "--exit" => options.command = MaintenanceCommand::Exit,
                "--enable-autostart" => options.command = MaintenanceCommand::EnableAutostart,
                "--disable-autostart" => options.command = MaintenanceCommand::DisableAutostart,
                "--start-service" => options.command = MaintenanceCommand::StartService,
                "--setup" => options.command = MaintenanceCommand::Setup,
                "--uninstall" => options.command = MaintenanceCommand::Uninstall,
                "--remove-data" => options.remove_data = true,
                "--no-autostart" => options.no_autostart = true,
                "--silent" => options.silent = true,
                "--apply-update" if has_value => {
                    i += 1;
                    options.command = MaintenanceCommand::ApplyUpdate;
                    options.update_target = Some(PathBuf::from(args[i].as_ref()));
                }
                "--wait" if has_value => {
                    i += 1;
                    // ASCII digits only (no signs or whitespace).
                    let text = args[i].as_ref();
                    options.wait_for_process = if text.bytes().all(|b| b.is_ascii_digit()) {
                        text.parse().ok()
                    } else {
                        None
                    };
                }
                _ => {}
            }
            i += 1;
        }
        options
    }

    /// Arguments to pass on when relaunching (e.g. elevated).
    pub fn to_arguments(&self) -> String {
        let mut parts = Vec::new();
        if self.autostart {
            parts.push("--autostart".to_owned());
        }
        if let Some(page) = self.page.as_deref().and_then(crate::app::Page::from_tag) {
            parts.push(format!("--page {}", page.tag()));
        }
        if let Some(pid) = self.wait_for_process {
            parts.push(format!("--wait {pid}"));
        }
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_the_installer_and_restart_pass() {
        let options = LaunchOptions::parse(&["--PAGE", "settings", "--wait", "1234"]);
        assert_eq!(options.page.as_deref(), Some("settings"));
        assert_eq!(options.wait_for_process, Some(1234));
        assert_eq!(options.to_arguments(), "--page settings --wait 1234");
        assert_eq!(
            LaunchOptions::parse(&["--apply-update", r"C:\x"]).command,
            MaintenanceCommand::ApplyUpdate
        );
        assert_eq!(LaunchOptions::parse(&["--wait", "-5"]).wait_for_process, None);
        let uninstall = LaunchOptions::parse(&["--uninstall", "--remove-data"]);
        assert_eq!(uninstall.command, MaintenanceCommand::Uninstall);
        assert!(uninstall.remove_data);
        let setup = LaunchOptions::parse(&["--setup", "--no-autostart", "--silent"]);
        assert_eq!(setup.command, MaintenanceCommand::Setup);
        assert!(setup.no_autostart);
        assert!(setup.silent);
    }

    #[test]
    fn to_arguments_validates_and_canonicalizes_page() {
        let valid = LaunchOptions::parse(&["--autostart", "--page", "Settings", "--wait", "42"]);
        assert_eq!(valid.to_arguments(), "--autostart --page settings --wait 42");

        for crafted in [
            "settings --uninstall --remove-data",
            "\" --apply-update C:\\evil",
            "unknown",
            "",
        ] {
            let options = LaunchOptions {
                page: Some(crafted.to_owned()),
                ..LaunchOptions::default()
            };
            assert_eq!(options.to_arguments(), "", "crafted page {crafted:?} must be omitted");
        }
    }
}
