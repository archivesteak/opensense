//! Words, in the app's language, for the values the engine reports (C#'s `Names`).

use opensense_contract::bios::BiosChangeResult;
use opensense_contract::control::{ControlNotice, FanControlMode, FanLock, NoticeKind, PowerLimit};
use opensense_contract::hardware::{FanChannel, FanChip, FanId, OperatingMode};
use opensense_contract::lighting::{
    EffectTraits, KeyboardLayout, LightingBackendKind, LightingDirection, LightingEffect, LightingLocation,
};
use opensense_contract::monitoring::{ChipSensor, SensorProblem, SensorStatus};

use super::{format, get};

/// Notices shown as a toast that replaces the one before (tag "opmode"), not as a banner in the window.
pub fn is_mode_toast(kind: NoticeKind) -> bool {
    matches!(
        kind,
        NoticeKind::OperatingModeSwitchedByKey | NoticeKind::OperatingModeChangedByPower | NoticeKind::TurboUnavailable
    )
}

/// What a BIOS change that did not go through says; empty when the user's own answer explains it (they gave up at the
/// password).
pub fn bios_problem(result: BiosChangeResult) -> String {
    match result {
        BiosChangeResult::NotAllowed => get("Notice_BiosOff"),
        BiosChangeResult::Unsupported => get("Notice_BiosUnsupported"),
        BiosChangeResult::Rejected => get("Notice_BiosRejected"),
        BiosChangeResult::TooManyAttempts => get("Notice_BiosLocked"),
        BiosChangeResult::Unavailable | BiosChangeResult::Failed => get("Notice_BiosFailed"),
        _ => "",
    }
    .to_owned()
}

pub fn fan_mode(mode: FanControlMode) -> &'static str {
    match mode {
        FanControlMode::Max => get("FanMode_Max"),
        FanControlMode::Custom => get("FanMode_Custom"),
        FanControlMode::Auto => get("FanMode_Auto"),
    }
}

/// `fixed_speeds`: Custom speeds are the fans' own, not added to Auto.
pub fn fan_mode_description(mode: FanControlMode, fixed_speeds: bool) -> &'static str {
    match mode {
        FanControlMode::Max => get("FanMode_Max_Description"),
        FanControlMode::Custom if fixed_speeds => get("FanMode_Custom_DescriptionFixed"),
        FanControlMode::Custom => get("FanMode_Custom_Description"),
        FanControlMode::Auto => get("FanMode_Auto_Description"),
    }
}

pub fn operating_mode(mode: OperatingMode) -> &'static str {
    match mode {
        OperatingMode::Eco => get("OperatingMode_Eco"),
        OperatingMode::Quiet => get("OperatingMode_Quiet"),
        OperatingMode::Performance => get("OperatingMode_Performance"),
        OperatingMode::Turbo => get("OperatingMode_Turbo"),
        OperatingMode::Balanced => get("OperatingMode_Balanced"),
    }
}

pub fn operating_mode_description(mode: OperatingMode) -> &'static str {
    match mode {
        OperatingMode::Eco => get("OperatingMode_Eco_Description"),
        OperatingMode::Quiet => get("OperatingMode_Quiet_Description"),
        OperatingMode::Performance => get("OperatingMode_Performance_Description"),
        OperatingMode::Turbo => get("OperatingMode_Turbo_Description"),
        OperatingMode::Balanced => get("OperatingMode_Balanced_Description"),
    }
}

pub fn effect(effect: LightingEffect) -> String {
    use LightingEffect as E;
    let key = match effect {
        E::Breathing => "Effect_Breathing",
        E::Neon => "Effect_Neon",
        E::Wave => "Effect_Wave",
        E::Shifting => "Effect_Shifting",
        E::Zoom | E::ZoomIn => "Effect_Zoom",
        E::Meteor => "Effect_Meteor",
        E::Twinkling => "Effect_Twinkling",
        E::Snake => "Effect_Snake",
        E::Lightning => "Effect_Lightning",
        E::Stack => "Effect_Stack",
        E::MotionPoint => "Effect_MotionPoint",
        E::Ripple => "Effect_Ripple",
        E::Raindrop => "Effect_Raindrop",
        E::Fireball => "Effect_Fireball",
        E::Snow => "Effect_Snow",
        E::Heartbeat => "Effect_Heartbeat",
        E::Dazzling => "Effect_Dazzling",
        E::Matrix => "Effect_Matrix",
        E::Swiping => "Effect_Swiping",
        E::RowWave => "Effect_RowWave",
        E::Racing => "Effect_Racing",
        E::Sprouting => "Effect_Sprouting",
        E::Disco => "Effect_Disco",
        E::PingPong => "Effect_PingPong",
        E::LightShow => "Effect_LightShow",
        E::FollowOperatingMode => "Effect_FollowOperatingMode",
        E::Combo => "Effect_Combo",
        E::Rainbow => "Effect_Rainbow",
        E::Slash => "Effect_Slash",
        E::Star => "Effect_Star",
        E::Blasting => "Effect_Blasting",
        E::Static | E::PerKey => return effect.name().to_owned(),
    };
    get(key).to_owned()
}

