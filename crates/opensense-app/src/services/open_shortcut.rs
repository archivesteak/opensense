//! The key or key combination chosen in Settings to open OpenSense from anywhere (C#'s `OpenShortcut`). It is a
//! system-wide hot key (RegisterHotKey), so the app in front does not also react to it. Calls the handler on the UI
//! thread.

use std::cell::RefCell;
use std::rc::Rc;

use opensense_contract::settings::KeyShortcut;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, HOT_KEY_MODIFIERS, MAPVK_VK_TO_VSC_EX, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    MapVirtualKeyW, RegisterHotKey, UnregisterHotKey, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

use super::message_window::{MessageWindow, WindowOptions};

const HOT_KEY_ID: i32 = 1;
const WINDOW_CLASS: &str = "OpenSense.OpenShortcut";

thread_local! {
    static WINDOW: RefCell<Option<MessageWindow>> = const { RefCell::new(None) };
    static PRESSED: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// What runs when the shortcut is pressed (UI thread).
pub fn on_pressed(pressed: impl Fn() + 'static) {
    PRESSED.with(|p| *p.borrow_mut() = Some(Rc::new(pressed)));
}

/// A shortcut is registered and working.
pub fn is_set() -> bool {
    WINDOW.with(|w| w.borrow().is_some())
}

/// Makes `shortcut` the one that opens OpenSense, in place of the current one (`None`: none). False when Windows
/// refuses it, usually because another app already uses it; nothing is registered then.
pub fn set(shortcut: Option<KeyShortcut>) -> bool {
    clear();
    let Some(shortcut) = shortcut else { return true };
    let window = MessageWindow::new(WINDOW_CLASS, WindowOptions::default(), |_, message, wparam, _| {
        if message == WM_HOTKEY && wparam.0 == HOT_KEY_ID as usize {
            log::info!("Shortcut pressed");
            if let Some(pressed) = PRESSED.with(|p| p.borrow().clone()) {
                pressed();
            }
        }
        None
    });
    let window = match window {
        Ok(window) => window,
        Err(error) => {
            log::warn!("Could not register the shortcut: CreateWindowEx failed ({error})");
            return false;
        }
    };
    if let Err(error) = unsafe {
        RegisterHotKey(
            Some(window.hwnd()),
            HOT_KEY_ID,
            modifiers(&shortcut),
            shortcut.key as u32,
        )
    } {
        log::warn!("Could not register the shortcut: RegisterHotKey failed ({error})");
        return false;
    }
    WINDOW.with(|w| *w.borrow_mut() = Some(window));
    true
}

fn clear() {
    if let Some(window) = WINDOW.with(|w| w.borrow_mut().take()) {
        _ = unsafe { UnregisterHotKey(Some(window.hwnd()), HOT_KEY_ID) };
    }
}

fn modifiers(shortcut: &KeyShortcut) -> HOT_KEY_MODIFIERS {
    let mut modifiers = MOD_NOREPEAT;
    if shortcut.control {
        modifiers |= MOD_CONTROL;
    }
    if shortcut.alt {
        modifiers |= MOD_ALT;
    }
    if shortcut.shift {
        modifiers |= MOD_SHIFT;
    }
    if shortcut.windows {
        modifiers |= MOD_WIN;
    }
    modifiers
}

/// The shortcut as the current keyboard layout spells it ("Strg + Alt + O" on a German one).
pub fn describe(shortcut: &KeyShortcut) -> String {
    let mut parts = Vec::new();
    if shortcut.control {
        parts.push(key_name(VK_CONTROL.0 as u32));
    }
    if shortcut.alt {
        parts.push(key_name(VK_MENU.0 as u32));
    }
    if shortcut.shift {
        parts.push(key_name(VK_SHIFT.0 as u32));
    }
    if shortcut.windows {
        parts.push("Win".into());
    }
    parts.push(key_name(shortcut.key as u32));
    parts.join(" + ")
}

/// A key's name in the current keyboard layout; its virtual-key code where the layout has none.
fn key_name(key: u32) -> String {
    // GetKeyNameText takes the scan code in bits 16-23, and bit 24 for the E0-prefixed (extended) keys.
    let scan = unsafe { MapVirtualKeyW(key, MAPVK_VK_TO_VSC_EX) };
    let lparam = (((scan & 0xFF) << 16) | if scan & 0xFF00 != 0 { 1 << 24 } else { 0 }) as i32;
    let mut buffer = [0u16; 64];
    let length = if scan == 0 {
        0
    } else {
        unsafe { GetKeyNameTextW(lparam, &mut buffer) }
    };
    if length > 0 {
        String::from_utf16_lossy(&buffer[..length as usize])
    } else {
        virtual_key_name(key)
    }
}

/// .NET's VirtualKey enum names, which the C# app showed for keys without a layout name.
fn virtual_key_name(key: u32) -> String {
    match key {
        0x30..=0x39 => format!("Number{}", key - 0x30),
        0x41..=0x5A => char::from_u32(key).map(String::from).unwrap_or_default(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        0x60..=0x69 => format!("NumberPad{}", key - 0x60),
        _ => key.to_string(),
    }
}
