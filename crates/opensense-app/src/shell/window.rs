//! The main window (C#'s MainWindow.xaml): the title bar, the navigation, the update banner and notices above the
//! page, and the startup and problem screens.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_reactor::*;

use crate::app::{FansMsg, Model, Msg, Page, SettingsMsg};
use crate::localization as l10n;
use crate::notices::Severity;
use crate::pages::transition::PageAnimator;
use crate::session::SessionState;
use crate::theme::{self, Theme};

/// The window's size at 100 % scale, as the C# app placed it.
const WIDTH: f64 = 1220.0;
const HEIGHT: f64 = 860.0;
const MIN_WIDTH: f64 = 900.0;
const MIN_HEIGHT: f64 = 640.0;
pub const PANE_WIDTH: f64 = 220.0;
/// The navigation pane's width while it is closed (NavigationView's compact pane).
pub const COMPACT_PANE_WIDTH: f64 = 48.0;

/// The Fans item's icon (a fan in a ring), as the C# app drew it.
const FAN_ICON: &str = "M15.5,8 A7.5,7.5 0 1 1 0.5,8 A7.5,7.5 0 1 1 15.5,8 Z M14.5,8 A6.5,6.5 0 1 1 1.5,8 A6.5,6.5 0 1 1 14.5,8 Z M9.75,8 A1.75,1.75 0 1 1 6.25,8 A1.75,1.75 0 1 1 9.75,8 Z M8.71,5.42 L8.71,5.48 L8.88,5.3 L9.13,5.13 L9.46,4.99 L9.85,4.89 L10.31,4.86 L10.82,4.91 L11.37,5.05 L11.93,5.3 L12.5,5.67 A0.58,0.58 0 0 0 13.22,4.76 L12.52,4.27 L11.8,3.91 L11.07,3.69 L10.36,3.59 L9.69,3.6 L9.08,3.72 L8.52,3.92 L8.04,4.2 L7.64,4.56 L7.29,5.18 A0.72,0.72 0 0 0 8.71,5.42 Z M10.67,7.88 L10.62,7.9 L10.84,8 L11.08,8.19 L11.31,8.45 L11.53,8.8 L11.7,9.23 L11.81,9.73 L11.84,10.29 L11.78,10.91 L11.61,11.55 A0.58,0.58 0 0 0 12.69,11.96 L12.95,11.15 L13.06,10.35 L13.05,9.59 L12.92,8.88 L12.71,8.25 L12.41,7.7 L12.04,7.24 L11.63,6.87 L11.17,6.59 L10.47,6.45 A0.72,0.72 0 0 0 10.67,7.88 Z M8.94,10.5 L8.91,10.46 L8.88,10.7 L8.77,10.98 L8.59,11.29 L8.33,11.6 L7.97,11.9 L7.53,12.16 L7.01,12.36 L6.4,12.49 L5.73,12.53 A0.58,0.58 0 0 0 5.68,13.69 L6.54,13.68 L7.33,13.54 L8.05,13.29 L8.68,12.96 L9.21,12.55 L9.65,12.1 L9.98,11.61 L10.2,11.1 L10.32,10.58 L10.23,9.87 A0.72,0.72 0 0 0 8.94,10.5 Z M5.91,9.67 L5.94,9.62 L5.71,9.67 L5.4,9.66 L5.05,9.58 L4.67,9.42 L4.28,9.18 L3.9,8.84 L3.54,8.41 L3.23,7.87 L2.99,7.24 A0.58,0.58 0 0 0 1.87,7.55 L2.15,8.36 L2.53,9.08 L2.98,9.68 L3.5,10.18 L4.05,10.56 L4.61,10.83 L5.18,10.99 L5.73,11.05 L6.27,11 L6.91,10.7 A0.72,0.72 0 0 0 5.91,9.67 Z M5.77,6.53 L5.82,6.54 L5.71,6.33 L5.62,6.04 L5.59,5.69 L5.62,5.28 L5.73,4.83 L5.93,4.36 L6.24,3.89 L6.65,3.43 L7.17,3 A0.58,0.58 0 0 0 6.53,2.04 L5.85,2.55 L5.29,3.13 L4.85,3.75 L4.54,4.39 L4.34,5.03 L4.26,5.65 L4.28,6.24 L4.4,6.79 L4.61,7.28 L5.1,7.8 A0.72,0.72 0 0 0 5.77,6.53 Z";

