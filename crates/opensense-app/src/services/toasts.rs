//! Windows notifications (toasts), as the C# app's `ToastService` showed them:
//!
//! - The installed app registers with Windows App SDK app notifications as "OpenSense": a toast can replace the one
//!   before it (same tag), and clicking one opens the window. The registration is per user and kept between runs, so
//!   toasts left in the notification centre still open the app; the uninstaller removes it.
//! - A portable copy has no uninstaller to remove a registration, and Windows gives no app notifications to an elevated
//!   process. These use the notification-area icon's balloon, which Windows also shows as a toast.

use std::cell::RefCell;
use std::time::Duration;

use windows_core::{EventRevoker, HSTRING, Interface};

use crate::winui::bindings::{AppNotificationBuilder, AppNotificationManager, Uri};

const DISPLAY_NAME: &str = "OpenSense";
const GROUP: &str = "OpenSense";

type Balloon = Box<dyn Fn(&str, &str, bool)>;

#[derive(Default)]
struct State {
    registered: bool,
    closed: bool,
    balloon: Option<Balloon>,
    _invoked: Option<EventRevoker>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Registers for app notifications where Windows allows them (an installed, unelevated copy); `balloon` shows a
/// notification-area balloon instead. Call on the UI thread.
pub fn initialize(balloon: Option<Balloon>, installed: bool) {
    STATE.with(|state| state.borrow_mut().balloon = balloon);
    if !installed || crate::platform::is_elevated() || !AppNotificationManager::IsSupported().unwrap_or(false) {
        return;
    }
    let Ok(manager) = AppNotificationManager::Default() else {
        return;
    };
    // Before Register, so that a click reaches this process instead of starting another one.
    let invoked = manager
        .NotificationInvoked(|_, _| {
            crate::ui_thread::post(|| crate::app::send(crate::app::Msg::ShowWindow));
        })
        .ok();
    let icon = crate::assets_dir().join("OpenSense.png");
    let registered = windows::Foundation::Uri::CreateUri(&HSTRING::from(icon.as_os_str()))
        .and_then(|uri| uri.cast::<Uri>())
        .and_then(|uri| manager.Register2(&HSTRING::from(DISPLAY_NAME), &uri));
    match registered {
        Ok(()) => STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.registered = true;
            state._invoked = invoked;
        }),
        Err(error) => log::warn!("App notifications unavailable; using the notification-area icon: {error}"),
    }
}

/// Shows a toast. One with the same `tag` replaces the one before, and `expire_after` takes it out of the notification
/// centre after that long.
pub fn show(title: &str, message: &str, tag: Option<&str>, expire_after: Option<Duration>) {
    show_with(title, message, tag, expire_after, false);
}

/// A warning: the balloon (where it stands in for the toast) gets the warning icon.
pub fn show_warning(title: &str, message: &str) {
    show_with(title, message, None, None, true);
}

fn show_with(title: &str, message: &str, tag: Option<&str>, expire_after: Option<Duration>, warning: bool) {
    let registered = STATE.with(|state| {
        let state = state.borrow();
        if state.closed { None } else { Some(state.registered) }
    });
    let Some(registered) = registered else { return };
    if registered {
        match app_notification(title, message, tag, expire_after) {
            Ok(()) => return,
            Err(error) => log::warn!("App notification call failed: {error}"),
        }
    }
    STATE.with(|state| {
        if let Some(balloon) = &state.borrow().balloon {
            balloon(title, message, warning);
        }
    });
}

fn app_notification(
    title: &str,
    message: &str,
    tag: Option<&str>,
    expire_after: Option<Duration>,
) -> windows_core::Result<()> {
    let toast = AppNotificationBuilder::new()?
        .AddText(&HSTRING::from(title))?
        .AddText(&HSTRING::from(message))?
        .BuildNotification()?;
    if let Some(tag) = tag {
        toast.SetTag(&HSTRING::from(tag))?;
        toast.SetGroup(&HSTRING::from(GROUP))?;
    }
    if let Some(after) = expire_after {
        toast.SetExpiration(crate::platform::date_time_after(after))?;
    }
    AppNotificationManager::Default()?.Show(&toast)
}

/// Stops showing toasts and hands clicks back to Windows (which starts the app for them); the registration stays.
pub fn shutdown() {
    let registered = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.closed = true;
        state.balloon = None;
        state._invoked = None;
        std::mem::take(&mut state.registered)
    });
    if registered && let Err(error) = AppNotificationManager::Default().and_then(|manager| manager.Unregister()) {
        log::warn!("App notification call failed: {error}");
    }
}
