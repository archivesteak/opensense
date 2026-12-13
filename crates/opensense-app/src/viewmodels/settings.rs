//! The Settings page: app preferences, capability overrides, diagnostics and about. The preferences themselves (close
//! to tray, Fahrenheit, theme, the NitroSense key, the shortcut) are read from the user's settings where the page
//! shows them; this holds what comes from elsewhere and the page's own state.

use std::time::Duration;

use opensense_contract::bios::BiosAccess;
use opensense_contract::hardware::DeviceCapabilities;
use opensense_contract::lighting::LightingLocation;
use opensense_contract::settings::KeyShortcut;
use windows_reactor::VirtualKey;

use crate::app::{Model, post, schedule_after};
use crate::dialogs::DialogKind;
use crate::localization::{self as l10n, language, names};
use crate::notices::Severity;
use crate::services::{autostart, nitrosense_key, open_shortcut};
use crate::ui_thread;

/// How long the Copy button says "Copied".
const COPIED_FOR: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct SettingsViewModel {
    pub start_with_windows: bool,
    /// The shortcut button is waiting for a key.
    pub recording_shortcut: bool,
    /// The shortcut card's description: how to set one, or that another app has it.
    pub shortcut_taken: bool,
    /// 0 = follow Windows, then [`language::Available`] in order.
    pub language_index: usize,
    /// The chosen language isn't the one on screen until OpenSense restarts.
    pub language_restart_needed: bool,
    /// The firmware lists operating modes, so the user can switch them on or off.
    pub operating_modes_switch_available: bool,
    pub operating_modes_on: bool,
    pub operating_modes_description: String,
    /// A Sunrex per-key keyboard, which may have the MagForce keys' lights.
    pub mag_key_switch_available: bool,
    pub mag_key_on: bool,
    /// The BIOS has Acer's settings interface, so the user can allow changing its settings.
    pub bios_settings_available: bool,
    pub bios_settings_on: bool,
    pub dangerous_bios_settings_on: bool,
    pub laptop_model: String,
    pub bios_version: String,
    /// The serial number on the laptop's label; empty when Windows does not say.
    pub serial_number: String,
    /// Acer's SNID, worked out from the serial number; empty for a serial not in Acer's format.
    pub snid: String,
    pub temperature_sources: String,
    pub pawn_io_missing: bool,
    /// How this copy reaches the laptop, for the About section.
    pub mode_description: String,
    pub has_service_logs: bool,
    /// The Copy button says "Copied" (counts copies, so only the last one's timer puts the text back).
    pub copied: Option<u64>,
    copies: u64,
}

impl SettingsViewModel {
    /// The switch for the dangerous BIOS settings shows once the others are on.
    pub fn dangerous_bios_settings_available(&self) -> bool {
        self.bios_settings_available && self.bios_settings_on
    }

    /// The language picker's entries: "use system setting", then every translation by its own name.
    pub fn languages() -> Vec<String> {
        std::iter::once(l10n::get("Language_System").to_owned())
            .chain(language::Available.iter().map(|option| option.native_name.to_owned()))
            .collect()
    }

    pub fn theme_names() -> Vec<String> {
        ["Theme_System", "Theme_Light", "Theme_Dark"]
            .iter()
            .map(|key| l10n::get(key).to_owned())
            .collect()
    }

    pub fn version() -> String {
        crate::updates::github::Version::current().to_string()
    }
}

fn describe_operating_modes(detected: &DeviceCapabilities) -> String {
    let modes = if detected.firmware_operating_modes.is_empty() {
        &detected.operating_modes
    } else {
        &detected.firmware_operating_modes
    };
    let listed = modes
        .iter()
        .map(|mode| names::operating_mode(*mode))
        .collect::<Vec<_>>()
        .join(l10n::get("ListSeparator"));
    let alternative = l10n::get(if detected.firmware_cool_boost {
        "Settings_OperatingModes_CoolBoost"
    } else {
        "Settings_OperatingModes_Default"
    });
    let key = if detected.has_operating_modes() {
        "Settings_OperatingModes_Supported"
    } else {
        "Settings_OperatingModes_Unused"
    };
    l10n::format(key, &[&listed, &alternative])
}