pub const LOGO: &[u8] = include_bytes!("../../assets/OpenSense.png");

/// What the window renders: the app's model, and its revision (bumped on every change) to tell when to render again.
#[derive(Clone)]
pub struct WindowInput {
    pub model: Rc<RefCell<Model>>,
    pub revision: u64,
}

impl PartialEq for WindowInput {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && Rc::ptr_eq(&self.model, &other.model)
    }
}

pub struct MainWindow {
    placement: Option<WindowPlacement>,
    handle_requested: bool,
    animator: PageAnimator,
}

impl Component for MainWindow {
    type Input = WindowInput;
    type Message = Msg;

    fn create(_: &WindowInput, _: &ComponentContext<Self>) -> Self {
        Self {
            placement: initial_placement(),
            handle_requested: false,
            animator: PageAnimator::new(),
        }
    }

    fn update(&mut self, msg: Msg, context: &ComponentContext<Self>) {
        if matches!(msg, Msg::SyncRender) {
            return;
        }
        // The first report from the window: it exists, and its handle can be had.
        if matches!(msg, Msg::ColorScheme(_)) && !self.handle_requested {
            self.handle_requested = context.run_window(|handle| Msg::WindowCreated(handle.as_raw() as isize));
        }
        // Apply synchronously to the shared model so the immediate `view()` pass matches every
        // controlled WinUI control (`ToggleSwitch`, `ColorPicker`, `NavigationView`, `Slider`, etc.)
        // instead of rendering stale state and writing the old value back onto the native control.
        let flush_app = {
            let may_affect_tray = matches!(
                msg,
                Msg::Fans(FansMsg::Mode(_)) | Msg::Settings(SettingsMsg::Fahrenheit(_))
            );
            let mut model = context.input().model.borrow_mut();
            model.apply_message(msg);
            model.has_commands() || may_affect_tray
        };
        if flush_app {
            crate::app::send(Msg::FlushApp);
        }
    }

    fn view(&self, input: &WindowInput, cx: &mut ViewContext<Self>) -> View {
        let model = input.model.borrow();
        let theme = model.theme();
        let ready = model.shell.is_ready();
        let active_page = model.shell.page;
        let transition = model.shell.page_transition;
        cx.window_title("OpenSense");
        cx.on_color_scheme(cx.callback(Msg::ColorScheme));
        cx.on_window_size(cx.callback(|size: WindowSize| Msg::WindowWidth(size.width)));
        let mut visuals = WindowVisuals::new()
            .backdrop(SystemBackdrop::Mica)
            .constraints(WindowConstraints {
                min_width: Some(MIN_WIDTH),
                min_height: Some(MIN_HEIGHT),
                ..Default::default()
            })
            .icon(crate::assets_dir().join("OpenSense.ico").to_string_lossy().as_ref())
            .theme(match model.theme_setting() {
                1 => WindowTheme::Light,
                2 => WindowTheme::Dark,
                _ => WindowTheme::System,
            });
        visuals = match self.placement {
            Some(placement) => visuals.initial_placement(placement),
            None => visuals.client_size(WIDTH, HEIGHT),
        };
        cx.window_visuals(visuals);

        let shell = &model.shell;
        let title_bar = TitleBar::new()
            .is_pane_toggle_button_visible(true)
            .icon(Icon::image_data(EncodedImage::from_static(LOGO)))
            // The title in the navigation items' 14 px, as the C# app restyled WinUI's 12 px caption.
            .content(
                TextBlock::new()
                    .text("OpenSense")
                    .font_size(14.0)
                    .horizontal_alignment(HorizontalAlignment::Left)
                    .vertical_alignment(VerticalAlignment::Center),
            )
            .on_pane_toggle_requested(cx.message(Msg::TogglePane));

        let body: View = match shell.state {
            SessionState::Ready => navigation(&model, theme, &self.animator, cx),
            SessionState::Starting => startup_screen(),
            _ => problem_screen(&model, theme, cx),
        };
        let root = RelativePanel::new().children((Grid::new()
            .relative_align_left()
            .relative_align_top()
            .relative_align_right()
            .relative_align_bottom()
            .rows([GridLength::Auto, GridLength::STAR])
            .children((title_bar, Border::new().grid_row(1).content(body))),));
        let view = match &model.dialogs.open {
            Some(dialog) => root.content_dialog(crate::dialogs::view(dialog, cx)),
            None => root.into(),
        };
        drop(model);
        self.animator.sync(ready, active_page, transition, cx.sender());
        view
    }
}