/// What the effect looks like on this light (Snake in one colour on the keyboards, in the rainbow's on the light bars;
/// the embedded controller's zoned keyboard runs Neon, Meteor and Twinkling its own way).
pub fn effect_description(traits: &EffectTraits, backend: LightingBackendKind) -> &'static str {
    use LightingEffect as E;
    let ec_keyboard = backend == LightingBackendKind::EcKeyboard;
    get(match traits.effect {
        E::Breathing => "Effect_Breathing_Description",
        E::Neon if ec_keyboard => "Effect_NeonKeyboard_Description",
        E::Neon => "Effect_Neon_Description",
        E::Wave => "Effect_Wave_Description",
        E::Shifting => "Effect_Shifting_Description",
        E::Zoom => "Effect_Zoom_Description",
        E::Meteor if ec_keyboard => "Effect_MeteorKeyboard_Description",
        E::Meteor => "Effect_Meteor_Description",
        E::Twinkling if ec_keyboard => "Effect_TwinklingKeyboard_Description",
        E::Twinkling => "Effect_Twinkling_Description",
        E::Snake if traits.color => "Effect_SnakeColor_Description",
        E::Snake => "Effect_Snake_Description",
        E::Lightning => "Effect_Lightning_Description",
        E::Stack => "Effect_Stack_Description",
        E::MotionPoint => "Effect_MotionPoint_Description",
        E::ZoomIn => "Effect_ZoomIn_Description",
        E::Ripple => "Effect_Ripple_Description",
        E::Raindrop => "Effect_Raindrop_Description",
        E::Fireball => "Effect_Fireball_Description",
        E::Snow => "Effect_Snow_Description",
        E::Heartbeat => "Effect_Heartbeat_Description",
        E::Dazzling => "Effect_Dazzling_Description",
        E::Matrix => "Effect_Matrix_Description",
        E::Swiping => "Effect_Swiping_Description",
        E::RowWave => "Effect_RowWave_Description",
        E::Racing => "Effect_Racing_Description",
        E::Sprouting => "Effect_Sprouting_Description",
        E::Disco => "Effect_Disco_Description",
        E::PingPong => "Effect_PingPong_Description",
        E::LightShow => "Effect_LightShow_Description",
        E::FollowOperatingMode => "Effect_FollowOperatingMode_Description",
        E::Combo => "Effect_Combo_Description",
        E::Rainbow => "Effect_Rainbow_Description",
        E::Slash => "Effect_Slash_Description",
        E::Star => "Effect_Star_Description",
        E::Blasting => "Effect_Blasting_Description",
        E::Static | E::PerKey => return "",
    })
}

/// "US (ANSI)", "UK and Europe (ISO)", "Japanese (JIS)".
pub fn layout(layout: KeyboardLayout) -> &'static str {
    match layout {
        KeyboardLayout::Iso => get("Layout_Iso"),
        KeyboardLayout::Jis => get("Layout_Jis"),
        KeyboardLayout::Ansi => get("Layout_Ansi"),
    }
}

pub fn direction(direction: LightingDirection) -> &'static str {
    match direction {
        LightingDirection::Left => get("Direction_Left"),
        LightingDirection::Up => get("Direction_Up"),
        LightingDirection::Down => get("Direction_Down"),
        LightingDirection::Right => get("Direction_Right"),
    }
}

/// "Keyboard", "Light bar", "Logo", "Cover logo", ….
pub fn light(light: LightingLocation) -> &'static str {
    use LightingLocation as L;
    get(match light {
        L::LightBar => "Light_LightBar",
        L::InfinityMirror => "Light_InfinityMirror",
        L::Logo => "Light_Logo",
        L::FrontLightBar => "Light_FrontLightBar",
        L::LeftLightBar => "Light_LeftLightBar",
        L::RightLightBar => "Light_RightLightBar",
        L::RearLightBar => "Light_RearLightBar",
        L::TurboKey => "Light_TurboKey",
        L::ModeKey => "Light_ModeKey",
        L::CoverLogo => "Light_CoverLogo",
        L::BaseLogo => "Light_BaseLogo",
        L::MagKey => "Light_MagKey",
        L::InfiniteRing => "Light_InfiniteRing",
        L::Keyboard => "Light_Keyboard",
    })
}

