//! All five application pages and the shared action enum emitted to `window.rs`.

use gtk4::prelude::*;
use opensense_contract::control::{FanControlMode, FanCurve, ModeKeyAction};
use opensense_contract::hardware::{FanId, FanTable, GpuMode, OperatingMode, RgbColor};
use opensense_contract::lighting::{KeyboardLayout, LightingDirection, LightingEffect};

use crate::widgets::per_key_keyboard::KeyPick;

pub mod dashboard;
pub mod fans;
pub mod lighting;
pub mod settings;
pub mod system;

pub type ActionFn = std::rc::Rc<dyn Fn(Action)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyGroup {
    Wasd,
    Arrows,
    Functions,
    Numbers,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightModeTab {
    Static,
    Effect,
    PerKey,
}

#[derive(Clone, Debug)]
pub enum Action {
    // Dashboard & Fans
    SetFanMode(FanControlMode),
    SetOperatingMode(OperatingMode),
    SetAutoBoost(bool),
    SetCoolBoost(bool),
    SetFanTable(FanTable),
    StartDustDefender,
    SetFanUseCurve(FanId, bool),
    SetFanPercent(FanId, i32),
    SetFanCurve(FanId, FanCurve),
    ResetFanCurveDefault(FanId),
    SetRestoreAutoOnExit(bool),

    // Lighting
    SelectLight(String),
    SetLightMode(LightModeTab),
    SetLightEffect(LightingEffect),
    SetLightBrightness(i32),
    SetLightSpeed(i32),
    SetLightDirection(LightingDirection),
    SetLightRandomColor(bool),
    SetLightEffectColor(RgbColor),
    SetLightZoneOn(usize, bool),
    SetLightZoneColor(usize, RgbColor),
    SetLightAllZonesColor(RgbColor),
    SelectKeyGroup(KeyGroup),
    ClearKeySelection,
    KeyPicked(KeyPick),
    PaintKeys(RgbColor),
    TurnOffKeys,
    SetLightLayout(KeyboardLayout),
    ApplyLightingToAll,
    SetBacklightAutoOff(bool),

    // System
    SetWindowsKey(bool),
    SetFnLock(bool),
    SetModeKey(ModeKeyAction),
    SetLcdOverdrive(bool),
    RequestGpuMode(GpuMode),
    SetChargeLimit(bool),
    RequestStartCalibration,
    StopCalibration,
    SetUsbCharging {
        on: Option<bool>,
        floor: Option<i32>,
    },
    RequestOverclocking(bool),
    SetFollowFirmwareClocks(bool),
    SetGpuOffset {
        mode: Option<OperatingMode>,
        memory: bool,
        value: i32,
    },
    ResetGpuClocks,
    SetBootAnimation(bool),
    ChooseBootLogo,
    RestoreBootLogo,
    BiosExpanded(bool),
    SetBiosSetting {
        name: String,
        value: String,
        dangerous: bool,
    },
    RequestSetBiosPassword(String),
    RemoveBiosPassword(String),
    RequestLoadBiosDefaults(bool),

    // Settings
    SetAutostart(bool),
    SetCloseToBackground(bool),
    SetTheme(i32),
    SetFahrenheit(bool),
    SetLanguage(Option<String>),
    SetOperatingModesOverride(bool),
    SetMagKeyOverride(bool),
    SetBiosEnabled(bool),
    RequestDangerousBios(bool),
    CopyDiagnostics,
    OpenLogs,
}

/// Clears all direct children from a `gtk4::Box`.
pub fn clear_box(container: &gtk4::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}
