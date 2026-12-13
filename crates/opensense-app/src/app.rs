//! The application: the model every window and service reads, the messages that change it, and the app's lifetime
//! (tray icon, toasts, single instance, quitting and restarting).
//!
//! The model lives on the UI thread in an `Rc<RefCell<…>>` the main window reads when it renders. Everything that
//! changes it goes through [`OpenSenseApp::update`]: messages from the window and the tray, and jobs other threads post
//! with [`post`] (answers from the engine, its events, timers).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use opensense_contract::control::FanControlMode;
use opensense_contract::hardware::FanChip;
use opensense_contract::monitoring::ThermalLimits;
use windows_reactor::*;

use crate::controls::per_key_keyboard::KeyPick;
use crate::dialogs::{DialogKind, Dialogs};
use crate::localization::{self as l10n, names};
use crate::notices::{Notices, Severity};
use crate::services::tray::{MenuEntry, TrayIcon, TrayOptions};
use crate::session::{Session, SessionChange, SessionEvent, SessionNews, SessionState};
use crate::shell::window::{COMPACT_PANE_WIDTH, MainWindow, PANE_WIDTH, WindowInput};
use crate::startup::LaunchOptions;
use crate::startup::single_instance::SingleInstance;
use crate::theme::{AccentColors, Theme};
use crate::ui_thread;
use crate::user_settings::{SAVE_DELAY, UserSettingsService};
use crate::viewmodels::battery::BatteryViewModel;
use crate::viewmodels::bios::BiosSettingsViewModel;
use crate::viewmodels::fans::{FAN_MODES, FanControlViewModel, PUSH_DELAY};
use crate::viewmodels::gpu_clocks::GpuClocksViewModel;
use crate::viewmodels::lighting::{APPLY_DELAY, KeyGroup, LightingMode, LightingViewModel};
use crate::viewmodels::monitor::MonitorViewModel;
use crate::viewmodels::settings::SettingsViewModel;
use crate::viewmodels::startup::StartupViewModel;
use crate::viewmodels::system::SystemViewModel;
use crate::viewmodels::updates::UpdateViewModel;
use crate::{format, platform};
use opensense_contract::hardware::RgbColor;

/// Operating-mode toasts replace each other, and leave the notification centre after a minute.
const MODE_TOAST_TAG: &str = "opmode";
const MODE_TOAST_LIFETIME: Duration = Duration::from_secs(60);

/// Windows shows at most this many characters of a notification-area tooltip.
const TOOLTIP_LIMIT: usize = 127;

pub type Job = Box<dyn FnOnce(&mut Model) -> bool>;

thread_local! {
    static SENDER: RefCell<Option<LocalSender<Msg>>> = const { RefCell::new(None) };
    static MODEL: RefCell<Option<Weak<RefCell<Model>>>> = const { RefCell::new(None) };
    static JOBS: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
}

pub fn send(msg: Msg) {
    SENDER.with(|sender| {
        if let Some(sender) = sender.borrow().as_ref() {
            let _ = sender.send(msg);
        }
    });
}

/// Applies `msg` synchronously to the shared UI-thread model. Returns `false` if the model is not
/// yet registered or is currently borrowed.
pub fn apply_sync(msg: Msg) -> bool {
    let Some(model) = MODEL.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade)) else {
        return false;
    };
    let Ok(mut model) = model.try_borrow_mut() else {
        return false;
    };
    let may_affect_tray = matches!(
        msg,
        Msg::Fans(FansMsg::Mode(_)) | Msg::Settings(SettingsMsg::Fahrenheit(_))
    );
    model.apply_message(msg);
    let flush_app = model.has_commands() || may_affect_tray;
    drop(model);
    if flush_app {
        send(Msg::FlushApp);
    }
    true
}

/// Creates a window callback that updates [`Model`] synchronously inside `windows-reactor`'s native
/// event dispatch (`event.invoke()`), before any already-queued `WindowInput` (such as 1 Hz
/// telemetry) or sibling message (`ShowZones`) can render stale state and write old values back
/// onto controlled WinUI elements (`ColorPicker`, `ToggleSwitch`, `NavigationView`, `Slider`, etc.).
pub fn sync_callback<T: 'static>(cx: &ViewContext<MainWindow>, map: impl Fn(T) -> Msg + 'static) -> Callback<T> {
    let sender = cx.sender();
    Callback::new(move |value: T| {
        let msg = map(value);
        if apply_sync(msg.clone()) {
            let _ = sender.send(Msg::SyncRender);
        } else {
            let _ = sender.send(msg);
        }
    })
}

/// Runs a background-flush `job` (saving settings or sending lighting/fan state to the service) on
/// the UI thread after `delay`, coalescing repeated triggers for `timer_id` into one Win32 timer
/// without spawning threads or bumping `model.revision` (which would queue a redundant
/// `WindowInput` render while the user is actively dragging a control).
fn schedule_quiet(timer_id: usize, delay: Duration, job: impl FnOnce(&mut Model) + 'static) {
    ui_thread::set_timer(timer_id, delay, move || {
        if let Some(model) = MODEL.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade))
            && let Ok(mut model) = model.try_borrow_mut()
        {
            job(&mut model);
            return;
        }
        apply(job);
    });
}

/// Runs `job` with the model on the UI thread, after the current message (UI thread).
pub fn apply(job: impl FnOnce(&mut Model) + 'static) {
    apply_checked(move |model| {
        job(model);
        true
    });
}

/// Runs `job` with the model on the UI thread; its return value controls whether the window re-renders.
fn apply_checked(job: impl FnOnce(&mut Model) -> bool + 'static) {
    JOBS.with(|jobs| jobs.borrow_mut().push_back(Box::new(job)));
    send(Msg::Jobs);
}

/// Runs `job` with the model on the UI thread, from any thread.
pub fn post(job: impl FnOnce(&mut Model) + Send + 'static) {
    ui_thread::post(move || apply(job));
}

/// Runs `job` with the model on the UI thread after `delay`, replacing any pending timer with `timer_id`.
pub fn schedule_after(timer_id: usize, delay: Duration, job: impl FnOnce(&mut Model) + 'static) {
    ui_thread::set_timer(timer_id, delay, move || apply(job));
}

/// The app's pages, by the tag the navigation and `--page` use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Fans,
    Lighting,
    System,
    Settings,
}

impl Page {
    pub const COUNT: usize = 5;
    pub const ALL: [Page; Self::COUNT] = [
        Page::Dashboard,
        Page::Fans,
        Page::Lighting,
        Page::System,
        Page::Settings,
    ];

