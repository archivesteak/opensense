//! A hidden window for Win32 input that arrives as window messages: raw input for the NitroSense key, WM_HOTKEY for
//! the open shortcut, the notification-area icon's callbacks (which need a top-level window: Explorer broadcasts
//! TaskbarCreated only to those). Create it on the UI thread, whose message loop delivers them.

use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_MESSAGE,
    RegisterClassExW, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NCCREATE, WM_NCDESTROY, WNDCLASSEXW,
};
use windows_core::{HSTRING, PCWSTR, Result};

type Handler = Box<dyn Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>>;

pub struct MessageWindow {
    hwnd: HWND,
    // The window's user data points at it (a thin pointer to the boxed closure); the window procedure calls it.
    _handler: Rc<Handler>,
}

pub struct WindowOptions {
    /// A message-only window (no broadcasts, never shown) or a hidden top-level one.
    pub message_only: bool,
    pub style: WINDOW_STYLE,
    pub ex_style: WINDOW_EX_STYLE,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            message_only: true,
            style: WINDOW_STYLE(0),
            ex_style: WINDOW_EX_STYLE(0),
        }
    }
}

impl MessageWindow {
    /// `handler` returns `Some` for a message it answered, `None` to let Windows handle it.
    pub fn new(
        class_name: &str,
        options: WindowOptions,
        handler: impl Fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT> + 'static,
    ) -> Result<Self> {
        let class_name = HSTRING::from(class_name);
        let instance = unsafe { GetModuleHandleW(None)? };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // A second window of the same class finds it registered; CreateWindowEx then reports any real failure.
        unsafe { RegisterClassExW(&class) };

        let handler: Rc<Handler> = Rc::new(Box::new(handler));
        let parent = options.message_only.then_some(HWND_MESSAGE);
        let hwnd = unsafe {
            CreateWindowExW(
                options.ex_style,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                options.style,
                0,
                0,
                0,
                0,
                parent,
                None,
                Some(instance.into()),
                Some(Rc::as_ptr(&handler).cast()),
            )?
        };
        Ok(Self {
            hwnd,
            _handler: handler,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        unsafe {
            _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let handler = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Handler;
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        } else if !handler.is_null() {
            // Keep the closure alive even if handling this message drops the owning MessageWindow re-entrantly.
            Rc::increment_strong_count(handler);
            let handler = Rc::from_raw(handler);
            if let Some(result) = handler(hwnd, message, wparam, lparam) {
                return result;
            }
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}
