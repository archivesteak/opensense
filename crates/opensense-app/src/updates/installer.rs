//! Applies a downloaded update (C#'s `UpdateInstaller`). Installed copies run the next setup silently (it updates in
//! place and reopens the app); portable copies are updated in two steps, as Prism Launcher does: the new version,
//! unpacked to a temporary folder, waits for this one to exit and then replaces its files.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use super::github::InstallKind;
use super::github::UpdateError;
use crate::localization as l10n;
use crate::platform;

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\OpenSense";

/// Where updates are downloaded and unpacked.
pub fn download_directory() -> PathBuf {
    std::env::temp_dir().join("OpenSense-update")
}

/// The folder this app runs from.
pub fn app_directory() -> PathBuf {
    crate::app_directory()
}

/// Installed by setup (this is the folder setup registered), or a portable copy.
pub fn detect_kind() -> InstallKind {
    let location = windows_registry::LOCAL_MACHINE
        .options()
        .read()
        .access(0x0100) // KEY_WOW64_64KEY: setup registers in the 64-bit view
        .open(UNINSTALL_KEY)
        .and_then(|key| key.get_string("InstallLocation"));
    match location {
        Ok(location) if same_directory(Path::new(&location), &app_directory()) => InstallKind::Installer,
        _ => InstallKind::Portable,
    }
}

/// Setup writes `InstallLocation` in quotes.
fn same_directory(a: &Path, b: &Path) -> bool {
    let trim = |p: &Path| {
        p.to_string_lossy()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    trim(a) == trim(b)
}

/// Starts the downloaded setup silently; it closes this app and opens the new one (`/R`), adding no shortcuts the user
/// took away (`/NS`). False if UAC was declined.
pub fn start_setup(setup: &Path) -> Result<bool, UpdateError> {
    match platform::run_elevated_program(setup, "/S /NS /R") {
        platform::Elevated::Started => Ok(true),
        platform::Elevated::Declined => Ok(false),
        platform::Elevated::Failed => Err(UpdateError::Io(std::io::Error::other(format!(
            "{} could not be started",
            setup.display()
        )))),
    }
}

/// Unpacks the portable zip and starts its OpenSense.exe to replace this copy once it exits.
pub fn start_portable_update(zip_path: &Path) -> Result<(), UpdateError> {
    let stem = zip_path.file_stem().map(|s| s.to_owned()).unwrap_or_default();
    let staging = download_directory().join(stem);
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let file = std::fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| UpdateError::InvalidData(e.to_string()))?;
    archive
        .extract(&staging)
        .map_err(|e| UpdateError::InvalidData(e.to_string()))?;

    // The zip holds an OpenSense folder; find its app wherever it is.
    let new_app = find_file(&staging, "OpenSense.exe")
        .ok_or_else(|| UpdateError::InvalidData(l10n::get("Update_NoExecutable").to_owned()))?;
    // Started directly (not through the shell) so it keeps this copy's rights: the portable app runs elevated.
    std::process::Command::new(&new_app)
        .current_dir(new_app.parent().unwrap_or(&staging))
        .arg("--apply-update")
        .arg(app_directory())
        .arg("--wait")
        .arg(std::process::id().to_string())
        .spawn()?;
    Ok(())
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&directory).ok()?.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in &entries {
            if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) && entry.path().is_file() {
                return Some(entry.path());
            }
        }
        pending.extend(entries.iter().rev().filter(|e| e.path().is_dir()).map(|e| e.path()));
    }
    None
}

/// Runs in the new version's staging folder: waits for the old app to exit, copies itself over `target` (backing up
/// what it replaces, restoring it on failure), then starts it. Errors are for the user (a message box).
pub fn apply_portable_update(target: &Path, wait_for_process: Option<u32>) -> Result<(), String> {
    let mut log = UpdateLog::open();
    if let Some(pid) = wait_for_process
        && !platform::wait_for_process(pid, Duration::from_secs(30))
    {
        let message = l10n::get("Update_OldCopyRunning").to_owned();
        log.line(&format!("Update failed: {message}"));
        return Err(message);
    }
    let source = app_directory();
    let stamp = jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string();
    let backup = download_directory().join(format!("backup-{stamp}"));
    log.line(&format!("Updating {} from {}", target.display(), source.display()));
    let result = super::portable::copy_over(&source, target, &backup);
    let outcome = match result {
        Ok((replaced, added)) => {
            log.line(&format!("Replaced {replaced} files, added {added}"));
            Ok(())
        }
        Err(error) => {
            log.line(&format!("Update failed, the previous version is back: {error}"));
            Err(error.to_string())
        }
    };
    // The copy in `target` (new or old) starts again either way, through the shell as the C# app did.
    platform::open_with_shell(&target.join("OpenSense.exe"), Some(target));
    outcome
}

/// `%LOCALAPPDATA%\OpenSense\logs\update.log`: what a portable update did, for when it fails.
struct UpdateLog(Option<std::fs::File>);

impl UpdateLog {
    fn open() -> Self {
        let directory = platform::local_app_data().join("OpenSense").join("logs");
        _ = std::fs::create_dir_all(&directory);
        Self(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(directory.join("update.log"))
                .ok(),
        )
    }

    fn line(&mut self, text: &str) {
        if let Some(file) = &mut self.0 {
            // .NET's round-trip ("O") format, as the C# app wrote it.
            let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S%.7f%:z");
            _ = write!(file, "{now} {text}\r\n");
        }
    }
}
