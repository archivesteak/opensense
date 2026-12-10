//! The BIOS's own settings (Acer's settings interface, from the 2025 Predators on), on the System page once the user has
//! allowed changing them in Settings (C#'s `BiosSettingsViewModel`). The engine keeps and checks that permission; this
//! only shows what it will take.

use opensense_contract::bios::{self, BiosChangeResult, BiosRisk, BiosSetting, BiosSettingKind};

use crate::app::{Model, post};
use crate::dialogs::DialogKind;
use crate::localization::{self as l10n, names};
use crate::notices::Severity;
use crate::session::Session;

/// One BIOS setting: a switch, a choice between the values the BIOS lists, or a password to set.
pub struct BiosRow {
    /// The name as the BIOS gives it.
    pub name: String,
    pub risk: BiosRisk,
    pub options: Vec<String>,
    pub is_password: bool,
    /// Disabled or Enabled: a switch, as the BIOS setup's own "Disabled / Enabled" choices are.
    pub is_switch: bool,
    /// The value the BIOS holds.
    current: String,
}

impl BiosRow {
    fn new(setting: &BiosSetting) -> Self {
        let is_password = setting.kind == BiosSettingKind::Password;
        let has = |value: &str| setting.options.iter().any(|o| o == value);
        Self {
            name: setting.name.clone(),
            risk: setting.risk,
            options: setting.options.clone(),
            is_password,
            is_switch: !is_password && setting.options.len() == 2 && has("Disabled") && has("Enabled"),
            current: setting.current.clone(),
        }
    }

    pub fn is_choice(&self) -> bool {
        !self.is_password && !self.is_switch
    }

    pub fn is_on(&self) -> bool {
        self.current == "Enabled"
    }

    /// The option shown as selected; none when the BIOS holds a value it doesn't list.
    pub fn selected(&self) -> Option<usize> {
        self.options.iter().position(|o| *o == self.current)
    }

    /// The same setting with the same values to pick from (only its value may differ).
    fn matches(&self, setting: &BiosSetting) -> bool {
        self.name == setting.name
            && self.is_password == (setting.kind == BiosSettingKind::Password)
            && self.options == setting.options
    }
}

pub struct BiosSettingsViewModel {
    pub rows: Vec<BiosRow>,
    /// The BIOS has the interface and the user allowed BIOS settings (in Settings).
    pub available: bool,
    /// The dangerous settings and loading defaults can be used too.
    pub dangerous_allowed: bool,
    /// The expander is open: the settings are read from the BIOS each time it opens.
    pub expanded: bool,
    pub status: String,
    /// A change is waiting for the laptop to start again.
    pub restart_pending: bool,
    /// The BIOS is being read or written.
    pub busy: bool,
    /// The BIOS supervisor password, once the BIOS asked for it: kept only while the app runs.
    password: String,
    access: bios::BiosAccess,
}

impl Default for BiosSettingsViewModel {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            available: false,
            dangerous_allowed: false,
            expanded: false,
            status: l10n::get("Bios_StatusIdle").into(),
            restart_pending: false,
            busy: false,
            password: String::new(),
            access: bios::BiosAccess::default(),
        }
    }
}

impl BiosSettingsViewModel {
    /// Loading defaults changes everything at once, so it belongs to the dangerous settings.
    pub fn defaults_available(&self) -> bool {
        self.dangerous_allowed && !self.busy
    }

    /// The user's switches allow changing `row`, and the BIOS is not busy.
    pub fn can_change(&self, row: &BiosRow) -> bool {
        self.access.allows(row.risk) && !self.busy
    }

    /// Why `row` is set apart, when it is a dangerous one.
    pub fn description(&self, row: &BiosRow) -> &'static str {
        match row.risk {
            BiosRisk::Dangerous if self.access.allows(row.risk) => l10n::get("Bios_Dangerous"),
            BiosRisk::Dangerous => l10n::get("Bios_DangerousLocked"),
            _ => "",
        }
    }

    fn attach(&mut self, session: &Session) {
        self.access = session.settings().bios;
        self.available = session.capabilities().bios_settings && self.access.enabled;
        self.dangerous_allowed = self.access.dangerous;
        if !self.available {
            self.rows.clear();
            self.expanded = false;
            self.password.clear();
            self.status = l10n::get("Bios_StatusIdle").into();
        }
    }

    /// Puts `settings` on show: the rows stay as they are (and where they are) when nothing but values changed.
    fn show(&mut self, settings: &[BiosSetting]) {
        if self.rows.len() == settings.len()
            && self
                .rows
                .iter()
                .zip(settings)
                .all(|(row, setting)| row.matches(setting))
        {
            for (row, setting) in self.rows.iter_mut().zip(settings) {
                row.current = setting.current.clone();
            }
        } else {
            self.rows = settings.iter().map(BiosRow::new).collect();
        }
        self.status = if settings.is_empty() {
            l10n::get("Bios_StatusNone").into()
        } else {
            l10n::format("Bios_StatusCount", &[&settings.len()])
        };
    }
}

