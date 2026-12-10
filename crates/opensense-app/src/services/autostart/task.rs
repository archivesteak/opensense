//! The Task Scheduler task that starts a portable copy when its user signs in, and when a copy has to rewrite it (C#'s
//! `AutostartTask`). A portable copy runs elevated, so a Run entry would make Windows ask about it at every sign-in; a
//! task that runs with the highest rights available starts it without asking. Text and paths only (no Windows calls),
//! so the tests can run it.

use std::path::Path;

const NAMESPACE: &str = "http://schemas.microsoft.com/windows/2004/02/mit/task";
const DESCRIPTION: &str =
    "Starts OpenSense when you sign in. Made by its Start with Windows setting; switch that off to remove this task.";

/// Task XML (schema 1.2) that starts `exe_path` in the notification area when `user_sid` signs in.
pub fn build_xml(exe_path: &str, user_sid: &str) -> String {
    let directory = Path::new(exe_path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let exe = escape(&format!("\"{exe_path}\""));
    let directory = escape(&directory);
    let sid = escape(user_sid);
    // Task Scheduler's defaults suit a background job, not a laptop's tray app: they would not start it on battery, stop
    // it when the charger comes out, end it after 72 hours and run it at below-normal priority.
    [
        r#"<?xml version="1.0" encoding="utf-16"?>"#.to_owned(),
        format!(r#"<Task version="1.2" xmlns="{NAMESPACE}">"#),
        "  <RegistrationInfo>".into(),
        "    <Author>OpenSense</Author>".into(),
        format!("    <Description>{}</Description>", escape(DESCRIPTION)),
        "  </RegistrationInfo>".into(),
        "  <Triggers>".into(),
        "    <LogonTrigger>".into(),
        format!("      <UserId>{sid}</UserId>"),
        "    </LogonTrigger>".into(),
        "  </Triggers>".into(),
        "  <Principals>".into(),
        r#"    <Principal id="Author">"#.into(),
        format!("      <UserId>{sid}</UserId>"),
        "      <LogonType>InteractiveToken</LogonType>".into(),
        "      <RunLevel>HighestAvailable</RunLevel>".into(),
        "    </Principal>".into(),
        "  </Principals>".into(),
        "  <Settings>".into(),
        "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>".into(),
        "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>".into(),
        "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>".into(),
        "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>".into(),
        "    <Priority>4</Priority>".into(),
        "  </Settings>".into(),
        r#"  <Actions Context="Author">"#.into(),
        "    <Exec>".into(),
        format!("      <Command>{exe}</Command>"),
        "      <Arguments>--autostart</Arguments>".into(),
        format!("      <WorkingDirectory>{directory}</WorkingDirectory>"),
        "    </Exec>".into(),
        "  </Actions>".into(),
        "</Task>".into(),
    ]
    .join("\r\n")
}

/// The program an enabled task starts. `None` when the task is disabled (the user switched it off in Task Scheduler:
/// that counts as no task) or its XML has no program.
pub fn read_target(xml: &str) -> Option<String> {
    let task = element(xml, "Task")?;
    if let Some(settings) = element(task, "Settings")
        && element(settings, "Enabled").is_some_and(|enabled| unescape(enabled).trim().eq_ignore_ascii_case("false"))
    {
        return None;
    }
    let command = element(element(element(task, "Actions")?, "Exec")?, "Command")?;
    let command = unescape(command);
    let command = command.trim().trim_matches('"');
    (!command.is_empty()).then(|| expand_environment(command))
}

pub fn same_path(a: &str, b: &str) -> bool {
    let full = |p: &str| {
        std::path::absolute(p)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.into())
    };
    full(a).to_lowercase() == full(b).to_lowercase()
}

/// Whether a portable copy should write the task for itself when it starts. A task whose program is gone means the copy
/// was moved (or replaced by one in another folder), so it follows the copy. A task that points to another copy that
/// still exists stays with that copy. A Run entry for this copy, from versions that had no task, moves into the task.
pub fn needs_write(
    task_target: Option<&str>,
    run_entry_is_this_copy: bool,
    this_exe: &str,
    exists: impl Fn(&str) -> bool,
) -> bool {
    let task_is_this_copy = task_target.is_some_and(|target| same_path(target, this_exe));
    if let Some(target) = task_target
        && !task_is_this_copy
        && !exists(target)
    {
        return true;
    }
    run_entry_is_this_copy && (task_target.is_none() || task_is_this_copy)
}

/// The content of the first `<name …>…</name>` element in `xml` (its own text, unparsed), or `None`.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    loop {
        let start = from + xml[from..].find(&format!("<{name}"))?;
        let after = &xml[start + 1 + name.len()..];
        let next = after.chars().next()?;
        if next == '>' || next.is_whitespace() || next == '/' {
            let open_end = start + 1 + name.len() + after.find('>')?;
            if xml[..open_end].ends_with('/') {
                return Some("");
            }
            let close = format!("</{name}>");
            let end = open_end + 1 + xml[open_end + 1..].find(&close)?;
            return Some(&xml[open_end + 1..end]);
        }
        from = start + 1;
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `%VAR%` replaced by the environment's value (Environment.ExpandEnvironmentVariables); unknown names stay.
fn expand_environment(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let Some(length) = rest[start + 1..].find('%') else {
            break;
        };
        let name = &rest[start + 1..start + 1 + length];
        result.push_str(&rest[..start]);
        match std::env::var(name) {
            Ok(value) if !name.is_empty() => {
                result.push_str(&value);
                rest = &rest[start + length + 2..];
            }
            _ => {
                result.push('%');
                rest = &rest[start + 1..];
            }
        }
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-1-2-3-1001";
    const HERE: &str = r"D:\New place\OpenSense.exe";
    const OLD_PLACE: &str = r"D:\Old place\OpenSense.exe"; // gone: the copy was moved from here
    const OTHER_COPY: &str = r"D:\Other copy\OpenSense.exe"; // still on disk

    #[test]
    fn the_task_starts_at_sign_in_with_full_rights_and_keeps_running_on_battery() {
        let xml = build_xml(r"D:\Apps\OpenSense\OpenSense.exe", SID);
        let value = |path: &[&str]| {
            path.iter()
                .try_fold(xml.as_str(), |xml, name| element(xml, name))
                .unwrap()
                .to_owned()
        };
        assert_eq!(value(&["Task", "Triggers", "LogonTrigger", "UserId"]), SID);
        assert_eq!(
            value(&["Task", "Principals", "Principal", "RunLevel"]),
            "HighestAvailable"
        );
        assert_eq!(value(&["Task", "Actions", "Exec", "Arguments"]), "--autostart");
        // Task Scheduler's defaults would not start it on battery, stop it when the charger comes out, and end it after
        // 72 hours.
        assert_eq!(value(&["Task", "Settings", "DisallowStartIfOnBatteries"]), "false");
        assert_eq!(value(&["Task", "Settings", "StopIfGoingOnBatteries"]), "false");
        assert_eq!(value(&["Task", "Settings", "ExecutionTimeLimit"]), "PT0S");
    }

    #[test]
    fn the_program_comes_back_the_way_it_went_in() {
        for exe in [
            r"D:\Apps\OpenSense\OpenSense.exe",
            r"C:\Program Files\Open Sense\OpenSense.exe",
            r"E:\R&D 'beta'\Ünïcode\OpenSense.exe",
        ] {
            assert_eq!(read_target(&build_xml(exe, SID)).as_deref(), Some(exe));
        }
    }

    #[test]
    fn a_task_switched_off_in_task_scheduler_counts_as_no_task() {
        let xml = build_xml(HERE, SID).replace(
            "<Priority>4</Priority>",
            "<Priority>4</Priority><Enabled>false</Enabled>",
        );
        assert_eq!(read_target(&xml), None);
    }

    #[test]
    fn a_copy_keeps_its_task_pointed_at_itself() {
        let cases: [(Option<&str>, bool, bool); 8] = [
            (None, false, false),                                // nothing set up
            (Some(HERE), false, false),                          // the task already starts this copy
            (Some(r"d:\NEW place\opensense.EXE"), false, false), // the same file, differently cased
            (Some(OLD_PLACE), false, true), // this copy was moved: the task names a place that is gone, so it follows
            (Some(OTHER_COPY), false, false), // another copy that still exists keeps its task
            (None, true, true),             // an old Run entry (from versions before the task) moves into it
            (Some(HERE), true, true),       // ...and is cleaned up when the task is already there
            (Some(OTHER_COPY), true, false), // ...but does not take another copy's task
        ];
        for (target, run_entry, expected) in cases {
            assert_eq!(
                needs_write(target, run_entry, HERE, |path| path == OTHER_COPY),
                expected,
                "{target:?} {run_entry}"
            );
        }
    }
}
