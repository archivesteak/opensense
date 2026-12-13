//! What the main window does that windows-reactor leaves to the app, through a subclass of its window procedure:
//!
//! - Closing it (the close button, Alt+F4, the taskbar) asks the app ([`crate::app::Msg::CloseRequested`]), which hides
//!   the window to the notification area or quits. Once the app is quitting, the window closes normally.
//! - Showing and hiding it tells the app, which shows important notices as toasts only while it is hidden.
//! - In a start into the notification area ([`super::hidden_start`]) the window is hidden the moment it is first shown.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOTOWNER, GetAncestor, GetForegroundWindow, IsIconic, IsWindowVisible, SIZE_MAXIMIZED, SIZE_MINIMIZED,
    SIZE_RESTORED, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, WM_CLOSE, WM_NCDESTROY,
    WM_SHOWWINDOW, WM_SIZE,
};

use crate::app::{Msg, send};

const SUBCLASS_ID: usize = 0x4F53; // "OS"

thread_local! {
    static EXITING: Cell<bool> = const { Cell::new(false) };
    static WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// Subclasses the main window (once).
pub fn install(hwnd: isize) {
    if WINDOW.with(|window| window.replace(hwnd)) == hwnd {
        return;
    }
    let window = HWND(hwnd as *mut _);
    unsafe {
        if !SetWindowSubclass(window, Some(procedure), SUBCLASS_ID, 0).as_bool() {
            log::error!("Could not subclass the main window: closing it will quit the app");
        }
    }
    super::hidden_start::window_created(window);
    let visible = !super::hidden_start::is_active()
        && unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() };
    send(Msg::WindowVisibility(visible));
}

/// From now on the window closes when asked: the app is quitting.
pub fn set_exiting() {
    EXITING.with(|exiting| exiting.set(true));
}

/// Shows the window from the notification area (or a minimized one) and brings it to the front.
pub fn show(hwnd: isize) {
    let window = HWND(hwnd as *mut _);
    unsafe {
        if IsIconic(window).as_bool() {
            _ = ShowWindow(window, SW_RESTORE);
        } else if !IsWindowVisible(window).as_bool() {
            _ = ShowWindow(window, SW_SHOW);
        }
        // Windows may refuse the foreground under its focus-stealing rules (it flashes the taskbar button instead).
        _ = SetForegroundWindow(window);
    }
}

/// Hides the window to the notification area.
pub fn hide(hwnd: isize) {
    unsafe {
        _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
    }
}

/// The window is open on screen (not hidden, cloaked for a hidden start, or minimized) and in the foreground.
pub fn is_foreground(hwnd: isize) -> bool {
    if super::hidden_start::is_active() {
        return false;
    }
    let window = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return false;
        }
        let fg = GetForegroundWindow();
        fg == window || (!fg.0.is_null() && GetAncestor(fg, GA_ROOTOWNER) == window)
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_CLOSE if !EXITING.with(Cell::get) => {
            send(Msg::CloseRequested);
            return LRESULT(0);
        }
        WM_SHOWWINDOW => {
            let visible = wparam.0 != 0;
            if !(visible && super::hidden_start::hide_on_show(hwnd)) {
                let visible = visible && !unsafe { IsIconic(hwnd) }.as_bool();
                send(Msg::WindowVisibility(visible));
            }
        }
        WM_SIZE => match wparam.0 as u32 {
            SIZE_MINIMIZED => send(Msg::WindowVisibility(false)),
            SIZE_RESTORED | SIZE_MAXIMIZED => {
                let visible = !super::hidden_start::is_active() && unsafe { IsWindowVisible(hwnd) }.as_bool();
                send(Msg::WindowVisibility(visible));
            }
            _ => {}
        },
        WM_NCDESTROY => unsafe {
            _ = RemoveWindowSubclass(hwnd, Some(procedure), SUBCLASS_ID);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::message_window::{MessageWindow, WindowOptions};

    #[test]
    fn hidden_window_and_active_hidden_start_are_not_foreground() {
        assert!(!is_foreground(0));

        let hidden = MessageWindow::new(
            "OpenSense.TestHiddenWindow",
            WindowOptions {
                message_only: false,
                ..Default::default()
            },
            |_, _, _, _| None,
        )
        .unwrap();
        assert!(!is_foreground(hidden.hwnd().0 as isize));

        // Even for a visible foreground window, a pending hidden start counts as not foreground.
        let foreground = unsafe { GetForegroundWindow() };
        super::super::hidden_start::begin();
        assert!(super::super::hidden_start::is_active());
        assert!(!is_foreground(foreground.0 as isize));
        super::super::hidden_start::cancel();
        assert!(!super::super::hidden_start::is_active());
    }
}