/// What a change sends, with the password to give.
type Send = std::rc::Rc<dyn Fn(&Session, String, Box<dyn FnOnce(BiosChangeResult) + std::marker::Send>)>;
/// What follows a change once the BIOS has answered (on the UI thread).
type Done = Box<dyn FnOnce(&mut Model, BiosChangeResult)>;

impl Model {
    pub(crate) fn attach_bios(&mut self) {
        self.bios.attach(&self.session);
    }

    pub(crate) fn set_bios_expanded(&mut self, expanded: bool) {
        if expanded == self.bios.expanded {
            return;
        }
        self.bios.expanded = expanded;
        if !expanded || !self.bios.available || self.bios.busy {
            return;
        }
        self.bios.busy = true;
        self.bios.status = l10n::get("Bios_StatusReading").into();
        self.session.read_bios_settings(|settings| {
            post(move |model| {
                model.bios.show(&settings);
                model.bios.busy = false;
            })
        });
    }

    /// Sets the row to `value`; it goes back to what the BIOS holds if that does not work.
    pub(crate) fn change_bios_setting(&mut self, index: usize, value: String) {
        let vm = &self.bios;
        let Some(row) = vm.rows.get(index) else { return };
        if vm.busy || row.current == value || !vm.can_change(row) {
            return;
        }
        let (name, dangerous) = (row.name.clone(), row.risk == BiosRisk::Dangerous);
        let question = DialogKind::BiosDanger {
            name: name.clone(),
            value: value.clone(),
        };
        self.bios.busy = true;
        let send_change = move |model: &mut Model| {
            let (name_sent, value_sent) = (name.clone(), value.clone());
            let send: Send = std::rc::Rc::new(move |session, password, done| {
                session.set_bios_setting(name_sent.clone(), value_sent.clone(), password, done)
            });
            model.send_bios(send, move |model, result| {
                if bios::succeeded(result) {
                    if let Some(row) = model.bios.rows.iter_mut().find(|r| r.name == name) {
                        row.current = value;
                    }
                    model.bios.restart_pending = true;
                    model.reload_bios();
                } else {
                    model.bios.busy = false;
                    model.report_bios(result);
                }
            });
        };
        if dangerous {
            self.dialogs.ask(question, move |model, answer| {
                if answer.confirmed() {
                    send_change(model);
                } else {
                    model.bios.busy = false;
                }
            });
        } else {
            send_change(self);
        }
    }

    pub(crate) fn set_bios_password(&mut self, index: usize) {
        let Some(row) = self.bios.rows.get(index) else { return };
        if self.bios.busy {
            return;
        }
        let name = row.name.clone();
        let max_length = usize::try_from(self.session.capabilities().bios_password_max_length).unwrap_or(0);
        self.dialogs.ask(
            DialogKind::NewBiosPassword {
                setting: name.clone(),
                max_length,
            },
            move |model, answer| {
                if !answer.confirmed() {
                    return;
                }
                let new_password = answer.first;
                // Typing it twice is not saving it: nothing goes to the BIOS until the user says so.
                model.dialogs.ask(
                    DialogKind::BiosPasswordSave { setting: name.clone() },
                    move |model, answer| {
                        if !answer.confirmed() || model.bios.busy {
                            return;
                        }
                        model.bios.busy = true;
                        let (name_sent, value_sent) = (name.clone(), new_password.clone());
                        let send: Send = std::rc::Rc::new(move |session, password, done| {
                            session.set_bios_setting(name_sent.clone(), value_sent.clone(), password, done)
                        });
                        model.send_bios(send, move |model, result| {
                            model.bios.busy = false;
                            if !bios::succeeded(result) {
                                model.report_bios(result);
                                return;
                            }
                            // The supervisor password is the one every later change has to give.
                            if name.eq_ignore_ascii_case(bios::SUPERVISOR_PASSWORD) {
                                model.bios.password = new_password;
                            }
                            model.bios.restart_pending = true;
                            model.show_notice(
                                l10n::get("Notice_Bios_Title"),
                                l10n::get("Notice_BiosPasswordSet"),
                                Severity::Success,
                                false,
                            );
                        });
                    },
                );
            },
        );
    }

