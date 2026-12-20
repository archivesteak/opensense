//! Main `adw::ApplicationWindow`, `NavigationSplitView`, dynamic sidebar visibility,
//! status pages, notice banners, desktop notifications, action dispatching, and smoke test.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::bios::{self, BiosAccess, BiosChangeResult, BiosSetting};
use opensense_contract::boot::{BootLogoProblem, BootLogoResult, BootLogoState, rules};
use opensense_contract::control::{CalibrationResult, FanControlMode, UsbChargingSettings, anti_throttle};
use opensense_contract::control::fan_speed::DEFAULT_USB_CHARGING_FLOOR;
use opensense_contract::hardware::{BatteryHealth, DustDefenderStart};
use opensense_contract::lighting::{LightingEffect, LightingLocation, LightingSettings};
use opensense_contract::settings::{SettingsStore, UserSettings, paths};

use crate::autostart;
use crate::dialogs;
use crate::localization::{self as l10n, names};
use crate::notices::{Notices, Severity};
use crate::pages::dashboard::DashboardPage;
use crate::pages::fans::FansPage;
use crate::pages::lighting::LightingPage;
use crate::pages::settings::SettingsPage;
use crate::pages::system::{SystemPage, SystemViewState};
use crate::pages::{Action, ActionFn, KeyGroup, LightModeTab, clear_box};
use crate::session::{BiosAction, Session, SessionChange, SessionEvent, SessionNews, SessionState};
use crate::widgets::per_key_keyboard::KeyPick;

const PAGE_STATUS: &str = "status";
const PAGE_DASHBOARD: &str = "dashboard";
const PAGE_FANS: &str = "fans";
const PAGE_LIGHTING: &str = "lighting";
const PAGE_SYSTEM: &str = "system";
const PAGE_SETTINGS: &str = "settings";

pub struct LaunchOptions {
    pub socket_override: Option<PathBuf>,
    pub minimized: bool,
    pub smoke_test: bool,
    pub screenshot_dir: Option<PathBuf>,
    pub theme_override: Option<i32>,
}

pub struct WindowController {
    app: adw::Application,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    sidebar_list: gtk4::ListBox,
    bottom_sidebar_list: gtk4::ListBox,
    row_dashboard: gtk4::ListBoxRow,
    row_fans: gtk4::ListBoxRow,
    row_lighting: gtk4::ListBoxRow,
    row_system: gtk4::ListBoxRow,
    row_settings: gtk4::ListBoxRow,
    theme_btn: gtk4::Button,
    content_page: adw::NavigationPage,
    content_title: adw::WindowTitle,
    stack: gtk4::Stack,
    status_page: adw::StatusPage,
    notice_box: gtk4::Box,
    dashboard: DashboardPage,
    fans: FansPage,
    lighting: LightingPage,
    system: SystemPage,
    settings: SettingsPage,

    session: RefCell<Session>,
    user_store: SettingsStore<UserSettings>,
    user: RefCell<UserSettings>,
    notices: RefCell<Notices>,
    active_page: RefCell<String>,
    lang_restart_needed: Cell<bool>,
    dust_refusal: RefCell<Option<String>>,
    battery_health: RefCell<Option<BatteryHealth>>,
    boot_logo: RefCell<BootLogoState>,
    boot_logo_busy: Cell<bool>,
    gpu_restart_pending: Cell<bool>,
    gpu_overclock_unlocked: Cell<bool>,
    bios_settings: RefCell<Vec<BiosSetting>>,
    bios_expanded: Cell<bool>,
    bios_busy: Cell<bool>,
    bios_restart_pending: Cell<bool>,
    bios_password: RefCell<String>,
    active_light_id: RefCell<Option<String>>,
    light_draft: RefCell<Option<LightingSettings>>,
    selected_keys: RefCell<BTreeSet<String>>,
    light_push_gen: Cell<u64>,
    syncing_nav: Cell<bool>,
    smoke_test: bool,
    smoke_done: Cell<bool>,
    theme_override: Cell<Option<i32>>,
    screenshot_dir: Option<PathBuf>,
    screenshot_started: Cell<bool>,
    self_weak: RefCell<Weak<WindowController>>,
}

impl WindowController {
    pub fn build(
        app: &adw::Application,
        user_store: SettingsStore<UserSettings>,
        initial_user: UserSettings,
        opts: &LaunchOptions,
    ) -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded::<SessionEvent>();
        let session = Session::new(opts.socket_override.clone(), tx);

        // Action dispatcher uses Weak<WindowController> so zero reference cycles form.
        let controller_slot: Rc<RefCell<Weak<WindowController>>> = Rc::new(RefCell::new(Weak::new()));
        let on_action: ActionFn = {
            let slot = Rc::clone(&controller_slot);
            Rc::new(move |action| {
                if let Some(ctrl) = slot.borrow().upgrade() {
                    ctrl.handle_action(action);
                }
            })
        };

