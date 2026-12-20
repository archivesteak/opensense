//! Linux desktop helpers: XDG autostart (`~/.config/autostart/opensense.desktop`),
//! XDG state/log paths, and Acer SNID derivation.

use std::io;
use std::path::PathBuf;

pub fn autostart_path() -> PathBuf {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    config_home.join("autostart").join("opensense.desktop")
}

pub fn is_enabled() -> bool {
    autostart_path().is_file()
}

pub fn set_enabled(on: bool) -> io::Result<()> {
    let path = autostart_path();
    if !on {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let exe = autostart_exec_path();
    let contents = desktop_entry(&quote_exec(&exe.display().to_string()));
    std::fs::write(&path, contents)
}

fn autostart_exec_path() -> PathBuf {
    // Inside an AppImage, current_exe() points at a temporary /tmp/.mount_* path that disappears on exit.
    std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("opensense-gtk"))
}

fn desktop_entry(exec_line: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=OpenSense\n\
         Comment=Fan, performance and lighting control for Acer Nitro and Predator laptops\n\
         Exec={exec_line} --minimized\n\
         Icon=opensense\n\
         Terminal=false\n\
         Categories=Utility;System;\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

fn quote_exec(path: &str) -> String {
    if path.contains([' ', '\t', '"', '\'', '\\']) {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        path.to_owned()
    }
}

pub fn app_log_dir() -> PathBuf {
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    state_home.join("opensense").join("logs")
}

/// Derives Acer's 11-digit SNID from a 22-character Acer serial number (matching `opensense-core`).
pub fn snid(serial_number: Option<&str>) -> Option<String> {
    let serial: Vec<char> = serial_number?.trim().chars().collect();
    if serial.len() != 22 {
        return None;
    }
    let middle_text: String = serial[13..18].iter().collect();
    if !middle_text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let middle = i32::from_str_radix(&middle_text, 16).ok()?;
    let last = match serial[19].to_ascii_uppercase() {
        digit @ '0'..='9' => digit as i32 - '0' as i32,
        letter @ 'A'..='Z' => letter as i32 - 'A' as i32 + 10,
        _ => return None,
    };
    let start: String = serial[10..13].iter().collect();
    Some(format!("{start}{middle:06}{}{last}", serial[18]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_uses_opensense_icon_and_minimized_flag() {
        let entry = desktop_entry(&quote_exec("/opt/My Apps/opensense-gtk"));
        assert!(entry.contains("Icon=opensense\n"));
        assert!(entry.contains("Exec=\"/opt/My Apps/opensense-gtk\" --minimized\n"));
    }

    #[test]
    fn quote_exec_escapes_spaces_and_quotes() {
        assert_eq!(quote_exec("/usr/bin/opensense-gtk"), "/usr/bin/opensense-gtk");
        assert_eq!(quote_exec("/tmp/a b/app"), "\"/tmp/a b/app\"");
        assert_eq!(quote_exec("/tmp/a\"b\\c"), "\"/tmp/a\\\"b\\\\c\"");
    }

    #[test]
    fn snid_derivation_valid_and_invalid_cases() {
        // Middle hex 0010A -> 266 -> 000266, char 18 '9', char 19 'A' -> 10.
        assert_eq!(snid(Some("NHQ00AA0011230010A9A00")).as_deref(), Some("123000266910"));
        assert_eq!(snid(Some("NHQ00AA0011230010A9500")).as_deref(), Some("12300026695"));
        assert_eq!(snid(None), None);
        assert_eq!(snid(Some("TOO_SHORT")), None);
        assert_eq!(snid(Some("NHQ00AA001123ZZZZZ9500")), None);
        assert_eq!(snid(Some("NHQ00AA0011230010A9!00")), None);
    }
}
