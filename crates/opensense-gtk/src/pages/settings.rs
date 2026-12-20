//! Settings page: XDG autostart, Close to background, Theme, °C/°F, 36-language picker,
//! Laptop details (SN/SNID, sensors), Capability Overrides (Operating modes, MagKey),
//! BIOS Access switches (double-confirmed dangerous switch), Diagnostics copy, Logs, Service status & About.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use opensense_contract::lighting::LightingLocation;
use opensense_contract::settings::UserSettings;

use crate::autostart;
use crate::localization::{self as l10n, language_list, names};
use crate::pages::{Action, ActionFn, clear_box};
use crate::session::Session;

pub struct SettingsPage {
    scroll: gtk4::ScrolledWindow,
    content: gtk4::Box,
    copy_content: RefCell<Option<adw::ButtonContent>>,
    syncing: Rc<Cell<bool>>,
    on_action: ActionFn,
}

impl SettingsPage {
    pub fn new(on_action: ActionFn) -> Self {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(22)
            .build();
        content.add_css_class("page-scroll-content");

        let clamp = adw::Clamp::builder()
            .maximum_size(840)
            .tightening_threshold(600)
            .child(&content)
            .build();

        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&clamp)
            .build();

        Self {
            scroll,
            content,
            copy_content: RefCell::new(None),
            syncing: Rc::new(Cell::new(false)),
            on_action,
        }
    }

    pub fn widget(&self) -> &gtk4::ScrolledWindow {
        &self.scroll
    }

    pub fn set_copied(&self, copied: bool) {
        if let Some(content) = self.copy_content.borrow().as_ref() {
            content.set_icon_name(if copied {
                "object-select-symbolic"
            } else {
                "edit-copy-symbolic"
            });
            content.set_label(l10n::get(if copied {
                "Settings_Copied"
            } else {
                "Settings_Copy/Content"
            }));
        }
    }

    pub fn rebuild(&self, session: &Session, user: &UserSettings, lang_restart_needed: bool) {
        clear_box(&self.content);
        self.syncing.set(true);

        // Startup & Background
        let startup_group = adw::PreferencesGroup::builder()
            .title(l10n::get("Settings_Startup/Text"))
            .build();

        let autostart_row = adw::SwitchRow::builder()
            .title("Start automatically on login")
            .subtitle(autostart::autostart_path().display().to_string())
            .active(autostart::is_enabled())
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            autostart_row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetAutostart(r.is_active()));
                }
            });
        }
        startup_group.add(&autostart_row);

        let bg_row = adw::SwitchRow::builder()
            .title(l10n::get("Settings_CloseToTray/Header"))
            .subtitle("Leaves OpenSense running in the background so fan curves and shortcuts stay active.")
            .active(user.ui.close_to_tray)
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            bg_row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetCloseToBackground(r.is_active()));
                }
            });
        }
        startup_group.add(&bg_row);
        self.content.append(&startup_group);

        // Appearance
        let appearance_group = adw::PreferencesGroup::builder()
            .title(l10n::get("Settings_Appearance/Text"))
            .build();

        let lang_items = language_list();
        let lang_refs: Vec<&str> = lang_items.iter().map(String::as_str).collect();
        let lang_model = gtk4::StringList::new(&lang_refs);
        let lang_idx = user
            .ui
            .language
            .as_deref()
            .and_then(|tag| {
                l10n::AVAILABLE
                    .iter()
                    .position(|o| o.tag.eq_ignore_ascii_case(tag))
            })
            .map_or(0, |i| i + 1) as u32;
        let lang_row = adw::ComboRow::builder()
            .title(l10n::get("Settings_Language/Header"))
            .model(&lang_model)
            .selected(lang_idx)
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            lang_row.connect_selected_notify(move |r| {
                if !sync.get() {
                    let choice = (r.selected() as usize)
                        .checked_sub(1)
                        .and_then(|i| l10n::AVAILABLE.get(i))
                        .map(|o| o.tag.to_owned());
                    act(Action::SetLanguage(choice));
                }
            });
        }
        appearance_group.add(&lang_row);

        if lang_restart_needed {
            let banner = adw::Banner::builder()
                .title(l10n::get("Settings_LanguageRestart/Message"))
                .revealed(true)
                .build();
            self.content.append(&banner);
        }

        let theme_model = gtk4::StringList::new(&[
            l10n::get("Theme_System"),
            l10n::get("Theme_Light"),
            l10n::get("Theme_Dark"),
        ]);
        let theme_row = adw::ComboRow::builder()
            .title(l10n::get("Settings_Theme/Header"))
            .model(&theme_model)
            .selected(user.ui.theme.clamp(0, 2) as u32)
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            theme_row.connect_selected_notify(move |r| {
                if !sync.get() {
                    act(Action::SetTheme(r.selected() as i32));
                }
            });
        }
        appearance_group.add(&theme_row);

        let fahr_row = adw::SwitchRow::builder()
            .title(l10n::get("Settings_Fahrenheit/Header"))
            .active(user.ui.use_fahrenheit)
            .build();
        {
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            fahr_row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetFahrenheit(r.is_active()));
                }
            });
        }
        appearance_group.add(&fahr_row);
        self.content.append(&appearance_group);

        // Laptop & Overrides & BIOS Access
        let laptop_group = adw::PreferencesGroup::builder()
            .title(l10n::get("Settings_Laptop/Text"))
            .build();

        let model_name = session
            .device_name()
            .unwrap_or_else(|| l10n::get("Settings_UnknownModel"));
        let bios_ver = match session.bios_version() {
            Some(v) => l10n::format("Settings_Bios", &[&v]),
            None => l10n::get("Settings_BiosUnknown").to_owned(),
        };
        let laptop_exp = adw::ExpanderRow::builder()
            .title(model_name)
            .subtitle(bios_ver)
            .build();
        let laptop_icon = gtk4::Image::builder()
            .icon_name("computer-symbolic")
            .valign(gtk4::Align::Center)
            .build();
        laptop_exp.add_prefix(&laptop_icon);
        let conn_badge = connection_badge(session.connected());
        laptop_exp.add_suffix(&conn_badge);
        if let Some(sn) = session.serial_number().filter(|s| !s.is_empty()) {
            let sn_row = adw::ActionRow::builder().title("SN").subtitle(sn).build();
            sn_row.set_subtitle_selectable(true);
            laptop_exp.add_row(&sn_row);
            if let Some(snid) = autostart::snid(Some(sn)) {
                let snid_row = adw::ActionRow::builder().title("SNID").subtitle(snid).build();
                snid_row.set_subtitle_selectable(true);
                laptop_exp.add_row(&snid_row);
            }
        }
        laptop_group.add(&laptop_exp);

        let sources = session.temperature_sources();
        let src_text = l10n::format(
            "Settings_SensorSources",
            &[
                &names::temperature_source(&sources.cpu),
                &names::temperature_source(&sources.gpu),
            ],
        );
        let sensors_row = adw::ActionRow::builder()
            .title(l10n::get("Settings_Sensors/Header"))
            .subtitle(src_text)
            .build();
        laptop_group.add(&sensors_row);

        let detected = session.detected();
        let caps = session.capabilities();

        if !detected.firmware_operating_modes.is_empty() || detected.has_operating_modes() {
            let modes = if detected.firmware_operating_modes.is_empty() {
                &detected.operating_modes
            } else {
                &detected.firmware_operating_modes
            };
            let listed = modes
                .iter()
                .map(|m| names::operating_mode(*m))
                .collect::<Vec<_>>()
                .join(l10n::get("ListSeparator"));
            let alt = l10n::get(if detected.firmware_cool_boost {
                "Settings_OperatingModes_CoolBoost"
            } else {
                "Settings_OperatingModes_Default"
            });
            let key = if detected.has_operating_modes() {
                "Settings_OperatingModes_Supported"
            } else {
                "Settings_OperatingModes_Unused"
            };
            let row = adw::SwitchRow::builder()
                .title(l10n::get("Settings_OperatingModes/Header"))
                .subtitle(l10n::format(key, &[&listed, &alt]))
                .active(caps.has_operating_modes())
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetOperatingModesOverride(r.is_active()));
                }
            });
            laptop_group.add(&row);
        }

        if detected.mag_key_light.is_some() {
            let mag_on = caps.lights.iter().any(|l| l.location == LightingLocation::MagKey);
            let row = adw::SwitchRow::builder()
                .title(l10n::get("Settings_MagKey/Header"))
                .subtitle(l10n::get("Settings_MagKey/Description"))
                .active(mag_on)
                .build();
            let sync = Rc::clone(&self.syncing);
            let act = Rc::clone(&self.on_action);
            row.connect_active_notify(move |r| {
                if !sync.get() {
                    act(Action::SetMagKeyOverride(r.is_active()));
                }
            });
            laptop_group.add(&row);
        }

        if caps.bios_settings {
            let access = session.settings().bios;
            let bios_row = adw::SwitchRow::builder()
                .title(l10n::get("Settings_BiosSettings/Header"))
                .subtitle(l10n::get("Settings_BiosSettings/Description"))
                .active(access.enabled)
                .build();
            {
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                bios_row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::SetBiosEnabled(r.is_active()));
                    }
                });
            }
            laptop_group.add(&bios_row);

            if access.enabled {
                let danger_row = adw::SwitchRow::builder()
                    .title(l10n::get("Settings_DangerousBiosSettings/Header"))
                    .subtitle(l10n::get("Settings_DangerousBiosSettings/Description"))
                    .active(access.dangerous)
                    .build();
                let sync = Rc::clone(&self.syncing);
                let act = Rc::clone(&self.on_action);
                danger_row.connect_active_notify(move |r| {
                    if !sync.get() {
                        act(Action::RequestDangerousBios(r.is_active()));
                    }
                });
                laptop_group.add(&danger_row);
            }
        }
        self.content.append(&laptop_group);

        // Troubleshooting & Service status
        let diag_group = adw::PreferencesGroup::builder()
            .title(l10n::get("Settings_Troubleshooting/Text"))
            .build();

        let status_label = if session.connected() {
            format!("Connected · {}", session.socket_path().display())
        } else {
            format!("Disconnected · {}", session.socket_path().display())
        };
        let service_row = adw::ActionRow::builder()
            .title(l10n::get("Notice_Service_Title"))
            .subtitle(status_label)
            .build();
        service_row.set_subtitle_selectable(true);
        let service_icon = gtk4::Image::builder()
            .icon_name(if session.connected() {
                "network-wired-symbolic"
            } else {
                "network-offline-symbolic"
            })
            .valign(gtk4::Align::Center)
            .build();
        service_row.add_prefix(&service_icon);
        diag_group.add(&service_row);

        let diag_row = adw::ActionRow::builder()
            .title(l10n::get("Settings_Diagnostics/Header"))
            .subtitle(l10n::get("Settings_Diagnostics/Description"))
            .build();
        let copy_content = adw::ButtonContent::builder()
            .icon_name("edit-copy-symbolic")
            .label(l10n::get("Settings_Copy/Content"))
            .build();
        let copy_btn = gtk4::Button::builder()
            .child(&copy_content)
            .valign(gtk4::Align::Center)
            .build();
        copy_btn.add_css_class("pill");
        {
            let act = Rc::clone(&self.on_action);
            copy_btn.connect_clicked(move |_| act(Action::CopyDiagnostics));
        }
        diag_row.add_suffix(&copy_btn);
        *self.copy_content.borrow_mut() = Some(copy_content);
        diag_group.add(&diag_row);

        let logs_row = adw::ActionRow::builder()
            .title(l10n::get("Settings_AppLogs/Content"))
            .subtitle("Open the folder containing OpenSense desktop logs.")
            .activatable(true)
            .build();
        let logs_icon = gtk4::Image::builder()
            .icon_name("folder-open-symbolic")
            .valign(gtk4::Align::Center)
            .build();
        logs_icon.add_css_class("dim-label");
        logs_row.add_suffix(&logs_icon);
        {
            let act = Rc::clone(&self.on_action);
            logs_row.connect_activated(move |_| act(Action::OpenLogs));
        }
        diag_group.add(&logs_row);
        self.content.append(&diag_group);

        // About
        let about_group = adw::PreferencesGroup::builder()
            .title(l10n::get("Settings_About/Text"))
            .build();
        let version = env!("CARGO_PKG_VERSION");
        let engine_ver = session.engine_version();
        let ver_text = if engine_ver.is_empty() {
            l10n::format("Settings_Version", &[&version])
        } else {
            format!("{} (daemon {engine_ver})", l10n::format("Settings_Version", &[&version]))
        };
        let about_row = adw::ActionRow::builder()
            .title("OpenSense")
            .subtitle(l10n::get("Settings_AboutOpenSense/Description"))
            .build();
        let ver_badge = gtk4::Label::builder()
            .label(format!("v{version}"))
            .valign(gtk4::Align::Center)
            .build();
        ver_badge.add_css_class("status-badge");
        ver_badge.add_css_class("numeric");
        about_row.add_suffix(&ver_badge);
        about_group.add(&about_row);

        let ver_row = adw::ActionRow::builder()
            .title("Version")
            .subtitle(ver_text)
            .build();
        ver_row.set_subtitle_selectable(true);
        about_group.add(&ver_row);

        let repo_row = adw::ActionRow::builder()
            .title("Source code")
            .subtitle("github.com/archivesteak/opensense")
            .activatable(true)
            .build();
        let repo_icon = gtk4::Image::builder()
            .icon_name("go-next-symbolic")
            .valign(gtk4::Align::Center)
            .build();
        repo_icon.add_css_class("dim-label");
        repo_row.add_suffix(&repo_icon);
        repo_row.connect_activated(|_| {
            let launcher = gtk4::UriLauncher::new("https://github.com/archivesteak/opensense");
            launcher.launch(gtk4::Window::NONE, gtk4::gio::Cancellable::NONE, |_| {});
        });
        about_group.add(&repo_row);

        let legal_row = adw::ActionRow::builder()
            .subtitle(l10n::get("Settings_Trademarks/Text"))
            .build();
        about_group.add(&legal_row);
        self.content.append(&about_group);

        self.syncing.set(false);
    }
}

fn connection_badge(connected: bool) -> gtk4::Label {
    let badge = gtk4::Label::builder()
        .label(if connected { "Connected" } else { "Disconnected" })
        .valign(gtk4::Align::Center)
        .margin_end(6)
        .build();
    badge.add_css_class("status-badge");
    if connected {
        badge.add_css_class("status-badge-ok");
    } else {
        badge.add_css_class("status-badge-warn");
    }
    badge
}