        // Sidebar: primary navigation on top, Settings pinned at bottom
        let sidebar_list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::Single)
            .build();
        sidebar_list.add_css_class("navigation-sidebar");

        let row_dashboard = sidebar_row(PAGE_DASHBOARD, "view-grid-symbolic", l10n::get("Nav_Dashboard/Content"));
        let row_fans = sidebar_row(PAGE_FANS, "weather-windy-symbolic", l10n::get("Nav_Fans/Content"));
        let row_lighting = sidebar_row(PAGE_LIGHTING, "preferences-color-symbolic", l10n::get("Nav_Lighting/Content"));
        let row_system = sidebar_row(PAGE_SYSTEM, "computer-symbolic", l10n::get("Nav_System/Content"));

        sidebar_list.append(&row_dashboard);
        sidebar_list.append(&row_fans);
        sidebar_list.append(&row_lighting);
        sidebar_list.append(&row_system);
        sidebar_list.select_row(Some(&row_dashboard));

        let sidebar_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .child(&sidebar_list)
            .build();

        let sidebar_divider = gtk4::Separator::new(gtk4::Orientation::Horizontal);

        let bottom_sidebar_list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::Single)
            .build();
        bottom_sidebar_list.add_css_class("navigation-sidebar");
        let row_settings = sidebar_row(PAGE_SETTINGS, "preferences-system-symbolic", l10n::get("Settings_Title/Text"));
        bottom_sidebar_list.append(&row_settings);

        let sidebar_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .vexpand(true)
            .build();
        sidebar_content.append(&sidebar_scroll);
        sidebar_content.append(&sidebar_divider);
        sidebar_content.append(&bottom_sidebar_list);

        // Sidebar HeaderBar: stock centered title + subtle flat Light/Dark toggle
        let theme_btn = gtk4::Button::builder()
            .icon_name("weather-clear-night-symbolic")
            .valign(gtk4::Align::Center)
            .tooltip_text("Switch to dark theme")
            .build();
        theme_btn.add_css_class("flat");

        let sidebar_header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new("OpenSense", ""))
            .build();
        sidebar_header.pack_end(&theme_btn);

        let sidebar_toolbar = adw::ToolbarView::new();
        sidebar_toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        sidebar_toolbar.add_top_bar(&sidebar_header);
        sidebar_toolbar.set_content(Some(&sidebar_content));

        let sidebar_page = adw::NavigationPage::builder()
            .title("OpenSense")
            .child(&sidebar_toolbar)
            .build();

        // Pages & Stack
        let status_page = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title(l10n::get("Startup_Connecting/Text"))
            .description(session.socket_path().display().to_string())
            .build();
        let dashboard = DashboardPage::new(Rc::clone(&on_action));
        let fans = FansPage::new(Rc::clone(&on_action));
        let lighting = LightingPage::new(Rc::clone(&on_action));
        let system = SystemPage::new(Rc::clone(&on_action));
        let settings = SettingsPage::new(Rc::clone(&on_action));

        let stack = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::Crossfade)
            .transition_duration(160)
            .vexpand(true)
            .hexpand(true)
            .build();
        stack.add_named(&status_page, Some(PAGE_STATUS));
        stack.add_named(dashboard.widget(), Some(PAGE_DASHBOARD));
        stack.add_named(fans.widget(), Some(PAGE_FANS));
        stack.add_named(lighting.widget(), Some(PAGE_LIGHTING));
        stack.add_named(system.widget(), Some(PAGE_SYSTEM));
        stack.add_named(settings.widget(), Some(PAGE_SETTINGS));
        stack.set_visible_child_name(PAGE_STATUS);

        let notice_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .build();

        let content_inner = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .build();
        content_inner.append(&notice_box);
        content_inner.append(&stack);

        let content_title = adw::WindowTitle::new(l10n::get("Nav_Dashboard/Content"), "");

        let content_header = adw::HeaderBar::builder()
            .title_widget(&content_title)
            .build();

        let content_toolbar = adw::ToolbarView::new();
        content_toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
        content_toolbar.add_top_bar(&content_header);
        content_toolbar.set_content(Some(&content_inner));

        let content_page = adw::NavigationPage::builder()
            .title(l10n::get("Nav_Dashboard/Content"))
            .child(&content_toolbar)
            .build();

        let split = adw::NavigationSplitView::builder()
            .min_sidebar_width(224.0)
            .max_sidebar_width(248.0)
            .sidebar_width_fraction(0.22)
            .sidebar(&sidebar_page)
            .content(&content_page)
            .build();

        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&split));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("OpenSense")
            .default_width(1160)
            .default_height(760)
            .width_request(460)
            .height_request(480)
            .content(&toast_overlay)
            .build();

        let gpu_oc_initial = session.settings().profile.gpu_clocks.enabled;

        let ctrl = Rc::new(Self {
            app: app.clone(),
            window,
            toast_overlay,
            sidebar_list,
            bottom_sidebar_list,
            row_dashboard,
            row_fans,
            row_lighting,
            row_system,
            row_settings,
            theme_btn,
            content_page,
            content_title,
            stack,
            status_page,
            notice_box,
            dashboard,
            fans,
            lighting,
            system,
            settings,
            session: RefCell::new(session),
            user_store,
            user: RefCell::new(initial_user),
            notices: RefCell::new(Notices::default()),
            active_page: RefCell::new(PAGE_DASHBOARD.to_owned()),
            lang_restart_needed: Cell::new(false),
            dust_refusal: RefCell::new(None),
            battery_health: RefCell::new(None),
            boot_logo: RefCell::new(BootLogoState::default()),
            boot_logo_busy: Cell::new(false),
            gpu_restart_pending: Cell::new(false),
            gpu_overclock_unlocked: Cell::new(gpu_oc_initial),
            bios_settings: RefCell::new(Vec::new()),
            bios_expanded: Cell::new(false),
            bios_busy: Cell::new(false),
            bios_restart_pending: Cell::new(false),
            bios_password: RefCell::new(String::new()),
            active_light_id: RefCell::new(None),
            light_draft: RefCell::new(None),
            selected_keys: RefCell::new(BTreeSet::new()),
            light_push_gen: Cell::new(0),
            syncing_nav: Cell::new(false),
            smoke_test: opts.smoke_test,
            smoke_done: Cell::new(false),
            theme_override: Cell::new(opts.theme_override),
            screenshot_dir: opts.screenshot_dir.clone(),
            screenshot_started: Cell::new(false),
            self_weak: RefCell::new(Weak::new()),
        });

        *controller_slot.borrow_mut() = Rc::downgrade(&ctrl);
        *ctrl.self_weak.borrow_mut() = Rc::downgrade(&ctrl);

        // Sidebar selection handlers (keep top and pinned bottom ListBoxes mutually exclusive)
        {
            let weak = Rc::downgrade(&ctrl);
            ctrl.sidebar_list.connect_row_selected(move |_, row| {
                if let (Some(c), Some(r)) = (weak.upgrade(), row)
                    && !c.syncing_nav.get()
                {
                    let name = r.widget_name().to_string();
                    c.navigate_to(&name);
                }
            });
        }
        {
            let weak = Rc::downgrade(&ctrl);
            ctrl.bottom_sidebar_list.connect_row_selected(move |_, row| {
                if let (Some(c), Some(r)) = (weak.upgrade(), row)
                    && !c.syncing_nav.get()
                {
                    let name = r.widget_name().to_string();
                    c.navigate_to(&name);
                }
            });
        }

        // Sidebar Light / Dark quick toggle
        {
            let weak = Rc::downgrade(&ctrl);
            ctrl.theme_btn.connect_clicked(move |_| {
                if let Some(c) = weak.upgrade() {
                    let next = if adw::StyleManager::default().is_dark() { 1 } else { 2 };
                    c.theme_override.set(None);
                    c.update_user(|u| u.ui.theme = next);
                    c.apply_theme();
                    c.rebuild_settings();
                }
            });
        }

        // Keep OpenSense CSS classes & palette synced when system dark preference changes
        {
            let weak = Rc::downgrade(&ctrl);
            adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.sync_theme_visuals();
                }
            });
        }

        // Close-to-background handling (Ctrl+Q always quits)
        {
            let weak = Rc::downgrade(&ctrl);
            ctrl.window.connect_close_request(move |win| {
                if let Some(c) = weak.upgrade()
                    && !c.smoke_test
                    && c.screenshot_dir.is_none()
                    && c.user.borrow().ui.close_to_tray
                {
                    win.set_visible(false);
                    return glib::Propagation::Stop;
                }
                if let Some(c) = weak.upgrade() {
                    c.session.borrow_mut().shutdown();
                }
                glib::Propagation::Proceed
            });
        }

        // Keyboard shortcut Ctrl+Q to quit cleanly
        let quit_action = gio::SimpleAction::new("quit", None);
        {
            let weak = Rc::downgrade(&ctrl);
            quit_action.connect_activate(move |_, _| {
                if let Some(c) = weak.upgrade() {
                    c.session.borrow_mut().shutdown();
                    c.app.quit();
                }
            });
        }
        app.add_action(&quit_action);
        app.set_accels_for_action("app.quit", &["<Primary>q"]);

        // Apply initial theme and build settings page (available even while disconnected)
        ctrl.apply_theme();
        ctrl.update_sidebar_visibility();
        ctrl.rebuild_settings();
        ctrl.refresh_status_page();
        ctrl.navigate_to(PAGE_DASHBOARD);

        // Pump SessionEvent messages from background threads on GTK main loop
        {
            let weak = Rc::downgrade(&ctrl);
            glib::spawn_future_local(async move {
                while let Ok(ev) = rx.recv().await {
                    if let Some(c) = weak.upgrade() {
                        c.on_session_event(ev);
                    } else {
                        break;
                    }
                }
            });
        }

        // Start daemon connection loop
        ctrl.session.borrow().start();

        if !opts.minimized {
            ctrl.window.present();
        }

        if opts.smoke_test {
            let weak = Rc::downgrade(&ctrl);
            glib::timeout_add_local_once(Duration::from_millis(1100), move || {
                if let Some(c) = weak.upgrade() {
                    c.run_smoke_test();
                }
            });
        }

        if opts.screenshot_dir.is_some() {
            let weak = Rc::downgrade(&ctrl);
            glib::timeout_add_local_once(Duration::from_secs(20), move || {
                if let Some(c) = weak.upgrade()
                    && !c.screenshot_started.get()
                {
                    eprintln!(
                        "OPENSENSE_GTK_SCREENSHOTS error=timed out waiting for EngineState::Ready"
                    );
                    c.session.borrow_mut().shutdown();
                    std::process::exit(1);
                }
            });
        }

        ctrl
    }

    pub fn present(&self) {
        self.window.present();
    }

    fn apply_theme(&self) {
        let scheme = match self
            .theme_override
            .get()
            .unwrap_or_else(|| self.user.borrow().ui.theme)
        {
            1 => adw::ColorScheme::ForceLight,
            2 => adw::ColorScheme::ForceDark,
            _ => adw::ColorScheme::Default,
        };
        adw::StyleManager::default().set_color_scheme(scheme);
        self.sync_theme_visuals();
    }

    fn sync_theme_visuals(&self) {
        let is_dark = adw::StyleManager::default().is_dark();
        if is_dark {
            self.theme_btn.set_icon_name("display-brightness-symbolic");
            self.theme_btn.set_tooltip_text(Some("Switch to light theme"));
        } else {
            self.theme_btn.set_icon_name("weather-clear-night-symbolic");
            self.theme_btn.set_tooltip_text(Some("Switch to dark theme"));
        }
    }

    fn update_header_status(&self) {
        let session = self.session.borrow();
        if session.state != SessionState::Ready {
            self.content_title.set_subtitle("");
            return;
        }
        self.content_title
            .set_subtitle(session.device_name().unwrap_or(""));
    }

    fn cooling_available(&self) -> bool {
        let session = self.session.borrow();
        let caps = session.capabilities();
        !caps.controllable_fans().is_empty() || caps.cool_boost || caps.fan_table || caps.dust_defender
    }

    fn lighting_available(&self) -> bool {
        !self.session.borrow().capabilities().lights.is_empty()
    }

    fn update_sidebar_visibility(&self) {
        let ready = self.session.borrow().state == SessionState::Ready;
        let show_fans = ready && self.cooling_available();
        let show_lighting = ready && self.lighting_available();

        self.row_dashboard.set_visible(true);
        self.row_fans.set_visible(show_fans);
        self.row_lighting.set_visible(show_lighting);
        self.row_system.set_visible(ready);
        self.row_settings.set_visible(true);

        let cur = self.active_page.borrow().clone();
        if (cur == PAGE_FANS && !show_fans) || (cur == PAGE_LIGHTING && !show_lighting) {
            self.navigate_to(PAGE_DASHBOARD);
        }
    }

    fn navigate_to(&self, page: &str) {
        *self.active_page.borrow_mut() = page.to_owned();
        let title = match page {
            PAGE_FANS => l10n::get("Nav_Fans/Content"),
            PAGE_LIGHTING => l10n::get("Nav_Lighting/Content"),
            PAGE_SYSTEM => l10n::get("Nav_System/Content"),
            PAGE_SETTINGS => l10n::get("Settings_Title/Text"),
            _ => l10n::get("Nav_Dashboard/Content"),
        };
        self.content_page.set_title(title);
        self.content_title.set_title(title);

        self.syncing_nav.set(true);
        if page == PAGE_SETTINGS {
            self.sidebar_list.unselect_all();
            self.bottom_sidebar_list.select_row(Some(&self.row_settings));
        } else {
            self.bottom_sidebar_list.unselect_all();
            let row = match page {
                PAGE_FANS => &self.row_fans,
                PAGE_LIGHTING => &self.row_lighting,
                PAGE_SYSTEM => &self.row_system,
                _ => &self.row_dashboard,
            };
            self.sidebar_list.select_row(Some(row));
        }
        self.syncing_nav.set(false);

        if page == PAGE_SETTINGS {
            self.stack.set_visible_child_name(PAGE_SETTINGS);
        } else if self.session.borrow().state == SessionState::Ready {
            self.stack.set_visible_child_name(page);
        } else {
            self.stack.set_visible_child_name(PAGE_STATUS);
        }
    }

    fn refresh_status_page(&self) {
        let session = self.session.borrow();
        match session.state {
            SessionState::Connecting => {
                self.status_page.set_icon_name(Some("network-transmit-receive-symbolic"));
                self.status_page.set_title(l10n::get("Startup_Connecting/Text"));
                self.status_page
                    .set_description(Some(&session.socket_path().display().to_string()));
            }
            SessionState::ServiceUnavailable => {
                self.status_page.set_icon_name(Some("network-offline-symbolic"));
                self.status_page.set_title(l10n::get("Problem_ServiceUnavailable_Title"));
                self.status_page.set_description(Some(&format!(
                    "Waiting for opensensed at {} (retrying every 2s)…",
                    session.socket_path().display()
                )));
            }
            SessionState::Unsupported => {
                self.status_page.set_icon_name(Some("dialog-warning-symbolic"));
                self.status_page.set_title(l10n::get("Problem_Unsupported_Title"));
                self.status_page
                    .set_description(Some(l10n::get("Problem_Unsupported_Message")));
            }
            SessionState::Failed => {
                self.status_page.set_icon_name(Some("dialog-error-symbolic"));
                self.status_page.set_title(l10n::get("Problem_Failed_Title"));
                self.status_page.set_description(Some(
                    session
                        .error
                        .as_deref()
                        .unwrap_or_else(|| l10n::get("Problem_Failed_Message")),
                ));
            }
            SessionState::Ready => {}
        }

        let cur = self.active_page.borrow().clone();
        if cur != PAGE_SETTINGS {
            if session.state == SessionState::Ready {
                self.stack.set_visible_child_name(&cur);
            } else {
                self.stack.set_visible_child_name(PAGE_STATUS);
            }
        }
        drop(session);
        self.update_header_status();
    }

    fn on_session_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::BatteryHealth(health) => {
                *self.battery_health.borrow_mut() = health;
                self.rebuild_system();
            }
            SessionEvent::GpuModeResult { mode, ok } => {
                if ok {
                    self.session.borrow_mut().gpu_mode_switched(mode);
                    self.gpu_restart_pending.set(true);
                } else {
                    self.push_notice(
                        l10n::get("Notice_GpuMode_Title"),
                        l10n::get("Notice_GpuModeRejected"),
                        Severity::Warning,
                        false,
                    );
                }
                self.rebuild_system();
            }
            SessionEvent::DustDefenderResult(result) => {
                *self.dust_refusal.borrow_mut() = match result {
                    DustDefenderStart::Busy => Some(l10n::get("DustDefender_Busy").to_owned()),
                    DustDefenderStart::Failed => Some(l10n::get("DustDefender_Failed").to_owned()),
                    _ => None,
                };
                self.rebuild_fans();
            }
            SessionEvent::CalibrationResult(result) => {
                if result != CalibrationResult::Started {
                    let msg = match result {
                        CalibrationResult::NeedsAc => l10n::get("Calibration_NeedsAc"),
                        CalibrationResult::AlreadyRunning => l10n::get("Calibration_AlreadyRunning"),
                        _ => l10n::get("Calibration_Rejected"),
                    };
                    self.push_notice(l10n::get("Notice_Battery_Title"), msg, Severity::Warning, false);
                }
            }
            SessionEvent::BootAnimationResult { enabled, ok } => {
                if ok {
                    self.session.borrow_mut().boot_animation_switched(enabled);
                } else {
                    self.push_notice(
                        l10n::get("Notice_Startup_Title"),
                        l10n::get("Notice_BootAnimationRejected"),
                        Severity::Warning,
                        false,
                    );
                }
                self.rebuild_system();
                self.rebuild_lighting();
            }
            SessionEvent::BootLogoState(state) => {
                *self.boot_logo.borrow_mut() = state;
                self.boot_logo_busy.set(false);
                self.rebuild_system();
            }
            SessionEvent::BootLogoUploadResult {
                bytes,
                turn_on_animation,
                result,
            } => {
                if result == BootLogoResult::Done {
                    if turn_on_animation {
                        self.session.borrow().set_boot_animation(true);
                    }
                    self.session.borrow().get_boot_logo();
                } else {
                    self.boot_logo_busy.set(false);
                    let screen = self.boot_logo.borrow().screen;
                    let (_, img) = rules::check(&bytes, screen);
                    let msg = boot_logo_error(result, img.as_ref(), screen);
                    self.push_notice(l10n::get("Notice_Startup_Title"), &msg, Severity::Warning, false);
                    self.rebuild_system();
                }
            }
            SessionEvent::BootLogoRestoreResult(ok) => {
                if !ok {
                    self.boot_logo_busy.set(false);
                    self.push_notice(
                        l10n::get("Notice_Startup_Title"),
                        l10n::get("BootLogo_RestoreFailed"),
                        Severity::Warning,
                        false,
                    );
                }
                self.session.borrow().get_boot_logo();
            }
            SessionEvent::BiosSettings(list) => {
                *self.bios_settings.borrow_mut() = list;
                self.bios_busy.set(false);
                self.rebuild_system();
            }
            SessionEvent::BiosChangeOutcome {
                action,
                password_used,
                result,
            } => {
                if result == BiosChangeResult::WrongPassword {
                    let weak = self.self_weak.borrow().clone();
                    dialogs::prompt_bios_password(&self.window, !password_used.is_empty(), move |pw| {
                        let Some(c) = weak.upgrade() else { return };
                        if let Some(new_pw) = pw {
                            *c.bios_password.borrow_mut() = new_pw.clone();
                            c.session.borrow().execute_bios_action(action, new_pw);
                        } else {
                            c.bios_password.borrow_mut().clear();
                            c.bios_busy.set(false);
                            c.rebuild_system();
                        }
                    });
                    return;
                }

                self.bios_busy.set(false);
                if bios::succeeded(result) {
                    self.bios_restart_pending.set(true);
                    match &action {
                        BiosAction::SetPassword { name, new_password } => {
                            if name.eq_ignore_ascii_case(bios::SUPERVISOR_PASSWORD) {
                                *self.bios_password.borrow_mut() = new_password.clone();
                            }
                            self.push_notice(
                                l10n::get("Notice_Bios_Title"),
                                l10n::get("Notice_BiosPasswordSet"),
                                Severity::Success,
                                false,
                            );
                        }
                        BiosAction::RemovePassword { name } => {
                            if name.eq_ignore_ascii_case(bios::SUPERVISOR_PASSWORD) {
                                self.bios_password.borrow_mut().clear();
                            }
                            self.push_notice(
                                l10n::get("Notice_Bios_Title"),
                                l10n::get("Notice_BiosPasswordRemoved"),
                                Severity::Success,
                                false,
                            );
                        }
                        _ => {
                            self.session.borrow().read_bios_settings();
                            self.bios_busy.set(true);
                        }
                    }
                } else {
                    let msg = names::bios_problem(result);
                    if !msg.is_empty() {
                        self.push_notice(l10n::get("Notice_Bios_Title"), &msg, Severity::Error, false);
                    }
                }
                self.rebuild_system();
            }
            SessionEvent::Diagnostics(text) => {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&text);
                }
                self.settings.set_copied(true);
                let weak = self.self_weak.borrow().clone();
                glib::timeout_add_local_once(Duration::from_secs(2), move || {
                    if let Some(c) = weak.upgrade() {
                        c.settings.set_copied(false);
                    }
                });
            }
            other => {
                let news = self.session.borrow_mut().handle(other);
                for item in news {
                    match item {
                        SessionNews::StateChanged => {
                            self.update_sidebar_visibility();
                            self.refresh_status_page();
                            if self.session.borrow().state == SessionState::Ready {
                                self.on_attached();
                            } else {
                                self.rebuild_settings();
                            }
                        }
                        SessionNews::Telemetry => {
                            self.on_telemetry();
                        }
                        SessionNews::Notice(notice) => {
                            let (title, msg) = names::notice(&notice);
                            if names::is_mode_toast(notice.kind) {
                                self.send_desktop_notification("opmode", &title, &msg, false);
                                self.toast_overlay.add_toast(adw::Toast::new(&msg));
                            } else {
                                self.push_notice(&title, &msg, Severity::Warning, notice.important);
                            }
                        }
                        SessionNews::Changed(SessionChange::Rebuilt | SessionChange::Reconnected) => {
                            self.on_attached();
                        }
                        SessionNews::Changed(SessionChange::SettingsChanged) => {
                            self.rebuild_all();
                        }
                        SessionNews::ConnectionChanged(connected) => {
                            let disc_msg = l10n::get("Notice_Disconnected");
                            if connected {
                                self.notices.borrow_mut().dismiss_message(disc_msg);
                                self.render_notices();
                            } else {
                                self.push_notice(
                                    l10n::get("Notice_Service_Title"),
                                    disc_msg,
                                    Severity::Warning,
                                    false,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn on_attached(&self) {
        {
            let session = self.session.borrow();
            self.gpu_overclock_unlocked
                .set(session.settings().profile.gpu_clocks.enabled);
            if self.active_light_id.borrow().is_none()
                && let Some(first) = session.capabilities().lights.first()
            {
                *self.active_light_id.borrow_mut() = Some(first.id.clone());
            }
            *self.light_draft.borrow_mut() = None;
            session.read_battery_health();
            if session.capabilities().custom_boot_logo {
                session.get_boot_logo();
            }
        }
        self.update_sidebar_visibility();
        self.refresh_status_page();
        self.rebuild_all();

        if let Some(dir) = self.screenshot_dir.clone()
            && !self.screenshot_started.replace(true)
        {
            self.start_screenshot_sequence(dir);
        }
    }

    fn rebuild_all(&self) {
        let fahr = self.user.borrow().ui.use_fahrenheit;
        {
            let session = self.session.borrow();
            self.dashboard.rebuild(&session, fahr);
        }
        self.rebuild_fans();
        self.rebuild_lighting();
        self.rebuild_system();
        self.rebuild_settings();
        self.update_header_status();
    }

    fn rebuild_fans(&self) {
        let fahr = self.user.borrow().ui.use_fahrenheit;
        let session = self.session.borrow();
        let refusal = self.dust_refusal.borrow();
        self.fans.rebuild(&session, fahr, refusal.as_deref());
    }

    fn rebuild_lighting(&self) {
        let session = self.session.borrow();
        let id = self.active_light_id.borrow();
        let draft = self.light_draft.borrow();
        let sel = self.selected_keys.borrow();
        self.lighting
            .rebuild(&session, id.as_deref(), draft.as_ref(), &sel);
    }

    fn rebuild_system(&self) {
        let session = self.session.borrow();
        let health = self.battery_health.borrow();
        let logo = self.boot_logo.borrow();
        let bios_list = self.bios_settings.borrow();
        self.system.rebuild(&SystemViewState {
            session: &session,
            battery_health: health.as_ref(),
            boot_logo: &logo,
            boot_logo_busy: self.boot_logo_busy.get(),
            gpu_restart_pending: self.gpu_restart_pending.get(),
            bios_settings: &bios_list,
            bios_expanded: self.bios_expanded.get(),
            bios_busy: self.bios_busy.get(),
            bios_restart_pending: self.bios_restart_pending.get(),
            gpu_overclock_unlocked: self.gpu_overclock_unlocked.get(),
        });
    }

    fn rebuild_settings(&self) {
        let session = self.session.borrow();
        let user = self.user.borrow();
        self.settings
            .rebuild(&session, &user, self.lang_restart_needed.get());
    }

    fn on_telemetry(&self) {
        let fahr = self.user.borrow().ui.use_fahrenheit;
        {
            let session = self.session.borrow();
            let refusal = self.dust_refusal.borrow();
            self.dashboard.update_telemetry(&session, fahr);
            self.fans.update_telemetry(&session, fahr, refusal.as_deref());
            self.system.update_telemetry(&session);
        }
        self.update_header_status();
    }

    fn push_notice(&self, title: &str, message: &str, severity: Severity, important: bool) {
        let added = self.notices.borrow_mut().show(title, message, severity);
        if added.is_some() {
            self.render_notices();
            self.send_desktop_notification(
                if important { "important" } else { "notice" },
                title,
                message,
                important,
            );
        }
    }

    fn send_desktop_notification(&self, tag: &str, title: &str, body: &str, high: bool) {
        let notif = gio::Notification::new(title);
        notif.set_body(Some(body));
        notif.set_priority(if high {
            gio::NotificationPriority::High
        } else {
            gio::NotificationPriority::Normal
        });
        self.app.send_notification(Some(tag), &notif);
    }

    fn render_notices(&self) {
        clear_box(&self.notice_box);
        let items = self.notices.borrow().items().to_vec();
        for n in items {
            let bar = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(10)
                .build();
            bar.add_css_class("notice-bar");
            bar.add_css_class(match n.severity {
                Severity::Warning => "notice-warning",
                Severity::Error => "notice-error",
                Severity::Success => "notice-success",
                Severity::Informational => "notice-info",
            });
            let text = gtk4::Label::builder()
                .label(format!("{}: {}", n.title, n.message))
                .xalign(0.0)
                .wrap(true)
                .hexpand(true)
                .build();
            let close = gtk4::Button::builder()
                .icon_name("window-close-symbolic")
                .valign(gtk4::Align::Center)
                .build();
            close.add_css_class("flat");
            let weak = self.self_weak.borrow().clone();
            let id = n.id;
            close.connect_clicked(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.notices.borrow_mut().dismiss(id);
                    c.render_notices();
                }
            });
            bar.append(&text);
            bar.append(&close);
            self.notice_box.append(&bar);
        }
    }

    fn update_user(&self, f: impl FnOnce(&mut UserSettings)) {
        {
            let mut u = self.user.borrow_mut();
            f(&mut u);
        }
        if let Err(err) = self.user_store.save(&self.user.borrow()) {
            log::error!("Failed to save user settings: {err}");
        }
    }

    fn current_light_info(&self) -> Option<(String, opensense_contract::lighting::LightingDeviceInfo)> {
        let session = self.session.borrow();
        let lights = &session.capabilities().lights;
        let id = self.active_light_id.borrow();
        let dev = id
            .as_deref()
            .and_then(|s| lights.iter().find(|d| d.id == s))
            .or_else(|| lights.first())?;
        Some((dev.id.clone(), dev.clone()))
    }

    fn mutate_current_light(&self, f: impl FnOnce(&mut LightingSettings, &opensense_contract::lighting::LightingDeviceInfo)) {
        let Some((id, info)) = self.current_light_info() else {
            return;
        };
        let mut draft = self
            .light_draft
            .borrow()
            .clone()
            .or_else(|| self.session.borrow().settings().lighting.get(&id).cloned())
            .or_else(|| self.session.borrow().initial_lighting().and_then(|m| m.get(&id).cloned()))
            .unwrap_or_else(|| LightingSettings::for_device(&info));
        f(&mut draft, &info);
        *self.light_draft.borrow_mut() = Some(draft.clone());

        // Debounce daemon lighting writes slightly (80ms) while keeping preview snappy.
        let generation = self.light_push_gen.get().wrapping_add(1);
        self.light_push_gen.set(generation);
        let weak = self.self_weak.borrow().clone();
        glib::timeout_add_local_once(Duration::from_millis(80), move || {
            let Some(c) = weak.upgrade() else { return };
            if c.light_push_gen.get() != generation {
                return;
            }
            if let Some(d) = c.light_draft.borrow().clone() {
                let config = c.session.borrow().settings().lighting.with(&id, d);
                c.session.borrow_mut().set_lighting(config);
            }
        });
        self.rebuild_lighting();
    }

    fn handle_action(&self, action: Action) {
        match action {
            // Dashboard & Fans
            Action::SetFanMode(mode) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.mode = mode;
                self.session.borrow_mut().set_profile(profile);
                self.rebuild_fans();
                self.dashboard
                    .update_telemetry(&self.session.borrow(), self.user.borrow().ui.use_fahrenheit);
            }
            Action::SetOperatingMode(mode) => {
                let mut session = self.session.borrow_mut();
                let mut profile = session.settings().profile.clone();
                if session.latest.as_ref().is_some_and(|t| !t.on_ac_power) {
                    profile.battery_operating_mode = Some(mode);
                } else {
                    profile.operating_mode = Some(mode);
                }
                session.set_profile(profile);
                drop(session);
                self.dashboard
                    .update_telemetry(&self.session.borrow(), self.user.borrow().ui.use_fahrenheit);
                self.update_header_status();
            }
            Action::SetAutoBoost(on) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.auto_boost = on;
                self.session.borrow_mut().set_profile(profile);
            }
            Action::SetCoolBoost(on) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.cool_boost = Some(on);
                self.session.borrow_mut().set_profile(profile);
            }
            Action::SetFanTable(table) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.fan_table = Some(table);
                self.session.borrow_mut().set_profile(profile);
            }
            Action::StartDustDefender => {
                *self.dust_refusal.borrow_mut() = None;
                self.session.borrow().start_dust_defender();
            }
            Action::SetFanUseCurve(fid, use_curve) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                let mut m = profile.manual_for(fid);
                m.use_curve = use_curve;
                profile.manual.insert(fid, m);
                self.session.borrow_mut().set_profile(profile);
                self.rebuild_fans();
            }
            Action::SetFanPercent(fid, pct) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                let mut m = profile.manual_for(fid);
                m.percent = pct;
                profile.manual.insert(fid, m);
                self.session.borrow_mut().set_profile(profile);
            }
            Action::SetFanCurve(fid, curve) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.curves.insert(
                    fid,
                    opensense_contract::control::CurveFanSetting::new(curve),
                );
                self.session.borrow_mut().set_profile(profile);
            }
            Action::ResetFanCurveDefault(fid) => {
                let limits = self
                    .session
                    .borrow()
                    .latest
                    .as_ref()
                    .map(|t| t.limits)
                    .unwrap_or_default();
                let chip = opensense_contract::hardware::FanChannel::get(fid).chip;
                let curve = anti_throttle::for_chip(chip, limits);
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.curves.insert(
                    fid,
                    opensense_contract::control::CurveFanSetting::new(curve),
                );
                self.session.borrow_mut().set_profile(profile);
                self.rebuild_fans();
            }
            Action::SetRestoreAutoOnExit(on) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.safety.restore_auto_on_exit = on;
                self.session.borrow_mut().set_profile(profile);
            }

            // Lighting
            Action::SelectLight(id) => {
                *self.active_light_id.borrow_mut() = Some(id);
                *self.light_draft.borrow_mut() = None;
                self.selected_keys.borrow_mut().clear();
                self.rebuild_lighting();
            }
            Action::SetLightMode(tab) => {
                self.mutate_current_light(|draft, info| match tab {
                    LightModeTab::Static => draft.effect = LightingEffect::Static,
                    LightModeTab::Effect => {
                        if let Some(first) = info.effects.iter().find(|e| e.effect != LightingEffect::PerKey) {
                            draft.effect = first.effect;
                        }
                    }
                    LightModeTab::PerKey => {
                        draft.effect = LightingEffect::PerKey;
                        if draft.key_colors.is_empty() {
                            let color = draft
                                .zones
                                .iter()
                                .find(|z| z.on)
                                .map_or_else(|| draft.effect_color.clone(), |z| z.color.clone());
                            for k in &info.keys {
                                draft.key_colors.insert(k.clone(), color.clone());
                            }
                        }
                    }
                });
            }
            Action::SetLightEffect(eff) => {
                self.mutate_current_light(|draft, _| draft.effect = eff);
            }
            Action::SetLightBrightness(b) => {
                self.mutate_current_light(|draft, _| draft.brightness = b);
            }
            Action::SetLightSpeed(s) => {
                self.mutate_current_light(|draft, _| draft.speed = s);
            }
            Action::SetLightDirection(dir) => {
                self.mutate_current_light(|draft, _| draft.direction = dir);
            }
            Action::SetLightRandomColor(on) => {
                self.mutate_current_light(|draft, _| draft.random_color = on);
            }
            Action::SetLightEffectColor(rgb) => {
                self.mutate_current_light(|draft, _| draft.effect_color = rgb.to_hex());
            }
            Action::SetLightZoneOn(idx, on) => {
                self.mutate_current_light(|draft, info| {
                    while draft.zones.len() < info.zones.max(1) as usize {
                        draft.zones.push(opensense_contract::lighting::ZoneSetting::new(
                            true,
                            LightingSettings::DEFAULT_COLOR,
                        ));
                    }
                    if let Some(z) = draft.zones.get_mut(idx) {
                        z.on = on;
                    }
                });
            }
            Action::SetLightZoneColor(idx, rgb) => {
                self.mutate_current_light(|draft, info| {
                    while draft.zones.len() < info.zones.max(1) as usize {
                        draft.zones.push(opensense_contract::lighting::ZoneSetting::new(
                            true,
                            LightingSettings::DEFAULT_COLOR,
                        ));
                    }
                    if let Some(z) = draft.zones.get_mut(idx) {
                        z.color = rgb.to_hex();
                    }
                });
            }
            Action::SetLightAllZonesColor(rgb) => {
                let hex = rgb.to_hex();
                self.mutate_current_light(|draft, info| {
                    while draft.zones.len() < info.zones.max(1) as usize {
                        draft.zones.push(opensense_contract::lighting::ZoneSetting::new(true, &hex));
                    }
                    for z in draft.zones.iter_mut().filter(|z| z.on || !info.zone_switches) {
                        z.color = hex.clone();
                    }
                });
            }
            Action::SelectKeyGroup(group) => {
                let Some((_, info)) = self.current_light_info() else {
                    return;
                };
                let wanted: Vec<String> = match group {
                    KeyGroup::Wasd => ["KeyW", "KeyA", "KeyS", "KeyD"].map(String::from).to_vec(),
                    KeyGroup::Arrows => ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"]
                        .map(String::from)
                        .to_vec(),
                    KeyGroup::Functions => (1..=12).map(|i| format!("F{i}")).collect(),
                    KeyGroup::Numbers => (0..10).map(|i| format!("Digit{i}")).collect(),
                    KeyGroup::All => info.keys.clone(),
                };
                let mut sel = self.selected_keys.borrow_mut();
                sel.clear();
                for k in wanted {
                    if info.keys.contains(&k) {
                        sel.insert(k);
                    }
                }
                drop(sel);
                self.rebuild_lighting();
            }
            Action::ClearKeySelection => {
                self.selected_keys.borrow_mut().clear();
                self.rebuild_lighting();
            }
            Action::KeyPicked(pick) => {
                let mut sel = self.selected_keys.borrow_mut();
                match pick {
                    KeyPick::Select(code, toggle) => {
                        if !toggle {
                            sel.clear();
                        }
                        if !toggle || !sel.remove(&code) {
                            sel.insert(code);
                        }
                    }
                    KeyPick::Add(code) => {
                        sel.insert(code);
                    }
                    KeyPick::Clear => {
                        sel.clear();
                    }
                }
                drop(sel);
                self.rebuild_lighting();
            }
            Action::PaintKeys(rgb) => {
                let selected: Vec<String> = self.selected_keys.borrow().iter().cloned().collect();
                let hex = rgb.to_hex();
                self.mutate_current_light(|draft, info| {
                    let targets = if selected.is_empty() {
                        info.keys.as_slice()
                    } else {
                        selected.as_slice()
                    };
                    for k in targets {
                        draft.key_colors.insert(k.clone(), hex.clone());
                    }
                    draft.effect_color = hex.clone();
                });
            }
            Action::TurnOffKeys => {
                let selected: Vec<String> = self.selected_keys.borrow().iter().cloned().collect();
                self.mutate_current_light(|draft, info| {
                    let targets = if selected.is_empty() {
                        info.keys.as_slice()
                    } else {
                        selected.as_slice()
                    };
                    for k in targets {
                        draft.key_colors.remove(k);
                    }
                });
            }
            Action::SetLightLayout(layout) => {
                self.mutate_current_light(|draft, _| draft.layout = Some(layout));
            }
            Action::ApplyLightingToAll => {
                let Some((id, info)) = self.current_light_info() else {
                    return;
                };
                let draft = self
                    .light_draft
                    .borrow()
                    .clone()
                    .or_else(|| self.session.borrow().settings().lighting.get(&id).cloned())
                    .unwrap_or_else(|| LightingSettings::for_device(&info));
                let mut config = self.session.borrow().settings().lighting.with(&id, draft.clone());
                for other in self.session.borrow().capabilities().lights.iter() {
                    if other.id != id {
                        config = config.with(&other.id, draft.adapt_to(other));
                    }
                }
                self.session.borrow_mut().set_lighting(config);
                self.toast_overlay
                    .add_toast(adw::Toast::new(l10n::get("Lighting_ApplyToAll/Content")));
            }
            Action::SetBacklightAutoOff(on) => {
                let mut kb = self.session.borrow().settings().keyboard.clone();
                kb.backlight_auto_off = Some(on);
                self.session.borrow_mut().set_keyboard(kb);
                self.rebuild_lighting();
                self.rebuild_system();
            }

            // System
            Action::SetWindowsKey(on) => {
                let mut kb = self.session.borrow().settings().keyboard.clone();
                kb.windows_key = Some(on);
                self.session.borrow_mut().set_keyboard(kb);
            }
            Action::SetFnLock(on) => {
                let mut kb = self.session.borrow().settings().keyboard.clone();
                kb.fn_lock = Some(on);
                self.session.borrow_mut().set_keyboard(kb);
            }
            Action::SetModeKey(action) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.mode_key = action;
                self.session.borrow_mut().set_profile(profile);
            }
            Action::SetLcdOverdrive(on) => {
                let mut kb = self.session.borrow().settings().keyboard.clone();
                kb.lcd_overdrive = Some(on);
                self.session.borrow_mut().set_keyboard(kb);
            }
            Action::RequestGpuMode(mode) => {
                let weak = self.self_weak.borrow().clone();
                dialogs::confirm_gpu_mode(&self.window, mode, move |ok| {
                    let Some(c) = weak.upgrade() else { return };
                    if ok {
                        c.session.borrow().set_gpu_mode(mode);
                    } else {
                        c.rebuild_system();
                    }
                });
            }
            Action::SetChargeLimit(on) => {
                let mut power = self.session.borrow().settings().power;
                power.charge_limit = Some(on);
                self.session.borrow_mut().set_power(power);
            }
            Action::RequestStartCalibration => {
                let weak = self.self_weak.borrow().clone();
                dialogs::confirm_calibration(&self.window, move |ok| {
                    if ok && let Some(c) = weak.upgrade() {
                        c.session.borrow().start_battery_calibration();
                    }
                });
            }
            Action::StopCalibration => {
                self.session.borrow().stop_battery_calibration();
            }
            Action::SetUsbCharging { on, floor } => {
                let mut power = self.session.borrow().settings().power;
                let cur = power.usb_charging.unwrap_or(UsbChargingSettings::new(
                    false,
                    DEFAULT_USB_CHARGING_FLOOR,
                ));
                power.usb_charging = Some(UsbChargingSettings::new(
                    on.unwrap_or(cur.on),
                    floor.unwrap_or(cur.floor),
                ));
                self.session.borrow_mut().set_power(power);
                if on.is_some() {
                    self.rebuild_system();
                }
            }
            Action::RequestOverclocking(on) => {
                if !on {
                    let mut profile = self.session.borrow().settings().profile.clone();
                    profile.gpu_clocks.enabled = false;
                    self.gpu_overclock_unlocked.set(false);
                    self.session.borrow_mut().set_profile(profile);
                    self.rebuild_system();
                } else {
                    let weak = self.self_weak.borrow().clone();
                    dialogs::confirm_overclock(&self.window, move |ok| {
                        let Some(c) = weak.upgrade() else { return };
                        if ok {
                            c.gpu_overclock_unlocked.set(true);
                            let mut profile = c.session.borrow().settings().profile.clone();
                            profile.gpu_clocks.enabled = true;
                            profile.gpu_clocks.turned_off_after_crash = false;
                            c.session.borrow_mut().set_profile(profile);
                        }
                        c.rebuild_system();
                    });
                }
            }
            Action::SetFollowFirmwareClocks(on) => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.gpu_clocks.follow_firmware = on;
                if on {
                    profile.gpu_clocks.turned_off_after_crash = false;
                }
                self.session.borrow_mut().set_profile(profile);
                self.rebuild_system();
            }
            Action::SetGpuOffset { mode, memory, value } => {
                let mut profile = self.session.borrow().settings().profile.clone();
                if let Some(m) = mode {
                    let mut off = profile.gpu_clocks.modes.get(&m).copied().unwrap_or_default();
                    if memory {
                        off.memory_mhz = value;
                    } else {
                        off.core_mhz = value;
                    }
                    if off.is_none() {
                        profile.gpu_clocks.modes.remove(&m);
                    } else {
                        profile.gpu_clocks.modes.insert(m, off);
                    }
                } else if memory {
                    profile.gpu_clocks.fixed.memory_mhz = value;
                } else {
                    profile.gpu_clocks.fixed.core_mhz = value;
                }
                self.session.borrow_mut().set_profile(profile);
            }
            Action::ResetGpuClocks => {
                let mut profile = self.session.borrow().settings().profile.clone();
                profile.gpu_clocks.fixed = opensense_contract::hardware::ClockOffsets::NONE;
                profile.gpu_clocks.modes.clear();
                self.session.borrow_mut().set_profile(profile);
                self.rebuild_system();
            }
            Action::SetBootAnimation(on) => {
                self.session.borrow().set_boot_animation(on);
            }
            Action::ChooseBootLogo => {
                self.open_boot_logo_dialog();
            }
            Action::RestoreBootLogo => {
                self.boot_logo_busy.set(true);
                self.session.borrow().restore_boot_logo();
                self.rebuild_system();
            }
            Action::BiosExpanded(expanded) => {
                self.bios_expanded.set(expanded);
                if expanded && !self.bios_busy.get() {
                    self.bios_busy.set(true);
                    self.session.borrow().read_bios_settings();
                    self.rebuild_system();
                }
            }
            Action::SetBiosSetting { name, value, dangerous } => {
                if dangerous {
                    let weak = self.self_weak.borrow().clone();
                    let name_sent = name.clone();
                    let value_sent = value.clone();
                    dialogs::confirm_dangerous_bios_setting(&self.window, &name, &value, move |ok| {
                        let Some(c) = weak.upgrade() else { return };
                        if ok {
                            let pw = c.bios_password.borrow().clone();
                            c.bios_busy.set(true);
                            c.session.borrow().execute_bios_action(
                                BiosAction::SetChoice {
                                    name: name_sent,
                                    value: value_sent,
                                },
                                pw,
                            );
                        }
                        c.rebuild_system();
                    });
                } else {
                    let pw = self.bios_password.borrow().clone();
                    self.bios_busy.set(true);
                    self.session
                        .borrow()
                        .execute_bios_action(BiosAction::SetChoice { name, value }, pw);
                    self.rebuild_system();
                }
            }
            Action::RequestSetBiosPassword(name) => {
                let max_len = self
                    .session
                    .borrow()
                    .capabilities()
                    .bios_password_max_length
                    .max(0) as usize;
                let prompt_name = name.clone();
                let weak = self.self_weak.borrow().clone();
                dialogs::prompt_new_bios_password(&self.window, &prompt_name, max_len, move |pw_opt| {
                    let Some(new_password) = pw_opt else { return };
                    let Some(c) = weak.upgrade() else { return };
                    let weak2 = Rc::downgrade(&c);
                    let n2 = name.clone();
                    dialogs::confirm_bios_password_save(&c.window, &name, move |ok| {
                        if ok && let Some(c2) = weak2.upgrade() {
                            let pw = c2.bios_password.borrow().clone();
                            c2.bios_busy.set(true);
                            c2.session.borrow().execute_bios_action(
                                BiosAction::SetPassword {
                                    name: n2,
                                    new_password,
                                },
                                pw,
                            );
                            c2.rebuild_system();
                        }
                    });
                });
            }
            Action::RemoveBiosPassword(name) => {
                let pw = self.bios_password.borrow().clone();
                self.bios_busy.set(true);
                self.session
                    .borrow()
                    .execute_bios_action(BiosAction::RemovePassword { name }, pw);
                self.rebuild_system();
            }
            Action::RequestLoadBiosDefaults(user) => {
                let weak = self.self_weak.borrow().clone();
                dialogs::confirm_bios_defaults(&self.window, user, move |ok| {
                    if ok && let Some(c) = weak.upgrade() {
                        let pw = c.bios_password.borrow().clone();
                        c.bios_busy.set(true);
                        c.session
                            .borrow()
                            .execute_bios_action(BiosAction::LoadDefaults { user }, pw);
                        c.rebuild_system();
                    }
                });
            }

            // Settings
            Action::SetAutostart(on) => {
                if let Err(err) = autostart::set_enabled(on) {
                    self.push_notice(
                        l10n::get("Notice_Autostart_Title"),
                        &l10n::format("Notice_AutostartFailed", &[&err]),
                        Severity::Error,
                        false,
                    );
                }
                self.rebuild_settings();
            }
            Action::SetCloseToBackground(on) => {
                self.update_user(|u| u.ui.close_to_tray = on);
            }
            Action::SetTheme(theme) => {
                self.update_user(|u| u.ui.theme = theme.clamp(0, 2));
                self.apply_theme();
            }
            Action::SetFahrenheit(on) => {
                self.update_user(|u| u.ui.use_fahrenheit = on);
                self.rebuild_all();
            }
            Action::SetLanguage(choice) => {
                let resolved = l10n::resolve(choice.as_deref());
                self.lang_restart_needed.set(resolved != l10n::current());
                self.update_user(|u| u.ui.language = choice);
                self.rebuild_settings();
            }
            Action::SetOperatingModesOverride(on) => {
                let mut overrides = self.session.borrow().settings().overrides;
                let detected = self.session.borrow().detected().has_operating_modes();
                overrides.operating_modes = (on != detected).then_some(on);
                self.session.borrow_mut().set_overrides(overrides);
            }
            Action::SetMagKeyOverride(on) => {
                let mut overrides = self.session.borrow().settings().overrides;
                let detected = self
                    .session
                    .borrow()
                    .detected()
                    .lights
                    .iter()
                    .any(|l| l.location == LightingLocation::MagKey);
                overrides.mag_key = (on != detected).then_some(on);
                self.session.borrow_mut().set_overrides(overrides);
            }
            Action::SetBiosEnabled(on) => {
                let access = BiosAccess {
                    enabled: on,
                    dangerous: on && self.session.borrow().settings().bios.dangerous,
                };
                self.session.borrow_mut().set_bios_access(access);
                if !on {
                    self.bios_expanded.set(false);
                    self.bios_settings.borrow_mut().clear();
                    self.bios_password.borrow_mut().clear();
                }
                self.rebuild_system();
                self.rebuild_settings();
            }
            Action::RequestDangerousBios(on) => {
                if !on {
                    let access = BiosAccess {
                        enabled: self.session.borrow().settings().bios.enabled,
                        dangerous: false,
                    };
                    self.session.borrow_mut().set_bios_access(access);
                    self.rebuild_system();
                    self.rebuild_settings();
                } else {
                    let weak = self.self_weak.borrow().clone();
                    dialogs::confirm_dangerous_bios_first(&self.window, move |ok1| {
                        let Some(c) = weak.upgrade() else { return };
                        if !ok1 {
                            c.rebuild_settings();
                            return;
                        }
                        let weak2 = Rc::downgrade(&c);
                        dialogs::confirm_dangerous_bios_second(&c.window, move |ok2| {
                            let Some(c2) = weak2.upgrade() else { return };
                            if ok2 {
                                let access = BiosAccess {
                                    enabled: true,
                                    dangerous: true,
                                };
                                c2.session.borrow_mut().set_bios_access(access);
                            }
                            c2.rebuild_system();
                            c2.rebuild_settings();
                        });
                    });
                }
            }
            Action::CopyDiagnostics => {
                self.session.borrow().get_diagnostics();
            }
            Action::OpenLogs => {
                let dir = autostart::app_log_dir();
                let _ = std::fs::create_dir_all(&dir);
                let file = gio::File::for_path(&dir);
                gtk4::FileLauncher::new(Some(&file)).launch(
                    Some(&self.window),
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            }
        }
    }

    fn open_boot_logo_dialog(&self) {
        let filter = gtk4::FileFilter::new();
        filter.set_name(Some("GIF / JPEG"));
        filter.add_mime_type("image/gif");
        filter.add_mime_type("image/jpeg");
        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        let dialog = gtk4::FileDialog::builder()
            .title(l10n::get("System_BootLogoChoose/Content"))
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let weak = self.self_weak.borrow().clone();
        dialog.open(Some(&self.window), None::<&gio::Cancellable>, move |res| {
            let Ok(file) = res else { return };
            let Some(path) = file.path() else { return };
            let Some(c) = weak.upgrade() else { return };
            c.validate_and_confirm_logo(path);
        });
    }

    fn validate_and_confirm_logo(&self, path: PathBuf) {
        let screen = self.boot_logo.borrow().screen;
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.len() > rules::MAX_BYTES as u64
        {
            self.push_notice(
                l10n::get("Notice_Startup_Title"),
                l10n::get("BootLogo_FileTooLarge"),
                Severity::Warning,
                false,
            );
            return;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                self.push_notice(
                    l10n::get("Notice_Startup_Title"),
                    &l10n::format("BootLogo_ReadFailed", &[&err]),
                    Severity::Warning,
                    false,
                );
                return;
            }
        };
        let (problem, img) = rules::check(&bytes, screen);
        if problem != BootLogoProblem::None {
            let res = match problem {
                BootLogoProblem::FileTooLarge => BootLogoResult::FileTooLarge,
                BootLogoProblem::TooManyPixels => BootLogoResult::TooManyPixels,
                BootLogoProblem::ColorDepth => BootLogoResult::ColorDepth,
                BootLogoProblem::NotBaseline => BootLogoResult::NotBaseline,
                _ => BootLogoResult::NotGifOrJpeg,
            };
            self.push_notice(
                l10n::get("Notice_Startup_Title"),
                &boot_logo_error(res, img.as_ref(), screen),
                Severity::Warning,
                false,
            );
            return;
        }

        let arc_bytes: Arc<[u8]> = Arc::from(bytes);
        let turn_on_anim = {
            let session = self.session.borrow();
            session.capabilities().boot_animation
                && !session.firmware().and_then(|f| f.boot_animation).unwrap_or(false)
        };
        let weak = self.self_weak.borrow().clone();
        dialogs::confirm_boot_logo(&self.window, Arc::clone(&arc_bytes), turn_on_anim, move |ok| {
            if ok && let Some(c) = weak.upgrade() {
                c.boot_logo_busy.set(true);
                c.session.borrow().set_boot_logo(arc_bytes, turn_on_anim);
                c.rebuild_system();
            }
        });
    }

    fn run_smoke_test(&self) {
        if self.smoke_done.replace(true) {
            return;
        }
        let pages = [PAGE_DASHBOARD, PAGE_FANS, PAGE_LIGHTING, PAGE_SYSTEM, PAGE_SETTINGS];
        let mut rendered = Vec::new();
        for p in pages {
            let visible = match p {
                PAGE_FANS => self.row_fans.is_visible(),
                PAGE_LIGHTING => self.row_lighting.is_visible(),
                PAGE_SYSTEM => self.row_system.is_visible(),
                _ => true,
            };
            if visible {
                self.navigate_to(p);
                rendered.push(p);
            }
        }
        let session = self.session.borrow();
        println!(
            "OPENSENSE_GTK_SMOKE state={:?} connected={} socket={} device={} pages={} lang={} theme={}",
            session.state,
            session.connected(),
            session.socket_path().display(),
            session.device_name().unwrap_or("none"),
            rendered.join(","),
            l10n::current(),
            self.user.borrow().ui.theme,
        );
        drop(session);
        self.session.borrow_mut().shutdown();
        self.app.quit();
    }

    fn start_screenshot_sequence(&self, dir: PathBuf) {
        let weak = self.self_weak.borrow().clone();
        glib::spawn_future_local(async move {
            let fail = |ctrl: Option<&Rc<WindowController>>, msg: &str| -> ! {
                eprintln!("OPENSENSE_GTK_SCREENSHOTS error={msg}");
                if let Some(c) = ctrl {
                    c.session.borrow_mut().shutdown();
                }
                std::process::exit(1);
            };

            if let Err(err) = std::fs::create_dir_all(&dir) {
                let c = weak.upgrade();
                fail(c.as_ref(), &format!("create_dir_all {}: {err}", dir.display()));
            }

            // Disable stack crossfade during screenshot capture so every frame shows the target page.
            if let Some(c) = weak.upgrade() {
                c.stack.set_transition_duration(0);
                c.navigate_to(PAGE_DASHBOARD);
            }
            // 1. Dashboard: wait for live telemetry samples to populate sparklines and gauges.
            glib::timeout_future(Duration::from_millis(6600)).await;

            let capture_step = async |filename: &str, expected_page: &str| {
                // Explicitly enforce the expected sidebar row and stack child before capturing.
                for _ in 0..10 {
                    let c = weak.upgrade().unwrap_or_else(|| fail(None, "window dropped"));
                    c.navigate_to(expected_page);
                    let row_ok = if expected_page == PAGE_DASHBOARD {
                        c.row_dashboard.is_selected() && !c.row_settings.is_selected()
                    } else if expected_page == PAGE_SETTINGS {
                        c.row_settings.is_selected()
                    } else {
                        true
                    };
                    if c.stack.visible_child_name().as_deref() == Some(expected_page) && row_ok {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(100)).await;
                }

                // Settle page layout before pausing animations so no redraw tick is pending.
                glib::timeout_future(Duration::from_millis(400)).await;

                let c = weak.upgrade().unwrap_or_else(|| fail(None, "window dropped"));
                if c.stack.visible_child_name().as_deref() != Some(expected_page) {
                    c.navigate_to(expected_page);
                    glib::timeout_future(Duration::from_millis(200)).await;
                }
                let actual = c.stack.visible_child_name().map(|s| s.to_string());
                if actual.as_deref() != Some(expected_page) {
                    fail(
                        Some(&c),
                        &format!("{filename}: expected stack page {expected_page}, got {actual:?}"),
                    );
                }

                c.dashboard.set_animations_paused(true);
                c.fans.set_animations_paused(true);
                c.window.queue_draw();

                // Wait ~2 frame ticks so GTK finishes painting cleanly without pending redraws.
                glib::timeout_future(Duration::from_millis(120)).await;

                let path = dir.join(filename);
                let mut outcome = None;
                let mut last_err = String::new();
                for attempt in 0..=3 {
                    let c = weak.upgrade().unwrap_or_else(|| fail(None, "window dropped"));
                    if attempt > 0 {
                        c.window.queue_draw();
                        glib::timeout_future(Duration::from_millis(150)).await;
                    }
                    match capture_window_png(&c.window, &path) {
                        Ok(info) => {
                            outcome = Some(info);
                            break;
                        }
                        Err(err) => {
                            log::warn!("{filename} capture attempt {} failed: {err}", attempt + 1);
                            last_err = err;
                        }
                    }
                }

                if let Some(c) = weak.upgrade() {
                    c.dashboard.set_animations_paused(false);
                    c.fans.set_animations_paused(false);
                }

                match outcome {
                    Some((w, h, source)) => {
                        println!(
                            "OPENSENSE_GTK_SCREENSHOT file={} page={expected_page} size={}x{} source={source}",
                            path.display(),
                            w,
                            h
                        );
                    }
                    None => {
                        let c = weak.upgrade();
                        fail(c.as_ref(), &format!("{filename}: {last_err}"));
                    }
                }
            };

            capture_step("01-dashboard.png", PAGE_DASHBOARD).await;

            // 2. Fans: switch to Custom + curve mode on the first controllable fan via RPC.
            if let Some(c) = weak.upgrade() {
                c.navigate_to(PAGE_FANS);
                c.handle_action(Action::SetFanMode(FanControlMode::Custom));
                let first_fan = c
                    .session
                    .borrow()
                    .capabilities()
                    .controllable_fans()
                    .first()
                    .map(|f| f.id);
                if let Some(fid) = first_fan {
                    c.handle_action(Action::SetFanUseCurve(fid, true));
                }
            }
            glib::timeout_future(Duration::from_millis(250)).await;
            capture_step("02-fans.png", PAGE_FANS).await;

            // 3. Lighting
            if let Some(c) = weak.upgrade() {
                c.navigate_to(PAGE_LIGHTING);
            }
            glib::timeout_future(Duration::from_millis(50)).await;
            capture_step("03-lighting.png", PAGE_LIGHTING).await;

            // 4. System
            if let Some(c) = weak.upgrade() {
                c.navigate_to(PAGE_SYSTEM);
            }
            glib::timeout_future(Duration::from_millis(50)).await;
            capture_step("04-system.png", PAGE_SYSTEM).await;

            // 5. Settings
            if let Some(c) = weak.upgrade() {
                c.navigate_to(PAGE_SETTINGS);
            }
            glib::timeout_future(Duration::from_millis(50)).await;
            capture_step("05-settings.png", PAGE_SETTINGS).await;

            println!("OPENSENSE_GTK_SCREENSHOTS saved=5 dir={}", dir.display());
            if let Some(c) = weak.upgrade() {
                c.session.borrow_mut().shutdown();
                c.app.quit();
            }
        });
    }
}

