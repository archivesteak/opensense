//! Starting into the notification area (`--autostart`, as at sign-in): windows-reactor shows and activates every window
//! it opens, and the app exits once it has none, so the main window is opened as usual but never seen. A CBT hook on
//! the UI thread cloaks it as it is created (DWM draws nothing of a cloaked window) and refuses its activation (no
//! focus taken); the moment it is first shown it is hidden again and uncloaked, ready for the tray icon to show it.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClassNameW, HCBT_ACTIVATE, HCBT_CREATEWND, HHOOK, IsWindowVisible, SW_HIDE, SetWindowsHookExW,
    ShowWindow, UnhookWindowsHookEx, WH_CBT,
};
use windows_core::BOOL;

/// The class of a WinUI 3 desktop window.
const WINDOW_CLASS: &str = "WinUIDesktopWin32WindowClass";

thread_local! {
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// Hides the main window that is about to be opened (UI thread, before it is).
pub fn begin() {
    let hook = unsafe { SetWindowsHookExW(WH_CBT, Some(cbt), None, GetCurrentThreadId()) };
    match hook {
        Ok(hook) => HOOK.with(|slot| slot.set(Some(hook))),
        Err(error) => log::warn!("Could not start hidden; the window will show: {error}"),
    }
}

/// The user asked for the window before it was first hidden: show it as usual.
pub fn cancel() {
    end();
}

/// A hidden start is still waiting to hide the window after creation.
pub(super) fn is_active() -> bool {
    HOOK.with(Cell::get).is_some()
}

/// The main window exists; one already shown is hidden now.
pub(super) fn window_created(hwnd: HWND) {
    if HOOK.with(Cell::get).is_some() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        hide(hwnd);
    }
}

/// The main window is being shown: hidden again (after Windows has finished showing it) if the start is hidden.
/// Returns `true` when hiding was scheduled (so callers can skip reporting the window as visible).
pub(super) fn hide_on_show(hwnd: HWND) -> bool {
    if HOOK.with(Cell::get).is_none() || WINDOW.with(Cell::get) != Some(hwnd) {
        return false;
    }
    let raw = hwnd.0 as isize;
    crate::ui_thread::post(move || hide(HWND(raw as *mut _)));
    true
}

fn hide(hwnd: HWND) {
    if HOOK.with(Cell::get).is_none() {
        return;
    }
    unsafe {
        _ = ShowWindow(hwnd, SW_HIDE);
    }
    end();
}

fn end() {
    if let Some(hook) = HOOK.with(|slot| slot.take()) {
        unsafe {
            _ = UnhookWindowsHookEx(hook);
        }
    }
    if let Some(hwnd) = WINDOW.with(|slot| slot.take()) {
        cloak(hwnd, false);
    }
}

fn cloak(hwnd: HWND, on: bool) {
    let value = BOOL::from(on);
    unsafe {
        _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const value).cast(), size_of::<BOOL>() as u32);
    }
}

fn is_main_window(hwnd: HWND) -> bool {
    let mut name = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..length]) == WINDOW_CLASS
}

unsafe extern "system" fn cbt(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hwnd = HWND(wparam.0 as *mut _);
    if code == HCBT_CREATEWND as i32 && WINDOW.with(Cell::get).is_none() && is_main_window(hwnd) {
        WINDOW.with(|slot| slot.set(Some(hwnd)));
        cloak(hwnd, true);
    } else if code == HCBT_ACTIVATE as i32 && WINDOW.with(Cell::get) == Some(hwnd) {
        return LRESULT(1); // not activated: the start takes no focus
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
