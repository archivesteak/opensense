//! The UI thread's mailbox: other threads (the service connection, workers, the single-instance watcher) hand it
//! closures, and a hidden window of its own runs them in its message loop. The same window hears Windows' power
//! broadcasts (suspend, resume, power source) and the end of the session, which a portable copy passes on to the engine
//! it hosts.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMECRITICAL, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PostMessageW, WM_APP,
    WM_ENDSESSION, WM_POWERBROADCAST, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::services::message_window::{MessageWindow, WindowOptions};

const WM_RUN: u32 = WM_APP + 1;

type Job = Box<dyn FnOnce() + Send>;
type SystemHandler = Box<dyn Fn(SystemEvent)>;

static WINDOW: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static MAILBOX: RefCell<Option<MessageWindow>> = const { RefCell::new(None) };
    static SYSTEM: RefCell<Vec<SystemHandler>> = const { RefCell::new(Vec::new()) };
}

/// What Windows broadcast, as .NET's SystemEvents reported it to the C# app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemEvent {
    Suspend,
    Resume,
    PowerSourceChanged,
    /// Windows ends the session next (shutdown, restart, sign-out).
    SessionEnded,
}

/// Creates the mailbox; call once, on the UI thread, before anything posts.
pub fn init() -> windows_core::Result<()> {
    let window = MessageWindow::new(
        "OpenSense.UiThread",
        // Top-level (hidden), not message-only: power broadcasts only reach top-level windows.
        WindowOptions {
            message_only: false,
            style: WS_POPUP,
            ex_style: WS_EX_TOOLWINDOW,
        },
        handle,
    )?;
    WINDOW.store(window.hwnd().0 as isize, Ordering::Release);
    MAILBOX.with(|mailbox| *mailbox.borrow_mut() = Some(window));
    Ok(())
}

/// Closes the mailbox (at exit); what is posted afterwards is dropped.
pub fn shutdown() {
    WINDOW.store(0, Ordering::Release);
    MAILBOX.with(|mailbox| mailbox.borrow_mut().take());
    SYSTEM.with(|handlers| handlers.borrow_mut().clear());
}

/// Runs `job` on the UI thread. False (and `job` dropped here) once the app is closing.
pub fn post(job: impl FnOnce() + Send + 'static) -> bool {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd == 0 {
        return false;
    }
    let job: Box<Job> = Box::new(Box::new(job));
    let raw = Box::into_raw(job);
    match unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_RUN, WPARAM(0), LPARAM(raw as isize)) } {
        Ok(()) => true,
        Err(_) => {
            drop(unsafe { Box::from_raw(raw) });
            false
        }
    }
}

/// Runs `job` on the UI thread after `delay`.
pub fn post_after(delay: Duration, job: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        post(job);
    });
}

thread_local! {
    static PARKED: RefCell<std::collections::HashMap<u64, Box<dyn std::any::Any>>> = RefCell::new(Default::default());
    static NEXT_PARKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A value that stays on the UI thread while a token for it goes through other threads (and comes back with a job
/// posted to the UI thread): for what can't be sent, such as continuations holding `Rc`s. Never taken, it stays parked.
pub struct Parked<T: 'static> {
    id: u64,
    _value: std::marker::PhantomData<fn() -> T>,
}

impl<T: 'static> Parked<T> {
    /// Parks `value` (on the UI thread).
    pub fn new(value: T) -> Self {
        let id = NEXT_PARKED.with(|next| {
            next.set(next.get() + 1);
            next.get()
        });
        PARKED.with(|parked| parked.borrow_mut().insert(id, Box::new(value)));
        Self {
            id,
            _value: std::marker::PhantomData,
        }
    }

    /// The value back (on the UI thread, where it was parked).
    pub fn take(self) -> T {
        PARKED
            .with(|parked| parked.borrow_mut().remove(&self.id))
            .and_then(|value| value.downcast::<T>().ok())
            .map(|value| *value)
            .expect("a parked value is taken on the UI thread, once")
    }
}

/// Calls `handler` (on the UI thread) with every power broadcast and the end of the session.
pub fn on_system_event(handler: impl Fn(SystemEvent) + 'static) {
    SYSTEM.with(|handlers| handlers.borrow_mut().push(Box::new(handler)));
}

fn raise(event: SystemEvent) {
    // Handlers may add handlers; take them out while they run.
    let handlers = SYSTEM.with(|handlers| std::mem::take(&mut *handlers.borrow_mut()));
    for handler in &handlers {
        handler(event);
    }
    SYSTEM.with(|current| {
        let mut current = current.borrow_mut();
        let added = std::mem::take(&mut *current);
        *current = handlers;
        current.extend(added);
    });
}

fn handle(_: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match message {
        WM_RUN => {
            let job = unsafe { Box::from_raw(lparam.0 as *mut Job) };
            job();
            Some(LRESULT(0))
        }
        WM_POWERBROADCAST => {
            // .NET's mapping: suspend; resume after a suspend (or a critical one); battery/AC changes.
            match wparam.0 as u32 {
                PBT_APMSUSPEND => raise(SystemEvent::Suspend),
                PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL => raise(SystemEvent::Resume),
                PBT_APMPOWERSTATUSCHANGE => raise(SystemEvent::PowerSourceChanged),
                _ => {}
            }
            Some(LRESULT(1))
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            raise(SystemEvent::SessionEnded);
            Some(LRESULT(0))
        }
        _ => None,
    }
}
