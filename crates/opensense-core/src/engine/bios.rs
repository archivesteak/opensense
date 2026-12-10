//! The BIOS's own settings (2025 Predators), behind the user's switches, which the engine enforces: any client could
//! ask.

use opensense_contract::bios::{self, BiosAccess, BiosChangeResult, BiosRisk, BiosSetting};

use super::OpenSenseEngine;
use crate::control::dispatcher::DeviceDispatcher;
use crate::error::{Error, Result};
use crate::hardware::acer_device::AcerDevice;

impl OpenSenseEngine {
    pub(super) fn set_bios_access_core(&self, access: &BiosAccess) {
        // The dangerous settings only follow the switch for BIOS settings as a whole.
        let allowed = BiosAccess {
            dangerous: access.enabled && access.dangerous,
            ..*access
        };
        self.update_settings(|s| s.bios = allowed);
        log::info!(
            "BIOS settings allowed: {}, dangerous ones too: {}",
            allowed.enabled,
            allowed.dangerous
        );
    }

    pub(super) fn read_bios_settings_core(&self) -> Result<Vec<BiosSetting>> {
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.bios_settings) else {
            return Ok(Vec::new());
        };
        let dispatcher: &dyn DeviceDispatcher = controller.as_ref();
        match dispatcher.invoke(|d| d.get_bios_settings()).wait() {
            Err(Error::Wmi(message)) => {
                log::warn!("The BIOS settings interface failed: {message}");
                Ok(Vec::new())
            }
            result => result,
        }
    }

    pub(super) fn set_bios_setting_core(&self, name: &str, value: &str, password: &str) -> Result<BiosChangeResult> {
        let risk = bios::risk_of(name);
        // An empty new password takes the password away; every other value has to be text the BIOS can take.
        let is_password = bios::is_password(name);
        let texts: Vec<&str> = if is_password && value.is_empty() {
            vec![name]
        } else {
            vec![name, value]
        };
        let (name_owned, value_owned, password_owned) = (name.to_owned(), value.to_owned(), password.to_owned());
        let result = self.change_bios(
            risk,
            password,
            &texts,
            move |d| d.set_bios_setting(&name_owned, &value_owned, &password_owned),
            is_password.then_some(value),
        )?;
        // A password is never logged, nor the one being set.
        log::info!(
            "BIOS setting {name} = '{}' ({risk}): {result}",
            if is_password { "" } else { value }
        );
        Ok(result)
    }

    pub(super) fn load_bios_defaults_core(&self, password: &str, user: bool) -> Result<BiosChangeResult> {
        let owned = password.to_owned();
        let result = if user {
            self.change_bios(
                BiosRisk::Dangerous,
                password,
                &[],
                move |d| d.load_bios_user_defaults(&owned),
                None,
            )?
        } else {
            self.change_bios(
                BiosRisk::Dangerous,
                password,
                &[],
                move |d| d.load_bios_defaults(&owned),
                None,
            )?
        };
        log::info!("BIOS {} defaults loaded: {result}", if user { "user" } else { "BIOS" });
        Ok(result)
    }

    /// Checks the user's switches for BIOS settings (here, not in the app: any client could ask), then that the BIOS has
    /// the interface and that what goes into it (the password, and the `texts` that name and give the change) is text it
    /// can take, then makes the change on the control thread. A `new_password` longer than the BIOS keeps whole isn't
    /// sent: what it kept could not be typed at the next start.
    fn change_bios(
        &self,
        risk: BiosRisk,
        password: &str,
        texts: &[&str],
        change: impl FnOnce(&AcerDevice) -> Result<BiosChangeResult> + Send + 'static,
        new_password: Option<&str>,
    ) -> Result<BiosChangeResult> {
        if !self.current().bios.allows(risk) {
            return Ok(BiosChangeResult::NotAllowed);
        }
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.bios_settings) else {
            return Ok(BiosChangeResult::Unavailable);
        };
        let too_long = new_password.is_some_and(|p| p.chars().count() > caps.bios_password_max_length.max(0) as usize);
        if !bios::is_plain_text(password, true) || !texts.iter().all(|t| bios::is_plain_text(t, false)) || too_long {
            return Ok(BiosChangeResult::Rejected);
        }
        let dispatcher: &dyn DeviceDispatcher = controller.as_ref();
        match dispatcher.invoke(change).wait() {
            Err(Error::Wmi(message)) => {
                log::warn!("The BIOS settings interface failed: {message}");
                Ok(BiosChangeResult::Failed)
            }
            result => result,
        }
    }
}
