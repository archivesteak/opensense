//! The UI thread's mailbox: other threads (the service connection, workers, the single-instance watcher) hand it
//! closures, and a hidden window of its own runs them in its message loop. The same window hears Windows' power
//! broadcasts (suspend, resume, power source) and the end of the session, which a portable copy passes on to the engine
//! it hosts.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMECRITICAL, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PostMessageW,
    SetTimer, WM_APP, WM_ENDSESSION, WM_POWERBROADCAST, WM_TIMER, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::services::message_window::{MessageWindow, WindowOptions};

const WM_RUN: u32 = WM_APP + 1;

/// Centralized Win32 timer IDs on the UI thread mailbox so none collide.
pub const TIMER_USER_SETTINGS_SAVE: usize = 1;
pub const TIMER_FANS_PUSH: usize = 2;
pub const TIMER_LIGHTING_APPLY: usize = 3;
pub const TIMER_TRANSITION_FALLBACK: usize = 4;
pub const TIMER_UPDATE_CHECK: usize = 5;
pub const TIMER_SETTINGS_RECONCILE: usize = 6;
pub const TIMER_COPIED_RESET: usize = 7;

type Job = Box<dyn FnOnce() + Send>;
type LocalJob = Box<dyn FnOnce()>;
type SystemHandler = Box<dyn Fn(SystemEvent)>;

static WINDOW: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static MAILBOX: RefCell<Option<MessageWindow>> = const { RefCell::new(None) };
    static SYSTEM: RefCell<Vec<SystemHandler>> = const { RefCell::new(Vec::new()) };
    static TIMERS: RefCell<HashMap<usize, LocalJob>> = RefCell::new(HashMap::new());
}

/// Windows power and session broadcasts.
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
    let hwnd = WINDOW.swap(0, Ordering::AcqRel);
    let ids: Vec<usize> = TIMERS.with(|timers| timers.borrow_mut().drain().map(|(id, _)| id).collect());
    if hwnd != 0 {
        let hwnd = HWND(hwnd as *mut _);
        for id in ids {
            unsafe {
                _ = KillTimer(Some(hwnd), id);
            }
        }
    }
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

/// Runs `job` on the UI thread after `delay`, replacing any pending timer with the same `id`.
/// Uses a Win32 timer on the UI thread's mailbox window so repeated triggers coalesce in place
/// without spawning OS threads.
pub fn set_timer(id: usize, delay: Duration, job: impl FnOnce() + 'static) {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    TIMERS.with(|timers| {
        timers.borrow_mut().insert(id, Box::new(job));
    });
    // Win32 SetTimer caps uElapse at USER_TIMER_MAXIMUM (0x7FFF_FFFF ≈ 24.8 days).
    let ms = delay.as_millis().clamp(1, u128::from(i32::MAX as u32)) as u32;
    if unsafe { SetTimer(Some(HWND(hwnd as *mut _)), id, ms, None) } == 0 {
        TIMERS.with(|timers| {
            timers.borrow_mut().remove(&id);
        });
    }
}

pub fn cancel_timer(id: usize) {
    TIMERS.with(|timers| {
        timers.borrow_mut().remove(&id);
    });
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            _ = KillTimer(Some(HWND(hwnd as *mut _)), id);
        }
    }
}

thread_local! {
    static PARKED: RefCell<HashMap<u64, Box<dyn std::any::Any>>> = RefCell::new(Default::default());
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

fn handle(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match message {
        WM_RUN => {
            let job = unsafe { Box::from_raw(lparam.0 as *mut Job) };
            job();
            Some(LRESULT(0))
        }
        WM_TIMER => {
            let id = wparam.0;
            let job = TIMERS.with(|timers| timers.borrow_mut().remove(&id));
            if let Some(job) = job {
                unsafe {
                    _ = KillTimer(Some(hwnd), id);
                }
                job();
                return Some(LRESULT(0));
            }
            None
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