    pub const fn index(self) -> usize {
        match self {
            Page::Dashboard => 0,
            Page::Fans => 1,
            Page::Lighting => 2,
            Page::System => 3,
            Page::Settings => 4,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Page::Dashboard => "dashboard",
            Page::Fans => "fans",
            Page::Lighting => "lighting",
            Page::System => "system",
            Page::Settings => "settings",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Page> {
        Self::ALL.into_iter().find(|p| p.tag().eq_ignore_ascii_case(tag))
    }
}

/// What the app does next, outside the model (the window, the process).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    ShowWindow,
    ToggleWindow,
    Quit,
    Restart,
    RelaunchElevated,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Run the queued jobs ([`apply`]).
    Jobs,
    /// Drain app-level commands and refresh the tray after [`MainWindow`] applied a message synchronously.
    FlushApp,
    /// Re-render [`MainWindow`] after [`sync_callback`] already mutated the shared model.
    SyncRender,
    Navigate(Page),
    /// Incoming page is laid out and the atomic GPU transition batch has started; make its outer `Border` visible.
    PageTransitionStart(u64),
    /// GPU transition batch completed; unmount the outgoing page and settle on the active page.
    PageTransitionFinish(u64),
    TogglePane,
    WindowCreated(isize),
    /// The window's light or dark scheme, as Windows or the theme setting makes it.
    ColorScheme(ColorScheme),
    /// The window's client width, in DIPs.
    WindowWidth(f64),
    /// The window was shown (true) or hidden.
    WindowVisibility(bool),
    /// The window's close button, Alt+F4 or the taskbar's Close.
    CloseRequested,
    ShowWindow,
    ToggleWindow,
    Quit,
    DismissNotice(u64),
    RetryElevation,
    StartService,
    Fans(FansMsg),
    Lighting(LightingMsg),
    System(SystemMsg),
    Settings(SettingsMsg),
    /// Text typed in the open dialog's first (false) or second password box.
    DialogText(u64, bool, String),
    DialogClosed(u64, ContentDialogResult),
    AccentChanged,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SystemMsg {
    BacklightAutoOff(bool),
    WindowsKey(bool),
    FnLock(bool),
    LcdOverdrive(bool),
    StickyKeys(bool),
    PowerPlan(Option<usize>),
    GpuMode(Option<usize>),
    RestartNow,
    ChargeLimit(bool),
    StartCalibration,
    StopCalibration,
    UsbCharging(bool),
    UsbFloor(Option<usize>),
    BootAnimation(bool),
    ChooseLogo,
    RestoreLogo,
    Overclocking(bool),
    FollowFirmware(bool),
    /// A row's core (false) or memory (true) offset.
    GpuOffset(usize, bool, Option<f64>),
    ResetGpuClocks,
    BiosExpanded(bool),
    /// A row's switch, or its pick of the BIOS's values.
    BiosSwitch(usize, bool),
    BiosChoice(usize, Option<usize>),
    BiosSetPassword(usize),
    BiosRemovePassword(usize),
    /// Load the BIOS's defaults, or (true) the user's own saved in the setup.
    BiosDefaults(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsMsg {
    StartWithWindows(bool),
    NitroSenseKey(bool),
    RecordShortcut,
    /// A key while recording, with Ctrl, Alt, Shift and Windows as held.
    ShortcutKey(VirtualKey, bool, bool, bool, bool),
    CancelShortcut,
    ClearShortcut,
    CloseToTray(bool),
    Language(Option<usize>),
    Restart,
    Theme(Option<usize>),
    Fahrenheit(bool),
    GetPawnIo,
    OperatingModes(bool),
    MagKey(bool),
    BiosSettings(bool),
    DangerousBios(bool),
    CheckNow,
    UpdateExpanded(bool),
    InstallUpdate,
    SkipUpdate,
    WhatsNew,
    CloseBanner,
    AutoUpdate(bool),
    CopyDiagnostics,
    ServiceLogs,
    AppLogs,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LightingMsg {
    Device(usize),
    Mode(LightingMode),
    Effect(usize),
    RandomColor(bool),
    Layout(usize),
    KeysColor(RgbColor),
    Speed(f64),
    Direction(usize),
    EffectColor(RgbColor),
    Brightness(usize),
    AllZonesColor(RgbColor),
    /// A swatch of "all zones".
    SetAllZones(RgbColor),
    ZoneOn(usize, bool),
    ZoneColor(usize, RgbColor),
    PaintKeys(RgbColor),
    TurnOffKeys,
    Pick(KeyPick),
    SelectKeys(KeyGroup),
    ApplyToAll,
    /// The keyboard preview showed the last change.
    ShowZones,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FansMsg {
    Mode(FanControlMode),
    AutoBoost(bool),
    CoolBoost(bool),
    FanTable(usize),
    OperatingMode(usize),
    ModeKey(usize),
    RestoreAutoOnExit(bool),
    Kind(usize, bool),
    Percent(usize, f64),
    Curve(usize, opensense_contract::control::FanCurve),
    DefaultCurve(usize),
    CleanFans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTransition {
    /// Initial page mounts invisibly until laid out, then slides up on the GPU over 300 ms.
    Initial { page: Page, id: u64, started: bool },
    /// Page-to-page GPU transition: `to` pre-mounts invisibly while XAML constructs & lays it out (`started = false`),
    /// then ONE atomic Composition batch runs `from`'s 150 ms ease-in fade-out and `to`'s 150 ms-delayed instant
    /// reveal + 300 ms Fluent-decelerate slide-up on the same GPU clock (`started = true`, 0 ms blank gap).
    Switch {
        from: Page,
        to: Page,
        id: u64,
        started_at: Option<Instant>,
    },
}

pub struct Shell {
    pub state: SessionState,
    pub page: Page,
    pub page_transition: Option<PageTransition>,
    pub page_transition_id: u64,
    pub pane_open: bool,
    pub lighting_available: bool,
    pub fans_available: bool,
}

impl Shell {
    pub fn is_ready(&self) -> bool {
        self.state == SessionState::Ready
    }
}

pub struct Model {
    pub options: LaunchOptions,
    pub user: UserSettingsService,
    pub session: Session,
    pub notices: Notices,
    pub shell: Shell,
    pub monitor: MonitorViewModel,
    pub fans: FanControlViewModel,
    pub lighting: LightingViewModel,
    pub system: SystemViewModel,
    pub battery: BatteryViewModel,
    pub startup: StartupViewModel,
    pub gpu_clocks: GpuClocksViewModel,
    pub bios: BiosSettingsViewModel,
    pub settings: SettingsViewModel,
    pub updates: UpdateViewModel,
    pub dialogs: Dialogs,
    /// The main window, once created.
    pub hwnd: Option<isize>,
    pub window_visible: bool,
    /// Windows' animation effects are on (read when the window shows or hides).
    pub animations: bool,
    pub accent: AccentColors,
    pub color_scheme: ColorScheme,
    /// The window's client width in DIPs (the pages lay their tiles out by it).
    pub window_width: f64,
    pub exiting: bool,
    commands: Vec<Command>,
    /// Bumped on every change, so the window renders again.
    pub revision: u64,
}

impl Model {
    #[cfg(test)]
    pub(crate) fn new_for_test(options: LaunchOptions) -> Self {
        Self::new(options)
    }

    fn new(options: LaunchOptions) -> Self {
        let user = UserSettingsService::load();
        let fahrenheit = user.current().ui.use_fahrenheit;
        let updates = UpdateViewModel::new(user.current());
        let session = Session::new(std::sync::Arc::new(|event: SessionEvent| {
            ui_thread::post(move || apply_checked(move |model| model.on_session(event)));
        }));
        Model {
            options,
            user,
            session,
            notices: Notices::default(),
            shell: Shell {
                state: SessionState::Starting,
                page: Page::Dashboard,
                page_transition: None,
                page_transition_id: 0,
                pane_open: true,
                lighting_available: false,
                fans_available: false,
            },
            monitor: MonitorViewModel::new(fahrenheit),
            fans: FanControlViewModel::default(),
            lighting: LightingViewModel::default(),
            system: SystemViewModel::default(),
            battery: BatteryViewModel::default(),
            startup: StartupViewModel::default(),
            gpu_clocks: GpuClocksViewModel::default(),
            bios: BiosSettingsViewModel::default(),
            settings: SettingsViewModel::default(),
            updates,
            dialogs: Dialogs::default(),
            hwnd: None,
            window_visible: false,
            animations: platform::animations_enabled(),
            accent: AccentColors::read(),
            color_scheme: ColorScheme::Light,
            window_width: 1220.0,
            exiting: false,
            commands: Vec::new(),
            revision: 0,
        }
    }

    pub fn command(&mut self, command: Command) {
        if !self.commands.contains(&command) {
            self.commands.push(command);
        }
    }

    pub fn initialize(&mut self) {
        self.shell.state = SessionState::Starting;
        self.session.initialize();
    }

    fn displays_telemetry(&self) -> bool {
        if !self.window_visible || !self.shell.is_ready() {
            return false;
        }
        let is_telemetry_page = |page: Page| !matches!(page, Page::Lighting | Page::Settings);
        match self.shell.page_transition {
            Some(PageTransition::Switch { from, to, .. }) => is_telemetry_page(from) || is_telemetry_page(to),
            Some(PageTransition::Initial { page, .. }) => is_telemetry_page(page),
            None => is_telemetry_page(self.shell.page),
        }
    }

    fn on_session(&mut self, event: SessionEvent) -> bool {
        let started = matches!(event, SessionEvent::Started(_));
        let prev_shell = (
            self.shell.state,
            self.shell.fans_available,
            self.shell.lighting_available,
        );
        let news = self.session.handle(event);
        let mut needs_render = started;
        if started {
            if self.session.state == SessionState::Ready {
                self.attach_all();
                // After attaching, so every page and nav item is ready to show.
                self.shell.state = SessionState::Ready;
                self.select_initial_page();
            } else {
                self.shell.state = self.session.state;
            }
        }
        for item in news {
            match item {
                SessionNews::Telemetry => {
                    self.on_telemetry();
                    if self.displays_telemetry() {
                        needs_render = true;
                    }
                }
                SessionNews::Notice(notice) => {
                    let (title, message) = names::notice(&notice);
                    if names::is_mode_toast(notice.kind) {
                        // Like Acer's on-screen display for the Mode key and the adapter: a toast, not a banner.
                        crate::services::toasts::show(
                            &title,
                            &message,
                            Some(MODE_TOAST_TAG),
                            Some(MODE_TOAST_LIFETIME),
                        );
                        continue;
                    }
                    let severity = if notice.kind == opensense_contract::control::NoticeKind::CalibrationFinished {
                        Severity::Success
                    } else {
                        Severity::Warning
                    };
                    self.show_notice(title, message, severity, notice.important);
                    needs_render = true;
                }
                SessionNews::Changed(
                    SessionChange::Rebuilt | SessionChange::Reconnected | SessionChange::SettingsChanged,
                ) => {
                    self.attach_all();
                    needs_render = true;
                }
                SessionNews::ConnectionChanged(connected) => {
                    // Back again is not news: the "reconnecting" notice just goes away.
                    if connected {
                        self.notices.dismiss_message(l10n::get("Notice_Disconnected"));
                    } else {
                        self.show_notice(
                            l10n::get("Notice_Service_Title"),
                            l10n::get("Notice_Disconnected"),
                            Severity::Warning,
                            false,
                        );
                    }
                    needs_render = true;
                }
            }
        }
        if (
            self.shell.state,
            self.shell.fans_available,
            self.shell.lighting_available,
        ) != prev_shell
        {
            needs_render = true;
        }
        needs_render
    }

    fn attach_all(&mut self) {
        let limits = self
            .session
            .latest
            .as_ref()
            .map(|t| t.limits)
            .unwrap_or(ThermalLimits::DEFAULT);
        self.monitor.attach(&self.session);
        self.fans.attach(&self.session, limits);
        self.system.attach(&self.session);
        self.attach_battery();
        self.attach_startup();
        self.attach_gpu_clocks();
        self.attach_bios();
        self.attach_settings();
        self.lighting.attach(&self.session);
        self.shell.fans_available = self.fans.cooling_available;
        self.shell.lighting_available = self.lighting.available();
    }

    fn on_telemetry(&mut self) {
        let Some(telemetry) = self.session.latest.clone() else {
            return;
        };
        self.battery.show_calibration(telemetry.battery.as_ref());
        self.gpu_clocks.show(Some(&telemetry));
        self.monitor
            .apply(telemetry, self.session.capabilities().fixed_fan_speeds);
        self.fans.on_telemetry(&self.session);
    }

    fn select_initial_page(&mut self) {
        let page = self
            .options
            .page
            .as_deref()
            .and_then(Page::from_tag)
            .unwrap_or(Page::Dashboard);
        let target = self.resolve_page(page);
        self.shell.page = target;
        self.lighting.show_zones();
        if self.animate() {
            let id = self.next_transition_id();
            self.shell.page_transition = Some(PageTransition::Initial {
                page: target,
                id,
                started: false,
            });
        } else {
            self.finish_page_transition();
        }
    }

    fn resolve_page(&self, page: Page) -> Page {
        let available = match page {
            Page::Fans => self.shell.fans_available,
            Page::Lighting => self.shell.lighting_available,
            _ => true,
        };
        if available { page } else { Page::Dashboard }
    }

    fn next_transition_id(&mut self) -> u64 {
        self.shell.page_transition_id = self.shell.page_transition_id.wrapping_add(1).max(1);
        self.shell.page_transition_id
    }

    pub fn navigate(&mut self, page: Page) {
        self.navigate_at(page, Instant::now());
    }

    pub(crate) fn navigate_at(&mut self, page: Page, now: Instant) {
        self.cancel_shortcut_recording();
        let target = self.resolve_page(page);
        // A change the keyboard preview had yet to show when it went.
        self.lighting.show_zones();
        if target == self.shell.page {
            return;
        }
        let prev = self.shell.page;
        self.shell.page = target;
        if !self.shell.is_ready() || !self.animate() {
            self.finish_page_transition();
            return;
        }
        // Determine which page is visually on screen right now: during the first 150 ms of a running
        // `Switch` (or while `to` is still pre-mounting), `from` is still the visible page; once `150 ms`
        // has elapsed, `to` has taken over and becomes the new outgoing page.
        let visible = match self.shell.page_transition {
            Some(PageTransition::Switch {
                from, started_at: None, ..
            }) => from,
            Some(PageTransition::Switch {
                from,
                started_at: Some(t0),
                ..
            }) if now.saturating_duration_since(t0) < crate::pages::transition::OUTGOING_FADE_DURATION => from,
            _ => prev,
        };
        if visible == target {
            self.finish_page_transition();
            return;
        }
        let id = self.next_transition_id();
        self.shell.page_transition = Some(PageTransition::Switch {
            from: visible,
            to: target,
            id,
            started_at: None,
        });
    }

    pub fn start_page_transition(&mut self, id: u64) {
        self.start_page_transition_at(id, Instant::now());
    }

    pub(crate) fn start_page_transition_at(&mut self, id: u64, now: Instant) {
        match &mut self.shell.page_transition {
            Some(PageTransition::Initial { id: cur, started, .. }) if *cur == id => {
                *started = true;
            }
            Some(PageTransition::Switch {
                id: cur, started_at, ..
            }) if *cur == id && started_at.is_none() => {
                *started_at = Some(now);
            }
            _ => {}
        }
    }

    pub fn finish_page_transition_if(&mut self, id: u64) {
        let matches = matches!(
            self.shell.page_transition,
            Some(PageTransition::Initial { id: cur, .. } | PageTransition::Switch { id: cur, .. }) if cur == id
        );
        if matches {
            self.finish_page_transition();
        }
    }

    fn finish_page_transition(&mut self) {
        self.shell.page_transition = None;
    }

    /// An in-app notice; an important one also shows as a toast whether or not the window is open (a warning's balloon
    /// gets the warning icon).
    pub fn show_notice(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        severity: Severity,
        important: bool,
    ) {
        if let Some(notice) = self.notices.show(title, message, severity)
            && important
        {
            if matches!(severity, Severity::Warning | Severity::Error) {
                crate::services::toasts::show_warning(&notice.title, &notice.message);
            } else {
                crate::services::toasts::show(&notice.title, &notice.message, None, None);
            }
        }
    }

    /// Changes this user's settings and saves them shortly after.
    pub fn update_user_settings(&mut self, change: impl FnOnce(&mut opensense_contract::settings::UserSettings)) {
        if let Some(generation) = self.user.update(change) {
            schedule_quiet(ui_thread::TIMER_USER_SETTINGS_SAVE, SAVE_DELAY, move |model| {
                model.user.save_if_last(generation);
            });
        }
    }

    fn schedule_fans_push(&mut self, generation: Option<u64>) {
        if let Some(generation) = generation {
            schedule_quiet(ui_thread::TIMER_FANS_PUSH, PUSH_DELAY, move |model| {
                let current = model.session.settings().profile.clone();
                if let Some(profile) = model.fans.profile(generation, &current) {
                    model.session.set_profile(profile);
                }
            });
        }
    }

    fn on_fans(&mut self, msg: FansMsg) {
        let fans = &mut self.fans;
        let push = match msg {
            FansMsg::Mode(mode) => fans.set_mode(mode),
            FansMsg::AutoBoost(on) => fans.set_auto_boost(on),
            FansMsg::CoolBoost(on) => fans.set_cool_boost(on),
            FansMsg::FanTable(index) => fans.set_fan_table(index),
            FansMsg::OperatingMode(index) => fans.set_operating_mode(index),
            FansMsg::ModeKey(index) => fans.set_mode_key(index),
            FansMsg::RestoreAutoOnExit(on) => fans.set_restore_auto_on_exit(on),
            FansMsg::Kind(fan, use_curve) => fans.set_fan_kind(fan, use_curve),
            FansMsg::Percent(fan, percent) => fans.set_fan_percent(fan, percent),
            FansMsg::Curve(fan, curve) => fans.set_curve(fan, curve),
            FansMsg::DefaultCurve(fan) => fans.apply_default_curve(fan),
            FansMsg::CleanFans => {
                fans.dust_defender_refusal = None;
                self.session
                    .start_dust_defender(|result| apply(move |m| m.fans.dust_defender_started(result)));
                None
            }
        };
        self.schedule_fans_push(push);
    }

    fn on_lighting(&mut self, msg: LightingMsg) {
        let (vm, session) = (&mut self.lighting, &mut self.session);
        let push = match msg {
            LightingMsg::Device(index) => {
                if let Some(config) = vm.select_device(index, session) {
                    session.set_lighting(config);
                }
                None
            }
            LightingMsg::Mode(mode) => vm.set_mode(mode),
            LightingMsg::Effect(index) => vm.set_effect(index),
            LightingMsg::RandomColor(on) => vm.set_random_color(on),
            LightingMsg::Layout(index) => vm.set_layout(index),
            LightingMsg::KeysColor(color) => vm.set_keys_color(color),
            LightingMsg::Speed(speed) => vm.set_speed(speed),
            LightingMsg::Direction(index) => vm.set_direction(index),
            LightingMsg::EffectColor(color) => vm.set_effect_color(color),
            LightingMsg::Brightness(index) => vm.set_brightness(index),
            LightingMsg::AllZonesColor(color) => vm.set_all_zones_color(color),
            LightingMsg::SetAllZones(color) => vm.set_all_zones(color),
            LightingMsg::ZoneOn(index, on) => vm.set_zone_on(index, on),
            LightingMsg::ZoneColor(index, color) => vm.set_zone_color(index, color),
            LightingMsg::PaintKeys(color) => vm.paint_keys(color),
            LightingMsg::TurnOffKeys => vm.turn_off_keys(),
            LightingMsg::Pick(KeyPick::Select(key, toggle)) => {
                vm.select_key(&key, toggle);
                None
            }
            LightingMsg::Pick(KeyPick::Add(key)) => {
                vm.add_key_to_selection(&key);
                None
            }
            LightingMsg::Pick(KeyPick::Clear) => {
                vm.clear_key_selection();
                None
            }
            LightingMsg::SelectKeys(group) => {
                vm.select_keys(group);
                None
            }
            LightingMsg::ApplyToAll => {
                if let Some(config) = vm.apply_to_all(session) {
                    session.set_lighting(config);
                }
                None
            }
            LightingMsg::ShowZones => {
                vm.show_zones();
                None
            }
        };
        if let Some(generation) = push {
            schedule_quiet(ui_thread::TIMER_LIGHTING_APPLY, APPLY_DELAY, move |model| {
                if let Some(config) = model.lighting.config(generation, &model.session) {
                    model.session.set_lighting(config);
                }
            });
        }
        // The zones' buttons change with the keyboard preview where it shows; else at once.
        if !crate::pages::lighting::preview_shows_zones(self) {
            self.lighting.show_zones();
        }
    }

    fn on_system(&mut self, msg: SystemMsg) {
        let keyboard = |model: &mut Model, change: &dyn Fn(&mut opensense_contract::control::KeyboardSettings)| {
            let mut keyboard = model.session.settings().keyboard.clone();
            change(&mut keyboard);
            model.session.set_keyboard(keyboard);
        };
        match msg {
            SystemMsg::BacklightAutoOff(on) if on != self.system.backlight_auto_off => {
                self.system.backlight_auto_off = on;
                keyboard(self, &|k| k.backlight_auto_off = Some(on));
            }
            SystemMsg::WindowsKey(on) if on != self.system.windows_key => {
                self.system.windows_key = on;
                keyboard(self, &|k| k.windows_key = Some(on));
            }
            SystemMsg::FnLock(on) if on != self.system.fn_lock => {
                self.system.fn_lock = on;
                keyboard(self, &|k| k.fn_lock = Some(on));
            }
            SystemMsg::LcdOverdrive(on) if on != self.system.lcd_overdrive => {
                self.system.lcd_overdrive = on;
                keyboard(self, &|k| k.lcd_overdrive = Some(on));
            }
            SystemMsg::StickyKeys(on) if on != self.system.sticky_keys_on => self.system.set_sticky_keys(on),
            SystemMsg::PowerPlan(index) if index.is_some() && index != self.system.selected_power_plan => {
                if let Err(name) = self.system.select_power_plan(index) {
                    self.show_notice(
                        l10n::get("Notice_PowerPlan_Title"),
                        l10n::format("Notice_PowerPlanFailed", &[&name]),
                        Severity::Warning,
                        false,
                    );
                }
            }
            SystemMsg::GpuMode(Some(index)) => {
                let Some(mode) = self.system.gpu_switch_request(index) else {
                    return;
                };
                self.dialogs.ask(DialogKind::GpuSwitch(mode), move |model, answer| {
                    if answer.result == ContentDialogResult::None {
                        model.system.revert_gpu_mode();
                        return;
                    }
                    let restart = answer.confirmed();
                    model.session.set_gpu_mode(mode, move |ok| {
                        post(move |model| {
                            if !ok {
                                model.show_notice(
                                    l10n::get("Notice_GpuMode_Title"),
                                    l10n::get("Notice_GpuModeRejected"),
                                    Severity::Error,
                                    false,
                                );
                                model.system.revert_gpu_mode();
                                return;
                            }
                            model.session.gpu_mode_switched(mode);
                            model.system.gpu_mode_switched(index);
                            if restart {
                                opensense_core::hardware::windows_settings::restart_now();
                            }
                        });
                    });
                });
            }
            SystemMsg::RestartNow => {
                opensense_core::hardware::windows_settings::restart_now();
            }
            SystemMsg::ChargeLimit(on) => self.set_charge_limit(on),
            SystemMsg::StartCalibration => self.start_calibration(),
            SystemMsg::StopCalibration => self.stop_calibration(),
            SystemMsg::UsbCharging(on) => self.set_usb_charging(Some(on), None),
            SystemMsg::UsbFloor(index) => self.set_usb_charging(None, index),
            SystemMsg::BootAnimation(on) => self.set_boot_animation(on),
            SystemMsg::ChooseLogo if !self.startup.busy => self.choose_logo(),
            SystemMsg::RestoreLogo if !self.startup.busy => self.restore_logo(),
            SystemMsg::Overclocking(on) => self.set_overclocking(on),
            SystemMsg::FollowFirmware(on) => self.set_follow_firmware(on),
            SystemMsg::GpuOffset(row, memory, value) => self.set_gpu_offset(row, memory, value),
            SystemMsg::ResetGpuClocks => self.reset_gpu_clocks(),
            SystemMsg::BiosExpanded(expanded) => self.set_bios_expanded(expanded),
            SystemMsg::BiosSwitch(row, on) => {
                self.change_bios_setting(row, if on { "Enabled" } else { "Disabled" }.into())
            }
            SystemMsg::BiosChoice(row, Some(option)) => {
                if let Some(value) = self.bios.rows.get(row).and_then(|r| r.options.get(option)).cloned() {
                    self.change_bios_setting(row, value);
                }
            }
            SystemMsg::BiosSetPassword(row) => self.set_bios_password(row),
            SystemMsg::BiosRemovePassword(row) => self.remove_bios_password(row),
            SystemMsg::BiosDefaults(user) => self.load_bios_defaults(user),
            _ => {}
        }
    }

    fn on_settings(&mut self, msg: SettingsMsg) {
        match msg {
            SettingsMsg::StartWithWindows(on) => self.set_start_with_windows(on),
            SettingsMsg::NitroSenseKey(on) => self.set_open_with_nitro_sense_key(on),
            SettingsMsg::RecordShortcut => self.record_shortcut(),
            SettingsMsg::ShortcutKey(key, control, alt, shift, windows) => {
                self.record_shortcut_key(key, control, alt, shift, windows);
            }
            SettingsMsg::CancelShortcut => self.cancel_shortcut_recording(),
            SettingsMsg::ClearShortcut => self.clear_shortcut(),
            SettingsMsg::CloseToTray(on) if on != self.user.current().ui.close_to_tray => {
                self.update_user_settings(|s| s.ui.close_to_tray = on);
            }
            SettingsMsg::Language(Some(index)) => self.set_language(index),
            SettingsMsg::Restart => self.command(Command::Restart),
            SettingsMsg::Theme(Some(index)) if index as i32 != self.theme_setting() => self.set_theme(index),
            SettingsMsg::Fahrenheit(on) if on != self.user.current().ui.use_fahrenheit => {
                self.update_user_settings(|s| s.ui.use_fahrenheit = on);
                self.monitor.use_fahrenheit = on;
            }
            SettingsMsg::GetPawnIo => {
                platform::open_url(crate::pages::settings::PAWN_IO);
            }
            SettingsMsg::OperatingModes(on) => self.set_operating_modes(on),
            SettingsMsg::MagKey(on) => self.set_mag_key(on),
            SettingsMsg::BiosSettings(on) => self.set_bios_settings(on),
            SettingsMsg::DangerousBios(on) => self.set_dangerous_bios_settings(on),
            SettingsMsg::CheckNow => self.check_updates(true),
            SettingsMsg::UpdateExpanded(open) => self.updates.details_open = open,
            SettingsMsg::InstallUpdate => self.install_update(),
            SettingsMsg::SkipUpdate => self.skip_update(),
            SettingsMsg::WhatsNew => self.open_release_page(),
            SettingsMsg::CloseBanner => self.updates.banner_open = false,
            SettingsMsg::AutoUpdate(on) => self.set_check_automatically(on),
            SettingsMsg::CopyDiagnostics => self.copy_diagnostics(),
            SettingsMsg::ServiceLogs => self.open_logs(true),
            SettingsMsg::AppLogs => self.open_logs(false),
            _ => {}
        }
    }

    /// The pictures move: Windows' animation effects are on and the window is on screen.
    pub fn animate(&self) -> bool {
        self.animations && self.window_visible
    }

    fn dialog_closed(&mut self, id: u64, result: ContentDialogResult) {
        if let Some((then, answer)) = self.dialogs.closed(id, result) {
            then(self, answer);
        }
    }

    /// The tray icon's tooltip: the fan mode, temperatures and fan speeds.
    pub fn tooltip(&self) -> String {
        let Some(t) = &self.monitor.latest else {
            return "OpenSense".into();
        };
        let cpu = names::chip(FanChip::Cpu);
        let gpu = names::chip(FanChip::Gpu);
        // The fan mode and the fans' speeds only where there are fans.
        let title = if self.fans.cooling_available {
            format!("OpenSense · {}", names::fan_mode(t.effective_mode))
        } else {
            "OpenSense".into()
        };
        let header = format!(
            "{title}\n{cpu} {}  {gpu} {}",
            self.monitor.cpu_temperature_text(),
            self.monitor.gpu_temperature_text()
        );
        let fans = &self.monitor.fans;
        if fans.is_empty() {
            return header;
        }
        let tooltip = format!(
            "{header}\n{}",
            fans.iter()
                .map(|f| format!("{} {}", f.short_name, f.rpm_text()))
                .collect::<Vec<_>>()
                .join("  ")
        );
        if tooltip.chars().count() <= TOOLTIP_LIMIT {
            return tooltip;
        }
        // Many fans: their speeds alone, in the order the window lists them.
        let tooltip = format!(
            "{header}\n{}{}",
            fans.iter()
                .map(|f| format::rpm_number(f.rpm))
                .collect::<Vec<_>>()
                .join(" · "),
            format::rpm_suffix()
        );
        tooltip.chars().take(TOOLTIP_LIMIT).collect()
    }

    fn tray_menu(&self) -> Vec<MenuEntry> {
        let mut entries = vec![
            MenuEntry::Item {
                text: l10n::get("Tray_Open").into(),
                action: Rc::new(|| send(Msg::ShowWindow)),
            },
            MenuEntry::Separator,
        ];
        if self.fans.cooling_available {
            let items = FAN_MODES
                .iter()
                .map(|mode| {
                    let mode = *mode;
                    MenuEntry::Radio {
                        text: names::fan_mode(mode).into(),
                        group: "fanmode",
                        checked: self.fans.mode == mode,
                        action: Rc::new(move || send(Msg::Fans(FansMsg::Mode(mode)))),
                    }
                })
                .collect();
            entries.push(MenuEntry::Submenu {
                text: l10n::get("Tray_FanMode").into(),
                items,
            });
        }
        if self.fans.operating_modes_available {
            let items = self
                .fans
                .operating_modes
                .iter()
                .enumerate()
                .map(|(i, option)| MenuEntry::Radio {
                    text: option.name.clone(),
                    group: "opmode",
                    checked: self.fans.operating_mode_index == Some(i),
                    action: Rc::new(move || send(Msg::Fans(FansMsg::OperatingMode(i)))),
                })
                .collect();
            entries.push(MenuEntry::Submenu {
                text: l10n::get("Tray_OperatingMode").into(),
                items,
            });
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item {
            text: l10n::get("Tray_Exit").into(),
            action: Rc::new(|| send(Msg::Quit)),
        });
        entries
    }

    pub fn theme_setting(&self) -> i32 {
        self.user.current().ui.theme
    }

    /// The theme the window shows: the one chosen in Settings, else Windows' app mode.
    pub fn theme(&self) -> Theme {
        let light = match self.theme_setting() {
            1 => true,
            2 => false,
            _ => self.color_scheme == ColorScheme::Light,
        };
        Theme {
            light,
            accent: if light { self.accent.dark1 } else { self.accent.light2 },
            attention: if light { self.accent.base } else { self.accent.light2 },
        }
    }

    /// The width a page's content has (inside its padding), from the window's width and the navigation pane's.
    pub fn page_width(&self) -> f64 {
        let pane = if self.shell.pane_open {
            PANE_WIDTH
        } else {
            COMPACT_PANE_WIDTH
        };
        let padding = crate::theme::page_padding();
        (self.window_width - pane).min(crate::theme::PAGE_MAX_WIDTH) - padding.left - padding.right
    }

    /// The window's close button: to the notification area once started (when chosen in Settings), else quit.
    fn close_requested(&mut self) {
        if self.user.current().ui.close_to_tray && self.shell.is_ready() {
            if let Some(hwnd) = self.hwnd {
                crate::shell::window_hooks::hide(hwnd);
            }
            // Once, so that a window that vanishes isn't a surprise.
            if !self.user.current().ui.tray_hint_shown {
                self.update_user_settings(|s| s.ui.tray_hint_shown = true);
                crate::services::toasts::show(
                    l10n::get("Tray_Hint_Title"),
                    l10n::get("Tray_Hint_Message"),
                    Some("trayhint"),
                    None,
                );
            }
            return;
        }
        self.command(Command::Quit);
    }
    pub fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }

    /// Applies `msg` to the model. Returns `true` when the change should trigger a window render.
    /// Called synchronously from [`MainWindow::update`] so the window's immediate render matches
    /// every controlled WinUI element (`ToggleSwitch`, `ColorPicker`, `NavigationView`, `Slider`,
    /// etc.) without writing stale values back to native controls, and from [`OpenSenseApp::update`]
    /// for messages originating outside the window.
    pub fn apply_message(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Jobs => {
                let mut render = false;
                while let Some(job) = JOBS.with(|jobs| jobs.borrow_mut().pop_front()) {
                    render |= job(self);
                }
                return render;
            }
            Msg::FlushApp | Msg::SyncRender => return false,
            Msg::Navigate(page) => self.navigate(page),
            Msg::PageTransitionStart(id) => self.start_page_transition(id),
            Msg::PageTransitionFinish(id) => self.finish_page_transition_if(id),
            Msg::TogglePane => self.shell.pane_open = !self.shell.pane_open,
            Msg::WindowCreated(hwnd) => {
                self.hwnd = Some(hwnd);
                crate::shell::window_hooks::install(hwnd);
            }
            Msg::ColorScheme(scheme) => self.color_scheme = scheme,
            Msg::WindowWidth(width) => self.window_width = width,
            Msg::WindowVisibility(visible) => {
                self.window_visible = visible;
                if !visible {
                    self.cancel_shortcut_recording();
                }
                self.animations = platform::animations_enabled();
                if !self.animate() && self.shell.page_transition.is_some() {
                    self.finish_page_transition();
                }
            }
            Msg::CloseRequested => self.close_requested(),
            Msg::ShowWindow => self.command(Command::ShowWindow),
            Msg::ToggleWindow => self.command(Command::ToggleWindow),
            Msg::Quit => self.command(Command::Quit),
            Msg::DismissNotice(id) => self.notices.dismiss(id),
            Msg::RetryElevation => self.command(Command::RelaunchElevated),
            Msg::StartService => {
                std::thread::spawn(|| {
                    let started = platform::run_elevated("--start-service", true) == platform::Elevated::Started;
                    post(move |model| {
                        if started {
                            model.initialize();
                        } else {
                            model.show_notice(
                                l10n::get("Notice_Service_Title"),
                                l10n::get("Notice_ServiceStartFailed"),
                                Severity::Error,
                                false,
                            );
                        }
                    });
                });
            }
            Msg::Fans(msg) => self.on_fans(msg),
            Msg::Lighting(msg) => self.on_lighting(msg),
            Msg::System(msg) => self.on_system(msg),
            Msg::Settings(msg) => self.on_settings(msg),
            Msg::DialogText(id, second, text) => self.dialogs.set_text(id, second, text),
            Msg::DialogClosed(id, result) => self.dialog_closed(id, result),
            Msg::AccentChanged => self.accent = AccentColors::read(),
        }
        true
    }
}

/// The application root: the model, and what lives as long as the app (the tray icon, the single-instance claim).
pub struct OpenSenseApp {
    model: Rc<RefCell<Model>>,
    tray: Option<Rc<TrayIcon>>,
    instance: Option<SingleInstance>,
    tooltip: String,
    /// Kept for its accent-colour change event.
    _ui_settings: Option<windows::UI::ViewManagement::UISettings>,
}

pub struct AppInput {
    pub options: LaunchOptions,
    pub instance: RefCell<Option<SingleInstance>>,
}

impl Application for OpenSenseApp {
    type Input = AppInput;
    type Message = Msg;

    fn create(input: &AppInput, context: &ApplicationContext<Self>) -> Self {
        SENDER.with(|sender| *sender.borrow_mut() = Some(context.sender()));
        if let Err(error) = ui_thread::init() {
            log::error!("Could not create the UI thread's mailbox: {error}");
        }
        if let Err(error) = crate::winui::install_app_resources(l10n::is_right_to_left(), l10n::current()) {
            log::error!("Could not add the app's resources: {error}");
        }

        let model = Rc::new(RefCell::new(Model::new(input.options.clone())));
        MODEL.with(|slot| *slot.borrow_mut() = Some(Rc::downgrade(&model)));
        let mut instance = input.instance.borrow_mut().take();
        if let Some(instance) = &mut instance {
            watch_instance(instance);
        }

        let menu_model = Rc::clone(&model);
        let theme_model = Rc::clone(&model);
        let tray = TrayIcon::new(TrayOptions {
            icon_path: crate::assets_dir().join("OpenSense.ico"),
            tooltip: "OpenSense".into(),
            right_to_left: l10n::is_right_to_left(),
            menu: Box::new(move || menu_model.borrow().tray_menu()),
            theme: Box::new(move || match theme_model.borrow().theme_setting() {
                1 => crate::winui::bindings::ElementTheme::Light,
                2 => crate::winui::bindings::ElementTheme::Dark,
                _ => crate::winui::bindings::ElementTheme::Default,
            }),
            on_activate: Box::new(|| send(Msg::ShowWindow)),
        });
        let tray = match tray {
            Ok(tray) => Some(Rc::new(tray)),
            Err(error) => {
                log::error!("Could not add the notification-area icon: {error}");
                None
            }
        };
        let balloon = tray.as_ref().map(|tray| {
            let tray = Rc::downgrade(tray);
            Box::new(move |title: &str, message: &str, warning: bool| {
                if let Some(tray) = tray.upgrade() {
                    tray.show_balloon(title, message, warning);
                }
            }) as Box<dyn Fn(&str, &str, bool)>
        });
        let installed = crate::updates::installer::detect_kind() == crate::updates::installer::InstallKind::Installer;
        crate::services::toasts::initialize(balloon, installed);

        if input.options.autostart {
            crate::shell::hidden_start::begin();
        }
        // The drawn controls follow Windows' accent colour, as WinUI's own do.
        let ui_settings = platform::watch_accent(|| {
            ui_thread::post(|| send(Msg::AccentChanged));
        });

        // A portable copy's sign-in task follows it when it was moved.
        crate::services::autostart::refresh();

        context.show_window("main");
        {
            let mut model = model.borrow_mut();
            model.start_updates();
            if model.user.current().ui.open_with_nitro_sense_key {
                crate::viewmodels::settings::start_nitro_sense_key();
            }
            crate::services::open_shortcut::on_pressed(|| send(Msg::ToggleWindow));
            crate::services::open_shortcut::set(model.user.current().ui.open_shortcut);
            model.initialize();
        }
        OpenSenseApp {
            model,
            tray,
            instance,
            tooltip: String::new(),
            _ui_settings: ui_settings,
        }
    }

    fn update(&mut self, msg: Msg, context: &ApplicationContext<Self>) {
        if !matches!(msg, Msg::FlushApp) {
            let mut model = self.model.borrow_mut();
            if model.apply_message(msg) {
                model.revision += 1;
            }
        }
        let commands = std::mem::take(&mut self.model.borrow_mut().commands);
        for command in commands {
            match command {
                Command::ShowWindow => self.show_window(context),
                Command::ToggleWindow => self.toggle_window(context),
                Command::Quit => self.quit(context),
                Command::Restart => {
                    // Let the new copy become the running instance once this one has exited.
                    self.instance = None;
                    let pid = std::process::id().to_string();
                    // Started directly, not through the shell, so it keeps this copy's rights.
                    platform::start_self(&["--page", "settings", "--wait", &pid]);
                    self.quit(context);
                }
                Command::RelaunchElevated => {
                    self.instance = None; // let the elevated copy become the running instance
                    let arguments = self.model.borrow().options.to_arguments();
                    if platform::run_elevated(&arguments, false) == platform::Elevated::Started {
                        self.quit(context);
                    } else {
                        let mut reclaimed = SingleInstance::claim();
                        if let Some(instance) = &mut reclaimed {
                            watch_instance(instance);
                        }
                        self.instance = reclaimed;
                    }
                }
            }
        }
        self.refresh_tray();
    }

    fn view(&self, _: &AppInput, _: &ApplicationViewContext<Self>) -> ApplicationView {
        let revision = self.model.borrow().revision;
        ApplicationView::new().window::<MainWindow>(
            "main",
            WindowInput {
                model: Rc::clone(&self.model),
                revision,
            },
        )
    }
}

fn watch_instance(instance: &mut SingleInstance) {
    instance.watch(
        || {
            ui_thread::post(|| send(Msg::ShowWindow));
        },
        || {
            ui_thread::post(|| send(Msg::Quit));
        },
    );
}

impl OpenSenseApp {
    fn show_window(&self, context: &ApplicationContext<Self>) {
        crate::shell::hidden_start::cancel();
        if let Some(hwnd) = self.model.borrow().hwnd {
            crate::shell::window_hooks::show(hwnd);
        }
        context.show_window("main");
    }

    /// Hides the window to the notification area when it is already open and in the foreground; otherwise opens and
    /// focuses it.
    fn toggle_window(&self, context: &ApplicationContext<Self>) {
        if let Some(hwnd) = self.model.borrow().hwnd
            && crate::shell::window_hooks::is_foreground(hwnd)
        {
            crate::shell::window_hooks::hide(hwnd);
            return;
        }
        self.show_window(context);
    }

    fn refresh_tray(&mut self) {
        let tooltip = self.model.borrow().tooltip();
        if tooltip != self.tooltip
            && let Some(tray) = &self.tray
        {
            tray.set_tooltip(&tooltip);
            self.tooltip = tooltip;
        }
    }

    /// Each part closes whatever the one before did: a hosted engine must still hand the fans back.
    fn quit(&mut self, context: &ApplicationContext<Self>) {
        {
            let mut model = self.model.borrow_mut();
            if model.exiting {
                return;
            }
            model.exiting = true;
        }
        crate::shell::window_hooks::set_exiting();
        crate::services::nitrosense_key::stop();
        crate::services::open_shortcut::set(None);
        crate::services::toasts::shutdown();
        self.tray = None;
        {
            let mut model = self.model.borrow_mut();
            model.session.shutdown(); // the service keeps control; a hosted engine hands the fans back
            model.user.flush();
        }
        self.instance = None;
        MODEL.with(|slot| slot.borrow_mut().take());
        ui_thread::shutdown();
        context.exit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_sync_updates_registered_model_and_handles_reentrant_borrow() {
        let model = Rc::new(RefCell::new(Model::new_for_test(LaunchOptions::default())));
        model.borrow_mut().shell.state = SessionState::Ready;
        model.borrow_mut().shell.lighting_available = true;
        MODEL.with(|slot| *slot.borrow_mut() = Some(Rc::downgrade(&model)));

        assert!(apply_sync(Msg::TogglePane));
        assert!(!model.borrow().shell.pane_open);

        assert!(apply_sync(Msg::Fans(FansMsg::CoolBoost(true))));
        assert!(model.borrow().fans.cool_boost);

        // If the model is currently borrowed, `apply_sync` returns `false` instead of panicking.
        {
            let _borrowed = model.borrow();
            assert!(!apply_sync(Msg::TogglePane));
        }

        MODEL.with(|slot| slot.borrow_mut().take());
        assert!(!apply_sync(Msg::TogglePane));
    }

    #[test]
    fn toggle_window_message_queues_toggle_command() {
        let mut model = Model::new_for_test(LaunchOptions::default());
        model.apply_message(Msg::ToggleWindow);
        assert_eq!(model.commands, vec![Command::ToggleWindow]);
    }

    #[test]
    fn telemetry_render_skips_when_hidden_or_on_non_telemetry_pages() {
        use opensense_contract::control::Telemetry;
        use opensense_contract::ipc::ServiceEvent;

        let mut model = Model::new_for_test(LaunchOptions::default());
        model.shell.state = SessionState::Ready;
        model.shell.fans_available = true;
        model.shell.lighting_available = true;

        let telemetry_event = |cpu_temp: f64| SessionEvent::Service {
            generation: 0,
            event: Box::new(ServiceEvent::TelemetryUpdated(Telemetry {
                cpu_temperature: Some(cpu_temp),
                ..Telemetry::default()
            })),
        };

        // Hidden window: updates model telemetry, skips render.
        model.window_visible = false;
        assert!(!model.on_session(telemetry_event(50.0)));
        assert_eq!(model.monitor.cpu_temperature(), Some(50.0));

        // Visible on Dashboard: renders.
        assert!(model.apply_message(Msg::WindowVisibility(true)));
        model.shell.page = Page::Dashboard;
        assert!(model.on_session(telemetry_event(55.0)));

        // Visible on Lighting or Settings: updates model telemetry, skips render.
        model.shell.page = Page::Lighting;
        assert!(!model.on_session(telemetry_event(60.0)));
        assert_eq!(model.monitor.cpu_temperature(), Some(60.0));

        model.shell.page = Page::Settings;
        assert!(!model.on_session(telemetry_event(65.0)));
        assert_eq!(model.monitor.cpu_temperature(), Some(65.0));

        // Visible on Fans or System: renders.
        model.shell.page = Page::Fans;
        assert!(model.on_session(telemetry_event(70.0)));
        model.shell.page = Page::System;
        assert!(model.on_session(telemetry_event(72.0)));
    }
}