fn is_modifier(key: VirtualKey) -> bool {
    // Control, Alt and Shift with their left and right keys, and both Windows keys.
    matches!(key.0, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

impl Model {
    /// Called once the device session is ready, and whenever it changes.
    pub fn attach_settings(&mut self) {
        self.cancel_shortcut_recording();
        let ui = self.user.current().ui.clone();
        let session = &self.session;
        let detected = session.detected();
        let vm = &mut self.settings;
        vm.start_with_windows = autostart::is_enabled();
        vm.recording_shortcut = false;
        vm.shortcut_taken = ui.open_shortcut.is_some() && !open_shortcut::is_set();
        vm.language_index = ui
            .language
            .as_deref()
            .and_then(|tag| language::Available.iter().position(|o| o.tag.eq_ignore_ascii_case(tag)))
            .map_or(0, |i| i + 1);

        vm.operating_modes_switch_available =
            !detected.firmware_operating_modes.is_empty() || detected.has_operating_modes();
        vm.operating_modes_on = session.capabilities().has_operating_modes();
        vm.operating_modes_description = describe_operating_modes(detected);
        vm.mag_key_switch_available = detected.mag_key_light.is_some();
        vm.mag_key_on = session
            .capabilities()
            .lights
            .iter()
            .any(|l| l.location == LightingLocation::MagKey);
        vm.bios_settings_available = session.capabilities().bios_settings;
        vm.bios_settings_on = session.settings().bios.enabled;
        vm.dangerous_bios_settings_on = session.settings().bios.dangerous;

        vm.laptop_model = session
            .device_name()
            .map_or_else(|| l10n::get("Settings_UnknownModel").to_owned(), str::to_owned);
        vm.bios_version = match session.bios_version() {
            Some(bios) => l10n::format("Settings_Bios", &[&bios]),
            None => l10n::get("Settings_BiosUnknown").to_owned(),
        };
        vm.serial_number = session.serial_number().unwrap_or_default().to_owned();
        vm.snid = opensense_core::hardware::system_info::snid(session.serial_number()).unwrap_or_default();
        let sources = session.temperature_sources();
        vm.temperature_sources = l10n::format(
            "Settings_SensorSources",
            &[
                &names::temperature_source(&sources.cpu),
                &names::temperature_source(&sources.gpu),
            ],
        );
        vm.pawn_io_missing = sources.pawn_io_missing();
        vm.mode_description = l10n::get(if session.is_portable {
            "Settings_Mode_Portable"
        } else {
            "Settings_Mode_Installed"
        })
        .to_owned();
        vm.has_service_logs = session.uses_service();
    }

    pub fn set_start_with_windows(&mut self, on: bool) {
        if on == self.settings.start_with_windows {
            return;
        }
        let result = if on {
            autostart::try_enable()
        } else {
            autostart::try_disable()
        };
        match result {
            Ok(()) => self.settings.start_with_windows = on,
            Err(error) => {
                self.show_notice(
                    l10n::get("Notice_Autostart_Title"),
                    l10n::format("Notice_AutostartFailed", &[&error.message()]),
                    Severity::Error,
                    false,
                );
            }
        }
    }

    pub fn set_open_with_nitro_sense_key(&mut self, on: bool) {
        if on == self.user.current().ui.open_with_nitro_sense_key {
            return;
        }
        self.update_user_settings(|s| s.ui.open_with_nitro_sense_key = on);
        if on {
            start_nitro_sense_key();
        } else {
            nitrosense_key::stop();
        }
    }

    /// The shortcut button: waits for the next key (pressing the current shortcut then records it rather than opening
    /// the window).
    pub fn record_shortcut(&mut self) {
        open_shortcut::set(None);
        self.settings.recording_shortcut = true;
    }

    pub fn cancel_shortcut_recording(&mut self) {
        if !self.settings.recording_shortcut {
            return;
        }
        self.settings.recording_shortcut = false;
        open_shortcut::set(self.user.current().ui.open_shortcut);
    }

    /// A key pressed while recording: any key, alone or with modifiers. A modifier on its own waits for the key it goes
    /// with; Esc on its own cancels.
    pub fn record_shortcut_key(&mut self, key: VirtualKey, control: bool, alt: bool, shift: bool, windows: bool) {
        if !self.settings.recording_shortcut || is_modifier(key) {
            return;
        }
        if key == VirtualKey::ESCAPE && !(control || alt || shift || windows) {
            self.cancel_shortcut_recording();
            return;
        }
        self.settings.recording_shortcut = false;
        self.apply_shortcut(Some(KeyShortcut {
            key: key.0 as i32,
            control,
            alt,
            shift,
            windows,
        }));
    }

    pub fn clear_shortcut(&mut self) {
        self.apply_shortcut(None);
    }

    fn apply_shortcut(&mut self, shortcut: Option<KeyShortcut>) {
        if open_shortcut::set(shortcut) {
            self.settings.shortcut_taken = false;
            self.update_user_settings(|s| s.ui.open_shortcut = shortcut);
        } else {
            // Another app has it: keep the one that worked.
            open_shortcut::set(self.user.current().ui.open_shortcut);
            self.settings.shortcut_taken = true;
        }
    }

    pub fn set_theme(&mut self, index: usize) {
        self.update_user_settings(|s| s.ui.theme = index as i32);
    }

    pub fn set_language(&mut self, index: usize) {
        if index == self.settings.language_index || index > language::Available.len() {
            return;
        }
        self.settings.language_index = index;
        let choice = index.checked_sub(1).map(|i| language::Available[i].tag.to_owned());
        self.settings.language_restart_needed = language::resolve(choice.as_deref()) != l10n::current();
        self.update_user_settings(|s| s.ui.language = choice);
    }

    pub fn set_operating_modes(&mut self, on: bool) {
        if on == self.settings.operating_modes_on {
            return;
        }
        self.settings.operating_modes_on = on;
        // Store a choice only where it differs from what this model does by default.
        let choice = (on != self.session.detected().has_operating_modes()).then_some(on);
        let mut overrides = self.session.settings().overrides;
        overrides.operating_modes = choice;
        self.session.set_overrides(overrides);
    }

    pub fn set_mag_key(&mut self, on: bool) {
        if on == self.settings.mag_key_on {
            return;
        }
        self.settings.mag_key_on = on;
        let detected = self
            .session
            .detected()
            .lights
            .iter()
            .any(|l| l.location == LightingLocation::MagKey);
        let mut overrides = self.session.settings().overrides;
        overrides.mag_key = (on != detected).then_some(on);
        self.session.set_overrides(overrides);
    }

    pub fn set_bios_settings(&mut self, on: bool) {
        if on == self.settings.bios_settings_on {
            return;
        }
        self.settings.bios_settings_on = on;
        // The dangerous ones only ever follow the others.
        if !on {
            self.settings.dangerous_bios_settings_on = false;
        }
        self.allow_bios_settings();
    }

    /// Switching the dangerous ones on asks twice; only after both questions does the switch reach the engine,
    /// otherwise it goes back off. Switching off asks nothing.
    pub fn set_dangerous_bios_settings(&mut self, on: bool) {
        if on == self.settings.dangerous_bios_settings_on {
            return;
        }
        self.settings.dangerous_bios_settings_on = on;
        if !on {
            self.allow_bios_settings();
            return;
        }
        self.dialogs.ask(DialogKind::DangerousBiosFirst, |model, answer| {
            if !answer.confirmed() {
                model.settings.dangerous_bios_settings_on = false;
                return;
            }
            model.dialogs.ask(DialogKind::DangerousBiosSecond, |model, answer| {
                if answer.confirmed() {
                    model.allow_bios_settings();
                } else {
                    model.settings.dangerous_bios_settings_on = false;
                }
            });
        });
    }

    /// The engine keeps this for every user of the laptop and turns down BIOS changes without it.
    fn allow_bios_settings(&mut self) {
        let enabled = self.settings.bios_settings_on;
        self.session.set_bios_access(BiosAccess {
            enabled,
            dangerous: enabled && self.settings.dangerous_bios_settings_on,
        });
        // The session has the new switches by now (its own change is not announced back), so the System page follows.
        self.attach_bios();
    }

    /// Copies the diagnostics; the button says so for a moment rather than a notice.
    pub fn copy_diagnostics(&mut self) {
        self.session.get_diagnostics(|text| {
            post(move |model| {
                if let Err(error) = crate::platform::copy_text(model.hwnd, &text) {
                    log::warn!("Could not copy the diagnostics: {error}");
                    return;
                }
                model.settings.copies += 1;
                let copy = model.settings.copies;
                model.settings.copied = Some(copy);
                schedule_after(ui_thread::TIMER_COPIED_RESET, COPIED_FOR, move |model| {
                    if model.settings.copied == Some(copy) {
                        model.settings.copied = None;
                    }
                });
            });
        });
    }

    pub fn open_logs(&mut self, service: bool) {
        let folder = if service {
            opensense_contract::settings::paths::machine_directory().join("logs")
        } else {
            crate::platform::local_app_data().join("OpenSense").join("logs")
        };
        if let Err(error) = std::fs::create_dir_all(&folder) {
            log::warn!("Could not create {}: {error}", folder.display());
        }
        crate::platform::open_with_shell(&folder, None);
    }
}

/// Listens for the NitroSense key, which opens or hides the window (UI thread).
pub fn start_nitro_sense_key() {
    nitrosense_key::start(|| crate::app::send(crate::app::Msg::ToggleWindow));
}
