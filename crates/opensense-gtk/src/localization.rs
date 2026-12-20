//! 36-language localization compiled from `opensense-app/Strings/<lang>/Resources.resw`,
//! POSIX locale detection (`LC_ALL`, `LC_MESSAGES`, `LANG`), RTL detection, and localized names
//! for engine enums, notices, and sensor statuses.

use std::fmt::Display;
use std::sync::OnceLock;

use opensense_contract::bios::BiosChangeResult;
use opensense_contract::control::{ControlNotice, FanControlMode, FanLock, NoticeKind, PowerLimit};
use opensense_contract::hardware::{FanChannel, FanChip, FanId, OperatingMode};
use opensense_contract::lighting::{
    EffectTraits, KeyboardLayout, LightingBackendKind, LightingDirection, LightingEffect, LightingLocation,
};
use opensense_contract::monitoring::{ChipSensor, SensorProblem, SensorStatus};

mod table {
    include!(concat!(env!("OUT_DIR"), "/strings.rs"));
}

pub const DEFAULT: &str = "en-US";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageOption {
    pub tag: &'static str,
    pub native_name: &'static str,
}

const fn option(tag: &'static str, native_name: &'static str) -> LanguageOption {
    LanguageOption { tag, native_name }
}

/// All 36 translations in the order shown in Settings (sorted by native name).
pub const AVAILABLE: &[LanguageOption] = &[
    option("id-ID", "Bahasa Indonesia"),
    option("ca-ES", "Català"),
    option("cs-CZ", "Čeština"),
    option("de-DE", "Deutsch"),
    option("et-EE", "Eesti"),
    option("en-US", "English"),
    option("es-ES", "Español"),
    option("fr-FR", "Français"),
    option("it-IT", "Italiano"),
    option("lv-LV", "Latviešu"),
    option("hu-HU", "Magyar"),
    option("nl-NL", "Nederlands"),
    option("nb-NO", "Norsk bokmål"),
    option("pl-PL", "Polski"),
    option("pt-BR", "Português (Brasil)"),
    option("pt-PT", "Português (Portugal)"),
    option("ro-RO", "Română"),
    option("sk-SK", "Slovenčina"),
    option("fi-FI", "Suomi"),
    option("sv-SE", "Svenska"),
    option("vi-VN", "Tiếng Việt"),
    option("tr-TR", "Türkçe"),
    option("el-GR", "Ελληνικά"),
    option("bg-BG", "Български"),
    option("ru-RU", "Русский"),
    option("sr-Cyrl-RS", "Српски"),
    option("uk-UA", "Українська"),
    option("he-IL", "עברית"),
    option("ar-SA", "العربية"),
    option("fa-IR", "فارسی"),
    option("hi-IN", "हिन्दी"),
    option("th-TH", "ไทย"),
    option("ko-KR", "한국어"),
    option("zh-CN", "中文(简体)"),
    option("zh-TW", "中文(繁體)"),
    option("ja-JP", "日本語"),
];

static CURRENT: OnceLock<&'static str> = OnceLock::new();

pub fn current() -> &'static str {
    CURRENT.get().copied().unwrap_or(DEFAULT)
}

pub fn apply(choice: Option<&str>) -> &'static str {
    let resolved = resolve(choice);
    CURRENT.get_or_init(|| resolved)
}

pub fn resolve(choice: Option<&str>) -> &'static str {
    choice.and_then(find).or_else(best_posix_match).unwrap_or(DEFAULT)
}

pub fn find(tag: &str) -> Option<&'static str> {
    AVAILABLE
        .iter()
        .find(|opt| opt.tag.eq_ignore_ascii_case(tag))
        .map(|opt| opt.tag)
}

pub fn is_right_to_left() -> bool {
    is_right_to_left_language(current())
}

pub fn is_right_to_left_language(tag: &str) -> bool {
    matches!(tag.split('-').next(), Some("ar" | "he" | "fa"))
}

