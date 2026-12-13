//! Applies a downloaded update. Installed copies run the next setup silently (it updates in place and reopens the
//! app); portable copies are updated in two steps, as Prism Launcher does: the new version, unpacked to a
//! temporary folder, waits for this one to exit and then replaces its files.

use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

pub use super::github::InstallKind;
use super::github::UpdateError;
use crate::localization as l10n;
use crate::platform;

const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\OpenSense";
const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;

/// Where updates are downloaded and unpacked.
pub fn download_directory() -> PathBuf {
    std::env::temp_dir().join("OpenSense-update")
}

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
    let clean = |p: &Path| {
        let s = p.to_string_lossy();
        let trimmed = s.trim_matches('"').trim_end_matches(['\\', '/']);
        PathBuf::from(trimmed)
    };
    let a = clean(a);
    let b = clean(b);
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(&a), std::fs::canonicalize(&b)) {
        return ca.to_string_lossy().eq_ignore_ascii_case(&cb.to_string_lossy());
    }
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    norm(&a) == norm(&b)
}

/// Starts the downloaded setup silently; it closes this app and opens the new one (`/R`), adding no shortcuts the user
/// took away (`/NS`). False if UAC was declined.
pub fn start_setup(setup: &Path) -> Result<bool, UpdateError> {
    match platform::run_elevated_program(setup, "/S /NS /R") {
        platform::Elevated::Started => Ok(true),
        platform::Elevated::Declined => Ok(false),
        platform::Elevated::Failed => Err(UpdateError::Io(io::Error::other(format!(
            "{} could not be started",
            setup.display()
        )))),
    }
}

/// Unpacks the portable zip and starts its OpenSense.exe to replace this copy once it exits.
pub fn start_portable_update(zip_path: &Path) -> Result<(), UpdateError> {
    let stem = zip_path
        .file_stem()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| UpdateError::InvalidData("Update archive has no file name.".into()))?;
    let staging = download_directory().join(stem);
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    extract_zip_safely(zip_path, &staging, MAX_EXTRACTED_BYTES)?;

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

/// Extracts `zip_path` into `staging`, rejecting path traversal, symlinks, and archives exceeding `max_bytes`.
fn extract_zip_safely(zip_path: &Path, staging: &Path, max_bytes: u64) -> Result<(), UpdateError> {
    let run = || -> Result<(), UpdateError> {
        let file = std::fs::File::open(zip_path)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| UpdateError::InvalidData(e.to_string()))?;
        std::fs::create_dir_all(staging)?;
        let mut total_written = 0u64;
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|e| UpdateError::InvalidData(e.to_string()))?;
            let entry_name = String::from_utf8_lossy(entry.name_raw()).into_owned();
            if entry.is_symlink() {
                return Err(UpdateError::InvalidData(format!(
                    "Refusing symbolic link in update archive: {entry_name}"
                )));
            }
            let Some(relative) = entry.enclosed_name() else {
                return Err(UpdateError::InvalidData(format!(
                    "Refusing unsafe path in update archive: {entry_name}"
                )));
            };
            if relative
                .components()
                .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::ParentDir))
            {
                return Err(UpdateError::InvalidData(format!(
                    "Refusing unsafe path in update archive: {entry_name}"
                )));
            }
            let out_path = staging.join(&relative);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path)?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let remaining = max_bytes.saturating_sub(total_written);
            let mut limited = entry.take(remaining.saturating_add(1));
            let mut out_file = std::fs::File::create(&out_path)?;
            let copied = io::copy(&mut limited, &mut out_file)?;
            total_written = total_written.saturating_add(copied);
            if total_written > max_bytes {
                return Err(UpdateError::InvalidData(format!(
                    "Update archive exceeds maximum extracted size ({max_bytes} bytes)."
                )));
            }
        }
        Ok(())
    };
    let result = run();
    if result.is_err() {
        _ = std::fs::remove_dir_all(staging);
    }
    result
}

