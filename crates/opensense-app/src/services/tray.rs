//! The notification-area icon: Shell_NotifyIcon on a hidden window of our own, identified as H.NotifyIcon identified
//! the C# app's (a GUID hashed from the exe's path, so Windows keeps the user's "show on the taskbar" choice), and a
//! XAML menu in a window of its own, as H.NotifyIcon's SecondWindow mode showed it: radio items for the fan and
//! operating modes, which windows-reactor's notification icon menus can't show.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIIF_WARNING,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetCursorPos, HICON, HWND_TOPMOST, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE, LWA_ALPHA, LoadImageW,
    RegisterWindowMessageW, SWP_NOACTIVATE, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos,
    WM_CONTEXTMENU, WM_LBUTTONUP, WM_USER, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{EventRevoker, GUID, HSTRING, Interface, Result, w};

use super::message_window::{MessageWindow, WindowOptions};
use crate::winui::bindings::{
    ContentSizePolicy, DesktopWindowXamlSource, ElementTheme, FlyoutBase, FlyoutPlacementMode, FrameworkElement, Grid,
    HorizontalAlignment, MenuFlyout, MenuFlyoutItem, MenuFlyoutItemBase, MenuFlyoutSeparator, MenuFlyoutSubItem,
    RadioMenuFlyoutItem, Style, UIElement, VerticalAlignment, WindowId,
};
use crate::winui::{load_xaml, routed_handler};

/// The callback message H.NotifyIcon registered the icon with.
const CALLBACK_MESSAGE: u32 = WM_USER;
const HOST_SIZE: i32 = 2;
/// NIN_SELECT | NINF_KEY: Enter or Space on the focused icon.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

pub enum MenuEntry {
    Item {
        text: String,
        action: Rc<dyn Fn()>,
    },
    Radio {
        text: String,
        group: &'static str,
        checked: bool,
        action: Rc<dyn Fn()>,
    },
    Submenu {
        text: String,
        items: Vec<MenuEntry>,
    },
    Separator,
}

pub struct TrayOptions {
    pub icon_path: std::path::PathBuf,
    pub tooltip: String,
    pub right_to_left: bool,
    /// The menu's items, built when it opens (the C# app refreshed them on Opening).
    pub menu: Box<dyn Fn() -> Vec<MenuEntry>>,
    /// The theme the menu follows: the app's.
    pub theme: Box<dyn Fn() -> ElementTheme>,
    pub on_activate: Box<dyn Fn()>,
}

pub struct TrayIcon {
    state: Rc<TrayState>,
    _window: MessageWindow,
}

struct TrayState {
    hwnd: Cell<HWND>,
    guid: GUID,
    icon: HICON,
    tooltip: RefCell<String>,
    options: TrayOptions,
    menu_host: RefCell<Option<MenuHost>>,
}

impl TrayIcon {
    pub fn new(options: TrayOptions) -> Result<Self> {
        let path = HSTRING::from(options.icon_path.as_os_str());
        let icon = unsafe { LoadImageW(None, &path, IMAGE_ICON, 0, 0, LR_LOADFROMFILE | LR_DEFAULTSIZE)? };
        let state = Rc::new(TrayState {
            hwnd: Cell::new(HWND::default()),
            guid: icon_guid(),
            icon: HICON(icon.0),
            tooltip: RefCell::new(options.tooltip.clone()),
            options,
            menu_host: RefCell::new(None),
        });
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let weak = Rc::downgrade(&state);
        // Top-level (hidden, never shown): Explorer sends TaskbarCreated to top-level windows only.
        let window = MessageWindow::new(
            "OpenSense.TrayIcon",
            WindowOptions {
                message_only: false,
                ..Default::default()
            },
            move |_, message, wparam, lparam| {
                let state = weak.upgrade()?;
                if message == taskbar_created {
                    // Explorer restarted: the icon is gone and must be added again.
                    state.add();
                    return None;
                }
                (message == CALLBACK_MESSAGE).then(|| state.on_callback(wparam, lparam))
            },
        )?;
        state.hwnd.set(window.hwnd());
        state.add();
        Ok(Self { state, _window: window })
    }

