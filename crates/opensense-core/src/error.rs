//! What can go wrong in the engine, in place of the C# exceptions it caught by type.

use std::fmt;

/// An engine error. Cloneable, so a finished [`crate::task::Task`] can hand it to every waiter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A firmware call failed: WMI said no, or the class or method isn't there (C# `AcerWmiException`).
    Wmi(String),
    /// WMI refused the call: Acer's classes need administrator rights (C# `AcerWmiAccessDeniedException`).
    AccessDenied(String),
    /// The worker that would have run this has stopped (C# `ObjectDisposedException`).
    Stopped,
    /// Work was cancelled because its owner is stopping (C# `OperationCanceledException`).
    Cancelled,
    /// Something did not finish in time (C# `TimeoutException`).
    Timeout(String),
    /// A file or device could not be read or written (C# `IOException`, `UnauthorizedAccessException`).
    Io(String),
    /// Anything else.
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// What a caught panic said, for where C# caught every exception (the control loop, the engine's start).
pub fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "A worker panicked.".to_owned())
}

/// Runs `work`, with a panic in it as an error: for the boundaries where C# caught every exception (the engine's start, a
/// HID rescan), so a fault there leaves the laptop handed back to its firmware rather than half-driven.
pub fn catch_panic<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|panic| Err(Error::Other(panic_message(&*panic))))
}

impl Error {
    pub fn wmi(message: impl Into<String>) -> Self {
        Error::Wmi(message.into())
    }

    pub fn other(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }

    /// A firmware failure of any kind (C# `catch (AcerWmiException)`, which access-denied derives from).
    pub fn is_wmi(&self) -> bool {
        matches!(self, Error::Wmi(_) | Error::AccessDenied(_))
    }

    /// The message alone, as C#'s `ex.Message`.
    pub fn message(&self) -> String {
        match self {
            Error::Wmi(m) | Error::AccessDenied(m) | Error::Timeout(m) | Error::Io(m) | Error::Other(m) => m.clone(),
            Error::Stopped => "The worker has stopped.".to_owned(),
            Error::Cancelled => "The operation was canceled.".to_owned(),
        }
    }

    /// The exception's type name, for the diagnostics' "Type: message" lines.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Error::Wmi(_) => "AcerWmiException",
            Error::AccessDenied(_) => "AcerWmiAccessDeniedException",
            Error::Stopped => "ObjectDisposedException",
            Error::Cancelled => "OperationCanceledException",
            Error::Timeout(_) => "TimeoutException",
            Error::Io(_) => "IOException",
            Error::Other(_) => "Exception",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Io(error.to_string())
    }
}

impl From<windows::core::Error> for Error {
    fn from(error: windows::core::Error) -> Self {
        Error::Other(error.message())
    }
}
