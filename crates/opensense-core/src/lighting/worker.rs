//! The lighting thread.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::error::{Error, Result, catch_panic};
use crate::task::{Completer, Task};

type Job = Box<dyn FnOnce() + Send>;

struct Inner {
    queue: Option<Sender<Job>>,
}

/// A thread of its own for the HID and USB lights: their exchanges wait tens of milliseconds between reports, which the
/// firmware's thread (fans, sensors) can't spare. Work runs one item at a time, in order.
pub struct LightingWorker {
    inner: Mutex<Inner>,
    completion: Task<()>,
}

impl LightingWorker {
    pub fn new() -> Arc<LightingWorker> {
        let (sender, receiver) = mpsc::channel::<Job>();
        let (completion, completer): (Task<()>, Completer<()>) = Task::new();
        let spawned = thread::Builder::new().name("OpenSense lighting".into()).spawn(move || {
            for job in receiver {
                job();
            }
            completer.complete(Ok(()));
        });
        // Without a thread every call fails as stopped (the completer went with the closure).
        let queue = spawned.is_ok().then_some(sender);
        Arc::new(LightingWorker {
            inner: Mutex::new(Inner { queue }),
            completion,
        })
    }

    /// Runs `work` on the lighting thread; fails with [`Error::Stopped`] once the worker is stopping.
    pub fn invoke<T: Send + 'static>(&self, work: impl FnOnce() -> Result<T> + Send + 'static) -> Task<T> {
        let (task, completer) = Task::new();
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match &inner.queue {
            Some(queue) => {
                // A send fails only when the thread is gone; the dropped completer then reports it stopped. A job that
                // fails fails its own task and the thread goes on (C# caught every exception per job).
                let _ = queue.send(Box::new(move || completer.complete(catch_panic(work))));
            }
            None => completer.complete(Err(Error::Stopped)),
        }
        task
    }

    /// Lets queued work finish, then ends the thread.
    pub fn stop(&self) -> Task<()> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).queue = None;
        self.completion.clone()
    }

    /// Lets queued work finish (a few seconds at most), then ends the thread.
    pub fn dispose(&self) -> Result<()> {
        if self.stop().wait_done(Duration::from_secs(5)) {
            Ok(())
        } else {
            Err(Error::Timeout(
                "The lighting worker is still stopping; its device resources remain in use.".into(),
            ))
        }
    }
}
