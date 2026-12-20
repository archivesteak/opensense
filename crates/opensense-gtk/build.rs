//! Compiles the 36 shared `Strings/<lang>/Resources.resw` translation files from `opensense-app`
//! into a sorted static lookup table in `$OUT_DIR/strings.rs`.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let crate_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let app_dir = crate_dir.join("../opensense-app");

    println!("cargo:rerun-if-changed={}", app_dir.join("Strings").display());
    println!(
        "cargo:rerun-if-changed={}",
        app_dir.join("assets/Layouts").display()
    );

    compile_strings(&app_dir.join("Strings"), &out_dir);
}

fn compile_strings(strings_dir: &Path, out_dir: &Path) {
    let mut tags: Vec<String> = fs::read_dir(strings_dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", strings_dir.display()))
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|tag| strings_dir.join(tag).join("Resources.resw").is_file())
        .collect();
    tags.sort();

    let mut code = String::from("pub static TRANSLATIONS: &[(&str, &[(&str, &str)])] = &[\n");
    for tag in &tags {
        let path = strings_dir.join(tag).join("Resources.resw");
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).unwrap();
        let mut entries = parse_resw(text.trim_start_matches('\u{feff}'), &path);
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for pair in entries.windows(2) {
            assert_ne!(pair[0].0, pair[1].0, "{}: {} twice", path.display(), pair[0].0);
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
            _ if entity.starts_with("#x") => {
                char::from_u32(u32::from_str_radix(&entity[2..], 16).unwrap()).unwrap()
            }
            _ if entity.starts_with('#') => char::from_u32(entity[1..].parse().unwrap()).unwrap(),
            _ => panic!("unknown entity &{entity};"),
        };
        result.push(ch);
        rest = &rest[semi + 1..];
    }
    result.push_str(rest);
    result.replace("\r\n", "\n")
}