fn capture_window_png(
    window: &adw::ApplicationWindow,
    path: &std::path::Path,
) -> Result<(i32, i32, &'static str), String> {
    let w = window.width();
    let h = window.height();
    if w <= 0 || h <= 0 {
        return Err(format!(
            "window has invalid size {w}x{h} (mapped={}, visible={})",
            window.is_mapped(),
            window.is_visible()
        ));
    }
    let native = window.native().ok_or("window has no native")?;
    let renderer = native.renderer().ok_or("native has no GskRenderer")?;

    let paintable = gtk4::WidgetPaintable::new(Some(window));
    let snapshot = gtk4::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot.to_node().ok_or_else(|| {
        format!(
            "empty window render node ({w}x{h}, mapped={}, visible={})",
            window.is_mapped(),
            window.is_visible()
        )
    })?;

    let node_bounds = node.bounds();
    if node_bounds.width() <= 0.0 || node_bounds.height() <= 0.0 {
        return Err(format!(
            "window render node has empty bounds {}x{}",
            node_bounds.width(),
            node_bounds.height()
        ));
    }

    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let texture = renderer.render_texture(&node, Some(&bounds));
    texture.save_to_png(path).map_err(|e| e.to_string())?;
    Ok((texture.width(), texture.height(), "window"))
}

