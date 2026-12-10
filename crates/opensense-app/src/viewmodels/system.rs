//! Keyboard and display switches, power plans and the GPU (MUX) switch (C#'s `SystemViewModel`).

use opensense_contract::hardware::GpuMode;
use opensense_core::hardware::windows_settings::{PowerPlan, power_plans, sticky_keys};

use crate::session::Session;

#[derive(Default)]
pub struct SystemViewModel {
    pub backlight_auto_off_available: bool,
    pub backlight_auto_off: bool,
    pub windows_key_available: bool,
    pub windows_key: bool,
    pub fn_lock_available: bool,
    pub fn_lock: bool,
    pub lcd_overdrive_available: bool,
    pub lcd_overdrive: bool,
    pub sticky_keys_on: bool,
    pub power_plans_available: bool,
    pub power_plans: Vec<PowerPlan>,
    pub selected_power_plan: Option<usize>,
    pub gpu_switch_available: bool,
    /// The BIOS lists automatic selection as a third mode.
    pub gpu_automatic_available: bool,
    /// 0 = hybrid (Optimus), 1 = discrete only, 2 = automatic selection: what the switch shows.
    pub gpu_mode_index: usize,
    /// The GPU mode the firmware is set to (same numbering).
    firmware_gpu_index: usize,
    pub restart_pending: bool,
}

impl SystemViewModel {
    /// Once the device session is ready, and whenever it changes.
    pub fn attach(&mut self, session: &Session) {
        let caps = session.capabilities();
        let kb = &session.settings().keyboard;
        let state = session.initial_keyboard();

        self.backlight_auto_off_available = caps.keyboard.backlight_auto_off();
        self.backlight_auto_off = kb
            .backlight_auto_off
            .or(state.and_then(|s| s.backlight_auto_off))
            .unwrap_or(false);
        self.windows_key_available = caps.keyboard.windows_key;
        self.windows_key = kb.windows_key.or(state.and_then(|s| s.windows_key)).unwrap_or(true);
        self.fn_lock_available = caps.keyboard.fn_lock;
        self.fn_lock = kb.fn_lock.or(state.and_then(|s| s.fn_lock)).unwrap_or(false);
        self.lcd_overdrive_available = caps.keyboard.lcd_overdrive;
        self.lcd_overdrive = kb
            .lcd_overdrive
            .or(state.and_then(|s| s.lcd_overdrive))
            .unwrap_or(false);
        self.sticky_keys_on = sticky_keys::is_enabled().unwrap_or(false);

        self.power_plans_available = caps.power_plans();
        self.power_plans.clear();
        self.selected_power_plan = None;
        if self.power_plans_available {
            self.power_plans = power_plans::list();
            let active = power_plans::active();
            self.selected_power_plan = self.power_plans.iter().position(|plan| Some(plan.id) == active);
        }

        self.gpu_switch_available = caps.gpu_mode_switch;
        self.gpu_automatic_available = caps.gpu_mode_automatic;
        self.firmware_gpu_index = match session.firmware().and_then(|f| f.gpu_mode) {
            Some(GpuMode::Discrete) => 1,
            Some(GpuMode::Automatic) if caps.gpu_mode_automatic => 2,
            _ => 0,
        };
        self.gpu_mode_index = self.firmware_gpu_index;
    }

    /// The power plan picked in the list; false (and the name, for the notice) when Windows refused it.
    pub fn select_power_plan(&mut self, index: Option<usize>) -> Result<(), String> {
        let Some(plan) = index.and_then(|i| self.power_plans.get(i)) else {
            return Ok(());
        };
        self.selected_power_plan = index;
        if Some(plan.id) == power_plans::active() || power_plans::set_active(plan.id) {
            Ok(())
        } else {
            Err(plan.name.clone())
        }
    }

    /// A per-user Windows setting, so the app sets it itself (the service runs as SYSTEM).
    pub fn set_sticky_keys(&mut self, on: bool) {
        self.sticky_keys_on = on;
        std::thread::spawn(move || {
            sticky_keys::set_enabled(on);
        });
    }

    /// The mode a newly picked segment asks for, when it is a change from the firmware's.
    pub fn gpu_switch_request(&mut self, index: usize) -> Option<GpuMode> {
        if index > 2 || index == self.firmware_gpu_index {
            self.gpu_mode_index = index.min(2);
            return None;
        }
        self.gpu_mode_index = index;
        Some(match index {
            1 => GpuMode::Discrete,
            2 => GpuMode::Automatic,
            _ => GpuMode::Hybrid,
        })
    }

    /// The switch goes back to the firmware's mode (cancelled or refused).
    pub fn revert_gpu_mode(&mut self) {
        self.gpu_mode_index = self.firmware_gpu_index;
    }

    /// The firmware took the new mode; it applies at the next restart.
    pub fn gpu_mode_switched(&mut self, index: usize) {
        self.firmware_gpu_index = index;
        self.gpu_mode_index = index;
        self.restart_pending = true;
    }
}