/// "CPU" or "GPU".
pub fn chip(chip: FanChip) -> &'static str {
    match chip {
        FanChip::Gpu => get("Chip_Gpu"),
        FanChip::System => get("Chip_System"),
        FanChip::Cpu => get("Chip_Cpu"),
    }
}

fn has(fans: &[FanChannel], id: FanId) -> bool {
    fans.iter().any(|f| f.id == id)
}

/// "CPU fan", "GPU fan", or "GPU fan 1" and "GPU fan 2" on a laptop with two (as Acer's software names them).
pub fn fan(fan: FanId, fans: &[FanChannel]) -> &'static str {
    get(match fan {
        FanId::Gpu if has(fans, FanId::Gpu2) => "Fan_Gpu1",
        FanId::Gpu => "Fan_Gpu",
        FanId::Gpu2 => "Fan_Gpu2",
        FanId::System if has(fans, FanId::System2) => "Fan_System1",
        FanId::System => "Fan_System",
        FanId::System2 => "Fan_System2",
        FanId::Cpu => "Fan_Cpu",
    })
}

/// The fan's short name for tight spaces (the tray): "CPU", "GPU", "GPU 2".
pub fn fan_short(fan: FanId, fans: &[FanChannel]) -> &'static str {
    get(match fan {
        FanId::Gpu if has(fans, FanId::Gpu2) => "FanShort_Gpu1",
        FanId::Gpu => "Chip_Gpu",
        FanId::Gpu2 => "FanShort_Gpu2",
        FanId::System if has(fans, FanId::System2) => "FanShort_System1",
        FanId::System => "Chip_System",
        FanId::System2 => "FanShort_System2",
        FanId::Cpu => "Chip_Cpu",
    })
}

pub fn fan_lock(reason: FanLock) -> &'static str {
    match reason {
        FanLock::QuietMode => get("FanLock_QuietMode"),
        FanLock::EcoMode => get("FanLock_EcoMode"),
        FanLock::DustDefender => get("FanLock_DustDefender"),
    }
}

/// A notice's title and message.
pub fn notice(notice: &ControlNotice) -> (String, String) {
    let fan_control = || get("Notice_FanControl_Title").to_owned();
    let keyboard = || get("Notice_Keyboard_Title").to_owned();
    let lighting = || get("Notice_Lighting_Title").to_owned();
    let battery = || get("Notice_Battery_Title").to_owned();
    let text = |key: &str| get(key).to_owned();
    match notice.kind {
        NoticeKind::FirmwareAccessDenied => (fan_control(), text("Notice_FirmwareAccessDenied")),
        NoticeKind::OperatingModeRejected => (
            fan_control(),
            format(
                "Notice_OperatingModeRejected",
                &[&notice.operating_mode.map(operating_mode).unwrap_or("")],
            ),
        ),
        NoticeKind::CoolBoostRejected => (fan_control(), text("Notice_CoolBoostRejected")),
        NoticeKind::FanTableRejected => (fan_control(), text("Notice_FanTableRejected")),
        NoticeKind::FansHandedBack => (fan_control(), text("Notice_FansHandedBack")),
        NoticeKind::LightingRejected => match notice.light {
            Some(LightingLocation::LightBar | LightingLocation::InfinityMirror) => {
                (lighting(), text("Notice_LightBarRejected"))
            }
            Some(LightingLocation::Logo) => (lighting(), text("Notice_LogoRejected")),
            None | Some(LightingLocation::Keyboard) => (keyboard(), text("Notice_LightingRejected")),
            Some(other) => (lighting(), format("Notice_LightRejected", &[&light(other)])),
        },
        NoticeKind::BacklightTimeoutRejected => (keyboard(), text("Notice_BacklightTimeoutRejected")),
        NoticeKind::WindowsKeyRejected => (keyboard(), text("Notice_WindowsKeyRejected")),
        NoticeKind::FnLockRejected => (keyboard(), text("Notice_FnLockRejected")),
        NoticeKind::LcdOverdriveRejected => (text("Notice_Display_Title"), text("Notice_LcdOverdriveRejected")),
        NoticeKind::ChargeLimitRejected => (battery(), text("Notice_ChargeLimitRejected")),
        NoticeKind::UsbChargingRejected => (battery(), text("Notice_UsbChargingRejected")),
        NoticeKind::CalibrationFinished => (battery(), text("Notice_CalibrationFinished")),
        NoticeKind::CalibrationInterrupted => (battery(), text("Notice_CalibrationInterrupted")),
        NoticeKind::CalibrationStoppedUnplugged => (battery(), text("Notice_CalibrationStoppedUnplugged")),
        NoticeKind::GpuClocksRejected => (text("Notice_GpuClocks_Title"), text("Notice_GpuClocksRejected")),
        NoticeKind::OperatingModeSwitchedByKey | NoticeKind::OperatingModeChangedByPower => {
            (text("Notice_OperatingMode_Title"), mode_in_force(notice))
        }
        NoticeKind::TurboUnavailable => (
            text("Notice_OperatingMode_Title"),
            text(if notice.power_limit == Some(PowerLimit::Adapter) {
                "Notice_TurboNeedsAdapter"
            } else {
                "Notice_TurboUnavailable"
            }),
        ),
        NoticeKind::ControlLoopError => (
            fan_control(),
            format(
                "Notice_ControlLoopError",
                &[&notice.detail.clone().unwrap_or_else(|| notice.kind.name().to_owned())],
            ),
        ),
    }
}