fn navigation(model: &Model, theme: Theme, animator: &PageAnimator, cx: &mut ViewContext<MainWindow>) -> View {
    let shell = &model.shell;
    let page = shell.page;
    let item = |key: &str, page_item: Page, icon: Icon| {
        KeyedView::new(
            page_item.tag(),
            NavigationViewItem::new()
                .tag(page_item.tag())
                .is_selected(page == page_item)
                .icon(icon)
                .content(l10n::get(&format!("{key}/Content"))),
        )
    };
    let mut items = vec![item("Nav_Dashboard", Page::Dashboard, Icon::font("\u{E80F}"))];
    if shell.fans_available {
        items.push(item("Nav_Fans", Page::Fans, Icon::path(FAN_ICON)));
    }
    if shell.lighting_available {
        items.push(item("Nav_Lighting", Page::Lighting, Icon::font("\u{E781}")));
    }
    items.push(item("Nav_System", Page::System, Icon::font("\u{E770}")));
    let settings = NavigationViewItem::new()
        .tag(Page::Settings.tag())
        .is_selected(page == Page::Settings)
        .icon(Icon::font("\u{E713}"))
        .content(crate::winui::settings_item_name());

    let content = Grid::new().rows([GridLength::Auto, GridLength::STAR]).children((
        banners(model, theme, cx),
        Border::new()
            .grid_row(1)
            .content(crate::pages::view(model, theme, animator, cx)),
    ));
    NavigationView::new()
        .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
        .is_pane_toggle_button_visible(false)
        .is_settings_visible(false)
        .open_pane_length(PANE_WIDTH)
        .pane_display_mode(NavigationViewPaneDisplayMode::Left)
        .is_pane_open(shell.pane_open)
        .on_selected_tag_changed(crate::app::sync_callback(cx, |tag: Option<Rc<str>>| {
            Msg::Navigate(tag.as_deref().and_then(Page::from_tag).unwrap_or(Page::Settings))
        }))
        .keyed_menu_items(items)
        .footer_menu_items((settings,))
        .content(content)
        .into()
}

/// The update banner and the notices, above the page.
fn banners(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let mut children: Vec<KeyedView> = Vec::new();
    // In the C# app the update banner and the page-failure bar (never shown here) kept their 8 px bottom margins while
    // closed, so the page sits 16 px lower than the margin alone puts it; and it began half a pixel higher than this
    // layout puts it (measured at 115 %).
    let mut top = 8.0 + 8.0 - 0.5;
    if let Some(banner) = crate::pages::update_banner(model, theme, cx) {
        children.push(KeyedView::new("update", banner));
    } else {
        top += 8.0;
    }
    for notice in model.notices.items() {
        let id = notice.id;
        let bar = InfoBar::new()
            .title(&notice.title)
            .message(&notice.message)
            .severity(match notice.severity {
                Severity::Informational => InfoBarSeverity::Informational,
                Severity::Success => InfoBarSeverity::Success,
                Severity::Warning => InfoBarSeverity::Warning,
                Severity::Error => InfoBarSeverity::Error,
            })
            .is_open(true)
            .margin(Thickness::new(0.0, 0.0, 0.0, 8.0))
            .on_closed(cx.callback(move |()| Msg::DismissNotice(id)));
        children.push(KeyedView::new(format!("notice{id}"), bar));
    }
    StackPanel::new()
        .margin(Thickness::new(36.0, top, 36.0, 0.0))
        .keyed_children(children)
        .into()
}

