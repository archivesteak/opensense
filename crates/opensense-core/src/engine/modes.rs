//! The Mode key, and what the engine learns about the laptop from the firmware as it runs.

use opensense_contract::control::{ControlNotice, NoticeKind, mode_policy};
use opensense_contract::ipc::ServiceEvent;

use super::{OpenSenseEngine, lock};
use crate::error::Result;

impl OpenSenseEngine {
    /// The Mode key (WMI `APGeEvent` event 7 or Acer's `0x0088/0x0001` HID hotkey collection): the firmware leaves
    /// switching to software, so this does what Acer's software does (`mode_policy::next_for_key`), keeps the choice in
    /// the profile and tells the clients, which show it as a toast. The first press also shows that the laptop has the
    /// key.
    pub(super) fn on_mode_key(&self) {
        if let Err(error) = self.switch_mode_by_key() {
            log::error!("The Mode key could not switch the mode: {error}");
        }
    }

    fn switch_mode_by_key(&self) -> Result<()> {
        self.note_mode_key();
        let caps = self.capabilities();
        let Some(controller) = self.controller().filter(|_| caps.has_operating_modes()) else {
            return Ok(());
        };
        let profile = self.current().profile;
        let press = controller.press_mode_key(profile.clone()).wait()?;
        let name = |m: Option<opensense_contract::hardware::OperatingMode>| m.map_or(String::new(), |m| m.to_string());
        log::info!(
            "Mode key: {} -> {} ({})",
            name(press.current),
            name(press.next),
            press.limit
        );
        let Some(next) = press.next else {
            // Nowhere to go (Turbo on battery, or one mode only): say why Turbo can't, or what runs.
            if mode_policy::turbo_blocked(&profile, press.limit) {
                let notice = ControlNotice {
                    power_limit: Some(press.limit),
                    ..ControlNotice::new(NoticeKind::TurboUnavailable)
                };
                self.events.raise(&ServiceEvent::NoticeRaised(notice));
            } else if let Some(current) = press.current {
                let notice = ControlNotice {
                    operating_mode: Some(current),
                    power_limit: Some(press.limit),
                    ..ControlNotice::new(NoticeKind::OperatingModeSwitchedByKey)
                };
                self.events.raise(&ServiceEvent::NoticeRaised(notice));
            }
            return Ok(());
        };
        self.update_settings(|s| {
            s.profile = mode_policy::with_key_choice(&s.profile, press.current, next, press.limit)
        });
        controller.update(self.current().profile);
        let notice = ControlNotice {
            operating_mode: Some(next),
            power_limit: Some(press.limit),
            ..ControlNotice::new(NoticeKind::OperatingModeSwitchedByKey)
        };
        self.events.raise(&ServiceEvent::NoticeRaised(notice));
        Ok(())
    }

    /// Remembers that the laptop has a Mode key, and gives the clients the capability.
    fn note_mode_key(&self) {
        if self.runtime().mode_key_seen {
            return;
        }
        self.update_runtime(|r| r.mode_key_seen = true);
        let rebuilt = {
            let _session = lock(&self.session);
            {
                let mut parts = self.parts();
                parts.detected.mode_key = true;
                parts.capabilities.mode_key = true;
            }
            self.snapshot()
        };
        log::info!("The laptop has a Mode key (first press seen)");
        self.events.raise(&ServiceEvent::Rebuilt(Box::new(rebuilt)));
    }

    /// The battery-boost flag was seen on for the first time: it is a real flag, so from now on its 0 holds the
    /// performance modes back from the start (a constant 0, as on the NL16-71G, never gets here).
    pub(super) fn on_battery_boost_seen(&self) {
        if self.runtime().battery_boost_seen {
            return;
        }
        self.update_runtime(|r| r.battery_boost_seen = true);
        log::info!("The battery-boost flag was seen on: it holds the performance modes back when off");
    }
}
