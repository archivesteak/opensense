//! Stages the Windows App Runtime beside the exe (self-contained, as the C# app shipped it), embeds the manifest, icon
//! and version, copies the assets toasts and the tray need as files, and compiles the translations into the exe.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    windows_reactor_setup::as_self_contained();

    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // A second manifest input: the linker merges it with windows-reactor-setup's.
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        crate_dir.join("app.manifest").display()
    );
    println!("cargo:rerun-if-changed=app.manifest");

    version_resource(&crate_dir, &out_dir);
    copy_assets(&crate_dir, &out_dir);
    compile_strings(&crate_dir, &out_dir);
}

fn version_resource(crate_dir: &Path, out_dir: &Path) {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts = version.split(['.', '-']).map(|part| part.parse::<u16>().unwrap_or(0));
    let (major, minor, patch) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
    let rc = out_dir.join("app.rc");
    let source = crate_dir.join("app.rc").display().to_string().replace('\\', "/");
    fs::write(
        &rc,
        format!(
            "#define VERSION_MAJOR {major}\n#define VERSION_MINOR {minor}\n#define VERSION_PATCH {patch}\n\
             #define VERSION_TEXT \"{version}\"\n#include \"{source}\"\n"
        ),
    )
    .unwrap();
    // rc.exe resolves the icon's relative path against the current directory, so it runs from the crate.
    env::set_current_dir(crate_dir).unwrap();
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_optional()
        .unwrap();
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/OpenSense.ico");
}

/// The tray icon and the toast registration take files: `Assets\` beside the exe, as in the C# app's layout.
fn copy_assets(crate_dir: &Path, out_dir: &Path) {
    // OUT_DIR is <profile>\build\<crate>-<hash>\out or <profile>\build\<crate>\<hash>\out (as windows-reactor-setup
    // finds the profile directory it stages the runtime in).
    let profile_dir = [3, 2]
        .into_iter()
        .filter_map(|index| out_dir.ancestors().nth(index))
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .unwrap_or_else(|| panic!("unsupported OUT_DIR {}", out_dir.display()));
    let assets = profile_dir.join("Assets");
    fs::create_dir_all(&assets).unwrap();
    for name in ["OpenSense.ico", "OpenSense.png"] {
        fs::copy(crate_dir.join("assets").join(name), assets.join(name)).unwrap();
        println!("cargo:rerun-if-changed=assets/{name}");
    }
    copy_insights_resource(profile_dir);
}

/// `AppNotificationManager::Register` fails with "module not found" without Microsoft.WindowsAppRuntime.Insights.
/// Resource.dll beside the exe, and the runtime's file list leaves it out (WindowsAppSDK#6071; the C# app copied it out
/// of the SDK's framework package too). It is in the runtime package windows-reactor-setup has just unpacked into its
/// cache (`%LOCALAPPDATA%\windows-reactor-setup\temp\v1\Microsoft.WindowsAppSDK.Runtime-<version>\.msix_extract-<arch>`).
fn copy_insights_resource(profile_dir: &Path) {
    const NAME: &str = "Microsoft.WindowsAppRuntime.Insights.Resource.dll";
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let cache = PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA not set"))
        .join("windows-reactor-setup")
        .join("temp")
        .join("v1");
    let mut found: Vec<PathBuf> = fs::read_dir(&cache)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("Microsoft.WindowsAppSDK.Runtime-")
        })
        .map(|entry| entry.path().join(format!(".msix_extract-{arch}")).join(NAME))
        .filter(|path| path.is_file())
        .collect();
    // The newest runtime, should the cache hold more than one.
    found.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    let source = found
        .pop()
        .unwrap_or_else(|| panic!("{NAME} not found under {}", cache.display()));
    fs::copy(&source, profile_dir.join(NAME)).unwrap();
}

/// Every `Strings\<tag>\Resources.resw` becomes a sorted (key, text) table in `strings.rs`, keyed as the C# app's
/// ResourceLoader read them (`Nav_Dashboard.Content` → `Nav_Dashboard/Content`).
fn compile_strings(crate_dir: &Path, out_dir: &Path) {
    let strings = crate_dir.join("Strings");
    println!("cargo:rerun-if-changed=Strings");
    let mut tags: Vec<String> = fs::read_dir(&strings)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|tag| strings.join(tag).join("Resources.resw").is_file())
        .collect();
    tags.sort();
    let mut code = String::from("pub static TRANSLATIONS: &[(&str, &[(&str, &str)])] = &[\n");
    for tag in &tags {
        let path = strings.join(tag).join("Resources.resw");
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).unwrap();
        let mut entries = parse_resw(text.trim_start_matches('\u{feff}'), &path);
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for pair in entries.windows(2) {
            assert!(pair[0].0 != pair[1].0, "{}: {} twice", path.display(), pair[0].0);
        }
        writeln!(code, "    ({tag:?}, &[").unwrap();
        for (key, value) in entries {
            writeln!(code, "        ({key:?}, {value:?}),").unwrap();
        }
        code.push_str("    ]),\n");
    }
    code.push_str("];\n");
    fs::write(out_dir.join("strings.rs"), code).unwrap();
}

fn parse_resw(text: &str, path: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<data ") {
        rest = &rest[start..];
        let end = rest
            .find("</data>")
            .unwrap_or_else(|| panic!("{}: unclosed <data>", path.display()));
        let element = &rest[..end];
        rest = &rest[end..];
        let name_start = element.find("name=\"").unwrap() + 6;
        let name = &element[name_start..name_start + element[name_start..].find('"').unwrap()];
        let value = match (element.find("<value>"), element.find("</value>")) {
            (Some(open), Some(close)) => unescape(&element[open + 7..close]),
            _ => String::new(),
        };
        entries.push((name.replacen('.', "/", 1), value));
    }
    entries
}

fn unescape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        result.push_str(&rest[..amp]);
        let semi = rest[amp..].find(';').unwrap() + amp;
        let entity = &rest[amp + 1..semi];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ if entity.starts_with("#x") => char::from_u32(u32::from_str_radix(&entity[2..], 16).unwrap()).unwrap(),
            _ if entity.starts_with('#') => char::from_u32(entity[1..].parse().unwrap()).unwrap(),
            _ => panic!("unknown entity &{entity};"),
        };
        result.push(ch);
        rest = &rest[semi + 1..];
    }
    result.push_str(rest);
    // XML normalizes line breaks to \n; the C# app's strings carried \r\n from the file, which WinUI renders the same.
    result.replace("\r\n", "\n")
}
