//! Update checks against GitHub Releases, scheduled like Prism Launcher's: once a day, remembered across restarts, with
//! "skip this version". The daily check offers an update in a banner over the pages; a check asked for in Settings
//! answers in that card, which opens to show the update. Both show download progress.

use std::time::Duration;

use opensense_contract::settings::UserSettings;
use opensense_contract::{DateTime, DateTimeOffset};

use crate::app::{Command, Model, post, schedule_after};
use crate::format;
use crate::localization as l10n;
use crate::ui_thread;
use crate::updates::github::{
    AvailableUpdate, GitHubUpdater, InstallKind, UpdateError, VerificationFailure, Version, is_https_url,
    is_safe_asset_name, repository,
};
use crate::updates::http::WindowsHttp;
use crate::updates::installer;

const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Backoff after a failed update check (repeated failures fall back to `CHECK_INTERVAL`).
const FAILURE_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

/// Let the app finish starting before the first check of the day.
const STARTUP_DELAY: Duration = Duration::from_secs(15);

pub struct UpdateViewModel {
    pub kind: InstallKind,
    pub available: Option<AvailableUpdate>,
    /// The banner over the pages, for updates the daily check found; closing it means "later".
    pub banner_open: bool,
    /// The update card in Settings is open.
    pub details_open: bool,
    /// Why the last attempt to install did not go ahead; shown instead of the hint.
    pub install_problem: Option<String>,
    pub is_checking: bool,
    pub is_downloading: bool,
    pub download_progress: f64,
    /// One line for the Settings page.
    pub status: String,
    /// Counts schedules, so only the latest timer checks.
    schedule: u64,
    /// Consecutive failed update checks, used to back off retries.
    consecutive_failures: u32,
}

impl UpdateViewModel {
    pub fn new(user: &UserSettings) -> Self {
        Self {
            kind: installer::detect_kind(),
            available: None,
            banner_open: false,
            details_open: false,
            install_problem: None,
            is_checking: false,
            is_downloading: false,
            download_progress: 0.0,
            status: last_check_text(user),
            schedule: 0,
            consecutive_failures: 0,
        }
    }

    pub fn current_version_text() -> String {
        format!("OpenSense {}", Version::current())
    }

    pub fn can_check(&self) -> bool {
        !self.is_checking && !self.is_downloading
    }

    pub fn can_install(&self) -> bool {
        self.available.is_some() && !self.is_downloading
    }

    pub fn banner_title(&self) -> String {
        self.available
            .as_ref()
            .map(|u| l10n::format("Update_BannerTitle", &[&u.version]))
            .unwrap_or_default()
    }

    pub fn banner_message(&self) -> String {
        let Some(update) = &self.available else {
            return String::new();
        };
        if self.is_downloading {
            l10n::format(
                "Update_Downloading",
                &[&format::percent(Some(self.download_progress * 100.0))],
            )
        } else if let Some(problem) = &self.install_problem {
            problem.clone()
        } else if update.asset.is_none() {
            l10n::get("Update_NoAsset").to_owned()
        } else {
            l10n::get(if self.kind == InstallKind::Installer {
                "Update_InstallerHint"
            } else {
                "Update_PortableHint"
            })
            .to_owned()
        }
    }
}

fn last_check_text(user: &UserSettings) -> String {
    match user.updates.last_check {
        Some(last) => l10n::format("Update_LastChecked", &[&format::short_date_time(DateTime::from(last))]),
        None => l10n::get("Update_NotChecked").to_owned(),
    }
}

fn updater() -> Result<GitHubUpdater<WindowsHttp>, UpdateError> {
    Ok(GitHubUpdater::new(
        WindowsHttp::new()?,
        repository(),
        Version::current(),
    ))
}

enum Installed {
    Started,
    Cancelled,
}

impl Model {
    /// Starts the daily schedule.
    pub fn start_updates(&mut self) {
        self.schedule_update_check(None);
    }

    pub fn set_check_automatically(&mut self, on: bool) {
        if on == self.user.current().updates.check_automatically {
            return;
        }
        self.update_user_settings(|s| s.updates.check_automatically = on);
        self.schedule_update_check(None);
    }

    fn schedule_update_check(&mut self, override_wait: Option<Duration>) {
        self.updates.schedule += 1;
        let schedule = self.updates.schedule;
        let settings = &self.user.current().updates;
        if !settings.check_automatically {
            ui_thread::cancel_timer(ui_thread::TIMER_UPDATE_CHECK);
            return;
        }
        let wait = override_wait.unwrap_or_else(|| {
            let due = settings.last_check.map(|last| DateTime::from(last).0);
            due.and_then(|due| {
                let elapsed = jiff::Timestamp::now().duration_since(due);
                Duration::try_from(elapsed).ok()
            })
            .map_or(Duration::ZERO, |elapsed| CHECK_INTERVAL.saturating_sub(elapsed))
            .max(STARTUP_DELAY)
        });
        log::debug!("Next update check in {wait:?}");
        schedule_after(ui_thread::TIMER_UPDATE_CHECK, wait, move |model| {
            if model.updates.schedule == schedule {
                model.check_updates(false);
            }
        });
    }

    /// Looks for a newer release; one asked for in Settings answers there, the daily one in the banner.
    pub fn check_updates(&mut self, user_initiated: bool) {
        if !self.updates.can_check() {
            return;
        }
        self.updates.is_checking = true;
        self.updates.status = l10n::get("Update_Checking").to_owned();
        let kind = self.updates.kind;
        std::thread::spawn(move || {
            let result = updater().and_then(|updater| updater.check(kind));
            post(move |model| model.update_checked(result, user_initiated));
        });
    }

