//! The firmware's ACPI tables, and what its code does with an operating-mode write.

use std::collections::{BTreeMap, HashSet};

use opensense_contract::hardware::OperatingMode;
use windows_registry::{Key, LOCAL_MACHINE};

/// An ACPI table as the firmware gave it to Windows. `name` is Windows' name for it: its signature, or SSD1, SSD2… for
/// the SSDTs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpiTable {
    pub name: String,
    pub data: Vec<u8>,
}

impl AcpiTable {
    pub fn new(name: impl Into<String>, data: Vec<u8>) -> Self {
        AcpiTable {
            name: name.into(),
            data,
        }
    }

    /// Every table, from the copies Windows keeps under `HKLM\HARDWARE\ACPI` (`GetSystemFirmwareTable` returns only the
    /// first SSDT); empty where they can't be read.
    pub fn read_all() -> Vec<AcpiTable> {
        let mut tables = Vec::new();
        let Ok(root) = LOCAL_MACHINE.open(r"HARDWARE\ACPI") else {
            return tables;
        };
        let Ok(names) = root.keys() else {
            return tables;
        };
        for name in names {
            if let Ok(key) = root.open(&name) {
                collect(&name, &key, &mut tables);
            }
        }
        tables
    }
}

// A table is the value "00000000" a few keys down (signature\OEM id\table id\revision).
fn collect(name: &str, key: &Key, tables: &mut Vec<AcpiTable>) {
    if let Ok(data) = key.get_bytes("00000000") {
        tables.push(AcpiTable::new(name, data));
    }
    let Ok(subs) = key.keys() else {
        return;
    };
    for sub_name in subs {
        if let Ok(sub) = key.open(&sub_name) {
            collect(name, &sub, tables);
        }
    }
}

/// What the BIOS's own ACPI code does with an operating-mode write (`SetGamingMiscSetting`, setting 0x0B), read from the
/// gaming WMI method (`WMBH`, method 0x16): in how many places it acts on each mode value. A board or GPU variant gets a
/// branch of its own and every branch acts on Balanced, so a mode acted on in fewer places than Balanced does nothing on
/// some of them. The AN515-58's BIOS 2.19 lists Turbo on its IH51A board (misc 0x0A answers 0x33), but only one of that
/// board's three branches acts on it, and there it picks a Quiet power policy; the others keep the last mode's. A place
/// that only answers an error status (the AN515-46's Turbo) doesn't count. Firmware whose WMI code hands the write to SMM
/// has none of this in ACPI: [`AcpiModeCode::find`] answers None there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpiModeCode {
    /// The table the method is in, for the diagnostics.
    pub table: String,
    /// Per mode value, the places in the code that act on it.
    pub places: BTreeMap<u8, i32>,
}

const METHOD_OP: u8 = 0x14;
const IF_OP: u8 = 0xA0;
const LEQUAL_OP: u8 = 0x93;
const RETURN_OP: u8 = 0xA4;
const SET_MISC_SETTING: i32 = 0x16;
const OPERATING_MODE_SETTING: i32 = 0x0B;

/// An `If (operand == constant)` block: its statements start at `body` and it ends at `end`.
struct Comparison {
    operand: String,
    value: i32,
    body: usize,
    end: usize,
}

impl AcpiModeCode {
    /// The code acts on the mode wherever it acts on Balanced.
    pub fn handles(&self, mode: OperatingMode) -> bool {
        let places = |value: u8| self.places.get(&value).copied().unwrap_or(0);
        places(mode as u8) >= places(OperatingMode::Balanced as u8)
    }

