//! The file work of a portable update (C#'s `PortableUpdate`): the new version's files go over the old copy, and when
//! one can't be copied (e.g. it is still in use), the old copy is put back as it was.

use std::io;
use std::path::{Path, PathBuf};

/// Copies every file of `source` into `target`, keeping each file it replaces in `backup`. Files in `target` that
/// `source` lacks stay. Returns how many files were replaced and how many added; on an error `target` holds the old
/// copy again.
pub fn copy_over(source: &Path, target: &Path, backup: &Path) -> io::Result<(usize, usize)> {
    let mut replaced = Vec::new();
    let mut added = Vec::new();
    let result = (|| {
        for relative in files(source)? {
            let destination = target.join(&relative);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if destination.exists() {
                let saved = backup.join(&relative);
                if let Some(parent) = saved.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&destination, &saved)?;
                replaced.push(relative.clone());
            } else {
                added.push(relative.clone());
            }
            std::fs::copy(source.join(&relative), &destination)?;
        }
        Ok((replaced.len(), added.len()))
    })();
    if result.is_err() {
        // File by file: the one that failed may still be in use, and the others go back all the same.
        for relative in &replaced {
            _ = std::fs::copy(backup.join(relative), target.join(relative));
        }
        for relative in &added {
            _ = std::fs::remove_file(target.join(relative));
        }
    }
    result
}

/// Every file under `root`, relative to it, in name order.
fn files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(&relative))?.collect::<io::Result<_>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries.into_iter().rev() {
            let path = relative.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    struct Folders(PathBuf);

    impl Folders {
        fn new() -> Self {
            let root = std::env::temp_dir().join("OpenSense.Tests").join(format!(
                "portable-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let folders = Self(root);
            folders.write("OpenSense", "OpenSense.exe", "old app");
            folders.write("OpenSense", "OpenSense.Core.dll", "old core");
            folders.write("OpenSense", r"logs\opensense.log", "the user's log");
            folders.write("update", "OpenSense.exe", "new app");
            folders.write("update", "OpenSense.Core.dll", "new core");
            folders.write("update", "OpenSense.Lighting.dll", "new lighting");
            folders
        }

        fn path(&self, folder: &str) -> PathBuf {
            self.0.join(folder)
        }

        fn write(&self, folder: &str, file: &str, text: &str) {
            let path = self.0.join(folder).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn read(&self, folder: &str, file: &str) -> String {
            std::fs::read_to_string(self.0.join(folder).join(file)).unwrap()
        }
    }

    impl Drop for Folders {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_new_version_replaces_the_old_and_keeps_what_it_replaced() {
        let f = Folders::new();
        assert_eq!(
            copy_over(&f.path("update"), &f.path("OpenSense"), &f.path("backup")).unwrap(),
            (2, 1)
        );
        assert_eq!(f.read("OpenSense", "OpenSense.exe"), "new app");
        assert_eq!(f.read("OpenSense", "OpenSense.Lighting.dll"), "new lighting");
        assert_eq!(f.read("OpenSense", r"logs\opensense.log"), "the user's log");
        assert_eq!(f.read("backup", "OpenSense.Core.dll"), "old core");
    }

    #[test]
    fn a_file_still_in_use_puts_the_old_version_back() {
        let f = Folders::new();
        f.write("OpenSense", "Zeta.dll", "old zeta");
        f.write("update", "Zeta.dll", "new zeta"); // copied after the others
        {
            const FILE_SHARE_READ: u32 = 1;
            let _open = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(f.path("OpenSense").join("Zeta.dll"))
                .unwrap();
            assert!(copy_over(&f.path("update"), &f.path("OpenSense"), &f.path("backup")).is_err());
        }
        assert_eq!(f.read("OpenSense", "OpenSense.exe"), "old app");
        assert_eq!(f.read("OpenSense", "OpenSense.Core.dll"), "old core");
        assert_eq!(f.read("OpenSense", "Zeta.dll"), "old zeta");
        assert!(!f.path("OpenSense").join("OpenSense.Lighting.dll").exists());
    }
}
