//! Work that finishes later, on threads: the engine's stand-in for C#'s `Task`, `TaskCompletionSource` and
//! `CancellationToken`. A [`Task`] is a result some thread will set once; any number of threads can wait for it or
//! run something when it is set.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::error::{Error, Result, catch_panic};

type Continuation = Box<dyn FnOnce() + Send>;

struct State<T> {
    result: Option<Result<T>>,
    continuations: Vec<Continuation>,
}

struct Cell<T> {
    state: Mutex<State<T>>,
    done: Condvar,
}

/// A result that is set once (see the module's docs). Cloning shares it.
pub struct Task<T> {
    cell: Arc<Cell<T>>,
}

impl<T> Clone for Task<T> {
    fn clone(&self) -> Self {
        Task {
            cell: self.cell.clone(),
        }
    }
}

/// Sets a [`Task`]'s result. Dropped without one, the task fails with [`Error::Stopped`], so nobody waits forever.
pub struct Completer<T: Send + 'static> {
    cell: Option<Arc<Cell<T>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere leaves the data as it was; going on is better than failing every later call.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<T: Send + 'static> Task<T> {
    /// A task and what completes it.
    pub fn new() -> (Task<T>, Completer<T>) {
        let cell = Arc::new(Cell {
            state: Mutex::new(State {
                result: None,
                continuations: Vec::new(),
            }),
            done: Condvar::new(),
        });
        (Task { cell: cell.clone() }, Completer { cell: Some(cell) })
    }

    /// A task that is already done.
    pub fn from_result(result: Result<T>) -> Task<T> {
        let (task, completer) = Task::new();
        completer.complete(result);
        task
    }

    pub fn completed(value: T) -> Task<T> {
        Task::from_result(Ok(value))
    }

    pub fn failed(error: Error) -> Task<T> {
        Task::from_result(Err(error))
    }

    /// Runs `work` on a thread of its own (C#'s `Task.Run`).
    pub fn spawn(name: &str, work: impl FnOnce() -> Result<T> + Send + 'static) -> Task<T> {
        let (task, completer) = Task::new();
        let spawned = std::thread::Builder::new()
            .name(name.to_owned())
            // A failure fails the task with its message, as an exception faulted C#'s task.
            .spawn(move || completer.complete(catch_panic(work)));
        if let Err(error) = spawned {
            // The completer went down with the closure: the task already failed with Stopped; say why instead.
            log::error!("Could not start a thread for {name}: {error}");
        }
        task
    }

    pub fn is_completed(&self) -> bool {
        lock(&self.cell.state).result.is_some()
    }

    /// Runs `then` once the task is done: at once (on this thread) if it is, else on the thread that completes it.
    pub fn on_completed(&self, then: impl FnOnce() + Send + 'static) {
        let mut state = lock(&self.cell.state);
        if state.result.is_some() {
            drop(state);
            then();
        } else {
            state.continuations.push(Box::new(then));
        }
    }

    /// Waits up to `timeout`; true once the task is done.
    pub fn wait_done(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.cell.state);
        while state.result.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self
                .cell
                .done
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        true
    }

    fn wait_until_done(&self) -> MutexGuard<'_, State<T>> {
        let mut state = lock(&self.cell.state);
        while state.result.is_none() {
            state = self.cell.done.wait(state).unwrap_or_else(|p| p.into_inner());
        }
        state
    }

    /// The error it failed with, once done; None while running or when it succeeded.
    pub fn error(&self) -> Option<Error> {
        match &lock(&self.cell.state).result {
            Some(Err(error)) => Some(error.clone()),
            _ => None,
        }
    }

    /// Waits for it to finish, ignoring the result.
    pub fn join(&self) -> Result<()> {
        match &self.wait_until_done().result {
            Some(Err(error)) => Err(error.clone()),
            _ => Ok(()),
        }
    }

    /// Like [`Task::join`], giving up after `timeout` with [`Error::Timeout`].
    pub fn join_timeout(&self, timeout: Duration) -> Result<()> {
        if !self.wait_done(timeout) {
            return Err(Error::Timeout("The work did not finish in time.".to_owned()));
        }
        self.join()
    }
}

impl<T: Clone + Send + 'static> Task<T> {
    /// Waits for the result (C#'s `GetAwaiter().GetResult()`).
    pub fn wait(&self) -> Result<T> {
        self.wait_until_done().result.clone().expect("done")
    }

    /// The result if it is done within `timeout`.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<T>> {
        if self.wait_done(timeout) {
            Some(self.wait())
        } else {
            None
        }
    }
}

impl Task<()> {
    /// Done when every one of `tasks` is: failed with the first failure among them, if any (C#'s `Task.WhenAll`).
    pub fn when_all(tasks: Vec<Task<()>>) -> Task<()> {
        let (all, completer) = Task::new();
        let remaining = Arc::new(Mutex::new((tasks.len(), Some(completer), None::<Error>)));
        if tasks.is_empty() {
            if let Some(completer) = lock(&remaining).1.take() {
                completer.complete(Ok(()));
            }
            return all;
        }
        for task in tasks {
            let remaining = remaining.clone();
            let observed = task.clone();
            task.on_completed(move || {
                let mut state = lock(&remaining);
                if state.2.is_none() {
                    state.2 = observed.error();
                }
                state.0 -= 1;
                if state.0 == 0
                    && let Some(completer) = state.1.take()
                {
                    let result = state.2.take().map_or(Ok(()), Err);
                    drop(state);
                    completer.complete(result);
                }
            });
        }
        all
    }
}

