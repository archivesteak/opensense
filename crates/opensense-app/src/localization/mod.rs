//! Text from `Strings\<language>\Resources.resw` (compiled into the exe by build.rs) in the app's language. Keys are
//! the C# app's: a property string such as `Nav_Dashboard.Content` reads here as `Nav_Dashboard/Content`.

pub mod language;
pub mod names;
#[cfg(test)]
mod tests;

use std::fmt::Display;
use std::sync::OnceLock;

mod table {
    include!(concat!(env!("OUT_DIR"), "/strings.rs"));
}

pub use language::DEFAULT;

static CURRENT: OnceLock<&'static str> = OnceLock::new();

/// The language in use (one of `language::AVAILABLE`'s tags); English until `apply` runs.
pub fn current() -> &'static str {
    CURRENT.get().copied().unwrap_or(DEFAULT)
}

/// Settles the app's language once, at startup: the one chosen in Settings, or Windows' best match.
pub fn apply(choice: Option<&str>) -> &'static str {
    let resolved = language::resolve(choice);
    CURRENT.get_or_init(|| resolved)
}

/// Arabic, Hebrew and Persian lay the window out from right to left.
pub fn is_right_to_left() -> bool {
    is_right_to_left_language(current())
}

pub fn is_right_to_left_language(tag: &str) -> bool {
    matches!(tag.split('-').next(), Some("ar" | "he" | "fa"))
}

fn lookup(tag: &str, key: &str) -> Option<&'static str> {
    let (_, entries) = table::TRANSLATIONS.iter().find(|(t, _)| *t == tag)?;
    entries
        .binary_search_by(|(k, _)| (*k).cmp(key))
        .ok()
        .map(|index| entries[index].1)
}

/// The string `key` in the app's language (English where a translation lacks it, empty for an unknown key, as
/// ResourceLoader returned).
pub fn get(key: &str) -> &'static str {
    lookup(current(), key).or_else(|| lookup(DEFAULT, key)).unwrap_or("")
}

/// A string with .NET-style `{0}` placeholders filled in.
pub fn format(key: &str, args: &[&dyn Display]) -> String {
    fill(get(key), args)
}

/// Fills `{0}`, `{1}`… (and `{{`/`}}`) as string.Format did; the app formats numbers before passing them.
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
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    index.push(c);
                }
                // An alignment or format suffix (`{0,5}`, `{0:N0}`) is not used by the app's strings.
                let number = index.split([',', ':']).next().unwrap_or_default();
                if let Some(arg) = number.trim().parse::<usize>().ok().and_then(|i| args.get(i)) {
                    use std::fmt::Write;
                    _ = write!(result, "{arg}");
                }
            }
            _ => result.push(c),
        }
    }
    result
}