pub fn load_user_settings() -> (SettingsStore<UserSettings>, UserSettings) {
    let store = SettingsStore::new(paths::user());
    let loaded = store.load();
    (store, loaded)
}

fn sidebar_row(name: &str, icon_name: &str, label: &str) -> gtk4::ListBoxRow {
    let hbox = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(12)
        .margin_top(7)
        .margin_bottom(7)
        .margin_start(6)
        .margin_end(6)
        .build();
    let icon = gtk4::Image::from_icon_name(icon_name);
    icon.set_pixel_size(16);
    hbox.append(&icon);
    hbox.append(
        &gtk4::Label::builder()
            .label(label)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    let row = gtk4::ListBoxRow::builder().child(&hbox).build();
    row.set_widget_name(name);
    row
}

fn boot_logo_error(
    result: BootLogoResult,
    image: Option<&opensense_contract::boot::BootLogoImage>,
    screen: Option<opensense_contract::boot::PixelSize>,
) -> String {
    match result {
        BootLogoResult::NotGifOrJpeg => l10n::get("BootLogo_NotGifOrJpeg").to_owned(),
        BootLogoResult::FileTooLarge => l10n::get("BootLogo_FileTooLarge").to_owned(),
        BootLogoResult::TooManyPixels if image.is_some() && screen.is_some() => {
            let img = image.unwrap();
            let max = rules::max_size(screen.unwrap());
            l10n::format(
                "BootLogo_TooManyPixels",
                &[&img.width, &img.height, &max.width, &max.height],
            )
        }
        BootLogoResult::ColorDepth => l10n::get("BootLogo_ColorDepth").to_owned(),
        BootLogoResult::NotBaseline => l10n::get("BootLogo_NotBaseline").to_owned(),
        BootLogoResult::ScreenUnknown | BootLogoResult::TooManyPixels => {
            l10n::get("BootLogo_ScreenUnknown").to_owned()
        }
        BootLogoResult::NoSpace => l10n::get("BootLogo_NoSpace").to_owned(),
        _ => l10n::get("BootLogo_WriteFailed").to_owned(),
    }
}