    pub fn set_tooltip(&self, tooltip: &str) {
        if *self.state.tooltip.borrow() == tooltip {
            return;
        }
        *self.state.tooltip.borrow_mut() = tooltip.to_owned();
        let mut data = self.state.data(NIF_TIP | NIF_SHOWTIP);
        copy_text(&mut data.szTip, tooltip);
        unsafe {
            _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// A balloon from the icon, which Windows shows as a toast (portable copies and elevated processes).
    pub fn show_balloon(&self, title: &str, message: &str, warning: bool) {
        let mut data = self.state.data(NIF_INFO);
        copy_text(&mut data.szInfoTitle, title);
        copy_text(&mut data.szInfo, message);
        data.dwInfoFlags = (if warning { NIIF_WARNING } else { NIIF_INFO }) | NIIF_RESPECT_QUIET_TIME;
        unsafe {
            _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.state.menu_host.borrow_mut().take();
        let data = self.state.data(Default::default());
        unsafe {
            _ = Shell_NotifyIconW(NIM_DELETE, &data);
            _ = DestroyIcon(self.state.icon);
        }
    }
}

impl TrayState {
    fn data(&self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd.get(),
            uFlags: flags | NIF_GUID,
            guidItem: self.guid,
            ..Default::default()
        }
    }

    fn add(&self) {
        let mut data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.uCallbackMessage = CALLBACK_MESSAGE;
        data.hIcon = self.icon;
        copy_text(&mut data.szTip, &self.tooltip.borrow());
        unsafe {
            // A previous run that ended without removing its icon left it registered under the same GUID.
            _ = Shell_NotifyIconW(NIM_DELETE, &self.data(Default::default()));
            if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
    }

    fn on_callback(self: &Rc<Self>, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // NOTIFYICON_VERSION_4: the event in lParam's low word, the anchor point in wParam.
        let event = (lparam.0 & 0xFFFF) as u32;
        match event {
            WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => (self.options.on_activate)(),
            WM_CONTEXTMENU => {
                let x = (wparam.0 & 0xFFFF) as i16 as i32;
                let y = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let point = if (x, y) == (0, 0) {
                    let mut point = POINT::default();
                    unsafe { _ = GetCursorPos(&mut point) };
                    point
                } else {
                    POINT { x, y }
                };
                if let Err(error) = self.show_menu(point) {
                    log::warn!("The notification-area menu failed to open: {error}");
                }
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn show_menu(self: &Rc<Self>, point: POINT) -> Result<()> {
        if self.menu_host.borrow().is_none() {
            *self.menu_host.borrow_mut() = Some(MenuHost::new(self.options.right_to_left)?);
        }
        let host = self.menu_host.borrow();
        let host = host.as_ref().unwrap();
        host.show(point, (self.options.theme)(), (self.options.menu)())
    }
}

/// A menu waiting for the island to load before it opens.
type Pending = Box<dyn FnOnce()>;

/// A 2×2 transparent topmost window under the pointer holding a XAML island; the menu opens from it.
struct MenuHost {
    _loaded: EventRevoker,
    // Declared before the window: the island goes first.
    _source: DesktopWindowXamlSource,
    window: MessageWindow,
    anchor: FrameworkElement,
    presenter_style: Option<Style>,
    loaded: Rc<Cell<bool>>,
    pending: Rc<RefCell<Option<Pending>>>,
    open: Rc<RefCell<Option<OpenMenu>>>,
}

impl MenuHost {
    fn new(right_to_left: bool) -> Result<Self> {
        let _coordinates = PhysicalCoordinates::enter();
        let window = MessageWindow::new(
            "OpenSense.TrayMenu",
            WindowOptions {
                message_only: false,
                style: WS_POPUP,
                ex_style: WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            },
            |_, _, _, _| None,
        )?;
        let hwnd = window.hwnd();
        unsafe {
            SetLayeredWindowAttributes(hwnd, Default::default(), 0, LWA_ALPHA)?;
            SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, HOST_SIZE, HOST_SIZE, SWP_NOACTIVATE)?;
            windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
            )
            .ok()
            .ok();
        }

        let root = Grid::new()?;
        let anchor = Grid::new()?;
        let anchor_element: FrameworkElement = anchor.cast()?;
        anchor_element.SetWidth(1.0)?;
        anchor_element.SetHeight(1.0)?;
        anchor_element.SetHorizontalAlignment(HorizontalAlignment::Left)?;
        anchor_element.SetVerticalAlignment(VerticalAlignment::Top)?;
        root.Children()?.Append(&anchor)?;

        let source = DesktopWindowXamlSource::new()?;
        source.Initialize(WindowId { Value: hwnd.0 as u64 })?;
        source.SetShouldConstrainPopupsToWorkArea(false)?;
        source.SetContent(&root)?;
        source
            .SiteBridge()?
            .SetResizePolicy(ContentSizePolicy::ResizeContentToParentWindow)?;

        let loaded = Rc::new(Cell::new(false));
        let pending: Rc<RefCell<Option<Pending>>> = Rc::new(RefCell::new(None));
        let loaded_revoker = {
            let loaded = Rc::clone(&loaded);
            let pending = Rc::downgrade(&pending);
            anchor_element.Loaded(routed_handler(move || {
                loaded.set(true);
                if let Some(pending) = pending.upgrade()
                    && let Some(show) = pending.borrow_mut().take()
                {
                    show();
                }
            }))?
        };
        if anchor_element.IsLoaded()? {
            loaded.set(true);
        }

        // The menu opens in its own window, outside the main window's right-to-left layout.
        let presenter_style = if right_to_left {
            Some(load_xaml::<Style>(&format!(
                r#"<Style {} TargetType="MenuFlyoutPresenter" BasedOn="{{StaticResource DefaultMenuFlyoutPresenterStyle}}">
  <Setter Property="FlowDirection" Value="RightToLeft" />
</Style>"#,
                r#"xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml""#
            ))?)
        } else {
            None
        };

        Ok(Self {
            _loaded: loaded_revoker,
            _source: source,
            window,
            anchor: anchor_element,
            presenter_style,
            loaded,
            pending,
            open: Rc::new(RefCell::new(None)),
        })
    }

    fn show(&self, point: POINT, theme: ElementTheme, entries: Vec<MenuEntry>) -> Result<()> {
        // The last menu (closed by now, or open from an earlier click) goes, with its handlers.
        if let Some(open) = self.open.borrow_mut().take() {
            open.flyout.Hide()?;
        }
        {
            let _coordinates = PhysicalCoordinates::enter();
            unsafe {
                SetWindowPos(
                    self.window.hwnd(),
                    Some(HWND_TOPMOST),
                    point.x,
                    point.y,
                    HOST_SIZE,
                    HOST_SIZE,
                    SWP_NOACTIVATE,
                )?;
            }
        }
        if self.anchor.RequestedTheme()? != theme {
            self.anchor.SetRequestedTheme(theme)?;
        }
        let hwnd = self.window.hwnd();
        let anchor = self.anchor.clone();
        let style = self.presenter_style.clone();
        let open = Rc::downgrade(&self.open);
        let show = move || {
            if let Err(error) = open_menu(hwnd, &anchor, style.as_ref(), entries, &open) {
                log::warn!("The notification-area menu failed to open: {error}");
            }
        };
        if self.loaded.get() {
            show();
        } else {
            *self.pending.borrow_mut() = Some(Box::new(show));
        }
        Ok(())
    }
}

impl Drop for MenuHost {
    fn drop(&mut self) {
        if let Some(open) = self.open.borrow_mut().take() {
            _ = open.flyout.Hide();
        }
    }
}

/// A menu on screen (or closed since) and the handlers of its items, which go with it.
struct OpenMenu {
    flyout: FlyoutBase,
    _revokers: Vec<EventRevoker>,
}

fn open_menu(
    hwnd: HWND,
    anchor: &FrameworkElement,
    presenter_style: Option<&Style>,
    entries: Vec<MenuEntry>,
    open: &Weak<RefCell<Option<OpenMenu>>>,
) -> Result<()> {
    // Windows may refuse the foreground under its focus-stealing rules; a notification-area click normally carries
    // the right to it, and without it the menu still opens.
    unsafe {
        _ = SetForegroundWindow(hwnd);
    }
    let menu = MenuFlyout::new()?;
    if let Some(style) = presenter_style {
        menu.SetMenuFlyoutPresenterStyle(style)?;
    }
    let flyout: FlyoutBase = menu.cast()?;
    flyout.SetPlacement(FlyoutPlacementMode::BottomEdgeAlignedLeft)?;
    flyout.SetShouldConstrainToRootBounds(false)?;
    flyout.SetXamlRoot(&anchor.cast::<UIElement>()?.XamlRoot()?)?;
    let mut revokers = Vec::new();
    append_entries(&menu.Items()?, entries, &mut revokers)?;
    if let Some(open) = open.upgrade() {
        *open.borrow_mut() = Some(OpenMenu {
            flyout: flyout.clone(),
            _revokers: revokers,
        });
    }
    flyout.ShowAt(anchor)
}

fn append_entries(
    items: &windows_collections::IVector<MenuFlyoutItemBase>,
    entries: Vec<MenuEntry>,
    revokers: &mut Vec<EventRevoker>,
) -> Result<()> {
    for entry in entries {
        let item: MenuFlyoutItemBase = match entry {
            MenuEntry::Item { text, action } => {
                let item = MenuFlyoutItem::new()?;
                item.SetText(&HSTRING::from(text))?;
                revokers.push(item.Click(routed_handler(move || action()))?);
                item.cast()?
            }
            MenuEntry::Radio {
                text,
                group,
                checked,
                action,
            } => {
                let item = RadioMenuFlyoutItem::new()?;
                item.SetText(&HSTRING::from(text))?;
                item.SetGroupName(&HSTRING::from(group))?;
                item.SetIsChecked(checked)?;
                revokers.push(item.Click(routed_handler(move || action()))?);
                item.cast()?
            }
            MenuEntry::Submenu { text, items } => {
                let item = MenuFlyoutSubItem::new()?;
                item.SetText(&HSTRING::from(text))?;
                append_entries(&item.Items()?, items, revokers)?;
                item.cast()?
            }
            MenuEntry::Separator => MenuFlyoutSeparator::new()?.cast()?,
        };
        items.Append(&item)?;
    }
    Ok(())
}

/// H.NotifyIcon's default icon id: the first 16 bytes of SHA-256 over the UTF-8 exe path and "_", as a .NET Guid.
fn icon_guid() -> GUID {
    let path = std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let hash = crate::platform::sha256(format!("{path}_").as_bytes());
    let bytes: [u8; 16] = hash[..16].try_into().unwrap();
    // .NET's Guid(byte[]) reads the first three fields little-endian, as Windows lays a GUID out in memory.
    GUID::from_values(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
        bytes[8..16].try_into().unwrap(),
    )
}

fn copy_text<const N: usize>(target: &mut [u16; N], text: &str) {
    let mut length = 0;
    for (slot, unit) in target.iter_mut().take(N - 1).zip(text.encode_utf16()) {
        *slot = unit;
        length += 1;
    }
    target[length] = 0;
}

/// Window positions in physical pixels, whatever the thread's DPI awareness.
struct PhysicalCoordinates(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);

impl PhysicalCoordinates {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalCoordinates {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}