pub fn language_list() -> Vec<String> {
    std::iter::once(get("Language_System").to_owned())
        .chain(AVAILABLE.iter().map(|opt| opt.native_name.to_owned()))
        .collect()
}

fn best_posix_match() -> Option<&'static str> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && let Some(tag) = match_posix_locale(trimmed)
            {
                return Some(tag);
            }
        }
    }
    None
}

fn match_posix_locale(raw: &str) -> Option<&'static str> {
    let (without_mod, modifier) = raw.split_once('@').map_or((raw, None), |(base, m)| (base, Some(m)));
    let base = without_mod.split('.').next().unwrap_or(without_mod).trim();
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    let normalized = base.replace('_', "-");
    if let Some(exact) = find(&normalized) {
        return Some(exact);
    }

    let mut parts = normalized.split('-');
    let lang = parts.next()?.to_ascii_lowercase();
    let region = parts.next().map(str::to_ascii_uppercase);

    if lang == "zh" {
        let hant = matches!(region.as_deref(), Some("TW" | "HK" | "MO" | "HANT"))
            || modifier.is_some_and(|m| m.eq_ignore_ascii_case("hant"));
        return find(if hant { "zh-TW" } else { "zh-CN" });
    }
    if lang == "sr" {
        if modifier.is_some_and(|m| m.eq_ignore_ascii_case("latin") || m.eq_ignore_ascii_case("latn")) {
            return None;
        }
        return find("sr-Cyrl-RS");
    }
    if lang == "nb" || lang == "no" {
        return find("nb-NO");
    }
    if lang == "pt" {
        return if region.as_deref() == Some("BR") {
            find("pt-BR")
        } else {
            find("pt-PT")
        };
    }

    if let Some(reg) = &region
        && let Some(exact) = find(&format!("{lang}-{reg}"))
    {
        return Some(exact);
    }

    AVAILABLE
        .iter()
        .map(|opt| opt.tag)
        .find(|candidate| candidate.split('-').next() == Some(lang.as_str()))
}

fn lookup(tag: &str, key: &str) -> Option<&'static str> {
    let (_, entries) = table::TRANSLATIONS.iter().find(|(t, _)| *t == tag)?;
    entries
        .binary_search_by(|(k, _)| (*k).cmp(key))
        .ok()
        .map(|index| entries[index].1)
}

pub fn get(key: &str) -> &'static str {
    lookup(current(), key).or_else(|| lookup(DEFAULT, key)).unwrap_or("")
}

pub fn format(key: &str, args: &[&dyn Display]) -> String {
    fill(get(key), args)
}

pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut result = String::with_capacity(template.len() + 16);
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                result.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                result.push('}');
            }
            '{' => {
                let mut index = String::new();
                for ch in chars.by_ref() {
                    if ch == '}' {
                        break;
                    }
                    index.push(ch);
                }
                let number = index.split([',', ':']).next().unwrap_or_default();
                if let Some(arg) = number.trim().parse::<usize>().ok().and_then(|i| args.get(i)) {
                    use std::fmt::Write as _;
                    let _ = write!(result, "{arg}");
                }
            }
            _ => result.push(c),
        }
    }
    result
}

pub mod names {
    use super::*;

    pub fn is_mode_toast(kind: NoticeKind) -> bool {
        matches!(
            kind,
            NoticeKind::OperatingModeSwitchedByKey
                | NoticeKind::OperatingModeChangedByPower
                | NoticeKind::TurboUnavailable
        )
    }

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

    #[allow(dead_code)]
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

