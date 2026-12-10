//! The engine logs through the `log` facade. The service and the app install [`FileLog`], which writes what the C#
//! product's Serilog file sink wrote: one file a day (`<prefix>20261209.log`), the last 7 kept, lines like
//! `2026-12-09 10:33:40.477 +01:00 [WRN] message`.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// How many daily files are kept.
const RETAINED_FILES: usize = 7;

/// A log writer to daily files in one folder.
pub struct FileLog {
    directory: PathBuf,
    prefix: String,
    level: LevelFilter,
    file: Mutex<Option<(String, File)>>,
}

impl FileLog {
    /// Writes `<directory>\<prefix><yyyyMMdd>.log` (the prefix as Serilog's path had it before its date: `service-`).
    pub fn new(directory: impl Into<PathBuf>, prefix: impl Into<String>, level: LevelFilter) -> Self {
        FileLog {
            directory: directory.into(),
            prefix: prefix.into(),
            level,
            file: Mutex::new(None),
        }
    }

    /// Makes this the process's logger. Only the first call in a process counts.
    pub fn install(self) {
        let level = self.level;
        if log::set_boxed_logger(Box::new(self)).is_ok() {
            log::set_max_level(level);
        }
    }

    fn write_line(&self, line: &str) {
        let now = jiff::ZonedDateTime::now();
        let day = now.strftime("%Y%m%d").to_string();
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        if file.as_ref().is_none_or(|(open, _)| *open != day) {
            *file = None;
            if fs::create_dir_all(&self.directory).is_err() {
                return;
            }
            let path = self.directory.join(format!("{}{day}.log", self.prefix));
            match OpenOptions::new().create(true).append(true).open(&path) {
                Ok(opened) => *file = Some((day, opened)),
                Err(_) => return,
            }
            remove_old_files(&self.directory, &self.prefix);
        }
        if let Some((_, file)) = file.as_mut() {
            let stamp = now.strftime("%Y-%m-%d %H:%M:%S%.3f %:z");
            // A log that can't be written is not worth failing the caller for.
            let _ = writeln!(file, "{stamp} {line}");
            let _ = file.flush();
        }
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "ERR",
        Level::Warn => "WRN",
        Level::Info => "INF",
        Level::Debug => "DBG",
        Level::Trace => "VRB",
    }
}

/// Keeps the newest [`RETAINED_FILES`] of this log's daily files.
fn remove_old_files(directory: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.len() == prefix.len() + 12
                    && n.starts_with(prefix)
                    && n.ends_with(".log")
                    && n[prefix.len()..prefix.len() + 8].bytes().all(|b| b.is_ascii_digit())
            })
        })
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(RETAINED_FILES);
    for old in &files[..excess] {
        let _ = fs::remove_file(old);
    }
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            self.write_line(&format!("[{}] {}", level_name(record.level()), record.args()));
        }
    }

    fn flush(&self) {
        if let Some((_, file)) = self.file.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            let _ = file.flush();
        }
    }
}