fn startup_screen() -> View {
    StackPanel::new()
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .spacing(16.0)
        .children((
            ProgressRing::new().width(48.0).height(48.0).is_active(true),
            theme::body(l10n::get("Startup_Connecting/Text")),
        ))
        .into()
}

fn problem_screen(model: &Model, theme: Theme, cx: &mut ViewContext<MainWindow>) -> View {
    let state = model.shell.state;
    let (title, message) = match state {
        SessionState::NeedsElevation => (
            l10n::get("Problem_NeedsElevation_Title"),
            l10n::get("Problem_NeedsElevation_Message").to_owned(),
        ),
        SessionState::ServiceUnavailable => (
            l10n::get("Problem_ServiceUnavailable_Title"),
            l10n::get("Problem_ServiceUnavailable_Message").to_owned(),
        ),
        SessionState::Unsupported => (
            l10n::get("Problem_Unsupported_Title"),
            l10n::get("Problem_Unsupported_Message").to_owned(),
        ),
        _ => (
            l10n::get("Problem_Failed_Title"),
            model
                .session
                .error
                .clone()
                .unwrap_or_else(|| l10n::get("Problem_Failed_Message").to_owned()),
        ),
    };
    let mut buttons: Vec<View> = Vec::new();
    if state == SessionState::NeedsElevation {
        buttons.push(
            Button::new()
                .style(ButtonStyle::Accent)
                .content(l10n::get("Problem_RestartElevated/Content"))
                .on_click(cx.message(Msg::RetryElevation))
                .into(),
        );
    }
    if state == SessionState::ServiceUnavailable {
        buttons.push(
            Button::new()
                .style(ButtonStyle::Accent)
                .content(l10n::get("Problem_StartService/Content"))
                .on_click(cx.message(Msg::StartService))
                .into(),
        );
    }
    StackPanel::new()
        .max_width(520.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .spacing(12.0)
        .children((
            Image::new()
                .width(72.0)
                .height(72.0)
                .source_data(EncodedImage::from_static(LOGO)),
            theme::subtitle(title).horizontal_alignment(HorizontalAlignment::Center),
            TextBlock::new()
                .text(message)
                .horizontal_alignment(HorizontalAlignment::Center)
                .foreground(theme.text_secondary())
                .text_alignment(TextAlignment::Center)
                .text_wrapping(TextWrapping::Wrap),
            StackPanel::new()
                .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
                .horizontal_alignment(HorizontalAlignment::Center)
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children(buttons),
        ))
        .into()
}

/// 1220 × 860 at the primary display's scale, no larger than its work area, centred on it (the C# app's PlaceWindow).
fn initial_placement() -> Option<WindowPlacement> {
    unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (96, 96);
        _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = f64::from(dpi_x) / 96.0;
        let work = info.rcWork;
        let (work_width, work_height) = (work.right - work.left, work.bottom - work.top);
        let width = ((WIDTH * scale) as i32).min(work_width);
        let height = ((HEIGHT * scale) as i32).min(work_height);
        Some(WindowPlacement {
            x: work.left + (work_width - width) / 2,
            y: work.top + (work_height - height) / 2,
            width,
            height,
            maximized: false,
        })
    }
}