    /// E.g. "Quiet 3, Balanced 3, Performance 3, Turbo 1".
    pub fn describe(&self) -> String {
        self.places
            .iter()
            .map(|(value, count)| match OperatingMode::from_number(*value as i64) {
                Some(mode) => format!("{} {count}", mode.name()),
                None => format!("value {value} {count}"),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The first table with the mode code; None where none has it.
    pub fn find(tables: &[AcpiTable]) -> Option<AcpiModeCode> {
        tables.iter().find_map(|t| read(&t.name, &t.data))
    }
}

fn read(table: &str, aml: &[u8]) -> Option<AcpiModeCode> {
    let (start, end) = find_method(aml, b"WMBH")?;
    let returned = returned_names(aml, start, end);
    for set in comparisons(aml, start, end)
        .into_iter()
        .filter(|c| c.value == SET_MISC_SETTING)
    {
        for setting in comparisons(aml, set.body, set.end)
            .into_iter()
            .filter(|c| c.value == OPERATING_MODE_SETTING)
        {
            // The mode is whatever the code compares with Quiet, Balanced and Performance (a local, or a Switch's
            // temporary), grouped in the order operands first appear.
            let all = comparisons(aml, setting.body, setting.end);
            let mut operands: Vec<&str> = Vec::new();
            for c in &all {
                if !operands.contains(&c.operand.as_str()) {
                    operands.push(&c.operand);
                }
            }
            let mode = operands
                .into_iter()
                .map(|op| all.iter().filter(|c| c.operand == op).collect::<Vec<_>>())
                .find(|g| {
                    [
                        OperatingMode::Quiet,
                        OperatingMode::Balanced,
                        OperatingMode::Performance,
                    ]
                    .iter()
                    .all(|m| g.iter().any(|c| c.value == *m as i32))
                });
            let Some(mode) = mode else {
                continue;
            };
            let mut places = BTreeMap::new();
            for c in mode {
                if c.value <= u8::MAX as i32 && acts(aml, c.body, c.end, &returned) {
                    *places.entry(c.value as u8).or_insert(0) += 1;
                }
            }
            if places.get(&(OperatingMode::Balanced as u8)).copied().unwrap_or(0) > 0 {
                return Some(AcpiModeCode {
                    table: table.to_owned(),
                    places,
                });
            }
        }
    }
    None
}

fn index_of(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The method's statements, after its name and flags, and where it ends.
fn find_method(aml: &[u8], name: &[u8]) -> Option<(usize, usize)> {
    let mut found = index_of(aml, name);
    while let Some(at) = found {
        // MethodOp, a PkgLength of one to four bytes, then the name.
        for size in 1..=4usize {
            let Some(op) = at.checked_sub(1 + size) else {
                continue;
            };
            if aml[op] == METHOD_OP
                && let Some((length, s)) = pkg_length(aml, op + 1)
                && s == size
            {
                let end = op + 1 + length;
                if end > at + 5 && end <= aml.len() {
                    return Some((at + 5, end));
                }
            }
        }
        found = index_of(&aml[at + 1..], name).map(|next| at + 1 + next);
    }
    None
}

/// Every `If (operand == constant)` block in [start, end), nested ones too.
fn comparisons(aml: &[u8], start: usize, end: usize) -> Vec<Comparison> {
    let mut found = Vec::new();
    let mut at = start;
    while at + 4 < end {
        if let Some(c) = comparison_at(aml, at, end) {
            found.push(c);
        }
        at += 1;
    }
    found
}

fn comparison_at(aml: &[u8], at: usize, end: usize) -> Option<Comparison> {
    if aml[at] != IF_OP {
        return None;
    }
    let (length, size) = pkg_length(aml, at + 1)?;
    let if_end = at.checked_add(1)?.checked_add(length)?;
    if if_end > end {
        return None;
    }
    let slice = &aml[..if_end];
    // LEqual, an operand and a constant: three bytes at least.
    let predicate = at + 1 + size;
    if predicate + 3 > if_end || slice[predicate] != LEQUAL_OP {
        return None;
    }
    let (operand, operand_size) = operand(slice, predicate + 1)?;
    let (value, constant_size) = constant(slice, predicate + 1 + operand_size)?;
    let body = predicate + 1 + operand_size + constant_size;
    if body > if_end {
        return None;
    }
    Some(Comparison {
        operand,
        value,
        body,
        end: if_end,
    })
}

/// A local, an argument or a Switch's temporary (`_T_n`).
fn operand(aml: &[u8], at: usize) -> Option<(String, usize)> {
    match *aml.get(at)? {
        b @ 0x60..=0x67 => Some((format!("Local{}", b - 0x60), 1)),
        b @ 0x68..=0x6E => Some((format!("Arg{}", b - 0x68), 1)),
        b'_' if at + 4 <= aml.len() && aml[at + 1] == b'T' && aml[at + 2] == b'_' => {
            Some((String::from_utf8_lossy(&aml[at..at + 4]).into_owned(), 4))
        }
        _ => None,
    }
}

fn constant(aml: &[u8], at: usize) -> Option<(i32, usize)> {
    match *aml.get(at)? {
        0x00 => Some((0, 1)), // Zero
        0x01 => Some((1, 1)), // One
        0x0A if at + 2 <= aml.len() => Some((aml[at + 1] as i32, 2)),
        0x0B if at + 3 <= aml.len() => Some((aml[at + 1] as i32 | (aml[at + 2] as i32) << 8, 3)),
        _ => None,
    }
}

/// (length, size of the encoding).
fn pkg_length(aml: &[u8], at: usize) -> Option<(usize, usize)> {
    let lead = *aml.get(at)?;
    let extra = (lead >> 6) as usize;
    if extra == 0 {
        return Some(((lead & 0x3F) as usize, 1));
    }
    if at + extra >= aml.len() {
        return None;
    }
    let mut length = (lead & 0x0F) as usize;
    for i in 0..extra {
        length |= (aml[at + 1 + i] as usize) << (4 + 8 * i);
    }
    Some((length, 1 + extra))
}

/// The names the method returns (its answer buffers): writing only those is answering, not acting.
fn returned_names(aml: &[u8], start: usize, end: usize) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut at = start;
    while at + 4 < end {
        if aml[at] == RETURN_OP {
            let name = if matches!(aml[at + 1], b'\\' | b'^') {
                at + 2
            } else {
                at + 1
            };
            if name + 4 <= end && is_name_segment(aml, name) {
                names.insert(String::from_utf8_lossy(&aml[name..name + 4]).into_owned());
            }
        }
        at += 1;
    }
    names
}

/// The statements name something other than the answer buffers and Switch temporaries: a variable, a method.
fn acts(aml: &[u8], start: usize, end: usize, returned: &HashSet<String>) -> bool {
    let mut at = start;
    while at + 4 <= end {
        if is_name_segment(aml, at) {
            let name = String::from_utf8_lossy(&aml[at..at + 4]);
            if !name.starts_with("_T_") && !returned.contains(name.as_ref()) {
                return true;
            }
        }
        at += 1;
    }
    false
}

fn is_name_segment(aml: &[u8], at: usize) -> bool {
    at + 4 <= aml.len()
        && (aml[at].is_ascii_uppercase() || aml[at] == b'_')
        && is_name_char(aml[at + 1])
        && is_name_char(aml[at + 2])
        && is_name_char(aml[at + 3])
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}
