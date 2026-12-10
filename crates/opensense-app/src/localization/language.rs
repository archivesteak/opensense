//! The language OpenSense runs in: the one chosen in Settings, or the best match for the user's Windows languages.
//! Settled once at startup, before anything loads a string; a new choice takes effect when OpenSense restarts.

use windows::Globalization::Language;
use windows::System::UserProfile::GlobalizationPreferences;
use windows::Win32::Globalization::{MUI_LANGUAGE_NAME, SetProcessPreferredUILanguages};
use windows_core::{HSTRING, PCWSTR};

/// The language OpenSense is written in, used when no translation matches.
pub const DEFAULT: &str = "en-US";

/// A language OpenSense is translated into: its folder under Strings, and its name in that language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageOption {
    pub tag: &'static str,
    pub native_name: &'static str,
}

const fn option(tag: &'static str, native_name: &'static str) -> LanguageOption {
    LanguageOption { tag, native_name }
}

/// One entry per Strings folder, named as Windows lists them, in the order the Settings page lists them (the C# app's
/// invariant-culture sort of the names).
#[allow(non_upper_case_globals)]
pub const Available: &[LanguageOption] = &[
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

/// The language `choice` (a tag, or None to follow Windows) comes down to.
pub fn resolve(choice: Option<&str>) -> &'static str {
    choice.and_then(find).or_else(best_match).unwrap_or(DEFAULT)
}

pub fn find(tag: &str) -> Option<&'static str> {
    Available
        .iter()
        .find(|option| option.tag.eq_ignore_ascii_case(tag))
        .map(|option| option.tag)
}

/// Makes WinUI's own strings follow the app's language: its .pri strings (NavigationView's Settings item) through the
/// primary language override, its .mui strings (On/Off, the colour picker) through the process's UI languages.
pub fn apply_to_windows(tag: &str) {
    if let Err(error) = crate::winui::set_primary_language_override(tag) {
        log::warn!("The app's language could not be passed to WinUI: {error}");
    }
    let list = if tag == DEFAULT {
        format!("{DEFAULT}\0\0")
    } else {
        format!("{tag}\0{DEFAULT}\0\0")
    };
    let wide: Vec<u16> = list.encode_utf16().collect();
    unsafe {
        _ = SetProcessPreferredUILanguages(MUI_LANGUAGE_NAME, PCWSTR(wide.as_ptr()), None);
    }
}

/// Matches the user's Windows languages, in their order, against the translations as the resource system matched
/// them for the C# app: the exact tag, else the same language in the same script (Chinese and Serbian translations
/// differ by script), preferring the same region.
fn best_match() -> Option<&'static str> {
    let languages = GlobalizationPreferences::Languages().ok()?;
    languages.into_iter().find_map(|tag| match_tag(&tag.to_string_lossy()))
}

fn match_tag(tag: &str) -> Option<&'static str> {
    if let Some(exact) = find(tag) {
        return Some(exact);
    }
    let language = tag.split('-').next()?.to_ascii_lowercase();
    let script = script_of(tag);
    let candidates: Vec<&'static str> = Available
        .iter()
        .map(|option| option.tag)
        .filter(|candidate| candidate.split('-').next() == Some(language.as_str()) && script_of(candidate) == script)
        .collect();
    let region = tag
        .rsplit('-')
        .next()
        .filter(|part| part.len() == 2 && *part != language)
        .map(str::to_ascii_uppercase);
    if let Some(region) = &region
        && let Some(same) = candidates
            .iter()
            .find(|candidate| candidate.ends_with(&format!("-{region}")))
    {
        return Some(same);
    }
    // Portuguese outside Brazil follows Portugal's (CLDR's parent locale); Brazil's is the language's default.
    if language == "pt" && region.as_deref().is_some_and(|region| region != "BR") {
        return find("pt-PT");
    }
    candidates.first().copied()
}

/// The script a tag is written in, as Windows infers it ("zh-HK" → "Hant").
fn script_of(tag: &str) -> String {
    Language::CreateLanguage(&HSTRING::from(tag))
        .and_then(|language| language.Script())
        .map(|script| script.to_string_lossy())
        .unwrap_or_default()
}
