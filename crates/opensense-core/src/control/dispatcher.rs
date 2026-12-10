//! Running work on the thread that owns the firmware.

use crate::error::{Result, catch_panic};
use crate::hardware::acer_device::AcerDevice;
use crate::task::Task;

/// Work for the firmware's thread. Dropped unrun when that thread has stopped, which fails the caller's task with
/// [`crate::Error::Stopped`].
pub type DeviceWork = Box<dyn FnOnce(&AcerDevice) + Send>;

/// Runs work on the thread that owns the firmware (C#'s `IDeviceDispatcher`): every WMI call goes through it.
pub trait DeviceDispatcher: Send + Sync {
    /// Queues `work`; drops it when the thread has stopped.
    fn post(&self, work: DeviceWork);
}

impl dyn DeviceDispatcher {
    /// Runs `action` on the firmware's thread; its result, or [`crate::Error::Stopped`] when the thread has stopped.
    pub fn invoke<T: Send + 'static>(&self, action: impl FnOnce(&AcerDevice) -> Result<T> + Send + 'static) -> Task<T> {
        let (task, completer) = Task::new();
        // A job that fails fails its own task, not the thread running it (C# caught every exception per job).
        self.post(Box::new(move |device| {
            completer.complete(catch_panic(|| action(device)))
        }));
        task
    }
}

/// Runs work at once on the caller's thread (tests).
pub struct ImmediateDispatcher {
    pub device: AcerDevice,
}

impl DeviceDispatcher for ImmediateDispatcher {
    fn post(&self, work: DeviceWork) {
        work(&self.device);
    }
}
