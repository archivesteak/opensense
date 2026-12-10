//! C#'s LocalizationTests: the translations against the English text and the code that uses it (the app's
//! `Strings\<language>\Resources.resw`, the languages Settings offers, and the installer's languages). Reads the source
//! tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::language::Available;
use super::table::TRANSLATIONS;

const ENGLISH: &str = "en-US";

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The folders under Strings (each a language).
fn app_languages() -> BTreeSet<String> {
    std::fs::read_dir(crate_dir().join("Strings"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// A language's strings as build.rs compiled them (keys as the app reads them: `Uid/Property`).
fn resources(tag: &str) -> BTreeMap<&'static str, &'static str> {
    let (_, entries) = TRANSLATIONS
        .iter()
        .find(|(t, _)| *t == tag)
        .unwrap_or_else(|| panic!("{tag} not compiled"));
    entries.iter().copied().collect()
}

fn placeholders(text: &str) -> BTreeSet<String> {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\d+)[^}]*\}").unwrap());
    REGEX.captures_iter(text).map(|c| c[1].to_owned()).collect()
}

fn line_breaks(text: &str) -> usize {
    text.matches('\n').count()
}

#[test]
fn translations_have_the_english_strings() {
    let english = resources(ENGLISH);
    let mut problems = Vec::new();
    for language in app_languages().iter().filter(|l| *l != ENGLISH) {
        let translated = resources(language);
        problems.extend(
            english
                .keys()
                .filter(|k| !translated.contains_key(*k))
                .map(|k| format!("{language}: missing {k}")),
        );
        problems.extend(
            translated
                .keys()
                .filter(|k| !english.contains_key(*k))
                .map(|k| format!("{language}: unknown {k}")),
        );
        for (key, source) in &english {
            let Some(text) = translated.get(key) else { continue };
            if text.trim().is_empty() {
                problems.push(format!("{language}: {key} is empty"));
            }
            if placeholders(text) != placeholders(source) {
                problems.push(format!(
                    "{language}: {key} has placeholders {:?}, English {:?}",
                    placeholders(text),
                    placeholders(source)
                ));
            }
            if line_breaks(text) != line_breaks(source) {
                problems.push(format!(
                    "{language}: {key} has {} line breaks, English {}",
                    line_breaks(text),
                    line_breaks(source)
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn settings_offers_every_translation() {
    let offered: BTreeSet<String> = Available.iter().map(|o| o.tag.to_owned()).collect();
    assert_eq!(offered, app_languages());
    assert_eq!(Available.len(), offered.len(), "a language offered twice");
}

/// The string literals in the app's source, comments left out.
fn literals() -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![crate_dir().join("src")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            if entry.is_dir() {
                folders.push(entry);
            } else if entry.extension().is_some_and(|e| e == "rs") && !entry.ends_with("localization/tests.rs") {
                string_literals(&std::fs::read_to_string(&entry).unwrap(), &mut found);
            }
        }
    }
    found
}

/// Collects the "…" and r"…"/r#"…"# literals of Rust `code`, skipping comments and the char literals '"' and '\"'.
fn string_literals(code: &str, found: &mut Vec<String>) {
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            '\'' if chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'\'') => i += 3,
            '\'' if chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'') => i += 4,
            'r' if (chars.get(i + 1) == Some(&'"') || chars.get(i + 1) == Some(&'#'))
                && (i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')) =>
            {
                let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
                if chars.get(i + 1 + hashes) != Some(&'"') {
                    i += 1;
                    continue;
                }
                let start = i + 2 + hashes;
                let mut end = start;
                while end < chars.len()
                    && !(chars[end] == '"'
                        && chars[end + 1..].iter().take(hashes).filter(|c| **c == '#').count() == hashes)
                {
                    end += 1;
                }
                found.push(chars[start..end].iter().collect());
                i = end + 1 + hashes;
            }
            '"' => {
                let mut text = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    text.push(chars[i]);
                    i += 1;
                }
                found.push(text);
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// The literals that name strings: `Uid/Property` keys in full, and `Uid` alone (a plain string's key, or, passed to a
/// helper that adds the property, what C#'s x:Uid was).
fn keys_in_code() -> (BTreeSet<String>, BTreeSet<String>) {
    let key = Regex::new(r"^[A-Z][a-z][A-Za-z0-9]*_[A-Za-z0-9_]+(/\S+)?$").unwrap();
    let (mut full, mut uids) = (BTreeSet::new(), BTreeSet::new());
    for literal in literals().into_iter().filter(|l| key.is_match(l)) {
        if literal.contains('/') {
            full.insert(literal);
        } else {
            uids.insert(literal);
        }
    }
    (full, uids)
}

#[test]
fn strings_the_app_asks_for_exist() {
    let english = resources(ENGLISH);
    let (full, uids) = keys_in_code();
    let mut missing: Vec<String> = full
        .iter()
        .filter(|k| !english.contains_key(k.as_str()))
        .cloned()
        .collect();
    missing.extend(
        uids.iter()
            .filter(|uid| {
                !english.contains_key(uid.as_str()) && !english.keys().any(|k| k.starts_with(&format!("{uid}/")))
            })
            .cloned(),
    );
    assert!(missing.is_empty(), "{missing:#?}");
}

#[test]
fn every_string_is_used() {
    let (_, uids) = keys_in_code();
    // Any literal naming a key in full, whatever its shape (`ListSeparator` has no underscore).
    let literals: BTreeSet<String> = literals().into_iter().collect();
    let unused: Vec<&str> = resources(ENGLISH)
        .into_keys()
        .filter(|k| !literals.contains(*k) && !uids.contains(k.split('/').next().unwrap()))
        .collect();
    assert!(unused.is_empty(), "{unused:#?}");
}

/// The installer offers every app language (cargo-packager's `languages` in Cargo.toml), English first.
#[test]
fn installer_has_every_language() {
    let manifest = std::fs::read_to_string(crate_dir().join("Cargo.toml")).unwrap();
    let list = Regex::new(r"(?s)\nlanguages = \[(.*?)\]")
        .unwrap()
        .captures(&manifest)
        .unwrap();
    let languages: Vec<&str> = Regex::new(r#""([^"]+)""#)
        .unwrap()
        .captures_iter(list.get(1).unwrap().as_str())
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    assert_eq!(languages.first(), Some(&"English"));
    assert_eq!(languages.iter().collect::<BTreeSet<_>>().len(), languages.len());
    assert_eq!(languages.len(), app_languages().len());
}
