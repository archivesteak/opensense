//! The laptop's NitroSense key, read the way Acer's agent reads it to open NitroSense:
//! - keyboard scan code E0 75 with no virtual key, so nothing else reacts to it (measured on the AN515-57);
//! - on models that send it through Acer's vendor HID collection (usage page 0x88), a report starting 81 FF.
//!
//! Raw input registered for background delivery to a message-only window on the UI thread; no administrator rights
//! needed. Calls the handler once per press, on the UI thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEHID, RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{RI_KEY_BREAK, RI_KEY_E0, WM_INPUT};

use super::message_window::{MessageWindow, WindowOptions};

const SCAN_CODE: u16 = 0x75;
const GENERIC_DESKTOP_PAGE: u16 = 0x01;
const KEYBOARD_USAGE: u16 = 0x06;
const ACER_GAMING_PAGE: u16 = 0x88;
const ACER_GAMING_USAGE: u16 = 0x01;
const WINDOW_CLASS: &str = "OpenSense.NitroSenseKey";

thread_local! {
    static WINDOW: RefCell<Option<MessageWindow>> = const { RefCell::new(None) };
}

/// Starts listening (UI thread); `pressed` runs once per press. Does nothing while already listening.
pub fn start(pressed: impl Fn() + 'static) {
    if WINDOW.with(|w| w.borrow().is_some()) {
        return;
    }
    let pressed: Rc<dyn Fn()> = Rc::new(pressed);
    let key_down = Rc::new(Cell::new(false));
    let window = MessageWindow::new(WINDOW_CLASS, WindowOptions::default(), move |_, message, _, lparam| {
        if message == WM_INPUT {
            on_input(HRAWINPUT(lparam.0 as *mut _), &key_down, &*pressed);
        }
        None::<LRESULT>
    });
    let window = match window {
        Ok(window) => window,
        Err(error) => {
            log::warn!("Could not listen for the NitroSense key: CreateWindowEx failed ({error})");
            return;
        }
    };
    if let Err(error) = register(window.hwnd(), RIDEV_INPUTSINK) {
        log::warn!("Could not listen for the NitroSense key: RegisterRawInputDevices failed ({error})");
        return;
    }
    log::info!("Listening for the NitroSense key");
    WINDOW.with(|w| *w.borrow_mut() = Some(window));
}

/// Stops listening (UI thread).
pub fn stop() {
    let Some(window) = WINDOW.with(|w| w.borrow_mut().take()) else {
        return;
    };
    _ = register(HWND::default(), RIDEV_REMOVE);
    drop(window);
}

fn register(target: HWND, flags: RAWINPUTDEVICE_FLAGS) -> windows_core::Result<()> {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: GENERIC_DESKTOP_PAGE,
            usUsage: KEYBOARD_USAGE,
            dwFlags: flags,
            hwndTarget: target,
        },
        RAWINPUTDEVICE {
            usUsagePage: ACER_GAMING_PAGE,
            usUsage: ACER_GAMING_USAGE,
            dwFlags: flags,
            hwndTarget: target,
        },
    ];
    unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) }
}

fn on_input(input: HRAWINPUT, key_down: &Cell<bool>, pressed: &dyn Fn()) {
    const { assert!(size_of::<RAWINPUT>() <= 128) };
    let header_size = size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    if unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, header_size) } != 0 || size < header_size {
        return;
    }
    // RAWINPUT-aligned storage for the variable-length data (stack buffer avoids per-keystroke allocation).
    let mut stack = [0u64; 16];
    let mut heap = Vec::new();
    let buffer: &mut [u64] = if size as usize <= size_of_val(&stack) {
        &mut stack
    } else {
        heap.resize((size as usize).max(size_of::<RAWINPUT>()).div_ceil(8), 0);
        &mut heap
    };
    let mut capacity = (buffer.len() * 8) as u32;
    let copied = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some(buffer.as_mut_ptr().cast()),
            &mut capacity,
            header_size,
        )
    };
    if copied == u32::MAX || copied < header_size {
        return;
    }
    let raw = unsafe { &*(buffer.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        if copied < header_size + size_of::<RAWKEYBOARD>() as u32 {
            return;
        }
        let key = unsafe { raw.data.keyboard };
        if key.MakeCode != SCAN_CODE || u32::from(key.Flags) & RI_KEY_E0 == 0 {
            return;
        }
        let down = u32::from(key.Flags) & RI_KEY_BREAK == 0;
        // Holding the key repeats key-down; one press opens OpenSense once.
        if down && !key_down.get() {
            press(pressed);
        }
        key_down.set(down);
    } else if raw.header.dwType == RIM_TYPEHID.0 {
        if copied < header_size + 8 {
            return;
        }
        let hid = unsafe { &raw.data.hid };
        // The report follows the two counts (dwSizeHid, dwCount) after the header.
        let available = (copied - header_size - 8) as usize;
        let length = (hid.dwSizeHid as usize).min(available);
        let report = unsafe { std::slice::from_raw_parts(hid.bRawData.as_ptr(), length) };
        if report.len() >= 3 && report[1] == 0x81 && report[2] == 0xFF {
            press(pressed);
        }
    }
}

fn press(pressed: &dyn Fn()) {
    log::info!("NitroSense key pressed");
    pressed();
}
