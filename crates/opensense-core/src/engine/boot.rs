//! What the firmware shows at power-on: the boot animation and sound, and a custom boot logo.

use opensense_contract::boot::{BootLogoProblem, BootLogoResult, BootLogoState, rules};
use opensense_contract::hardware::{DeviceCapabilities, GamingRecord};

use super::{OpenSenseEngine, cs_bool, lock};
use crate::control::dispatcher::DeviceDispatcher;
use crate::error::Result;

fn result_of(problem: BootLogoProblem) -> BootLogoResult {
    match problem {
        BootLogoProblem::FileTooLarge => BootLogoResult::FileTooLarge,
        BootLogoProblem::TooManyPixels => BootLogoResult::TooManyPixels,
        BootLogoProblem::ColorDepth => BootLogoResult::ColorDepth,
        BootLogoProblem::NotBaseline => BootLogoResult::NotBaseline,
        _ => BootLogoResult::NotGifOrJpeg,
    }
}

impl OpenSenseEngine {
    pub(super) fn set_boot_animation_core(&self, enabled: bool) -> Result<bool> {
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.boot_animation) else {
            return Ok(false);
        };
        let dispatcher: &dyn DeviceDispatcher = controller.as_ref();
        let ok = dispatcher.invoke(move |d| d.set_boot_animation(enabled)).wait()?;
        if ok && let Some(firmware) = self.parts().firmware.as_mut() {
            firmware.boot_animation = Some(enabled);
        }
        log::info!(
            "Boot animation {} requested, accepted: {}",
            cs_bool(enabled),
            cs_bool(ok)
        );
        Ok(ok)
    }

    pub(super) fn get_boot_logo_core(&self) -> BootLogoState {
        let (store, caps) = {
            let parts = self.parts();
            (parts.boot_logo.clone(), parts.capabilities.clone())
        };
        let Some(store) = store.filter(|_| caps.custom_boot_logo) else {
            return BootLogoState::default();
        };
        let _gate = lock(&self.boot_logo_gate);
        let screen = self.machine.read_internal_screen();
        match store.read() {
            Ok(Some((format, image))) => BootLogoState {
                custom: true,
                format: Some(format),
                image,
                screen,
            },
            Ok(None) => BootLogoState {
                screen,
                ..BootLogoState::default()
            },
            Err(error) => {
                log::warn!("Could not read the boot logo: {error}");
                BootLogoState {
                    screen,
                    ..BootLogoState::default()
                }
            }
        }
    }

    pub(super) fn set_boot_logo_core(&self, image: &[u8]) -> Result<BootLogoResult> {
        let (store, caps) = {
            let parts = self.parts();
            (parts.boot_logo.clone(), parts.capabilities.clone())
        };
        let Some(store) = store.filter(|_| caps.custom_boot_logo) else {
            return Ok(BootLogoResult::Unsupported);
        };
        let _gate = lock(&self.boot_logo_gate);
        let screen = self.machine.read_internal_screen();
        let result = match rules::check(image, screen) {
            (BootLogoProblem::None, Some(parsed)) if screen.is_some() => store.write(&parsed, image),
            (BootLogoProblem::None, _) => BootLogoResult::ScreenUnknown,
            (problem, _) => result_of(problem),
        };
        log::info!("Boot logo of {} bytes: {result}", image.len());
        // The BIOS setup's switch for the picture: on by default, but the picture stays hidden while it is off.
        if result == BootLogoResult::Done
            && caps.custom_boot_logo_switch
            && let Some(controller) = self.controller()
        {
            let dispatcher: &dyn DeviceDispatcher = controller.as_ref();
            let shown = dispatcher
                .invoke(|d| Ok(d.get_custom_boot_logo()? != Some(false) || d.set_custom_boot_logo(true)?))
                .wait()?;
            log::info!("The firmware shows the custom boot logo: {}", cs_bool(shown));
        }
        Ok(result)
    }

    pub(super) fn restore_boot_logo_core(&self) -> bool {
        let (store, caps) = {
            let parts = self.parts();
            (parts.boot_logo.clone(), parts.capabilities.clone())
        };
        let Some(store) = store.filter(|_| caps.custom_boot_logo) else {
            return false;
        };
        let _gate = lock(&self.boot_logo_gate);
        let ok = store.restore();
        log::info!("Boot logo restored to Acer's: {}", cs_bool(ok));
        ok
    }

    /// A custom boot logo needs the firmware's support (SMBIOS record 0x0D, or the BIOS setup's switch for it) and an EFI
    /// system partition to put it on.
    pub(super) fn detect_boot_logo(&self, caps: DeviceCapabilities) -> DeviceCapabilities {
        if caps.smbios.gaming(GamingRecord::CustomBootLogo) != Some(1) && !caps.custom_boot_logo_switch {
            return caps;
        }
        let mut log = String::new();
        let store = self.machine.open_boot_logo(&mut |line| {
            log.push_str(line);
            log.push_str("\r\n");
        });
        log.push_str(&format!("=> custom boot logo: {}\r\n", cs_bool(store.is_some())));
        let found = store.is_some();
        self.parts().boot_logo = store;
        let diagnostics = caps.diagnostics.clone() + &log;
        DeviceCapabilities {
            custom_boot_logo: found,
            diagnostics,
            ..caps
        }
    }
}