/// "Performance", "On battery: Eco", "Plugged in: Turbo", "Battery low: Balanced until it charges" or "Held back by the
/// adapter: Balanced".
fn mode_in_force(notice: &ControlNotice) -> String {
    let mode = notice.operating_mode.map(operating_mode).unwrap_or("");
    match notice.power_limit {
        Some(PowerLimit::Battery) => format("Notice_ModeOnBattery", &[&mode]),
        Some(PowerLimit::LowBattery) => format("Notice_ModeLowBattery", &[&mode]),
        Some(PowerLimit::Adapter) => format("Notice_ModeAdapter", &[&mode]),
        _ if notice.kind == NoticeKind::OperatingModeChangedByPower => format("Notice_ModePluggedIn", &[&mode]),
        _ => mode.to_owned(),
    }
}

/// Where a temperature comes from, e.g. "Intel package sensor (TjMax 100 °C)" or "Embedded controller (PawnIO is not
/// installed)".
pub fn temperature_source(status: &SensorStatus) -> String {
    let tj_max = status.tj_max.map(|t| t.to_string()).unwrap_or_default();
    match status.sensor {
        Some(ChipSensor::IntelPackage) => format("Sensor_IntelPackage", &[&tj_max]),
        Some(ChipSensor::AmdTctl) => get("Sensor_AmdTctl").to_owned(),
        Some(ChipSensor::NvidiaDriver) => get("Sensor_NvidiaDriver").to_owned(),
        Some(ChipSensor::GraphicsDriver) => get("Sensor_GraphicsDriver").to_owned(),
        None if status.problem == SensorProblem::None => get("Sensor_EmbeddedController").to_owned(),
        None => format("Sensor_EmbeddedControllerBecause", &[&reason(status)]),
    }
}

fn reason(status: &SensorStatus) -> String {
    let detail = status.detail.clone().unwrap_or_default();
    let with = |key: &str| format(key, &[&detail]);
    match status.problem {
        SensorProblem::NotX86Cpu => get("SensorProblem_NotX86Cpu").to_owned(),
        SensorProblem::UnsupportedCpuVendor => with("SensorProblem_UnsupportedCpuVendor"),
        SensorProblem::NoPackageSensor => get("SensorProblem_NoPackageSensor").to_owned(),
        SensorProblem::ImplausibleTjMax => with("SensorProblem_ImplausibleTjMax"),
        SensorProblem::NoReading => get("SensorProblem_NoReading").to_owned(),
        SensorProblem::PciLockUnavailable => with("SensorProblem_PciLockUnavailable"),
        SensorProblem::NoDiscreteGpu => get("SensorProblem_NoDiscreteGpu").to_owned(),
        SensorProblem::GpuAdapterUnavailable => with("SensorProblem_GpuAdapterUnavailable"),
        SensorProblem::PawnIONotInstalled => get("SensorProblem_PawnIONotInstalled").to_owned(),
        SensorProblem::PawnIOUnavailable => with("SensorProblem_PawnIOUnavailable"),
        SensorProblem::PawnIOModuleRefused => with("SensorProblem_PawnIOModuleRefused"),
        SensorProblem::None => status.problem.name().to_owned(),
    }
}