    fn update_checked(&mut self, result: Result<Option<AvailableUpdate>, UpdateError>, user_initiated: bool) {
        self.updates.is_checking = false;
        match result {
            Ok(update) => {
                self.updates.consecutive_failures = 0;
                self.update_user_settings(|s| s.updates.last_check = Some(DateTimeOffset::now()));
                let last_check = last_check_text(self.user.current());
                match update {
                    None => {
                        self.updates.available = None;
                        self.updates.banner_open = false;
                        self.updates.status = l10n::format("Update_UpToDate", &[&last_check]);
                    }
                    // Automatic checks respect "skip this version"; asking explicitly always shows it.
                    Some(update)
                        if !user_initiated
                            && self.user.current().updates.skipped_version.as_deref() == Some(update.tag.as_str()) =>
                    {
                        self.updates.status = l10n::format("Update_Skipped", &[&update.version, &last_check]);
                    }
                    Some(update) => {
                        log::info!("Update available: {}", update.tag);
                        self.updates.status = l10n::format("Update_Available", &[&update.version, &last_check]);
                        self.updates.available = Some(update);
                        self.updates.install_problem = None;
                        self.updates.details_open = true;
                        // Asked for in Settings: the card there opens instead.
                        self.updates.banner_open = !user_initiated;
                        if !user_initiated && !self.window_visible {
                            crate::services::toasts::show(
                                &self.updates.banner_title(),
                                l10n::get("Update_OpenToUpdate"),
                                None,
                                None,
                            );
                        }
                    }
                }
                self.schedule_update_check(None);
            }
            Err(error) => {
                log::warn!("Update check failed: {error}");
                self.updates.status = l10n::format("Update_CheckFailed", &[&error]);
                self.updates.consecutive_failures = self.updates.consecutive_failures.saturating_add(1);
                let backoff = if self.updates.consecutive_failures <= 1 {
                    FAILURE_RETRY_DELAY
                } else {
                    CHECK_INTERVAL
                };
                self.schedule_update_check(Some(backoff));
            }
        }
    }

    /// Downloads and verifies the update, then hands over to setup (or the new portable copy), which reopens OpenSense.
    pub fn install_update(&mut self) {
        if !self.updates.can_install() {
            return;
        }
        let Some(update) = self.updates.available.clone() else {
            return;
        };
        let Some(asset) = update.asset.clone() else {
            self.open_release_page();
            return;
        };
        if !is_safe_asset_name(&asset.name) {
            log::error!("Refusing unsafe release asset name: {}", asset.name);
            self.updates.install_problem = Some(l10n::format("Update_Failed", &[&"Invalid release asset name."]));
            return;
        }
        self.updates.is_downloading = true;
        self.updates.download_progress = 0.0;
        self.updates.install_problem = None;
        let kind = self.updates.kind;
        std::thread::spawn(move || {
            let path = installer::download_directory().join(&asset.name);
            let mut shown = 0.0;
            let result = updater()
                .and_then(|updater| {
                    updater.download(&asset, &path, &mut |progress| {
                        // A step of a percent at a time is enough for the bar and the text.
                        if progress - shown >= 0.01 || progress >= 1.0 {
                            shown = progress;
                            post(move |model| model.updates.download_progress = progress);
                        }
                    })
                })
                .and_then(|()| match kind {
                    InstallKind::Installer => installer::start_setup(&path).map(|started| {
                        if started {
                            Installed::Started
                        } else {
                            Installed::Cancelled
                        }
                    }),
                    InstallKind::Portable => installer::start_portable_update(&path).map(|()| Installed::Started),
                });
            post(move |model| model.update_installed(result, update.tag, kind));
        });
    }

    fn update_installed(&mut self, result: Result<Installed, UpdateError>, tag: String, kind: InstallKind) {
        self.updates.is_downloading = false;
        match result {
            Ok(Installed::Started) => {
                log::info!("Installing {tag} ({kind:?})");
                self.command(Command::Quit);
            }
            Ok(Installed::Cancelled) => self.updates.install_problem = Some(l10n::get("Update_Cancelled").to_owned()),
            Err(error) => {
                log::error!("Update failed: {error}");
                let reason = match &error {
                    UpdateError::Verification(VerificationFailure::NoDigest, _) => {
                        l10n::get("Update_NoDigest").to_owned()
                    }
                    UpdateError::Verification(VerificationFailure::DigestMismatch, _) => {
                        l10n::get("Update_DigestMismatch").to_owned()
                    }
                    other => other.to_string(),
                };
                self.updates.install_problem = Some(l10n::format("Update_Failed", &[&reason]));
            }
        }
    }

    pub fn skip_update(&mut self) {
        if !self.updates.can_install() {
            return;
        }
        let Some(update) = self.updates.available.take() else {
            return;
        };
        let tag = update.tag.clone();
        self.update_user_settings(|s| s.updates.skipped_version = Some(tag));
        self.updates.banner_open = false;
        self.updates.details_open = false;
        self.updates.status = l10n::format(
            "Update_Skipped",
            &[&update.version, &last_check_text(self.user.current())],
        );
    }

    pub fn open_release_page(&mut self) {
        if let Some(update) = &self.updates.available {
            if is_https_url(&update.release_page) {
                crate::platform::open_url(&update.release_page);
            } else {
                log::warn!("Refusing non-HTTPS release page URL: {}", update.release_page);
            }
        }
    }
}