    /// Takes a BIOS password away by setting it to nothing, without a question of its own. The BIOS doesn't say whether
    /// one is set, so this is offered either way. It goes out with the password the user typed earlier (the one just set,
    /// or the one given for an earlier change); only when the BIOS wants another, as after a restart, is the user asked.
    pub(crate) fn remove_bios_password(&mut self, index: usize) {
        let Some(row) = self.bios.rows.get(index) else { return };
        if self.bios.busy {
            return;
        }
        let name = row.name.clone();
        self.bios.busy = true;
        let name_sent = name.clone();
        let send: Send = std::rc::Rc::new(move |session, password, done| {
            session.set_bios_setting(name_sent.clone(), String::new(), password, done)
        });
        self.send_bios(send, move |model, result| {
            model.bios.busy = false;
            if !bios::succeeded(result) {
                model.report_bios(result);
                return;
            }
            if name.eq_ignore_ascii_case(bios::SUPERVISOR_PASSWORD) {
                model.bios.password.clear();
            }
            model.bios.restart_pending = true;
            model.show_notice(
                l10n::get("Notice_Bios_Title"),
                l10n::get("Notice_BiosPasswordRemoved"),
                Severity::Success,
                false,
            );
        });
    }

    pub(crate) fn load_bios_defaults(&mut self, user: bool) {
        if self.bios.busy || !self.bios.dangerous_allowed {
            return;
        }
        self.dialogs
            .ask(DialogKind::BiosDefaults { user }, move |model, answer| {
                if !answer.confirmed() || model.bios.busy {
                    return;
                }
                model.bios.busy = true;
                let send: Send = std::rc::Rc::new(move |session, password, done| {
                    if user {
                        session.load_bios_user_defaults(password, done)
                    } else {
                        session.load_bios_defaults(password, done)
                    }
                });
                model.send_bios(send, |model, result| {
                    if bios::succeeded(result) {
                        model.bios.restart_pending = true;
                        model.reload_bios();
                    } else {
                        model.bios.busy = false;
                        model.report_bios(result);
                    }
                });
            });
    }

    /// What the BIOS holds after a change; the rows stay as they are when it can't be read. Ends the busy spell.
    fn reload_bios(&mut self) {
        self.session.read_bios_settings(|settings| {
            post(move |model| {
                if !settings.is_empty() {
                    model.bios.show(&settings);
                }
                model.bios.busy = false;
            })
        });
    }

    /// Sends with the password the BIOS last accepted; where it wants another, asks until the user gives up. A password
    /// the BIOS turns down is forgotten.
    fn send_bios(&mut self, send: Send, done: impl FnOnce(&mut Model, BiosChangeResult) + 'static) {
        self.send_bios_with(send, false, Box::new(done));
    }

    fn send_bios_with(&mut self, send: Send, wrong: bool, done: Done) {
        let password = self.bios.password.clone();
        // The answer comes on another thread; what follows stays here, on the UI thread, until it does.
        let parked = crate::ui_thread::Parked::new((send.clone(), done));
        send(
            &self.session,
            password,
            Box::new(move |result| {
                post(move |model| {
                    let (send, done) = parked.take();
                    if result != BiosChangeResult::WrongPassword {
                        done(model, result);
                        return;
                    }
                    model
                        .dialogs
                        .ask(DialogKind::BiosPassword { wrong }, move |model, answer| {
                            if answer.confirmed() {
                                model.bios.password = answer.first;
                                model.send_bios_with(send, true, done);
                            } else {
                                model.bios.password.clear();
                                done(model, BiosChangeResult::WrongPassword);
                            }
                        });
                })
            }),
        );
    }

    fn report_bios(&mut self, result: BiosChangeResult) {
        // Turning down the password prompt is an answer, not a failure.
        let message = names::bios_problem(result);
        if !message.is_empty() {
            self.show_notice(l10n::get("Notice_Bios_Title"), message, Severity::Error, false);
        }
    }
}