impl<T: Send + 'static> Completer<T> {
    pub fn complete(mut self, result: Result<T>) {
        if let Some(cell) = self.cell.take() {
            Self::set(&cell, result);
        }
    }

    fn set(cell: &Cell<T>, result: Result<T>) {
        let continuations = {
            let mut state = lock(&cell.state);
            if state.result.is_some() {
                return;
            }
            state.result = Some(result);
            std::mem::take(&mut state.continuations)
        };
        cell.done.notify_all();
        for continuation in continuations {
            continuation();
        }
    }
}

impl<T: Send + 'static> Drop for Completer<T> {
    fn drop(&mut self) {
        if let Some(cell) = self.cell.take() {
            Self::set(&cell, Err(Error::Stopped));
        }
    }
}

/// Tells work that its owner is stopping (C#'s `CancellationToken`). Cloning shares it.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl CancelToken {
    pub fn new() -> Self {
        CancelToken::default()
    }

    pub fn cancel(&self) {
        *lock(&self.inner.0) = true;
        self.inner.1.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *lock(&self.inner.0)
    }

    /// Sleeps for `duration` of real time, or until cancelled; true when it slept the whole time.
    pub fn sleep(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let mut cancelled = lock(&self.inner.0);
        while !*cancelled {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            cancelled = self
                .inner
                .1
                .wait_timeout(cancelled, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        false
    }
}

/// Background work and resume delays of a service, so a replaced service can't keep using its devices: once stopped,
/// nothing new starts, running work sees its token cancelled, and [`Lifetime::stop`] is done when all of it is
/// (C#'s `ServiceLifetime`).
pub struct Lifetime {
    token: CancelToken,
    work: Mutex<(bool, Vec<Task<()>>)>,
}

impl Default for Lifetime {
    fn default() -> Self {
        Lifetime::new()
    }
}

impl Lifetime {
    pub fn new() -> Self {
        Lifetime {
            token: CancelToken::new(),
            work: Mutex::new((false, Vec::new())),
        }
    }

    pub fn stopped(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn token(&self) -> &CancelToken {
        &self.token
    }

    /// Runs `operation` on a thread of its own, unless stopped (then it is done at once without running).
    pub fn run(&self, name: &str, operation: impl FnOnce(CancelToken) -> Result<()> + Send + 'static) -> Task<()> {
        let mut work = lock(&self.work);
        if work.0 {
            return Task::completed(());
        }
        work.1.retain(|t| !t.is_completed());
        let token = self.token.clone();
        let task = Task::spawn(name, move || {
            if token.is_cancelled() {
                return Err(Error::Cancelled);
            }
            match operation(token.clone()) {
                Err(_) if token.is_cancelled() => Err(Error::Cancelled),
                result => result,
            }
        });
        work.1.push(task.clone());
        task
    }

    /// Like [`Lifetime::run`] for work with a result; [`Error::Stopped`] when stopped before it ran.
    pub fn run_for<T: Clone + Send + 'static>(
        &self,
        name: &str,
        operation: impl FnOnce(CancelToken) -> Result<T> + Send + 'static,
    ) -> Task<T> {
        let (task, completer) = Task::new();
        let ran = self.run(name, move |token| {
            let result = operation(token);
            let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
            completer.complete(result);
            outcome
        });
        // Stopped before it ran: the completer was dropped with the closure, so the task already failed with Stopped.
        drop(ran);
        task
    }

    /// Stops: no new work, the token cancelled; done when the work in flight is.
    pub fn stop(&self) -> Task<()> {
        let work = {
            let mut work = lock(&self.work);
            work.0 = true;
            self.token.cancel();
            work.1.clone()
        };
        let all = Task::when_all(work);
        // Cancelled work is stopped work, not a failure of stopping.
        let (done, completer) = Task::new();
        let observed = all.clone();
        all.on_completed(move || {
            completer.complete(match observed.error() {
                None | Some(Error::Cancelled) => Ok(()),
                Some(error) => Err(error),
            })
        });
        done
    }
}

struct TimerState {
    due: Option<Instant>,
    disposed: bool,
}

/// A one-shot timer that can be armed again (C#'s `Timer` with `Change(due, Infinite)`): the callback runs on the
/// timer's own thread, once per arming. Disposing it doesn't wait for a callback in progress, so the callback may take
/// locks its owner holds while disposing.
pub struct Timer {
    shared: Arc<(Mutex<TimerState>, Condvar)>,
}

impl Timer {
    pub fn new(name: &str, callback: impl Fn() + Send + 'static) -> Timer {
        let shared = Arc::new((
            Mutex::new(TimerState {
                due: None,
                disposed: false,
            }),
            Condvar::new(),
        ));
        let state = shared.clone();
        let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            loop {
                {
                    let (lock_, wake) = &*state;
                    let mut timer = lock(lock_);
                    loop {
                        if timer.disposed {
                            return;
                        }
                        match timer.due {
                            Some(due) if Instant::now() >= due => {
                                timer.due = None;
                                break;
                            }
                            Some(due) => {
                                let wait = due - Instant::now();
                                timer = wake.wait_timeout(timer, wait).unwrap_or_else(|p| p.into_inner()).0;
                            }
                            None => timer = wake.wait(timer).unwrap_or_else(|p| p.into_inner()),
                        }
                    }
                }
                callback();
            }
        });
        if spawned.is_err() {
            // Without a thread the timer never fires; its owner goes on without it.
            lock(&shared.0).disposed = true;
        }
        Timer { shared }
    }

    /// Fires once after `due` (replacing an earlier arming); None disarms it.
    pub fn change(&self, due: Option<Duration>) {
        let (lock_, wake) = &*self.shared;
        let mut timer = lock(lock_);
        timer.due = due.map(|d| Instant::now() + d);
        wake.notify_all();
    }

    pub fn dispose(&self) {
        let (lock_, wake) = &*self.shared;
        lock(lock_).disposed = true;
        wake.notify_all();
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.dispose();
    }
}