    pub fn fan_lock(reason: FanLock) -> &'static str {
        match reason {
            FanLock::QuietMode => get("FanLock_QuietMode"),
            FanLock::EcoMode => get("FanLock_EcoMode"),
            FanLock::DustDefender => get("FanLock_DustDefender"),
        }
    }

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

    pub fn temperature_source(status: &SensorStatus) -> String {
        let tj_max = status.tj_max.map(|t| t.to_string()).unwrap_or_default();
        match status.sensor {
            Some(ChipSensor::IntelPackage) => format("Sensor_IntelPackage", &[&tj_max]),
            Some(ChipSensor::AmdTctl) => get("Sensor_AmdTctl").to_owned(),
            Some(ChipSensor::NvidiaDriver) => get("Sensor_NvidiaDriver").to_owned(),
            Some(ChipSensor::GraphicsDriver) => get("Sensor_GraphicsDriver").to_owned(),
            None if status.problem == SensorProblem::None => get("Sensor_EmbeddedController").to_owned(),
            None => format("Sensor_EmbeddedControllerBecause", &[&sensor_reason(status)]),
        }
    }

    fn sensor_reason(status: &SensorStatus) -> String {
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

    pub fn fan_behavior(behavior: opensense_contract::hardware::FanBehavior, boost: Option<i32>) -> String {
        match behavior {
            opensense_contract::hardware::FanBehavior::Max => get("FanBehavior_Max").to_owned(),
            opensense_contract::hardware::FanBehavior::Custom => {
                if let Some(pct) = boost {
                    format("FanBehavior_Boost", &[&crate::format::percent(Some(f64::from(pct)))])
                } else {
                    get("FanMode_Custom").to_owned()
                }
            }
            opensense_contract::hardware::FanBehavior::Auto => get("FanBehavior_Auto").to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_available_languages_are_compiled_and_sorted() {
        assert_eq!(AVAILABLE.len(), 36);
        for opt in AVAILABLE {
            assert!(
                table::TRANSLATIONS.iter().any(|(tag, _)| *tag == opt.tag),
                "missing compiled table for {}",
                opt.tag
            );
        }
        for (_, entries) in table::TRANSLATIONS {
            for pair in entries.windows(2) {
                assert!(pair[0].0 < pair[1].0, "unsorted or duplicate key {:?}", pair[0].0);
            }
        }
        assert!(!get("Nav_Dashboard/Content").is_empty());
        assert!(!get("Unit_RpmValue").is_empty());
    }

    #[test]
    fn posix_locale_matching_handles_variants() {
        assert_eq!(match_posix_locale("de_DE.UTF-8"), Some("de-DE"));
        assert_eq!(match_posix_locale("fr.UTF-8"), Some("fr-FR"));
        assert_eq!(match_posix_locale("zh_TW.UTF-8"), Some("zh-TW"));
        assert_eq!(match_posix_locale("zh_HK"), Some("zh-TW"));
        assert_eq!(match_posix_locale("zh_CN.UTF-8"), Some("zh-CN"));
        assert_eq!(match_posix_locale("zh_SG@hant"), Some("zh-TW"));
        assert_eq!(match_posix_locale("sr_RS@latin"), None);
        assert_eq!(match_posix_locale("sr_RS.UTF-8"), Some("sr-Cyrl-RS"));
        assert_eq!(match_posix_locale("nb_NO.UTF-8"), Some("nb-NO"));
        assert_eq!(match_posix_locale("no_NO"), Some("nb-NO"));
        assert_eq!(match_posix_locale("pt_BR.UTF-8"), Some("pt-BR"));
        assert_eq!(match_posix_locale("pt_PT.UTF-8"), Some("pt-PT"));
        assert_eq!(match_posix_locale("pt.UTF-8"), Some("pt-PT"));
        assert_eq!(match_posix_locale("C"), None);
        assert_eq!(match_posix_locale("POSIX"), None);
    }

    #[test]
    fn rtl_and_template_fill() {
        assert!(is_right_to_left_language("ar-SA"));
        assert!(is_right_to_left_language("he-IL"));
        assert!(is_right_to_left_language("fa-IR"));
        assert!(!is_right_to_left_language("en-US"));
        assert_eq!(
            fill("{{literal}} {0} / {1:F1} / {2}", &[&"CPU", &65]),
            "{literal} CPU / 65 / "
        );
    }
}