/// Removes old `backup-*` folders and downloaded `.zip` archives left over from completed updates.
fn cleanup_update_artifacts(download_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(download_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_lossy = name.to_string_lossy();
        let is_backup_dir = path.is_dir() && name_lossy.to_ascii_lowercase().starts_with("backup-");
        let is_zip_file = path.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
        if is_backup_dir {
            _ = std::fs::remove_dir_all(&path);
        } else if is_zip_file {
            _ = std::fs::remove_file(&path);
        }
    }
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
    if same_directory(&source, target) {
        let message = "Update target is the same as the staging directory.".to_owned();
        log.line(&format!("Update refused: {message}"));
        return Err(message);
    }
    let stamp = jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string();
    let download_dir = download_directory();
    let backup = download_dir.join(format!("backup-{stamp}"));
    log.line(&format!("Updating {} from {}", target.display(), source.display()));
    let result = super::portable::copy_over(&source, target, &backup);
    let outcome = match result {
        Ok((replaced, added)) => {
            log.line(&format!("Replaced {replaced} files, added {added}"));
            cleanup_update_artifacts(&download_dir);
            Ok(())
        }
        Err(error) => {
            log.line(&format!("Update failed, the previous version is back: {error}"));
            Err(error.to_string())
        }
    };
    // The copy in `target` (new or old) starts again either way, through the shell.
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
            // .NET's round-trip ("O") format.
            let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S%.7f%:z");
            _ = write!(file, "{now} {text}\r\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use zip::write::SimpleFileOptions;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join("OpenSense.Tests").join(format!(
                "{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn same_directory_normalizes_quotes_slashes_case_and_relative_segments() {
        assert!(same_directory(
            Path::new(r#""C:\Program Files\OpenSense\""#),
            Path::new(r"c:/program files/opensense")
        ));
        assert!(!same_directory(
            Path::new(r"C:\Program Files\OpenSense"),
            Path::new(r"C:\Program Files\OpenSense2")
        ));

        let dir = TempDir::new("same-dir");
        let sub = dir.0.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(same_directory(&dir.0, &sub.join("..")));
    }

    #[test]
    fn extract_zip_safely_accepts_valid_and_rejects_traversal_symlinks_and_oversized() {
        let dir = TempDir::new("zip-safety");

        // 1. Valid archive extracts cleanly.
        let valid_zip = dir.0.join("valid.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&valid_zip).unwrap());
            writer
                .start_file("OpenSense/OpenSense.exe", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"exe-bytes").unwrap();
            writer.finish().unwrap();
        }
        let valid_out = dir.0.join("valid-out");
        extract_zip_safely(&valid_zip, &valid_out, 1024).unwrap();
        assert_eq!(
            std::fs::read(valid_out.join("OpenSense/OpenSense.exe")).unwrap(),
            b"exe-bytes"
        );

        // 2. Path traversal entry is rejected and staging is cleaned up.
        let traversal_zip = dir.0.join("traversal.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&traversal_zip).unwrap());
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"nope").unwrap();
            writer.finish().unwrap();
        }
        let traversal_out = dir.0.join("traversal-out");
        assert!(matches!(
            extract_zip_safely(&traversal_zip, &traversal_out, 1024),
            Err(UpdateError::InvalidData(_))
        ));
        assert!(!traversal_out.exists());
        assert!(!dir.0.join("escape.txt").exists());

        // 3. Symlink entry is rejected.
        let symlink_zip = dir.0.join("symlink.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&symlink_zip).unwrap());
            writer
                .add_symlink("OpenSense/link.exe", "target.exe", SimpleFileOptions::default())
                .unwrap();
            writer.finish().unwrap();
        }
        let symlink_out = dir.0.join("symlink-out");
        assert!(matches!(
            extract_zip_safely(&symlink_zip, &symlink_out, 1024),
            Err(UpdateError::InvalidData(_))
        ));
        assert!(!symlink_out.exists());

        // 4. Oversized total extracted payload is rejected.
        let big_zip = dir.0.join("big.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&big_zip).unwrap());
            writer
                .start_file("OpenSense/a.bin", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&[1u8; 64]).unwrap();
            writer
                .start_file("OpenSense/b.bin", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&[2u8; 64]).unwrap();
            writer.finish().unwrap();
        }
        let big_out = dir.0.join("big-out");
        assert!(matches!(
            extract_zip_safely(&big_zip, &big_out, 100),
            Err(UpdateError::InvalidData(_))
        ));
        assert!(!big_out.exists());
    }

    #[test]
    fn cleanup_update_artifacts_removes_backups_and_zips_only() {
        let dir = TempDir::new("cleanup");
        std::fs::create_dir_all(dir.0.join("backup-20260101-120000")).unwrap();
        std::fs::write(dir.0.join("backup-20260101-120000/old.exe"), b"old").unwrap();
        std::fs::write(dir.0.join("OpenSense-0.2.0-Portable-x64.zip"), b"zip").unwrap();
        std::fs::create_dir_all(dir.0.join("OpenSense-0.2.0-Portable-x64")).unwrap();

        cleanup_update_artifacts(&dir.0);

        assert!(!dir.0.join("backup-20260101-120000").exists());
        assert!(!dir.0.join("OpenSense-0.2.0-Portable-x64.zip").exists());
        assert!(dir.0.join("OpenSense-0.2.0-Portable-x64").exists());
    }
}
