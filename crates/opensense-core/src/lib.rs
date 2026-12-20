//! The OpenSense engine: everything that talks to the laptop's hardware.
//!
//! The types that cross the pipe or live on disk, with their pure logic, are in `opensense-contract`; this crate is
//! what acts on them. [`engine::OpenSenseEngine`] is the whole of it as one [`opensense_contract::ipc::OpenSenseService`]:
//! the service hosts it, and so does a portable copy of the app.

#[cfg(windows)]
mod com;
pub mod control;
pub mod engine;
pub mod error;
pub mod hardware;
pub mod lighting;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod logging;
pub mod monitoring;
mod named_mutex;
pub mod settings;
pub mod task;
pub mod time;
#[cfg(windows)]
mod wmi_query;

pub use error::{Error, Result};

/// Acquires `mutex`, recovering the inner value if a previous holder panicked.
pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
