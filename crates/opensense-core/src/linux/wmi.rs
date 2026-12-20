//! Linux ACPI-WMI transport backed by the `opensense-wmi` kernel module (`/dev/opensense-wmi`).

use std::alloc::{Layout, alloc_zeroed, handle_alloc_error};
use std::env;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;

use opensense_contract::bios;

use crate::error::{Error, Result};
use crate::hardware::acer_protocol::{ACTION_CLASS, BATTERY_CLASS, EVENT_CLASS, GAMING_CLASS};
use crate::hardware::wmi::{WmiArgument, WmiArrayResult, WmiOutputs, WmiTransport, WmiValue, access_denied};

/// Default character device exposed by the `opensense-wmi` kernel module.
pub const OPENSENSE_WMI_DEVICE_PATH: &str = "/dev/opensense-wmi";

/// Environment variable overriding [`OPENSENSE_WMI_DEVICE_PATH`].
pub const OPENSENSE_WMI_DEVICE_ENV: &str = "OPENSENSE_WMI_DEVICE";

/// Magic byte shared with `kernel/opensense-wmi/opensense_wmi.h`.
pub const OPENSENSE_WMI_MAGIC: u8 = b'O';

/// UAPI ABI version expected from the kernel module.
pub const OPENSENSE_WMI_ABI_VERSION: u32 = 1;

/// Maximum input/output buffer size in [`WmiMethodCall`] and [`WmiBlockQuery`].
pub const OPENSENSE_WMI_MAX_BUF: usize = 4096;

/// Maximum payload size in [`WmiEventRecord`].
pub const OPENSENSE_WMI_EVENT_MAX: usize = 64;

pub const CLASS_GAMING: u32 = 0;
pub const CLASS_ACTION: u32 = 1;
pub const CLASS_BATTERY: u32 = 2;
pub const CLASS_EVENT: u32 = 3;
pub const CLASS_BIOS_METHOD: u32 = 4;
pub const CLASS_BIOS_LIST: u32 = 5;

pub const TYPE_NONE: u32 = 0;
pub const TYPE_INTEGER: u32 = 1;
pub const TYPE_BUFFER: u32 = 2;
pub const TYPE_STRING: u32 = 3;

const GET_BIOS_SETTING_METHOD: &str = "GetBiosSetting";

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const IOC_RW: u32 = IOC_READ | IOC_WRITE;

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::Ioctl
}

const fn ior(ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ioc(IOC_READ, ty, nr, size)
}

const fn iowr(ty: u8, nr: u8, size: usize) -> libc::Ioctl {
    ioc(IOC_RW, ty, nr, size)
}

/// Device metadata returned by [`IOCTL_GET_INFO`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WmiInfo {
    pub abi_version: u32,
    pub present_mask: u32,
    pub bios_list_count: u32,
    pub flags: u32,
}

/// Method evaluation request/response passed to [`IOCTL_EVAL_METHOD`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmiMethodCall {
    pub class_id: u32,
    pub instance: u32,
    pub method_id: u32,
    pub in_len: u32,
    pub out_type: u32,
    pub out_len: u32,
    pub in_buf: [u8; OPENSENSE_WMI_MAX_BUF],
    pub out_buf: [u8; OPENSENSE_WMI_MAX_BUF],
}

/// Data block query request/response passed to [`IOCTL_QUERY_BLOCK`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct WmiBlockQuery {
    pub class_id: u32,
    pub instance: u32,
    pub out_type: u32,
    pub out_len: u32,
    pub out_buf: [u8; OPENSENSE_WMI_MAX_BUF],
}

/// Event record read from `/dev/opensense-wmi`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WmiEventRecord {
    pub timestamp_ns: u64,
    pub sequence: u32,
    pub data_len: u32,
    pub data: [u8; OPENSENSE_WMI_EVENT_MAX],
}

impl Default for WmiEventRecord {
    fn default() -> Self {
        Self {
            timestamp_ns: 0,
            sequence: 0,
            data_len: 0,
            data: [0; OPENSENSE_WMI_EVENT_MAX],
        }
    }
}

pub const IOCTL_GET_INFO: libc::Ioctl = ior(OPENSENSE_WMI_MAGIC, 0x01, size_of::<WmiInfo>());
pub const IOCTL_EVAL_METHOD: libc::Ioctl = iowr(OPENSENSE_WMI_MAGIC, 0x02, size_of::<WmiMethodCall>());
pub const IOCTL_QUERY_BLOCK: libc::Ioctl = iowr(OPENSENSE_WMI_MAGIC, 0x03, size_of::<WmiBlockQuery>());

/// Resolves the WMI character device path, honoring `OPENSENSE_WMI_DEVICE` when set and non-empty.
pub fn default_device_path() -> PathBuf {
    env::var_os(OPENSENSE_WMI_DEVICE_ENV)
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(OPENSENSE_WMI_DEVICE_PATH), PathBuf::from)
}

/// Allocates a zeroed `WmiMethodCall` directly on the heap to avoid putting an ~8 KB buffer on the stack.
fn alloc_method_call() -> Box<WmiMethodCall> {
    let layout = Layout::new::<WmiMethodCall>();
    // SAFETY: `WmiMethodCall` is `#[repr(C)]` containing only integer and byte-array fields, so all-zeros is valid.
    unsafe {
        let ptr = alloc_zeroed(layout).cast::<WmiMethodCall>();
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        Box::from_raw(ptr)
    }
}

/// Allocates a zeroed `WmiBlockQuery` directly on the heap to avoid putting a ~4 KB buffer on the stack.
fn alloc_block_query() -> Box<WmiBlockQuery> {
    let layout = Layout::new::<WmiBlockQuery>();
    // SAFETY: `WmiBlockQuery` is `#[repr(C)]` containing only integer and byte-array fields, so all-zeros is valid.
    unsafe {
        let ptr = alloc_zeroed(layout).cast::<WmiBlockQuery>();
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        Box::from_raw(ptr)
    }
}

/// Maps a class name to its UAPI class id.
fn class_id_for(class: &str) -> Option<u32> {
    if class == GAMING_CLASS {
        Some(CLASS_GAMING)
    } else if class == ACTION_CLASS {
        Some(CLASS_ACTION)
    } else if class == BATTERY_CLASS {
        Some(CLASS_BATTERY)
    } else if class == EVENT_CLASS {
        Some(CLASS_EVENT)
    } else if class == bios::METHOD_CLASS {
        Some(CLASS_BIOS_METHOD)
    } else if class == bios::LIST_CLASS {
        Some(CLASS_BIOS_LIST)
    } else {
        None
    }
}

/// `(method_id, default_input_width)` for `AcerGamingFunction` methods 1..=23.
fn gaming_method(method: &str) -> Option<(u32, usize)> {
    match method {
        "SetGamingProfile" => Some((1, 8)),
        "SetGamingLED" => Some((2, 8)),
        "GetGamingProfile" => Some((3, 4)),
        "GetGamingLED" => Some((4, 4)),
        "GetGamingSysInfo" => Some((5, 4)),
        "SetGamingRgbKb" => Some((6, 4)),
        "GetGamingRgbKb" => Some((7, 4)),
        "SetGamingProfileSetting" => Some((8, 8)),
        "GetGamingProfileSetting" => Some((9, 4)),
        "SetGamingLEDBehavior" => Some((10, 8)),
        "GetGamingLEDBehavior" => Some((11, 4)),
        "SetGamingLEDColor" => Some((12, 8)),
        "GetGamingLEDColor" => Some((13, 4)),
        "SetGamingFanBehavior" => Some((14, 8)),
        "GetGamingFanBehavior" => Some((15, 4)),
        "SetGamingFanSpeed" => Some((16, 8)),
        "GetGamingFanSpeed" => Some((17, 4)),
        "SetGamingFanTable" => Some((18, 8)),
        "GetGamingFanTable" => Some((19, 0)),
        "SetGamingKBBacklight" => Some((20, 16)),
        "GetGamingKBBacklight" => Some((21, 0)),
        "SetGamingMiscSetting" => Some((22, 8)),
        "GetGamingMiscSetting" => Some((23, 4)),
        _ => None,
    }
}

/// `(method_id, input_width)` for `APGeAction`.
fn action_method(method: &str) -> Option<(u32, usize)> {
    match method {
        "SetFunction" => Some((1, 8)),
        "GetFunction" => Some((2, 4)),
        _ => None,
    }
}

/// Method ids for `BatteryControl` (verified against AN515-57 V1.17 and PHN16-73 V1.28 MOF/ASL).
fn battery_method(method: &str) -> Option<u32> {
    match method {
        "GetBattInfoInterface" => Some(19),
        "GetBatteryHealthControlStatus" => Some(20),
        "SetBatteryHealthControl" => Some(21),
        _ => None,
    }
}

/// Method ids for `MethodForPowerShell`.
fn bios_method(method: &str) -> Option<u32> {
    match method {
        bios::SET_METHOD => Some(1),
        GET_BIOS_SETTING_METHOD => Some(2),
        bios::LOAD_DEFAULTS_METHOD => Some(3),
        bios::LOAD_USER_DEFAULTS_METHOD => Some(4),
        _ => None,
    }
}

fn resolve_method(class: &str, method: &str) -> Result<(u32, u32, usize)> {
    match class_id_for(class) {
        Some(CLASS_GAMING) => gaming_method(method)
            .map(|(id, width)| (CLASS_GAMING, id, width))
            .ok_or_else(|| Error::wmi(format!("Unknown method {class}.{method}."))),
        Some(CLASS_ACTION) => action_method(method)
            .map(|(id, width)| (CLASS_ACTION, id, width))
            .ok_or_else(|| Error::wmi(format!("Unknown method {class}.{method}."))),
        Some(CLASS_BATTERY) => battery_method(method)
            .map(|id| (CLASS_BATTERY, id, 0))
            .ok_or_else(|| Error::wmi(format!("Unknown method {class}.{method}."))),
        Some(CLASS_BIOS_METHOD) => bios_method(method)
            .map(|id| (CLASS_BIOS_METHOD, id, 0))
            .ok_or_else(|| Error::wmi(format!("Unknown method {class}.{method}."))),
        _ => Err(Error::wmi(format!(
            "WMI class {class} does not expose method {method}."
        ))),
    }
}

fn is_permission_errno(errno: Option<i32>) -> bool {
    matches!(errno, Some(libc::EACCES | libc::EPERM))
}

fn is_missing_errno(errno: Option<i32>) -> bool {
    matches!(errno, Some(libc::ENOENT | libc::ENODEV | libc::ENXIO))
}

fn is_stale_fd_errno(errno: Option<i32>) -> bool {
    matches!(errno, Some(libc::ENODEV | libc::EBADF | libc::EPIPE | libc::ENXIO))
}

fn map_os_error(context: &str, error: io::Error) -> Error {
    if is_permission_errno(error.raw_os_error()) {
        access_denied()
    } else {
        Error::wmi(format!("{context}: {error}"))
    }
}

fn encode_integer_le(value: u64, width: usize) -> [u8; 8] {
    let mut bytes = value.to_le_bytes();
    if width < 8 {
        bytes[width..].fill(0);
    }
    bytes
}

/// Decodes a little-endian integer payload (from `TYPE_INTEGER` or `TYPE_BUFFER`).
fn decode_u64_output(out_type: u32, buf: &[u8]) -> Result<u64> {
    if !matches!(out_type, TYPE_INTEGER | TYPE_BUFFER) {
        return Err(Error::wmi(format!(
            "Unexpected WMI output type {out_type} when an integer was expected."
        )));
    }
    if buf.is_empty() {
        return Err(Error::wmi("Firmware returned an empty integer output."));
    }
    let mut bytes = [0u8; 8];
    let n = buf.len().min(8);
    bytes[..n].copy_from_slice(&buf[..n]);
    Ok(u64::from_le_bytes(bytes))
}

/// Encodes a string using WMI's length-prefixed UTF-16LE format (`u16` byte length, then UTF-16LE code units).
fn encode_wmi_string(text: &str) -> Result<Vec<u8>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let byte_len = units
        .len()
        .checked_mul(2)
        .filter(|&len| len <= u16::MAX as usize && len + 2 <= OPENSENSE_WMI_MAX_BUF)
        .ok_or_else(|| Error::wmi("WMI string exceeds buffer capacity."))?;
    let mut out = Vec::with_capacity(2 + byte_len);
    out.extend_from_slice(&(byte_len as u16).to_le_bytes());
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(out)
}

/// Decodes one WMI length-prefixed UTF-16LE string from the start of `buf`, returning `(text, bytes_consumed)`.
fn decode_wmi_utf16_prefixed(buf: &[u8]) -> Result<(String, usize)> {
    if buf.is_empty() {
        return Ok((String::new(), 0));
    }
    if buf.len() < 2 {
        return Err(Error::wmi("Truncated WMI string length prefix."));
    }
    let byte_len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    if !byte_len.is_multiple_of(2) {
        return Err(Error::wmi("WMI UTF-16LE string has odd byte length."));
    }
    let end = 2usize
        .checked_add(byte_len)
        .filter(|&end| end <= buf.len())
        .ok_or_else(|| Error::wmi("Truncated WMI UTF-16LE string body."))?;
    let mut units = Vec::with_capacity(byte_len / 2);
    for &chunk in buf[2..end].as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(chunk);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Ok((String::from_utf16_lossy(&units), end))
}

/// Decodes a string returned by `IOCTL_EVAL_METHOD` or `IOCTL_QUERY_BLOCK`.
fn decode_wmi_string(out_type: u32, buf: &[u8]) -> Result<String> {
    match out_type {
        TYPE_NONE => Ok(String::new()),
        TYPE_STRING => {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Ok(String::from_utf8_lossy(&buf[..end]).into_owned())
        }
        TYPE_BUFFER => Ok(decode_wmi_utf16_prefixed(buf)?.0),
        other => Err(Error::wmi(format!(
            "Unexpected WMI output type {other} when a string was expected."
        ))),
    }
}

/// Decodes `MethodForPowerShell` outputs into `WmiOutputs`.
fn decode_bios_method_outputs(method_id: u32, out_type: u32, buf: &[u8]) -> Result<WmiOutputs> {
    if method_id == 2 {
        return match out_type {
            TYPE_BUFFER => {
                let (ret, consumed) = decode_wmi_utf16_prefixed(buf)?;
                let mut values = vec![("Return".to_owned(), WmiValue::Text(ret))];
                if consumed < buf.len() {
                    let (current, _) = decode_wmi_utf16_prefixed(&buf[consumed..])?;
                    values.push(("BiosCurrentSetting".to_owned(), WmiValue::Text(current)));
                }
                Ok(WmiOutputs::new(values))
            }
            TYPE_STRING => {
                let mut values = Vec::new();
                if let Some(nul) = buf.iter().position(|&b| b == 0) {
                    values.push((
                        "Return".to_owned(),
                        WmiValue::Text(String::from_utf8_lossy(&buf[..nul]).into_owned()),
                    ));
                    let rest = &buf[nul + 1..];
                    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                    if end > 0 {
                        values.push((
                            "BiosCurrentSetting".to_owned(),
                            WmiValue::Text(String::from_utf8_lossy(&rest[..end]).into_owned()),
                        ));
                    }
                } else {
                    values.push((
                        "Return".to_owned(),
                        WmiValue::Text(String::from_utf8_lossy(buf).into_owned()),
                    ));
                }
                Ok(WmiOutputs::new(values))
            }
            TYPE_NONE => Ok(WmiOutputs::new([("Return".to_owned(), WmiValue::Text(String::new()))])),
            other => Err(Error::wmi(format!(
                "Unexpected WMI output type {other} from MethodForPowerShell."
            ))),
        };
    }
    let text = decode_wmi_string(out_type, buf)?;
    Ok(WmiOutputs::new([("Return".to_owned(), WmiValue::Text(text))]))
}

fn find_arg<'a>(inputs: &'a [WmiArgument], name: &str) -> Option<&'a WmiValue> {
    inputs
        .iter()
        .find(|arg| arg.name.eq_ignore_ascii_case(name))
        .map(|arg| &arg.value)
}

fn require_int(inputs: &[WmiArgument], name: &str, max: u64) -> Result<u64> {
    match find_arg(inputs, name) {
        Some(WmiValue::Integer(value)) if *value <= max => Ok(*value),
        Some(WmiValue::Integer(value)) => Err(Error::wmi(format!(
            "Parameter {name} value {value} exceeds maximum {max}."
        ))),
        Some(_) => Err(Error::wmi(format!("Parameter {name} must be an integer."))),
        None => Err(Error::wmi(format!("Missing required parameter {name}."))),
    }
}

fn optional_bytes(inputs: &[WmiArgument], name: &str, len: usize) -> Result<Vec<u8>> {
    match find_arg(inputs, name) {
        None => Ok(vec![0u8; len]),
        Some(WmiValue::Bytes(bytes)) if bytes.len() <= len => {
            let mut out = vec![0u8; len];
            out[..bytes.len()].copy_from_slice(bytes);
            Ok(out)
        }
        Some(WmiValue::Bytes(bytes)) => Err(Error::wmi(format!(
            "Parameter {name} has {} bytes, expected at most {len}.",
            bytes.len()
        ))),
        Some(_) => Err(Error::wmi(format!("Parameter {name} must be a byte array."))),
    }
}

fn require_text<'a>(inputs: &'a [WmiArgument], name: &str) -> Result<&'a str> {
    match find_arg(inputs, name) {
        Some(WmiValue::Text(text)) => Ok(text.as_str()),
        Some(_) => Err(Error::wmi(format!("Parameter {name} must be a string."))),
        None => Err(Error::wmi(format!("Missing required parameter {name}."))),
    }
}

/// Packs `BatteryControl` method inputs into their exact ACPI binary buffer layout.
fn pack_battery_inputs(method_id: u32, inputs: &[WmiArgument]) -> Result<Vec<u8>> {
    match method_id {
        // GetBattInfoInterface(u32 uBatteryInfoIndex, u32 uBatteryNo) -> 8 bytes
        19 => {
            let index = require_int(inputs, "uBatteryInfoIndex", u32::MAX as u64)? as u32;
            let battery_no = require_int(inputs, "uBatteryNo", u32::MAX as u64)? as u32;
            let mut buf = Vec::with_capacity(8);
            buf.extend_from_slice(&index.to_le_bytes());
            buf.extend_from_slice(&battery_no.to_le_bytes());
            Ok(buf)
        }
        // GetBatteryHealthControlStatus(u8 uBatteryNo, u8 uFunctionQuery, u8[2] uReserved) -> 4 bytes
        20 => {
            let battery_no = require_int(inputs, "uBatteryNo", u8::MAX as u64)? as u8;
            let query = require_int(inputs, "uFunctionQuery", u8::MAX as u64)? as u8;
            let reserved = optional_bytes(inputs, "uReserved", 2)?;
            Ok(vec![battery_no, query, reserved[0], reserved[1]])
        }
        // SetBatteryHealthControl(u8 uBatteryNo, u8 uFunctionMask, u8 uFunctionStatus, u8[5] uReservedIn) -> 8 bytes
        21 => {
            let battery_no = require_int(inputs, "uBatteryNo", u8::MAX as u64)? as u8;
            let mask = require_int(inputs, "uFunctionMask", u8::MAX as u64)? as u8;
            let status = require_int(inputs, "uFunctionStatus", u8::MAX as u64)? as u8;
            let reserved = optional_bytes(inputs, "uReservedIn", 5)?;
            let mut buf = Vec::with_capacity(8);
            buf.push(battery_no);
            buf.push(mask);
            buf.push(status);
            buf.extend_from_slice(&reserved);
            Ok(buf)
        }
        _ => Err(Error::wmi(format!("Unsupported BatteryControl method id {method_id}."))),
    }
}

/// Unpacks `BatteryControl` method outputs from their exact ACPI binary buffer layout.
fn unpack_battery_outputs(method_id: u32, out_type: u32, buf: &[u8]) -> Result<WmiOutputs> {
    if !matches!(out_type, TYPE_BUFFER | TYPE_INTEGER) {
        return Err(Error::wmi(format!(
            "Unexpected WMI output type {out_type} from BatteryControl method {method_id}."
        )));
    }
    match method_id {
        // GetBattInfoInterface -> u32 uReturn
        19 => {
            if buf.len() < 4 {
                return Err(Error::wmi("GetBattInfoInterface returned fewer than 4 bytes."));
            }
            let value = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64;
            Ok(WmiOutputs::new([("uReturn".to_owned(), WmiValue::Integer(value))]))
        }
        // GetBatteryHealthControlStatus -> u8 uFunctionList, u8[2] uReturn, u8[5] uFunctionStatus
        20 => {
            if buf.len() < 8 {
                return Err(Error::wmi("GetBatteryHealthControlStatus returned fewer than 8 bytes."));
            }
            Ok(WmiOutputs::new([
                ("uFunctionList".to_owned(), WmiValue::Integer(buf[0] as u64)),
                ("uReturn".to_owned(), WmiValue::Bytes(buf[1..3].to_vec())),
                ("uFunctionStatus".to_owned(), WmiValue::Bytes(buf[3..8].to_vec())),
            ]))
        }
        // SetBatteryHealthControl -> u16 uReturn, u16 uReservedOut
        21 => {
            if buf.len() < 4 {
                return Err(Error::wmi("SetBatteryHealthControl returned fewer than 4 bytes."));
            }
            let ret = u16::from_le_bytes([buf[0], buf[1]]) as u64;
            let reserved = u16::from_le_bytes([buf[2], buf[3]]) as u64;
            Ok(WmiOutputs::new([
                ("uReturn".to_owned(), WmiValue::Integer(ret)),
                ("uReservedOut".to_owned(), WmiValue::Integer(reserved)),
            ]))
        }
        _ => Err(Error::wmi(format!("Unsupported BatteryControl method id {method_id}."))),
    }
}

/// Packs `MethodForPowerShell` string inputs into concatenated WMI UTF-16LE length-prefixed strings.
fn pack_bios_inputs(method_id: u32, inputs: &[WmiArgument]) -> Result<Vec<u8>> {
    let names: &[&str] = match method_id {
        1 => &["Password", "BiosItem", "BiosNewSetting"],
        2 => &["Password", "BiosItem"],
        3 | 4 => &["Password"],
        _ => {
            return Err(Error::wmi(format!(
                "Unsupported MethodForPowerShell method id {method_id}."
            )));
        }
    };
    let mut buf = Vec::new();
    for &name in names {
        let encoded = encode_wmi_string(require_text(inputs, name)?)?;
        if buf.len() + encoded.len() > OPENSENSE_WMI_MAX_BUF {
            return Err(Error::wmi("MethodForPowerShell input exceeds buffer capacity."));
        }
        buf.extend_from_slice(&encoded);
    }
    Ok(buf)
}

/// Decodes `GetGamingKBBacklight` output (`u8 gmReturn, u8[15] gmOutput`).
fn decode_kb_backlight_outputs(out_type: u32, buf: &[u8]) -> Result<WmiOutputs> {
    if out_type == TYPE_BUFFER && !buf.is_empty() {
        return Ok(WmiOutputs::new([
            ("gmReturn".to_owned(), WmiValue::Integer(buf[0] as u64)),
            ("gmOutput".to_owned(), WmiValue::Bytes(buf[1..].to_vec())),
        ]));
    }
    let raw = decode_u64_output(out_type, buf)?.to_le_bytes();
    Ok(WmiOutputs::new([
        ("gmReturn".to_owned(), WmiValue::Integer(raw[0] as u64)),
        ("gmOutput".to_owned(), WmiValue::Bytes(raw[1..].to_vec())),
    ]))
}

/// Decodes `GetGamingLED` output: either a u64 (pre-2.86) or `[gmReturn, gmOutput...]` (12 or 16 bytes).
fn decode_gaming_led_outputs(out_type: u32, buf: &[u8]) -> Result<WmiOutputs> {
    if out_type == TYPE_BUFFER && buf.len() > 8 {
        return Ok(WmiOutputs::new([
            ("gmReturn".to_owned(), WmiValue::Integer(buf[0] as u64)),
            ("gmOutput".to_owned(), WmiValue::Bytes(buf[1..].to_vec())),
        ]));
    }
    let value = decode_u64_output(out_type, buf)?;
    Ok(WmiOutputs::new([("gmOutput".to_owned(), WmiValue::Integer(value))]))
}

/// Decodes `invoke_array` output. For `GetGamingKBBacklight`, byte 0 is the status and the remaining bytes are data.
fn decode_array_result(class_id: u32, method_id: u32, out_type: u32, buf: &[u8]) -> Result<WmiArrayResult> {
    if class_id == CLASS_GAMING && method_id == 21 {
        if out_type == TYPE_BUFFER && !buf.is_empty() {
            return Ok(WmiArrayResult::new(buf[0] as u64, Some(buf[1..].to_vec())));
        }
        let raw = decode_u64_output(out_type, buf)?.to_le_bytes();
        return Ok(WmiArrayResult::new(raw[0] as u64, Some(raw[1..].to_vec())));
    }
    if out_type == TYPE_NONE {
        return Ok(WmiArrayResult::default());
    }
    let status = decode_u64_output(out_type, buf)?;
    Ok(WmiArrayResult::new(status, None))
}

/// Linux implementation of [`WmiTransport`] backed by `/dev/opensense-wmi`.
pub struct LinuxWmi {
    device_path: PathBuf,
    file: Mutex<Option<File>>,
}

impl Default for LinuxWmi {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxWmi {
    pub fn new() -> Self {
        Self::at(default_device_path())
    }

    pub fn at(device_path: PathBuf) -> Self {
        LinuxWmi {
            device_path,
            file: Mutex::new(None),
        }
    }

    fn with_file<T>(
        &self,
        work: impl FnOnce(&File) -> std::result::Result<T, io::Error>,
    ) -> std::result::Result<T, io::Error> {
        let mut guard = crate::lock(&self.file);
        if guard.is_none() {
            let opened = OpenOptions::new().read(true).write(true).open(&self.device_path)?;
            *guard = Some(opened);
        }
        let result = work(guard.as_ref().expect("opened"));
        if let Err(err) = &result
            && is_stale_fd_errno(err.raw_os_error())
        {
            *guard = None;
        }
        result
    }

    fn get_info(&self) -> std::result::Result<WmiInfo, io::Error> {
        let mut info = WmiInfo::default();
        self.with_file(|file| {
            // SAFETY: `info` is a valid, properly aligned `WmiInfo` matching `IOCTL_GET_INFO`.
            let rc = unsafe { libc::ioctl(file.as_raw_fd(), IOCTL_GET_INFO, &mut info) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(info)
            }
        })
    }

    fn checked_info(&self) -> Result<Option<WmiInfo>> {
        match self.get_info() {
            Ok(info) => {
                if info.abi_version != OPENSENSE_WMI_ABI_VERSION {
                    return Err(Error::wmi(format!(
                        "Unsupported opensense-wmi ABI version {} (expected {}).",
                        info.abi_version, OPENSENSE_WMI_ABI_VERSION
                    )));
                }
                Ok(Some(info))
            }
            Err(err) if is_permission_errno(err.raw_os_error()) => Err(access_denied()),
            Err(err) if is_missing_errno(err.raw_os_error()) => Ok(None),
            Err(err) => Err(map_os_error("IOCTL_GET_INFO failed", err)),
        }
    }

    fn eval_method(&self, class_id: u32, method_id: u32, input: &[u8]) -> Result<(u32, Vec<u8>)> {
        if input.len() > OPENSENSE_WMI_MAX_BUF {
            return Err(Error::wmi(format!(
                "WMI method input ({} bytes) exceeds maximum {OPENSENSE_WMI_MAX_BUF} bytes.",
                input.len()
            )));
        }
        let mut call = alloc_method_call();
        call.class_id = class_id;
        call.instance = 0;
        call.method_id = method_id;
        call.in_len = input.len() as u32;
        call.in_buf[..input.len()].copy_from_slice(input);
        let rc = self.with_file(|file| {
            // SAFETY: `call` is heap-allocated, valid, and matches `IOCTL_EVAL_METHOD`.
            let ret = unsafe { libc::ioctl(file.as_raw_fd(), IOCTL_EVAL_METHOD, &mut *call) };
            if ret < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(ret)
            }
        });
        if let Err(err) = rc {
            return Err(map_os_error("IOCTL_EVAL_METHOD failed", err));
        }
        let out_len = (call.out_len as usize).min(OPENSENSE_WMI_MAX_BUF);
        Ok((call.out_type, call.out_buf[..out_len].to_vec()))
    }

    fn query_block(&self, class_id: u32, instance: u32, query: &mut WmiBlockQuery) -> Result<(u32, usize)> {
        query.class_id = class_id;
        query.instance = instance;
        query.out_type = TYPE_NONE;
        query.out_len = 0;
        let rc = self.with_file(|file| {
            // SAFETY: `query` is valid and matches `IOCTL_QUERY_BLOCK`.
            let ret = unsafe { libc::ioctl(file.as_raw_fd(), IOCTL_QUERY_BLOCK, &raw mut *query) };
            if ret < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(ret)
            }
        });
        if let Err(err) = rc {
            return Err(map_os_error("IOCTL_QUERY_BLOCK failed", err));
        }
        let out_len = (query.out_len as usize).min(OPENSENSE_WMI_MAX_BUF);
        Ok((query.out_type, out_len))
    }
}

impl WmiTransport for LinuxWmi {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        let Some(class_id) = class_id_for(class) else {
            return Ok(false);
        };
        let Some(info) = self.checked_info()? else {
            return Ok(false);
        };
        Ok(info.present_mask & (1u32 << class_id) != 0)
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        let (class_id, method_id, default_width) = resolve_method(class, method)?;
        let width = if class_id == CLASS_GAMING && method_id == 6 && input > u32::MAX as u64 {
            // 2.86+ light-bar SetGamingRgbKb calls pass a 64-bit value with bar id and zone mask in bits 32+.
            8
        } else {
            default_width
        };
        if width != 4 && width != 8 {
            return Err(Error::wmi(format!("{class}.{method} does not take one integer value.")));
        }
        let encoded = encode_integer_le(input, width);
        let (out_type, out_buf) = self.eval_method(class_id, method_id, &encoded[..width])?;
        decode_u64_output(out_type, &out_buf)
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        let (class_id, method_id, _) = resolve_method(class, method)?;
        let payload = input.unwrap_or(&[]);
        let (out_type, out_buf) = self.eval_method(class_id, method_id, payload)?;
        decode_array_result(class_id, method_id, out_type, &out_buf)
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        let (class_id, method_id, default_width) = resolve_method(class, method)?;
        match class_id {
            CLASS_BATTERY => {
                let encoded = pack_battery_inputs(method_id, inputs)?;
                let (out_type, out_buf) = self.eval_method(class_id, method_id, &encoded)?;
                unpack_battery_outputs(method_id, out_type, &out_buf)
            }
            CLASS_BIOS_METHOD => {
                let encoded = pack_bios_inputs(method_id, inputs)?;
                let (out_type, out_buf) = self.eval_method(class_id, method_id, &encoded)?;
                decode_bios_method_outputs(method_id, out_type, &out_buf)
            }
            CLASS_GAMING => {
                let encoded = match inputs {
                    [] => Vec::new(),
                    [arg] => match &arg.value {
                        WmiValue::Integer(value) => {
                            let width = if method_id == 19 || method_id == 21 {
                                4
                            } else if method_id == 6 && *value > u32::MAX as u64 {
                                8
                            } else if default_width == 0 {
                                4
                            } else {
                                default_width
                            };
                            encode_integer_le(*value, width)[..width].to_vec()
                        }
                        WmiValue::Bytes(bytes) => bytes.clone(),
                        WmiValue::Text(_) => {
                            return Err(Error::wmi(format!("{class}.{method} does not accept string input.")));
                        }
                    },
                    _ => {
                        return Err(Error::wmi(format!(
                            "{class}.{method} takes at most one input parameter."
                        )));
                    }
                };
                let (out_type, out_buf) = self.eval_method(class_id, method_id, &encoded)?;
                match method_id {
                    4 => decode_gaming_led_outputs(out_type, &out_buf),
                    21 => decode_kb_backlight_outputs(out_type, &out_buf),
                    _ => Ok(WmiOutputs::new([(
                        "gmOutput".to_owned(),
                        WmiValue::Integer(decode_u64_output(out_type, &out_buf)?),
                    )])),
                }
            }
            CLASS_ACTION => {
                let [arg] = inputs else {
                    return Err(Error::wmi(format!("{class}.{method} takes one input parameter.")));
                };
                let WmiValue::Integer(value) = arg.value else {
                    return Err(Error::wmi(format!("{class}.{method} requires an integer input.")));
                };
                let encoded = encode_integer_le(value, default_width);
                let (out_type, out_buf) = self.eval_method(class_id, method_id, &encoded[..default_width])?;
                Ok(WmiOutputs::new([(
                    "uiOutput".to_owned(),
                    WmiValue::Integer(decode_u64_output(out_type, &out_buf)?),
                )]))
            }
            _ => Err(Error::wmi(format!("Unsupported class {class}."))),
        }
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        if class_id_for(class) != Some(CLASS_BIOS_LIST) || !property.eq_ignore_ascii_case(bios::LIST_PROPERTY) {
            return Ok(Vec::new());
        }
        let Some(info) = self.checked_info()? else {
            return Ok(Vec::new());
        };
        if info.present_mask & (1u32 << CLASS_BIOS_LIST) == 0 || info.bios_list_count == 0 {
            return Ok(Vec::new());
        }
        let mut query = alloc_block_query();
        let mut results = Vec::with_capacity(info.bios_list_count as usize);
        for instance in 0..info.bios_list_count {
            let (out_type, out_len) = self.query_block(CLASS_BIOS_LIST, instance, &mut query)?;
            results.push(decode_wmi_string(out_type, &query.out_buf[..out_len])?);
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::battery_protocol::{self, BatteryFunction, BatteryHealthStatus};

    #[test]
    fn uapi_struct_sizes_and_ioctls_match_contract() {
        assert_eq!(size_of::<WmiInfo>(), 16);
        assert_eq!(size_of::<WmiMethodCall>(), 8216);
        assert_eq!(size_of::<WmiBlockQuery>(), 4112);
        assert_eq!(size_of::<WmiEventRecord>(), 80);

        assert_eq!(IOCTL_GET_INFO as u32, 0x8010_4F01);
        assert_eq!(IOCTL_EVAL_METHOD as u32, 0xE018_4F02);
        assert_eq!(IOCTL_QUERY_BLOCK as u32, 0xD010_4F03);
    }

    #[test]
    fn gaming_and_action_method_mappings_match_protocol() {
        assert_eq!(gaming_method("SetGamingProfile"), Some((1, 8)));
        assert_eq!(gaming_method("SetGamingLED"), Some((2, 8)));
        assert_eq!(gaming_method("GetGamingProfile"), Some((3, 4)));
        assert_eq!(gaming_method("GetGamingLED"), Some((4, 4)));
        assert_eq!(gaming_method("GetGamingSysInfo"), Some((5, 4)));
        assert_eq!(gaming_method("SetGamingRgbKb"), Some((6, 4)));
        assert_eq!(gaming_method("GetGamingRgbKb"), Some((7, 4)));
        assert_eq!(gaming_method("SetGamingFanBehavior"), Some((14, 8)));
        assert_eq!(gaming_method("GetGamingFanBehavior"), Some((15, 4)));
        assert_eq!(gaming_method("SetGamingFanSpeed"), Some((16, 8)));
        assert_eq!(gaming_method("GetGamingFanSpeed"), Some((17, 4)));
        assert_eq!(gaming_method("SetGamingFanTable"), Some((18, 8)));
        assert_eq!(gaming_method("GetGamingFanTable"), Some((19, 0)));
        assert_eq!(gaming_method("SetGamingKBBacklight"), Some((20, 16)));
        assert_eq!(gaming_method("GetGamingKBBacklight"), Some((21, 0)));
        assert_eq!(gaming_method("SetGamingMiscSetting"), Some((22, 8)));
        assert_eq!(gaming_method("GetGamingMiscSetting"), Some((23, 4)));
        assert_eq!(action_method("SetFunction"), Some((1, 8)));
        assert_eq!(action_method("GetFunction"), Some((2, 4)));
        assert_eq!(battery_method("GetBattInfoInterface"), Some(19));
        assert_eq!(battery_method("GetBatteryHealthControlStatus"), Some(20));
        assert_eq!(battery_method("SetBatteryHealthControl"), Some(21));
    }

    #[test]
    fn battery_control_pack_and_unpack() {
        let info_in = pack_battery_inputs(
            19,
            &[
                WmiArgument::integer("uBatteryInfoIndex", 8),
                WmiArgument::integer("uBatteryNo", 1),
            ],
        )
        .unwrap();
        assert_eq!(info_in, [8, 0, 0, 0, 1, 0, 0, 0]);
        let info_out = unpack_battery_outputs(19, TYPE_BUFFER, &0x0BE0u32.to_le_bytes()).unwrap();
        assert_eq!(info_out.value("uReturn"), Some(0x0BE0));

        let status_in = pack_battery_inputs(20, &battery_protocol::status_arguments()).unwrap();
        assert_eq!(status_in, [1, 1, 0, 0]);
        let raw_status = [0x03u8, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        let status_out = unpack_battery_outputs(20, TYPE_BUFFER, &raw_status).unwrap();
        assert_eq!(
            battery_protocol::decode_status(&status_out),
            Some(BatteryHealthStatus {
                health_mode_supported: true,
                calibration_supported: true,
                health_mode: true,
                calibrating: false,
            })
        );

        let set_in =
            pack_battery_inputs(21, &battery_protocol::set_arguments(BatteryFunction::HealthMode, true)).unwrap();
        assert_eq!(set_in, [1, 1, 1, 0, 0, 0, 0, 0]);
        let set_out = unpack_battery_outputs(21, TYPE_BUFFER, &[0x00, 0x00, 0x34, 0x12]).unwrap();
        assert!(battery_protocol::set_succeeded(&set_out));
        assert_eq!(set_out.value("uReservedOut"), Some(0x1234));
    }

    #[test]
    fn wmi_utf16le_string_round_trip_and_bios_marshaling() {
        let encoded = encode_wmi_string("Wi-Fi").unwrap();
        assert_eq!(encoded, [10, 0, b'W', 0, b'i', 0, b'-', 0, b'F', 0, b'i', 0]);
        assert_eq!(decode_wmi_string(TYPE_BUFFER, &encoded).unwrap(), "Wi-Fi");
        assert_eq!(
            decode_wmi_string(TYPE_STRING, b"Wi-Fi, Enabled[Disabled;Enabled;]\0").unwrap(),
            "Wi-Fi, Enabled[Disabled;Enabled;]"
        );
        assert_eq!(decode_wmi_string(TYPE_NONE, &[]).unwrap(), "");

        let empty = encode_wmi_string("").unwrap();
        assert_eq!(empty, [0, 0]);
        assert_eq!(decode_wmi_string(TYPE_BUFFER, &empty).unwrap(), "");

        let packed = pack_bios_inputs(
            1,
            &[
                WmiArgument::text("Password", ""),
                WmiArgument::text("BiosItem", "Wi-Fi"),
                WmiArgument::text("BiosNewSetting", "Enabled"),
            ],
        )
        .unwrap();
        let (p, n1) = decode_wmi_utf16_prefixed(&packed).unwrap();
        let (item, n2) = decode_wmi_utf16_prefixed(&packed[n1..]).unwrap();
        let (val, n3) = decode_wmi_utf16_prefixed(&packed[n1 + n2..]).unwrap();
        assert_eq!((p.as_str(), item.as_str(), val.as_str()), ("", "Wi-Fi", "Enabled"));
        assert_eq!(n1 + n2 + n3, packed.len());

        let mut reply = encode_wmi_string("0x00 - Success").unwrap();
        reply.extend_from_slice(&encode_wmi_string("Enabled").unwrap());
        let get_out = decode_bios_method_outputs(2, TYPE_BUFFER, &reply).unwrap();
        assert_eq!(get_out.text("Return"), Some("0x00 - Success"));
        assert_eq!(get_out.text("BiosCurrentSetting"), Some("Enabled"));

        assert!(decode_wmi_utf16_prefixed(&[5, 0, b'a', 0, b'b']).is_err());
        assert!(decode_wmi_utf16_prefixed(&[3, 0, b'a', 0, b'b']).is_err());
    }

    #[test]
    fn kb_backlight_and_gaming_led_outputs_decode_correctly() {
        let mut kb = [0u8; 16];
        kb[0] = 0; // gmReturn = success
        kb[1] = 1; // breathing
        kb[2] = 5; // speed
        kb[3] = 100; // brightness
        kb[4] = 0xFF;
        kb[9] = 1; // repeated effect
        let out = decode_kb_backlight_outputs(TYPE_BUFFER, &kb).unwrap();
        assert_eq!(out.value("gmReturn"), Some(0));
        assert_eq!(out.bytes("gmOutput"), Some(&kb[1..]));

        let arr = decode_array_result(CLASS_GAMING, 21, TYPE_BUFFER, &kb).unwrap();
        assert_eq!(arr.status, 0);
        assert_eq!(arr.data.as_deref(), Some(&kb[1..]));

        // Pre-2.86 GetGamingLED(0x08) integer answer: all four zones enabled.
        let legacy = 0x0000_0F00_0000_0000u64.to_le_bytes();
        let legacy_out = decode_gaming_led_outputs(TYPE_INTEGER, &legacy).unwrap();
        assert_eq!(legacy_out.value("gmOutput"), Some(0x0000_0F00_0000_0000));
        assert_eq!(legacy_out.value("gmReturn"), None);

        // 2.91+ GetGamingLED(0x10) 16-byte array answer: gmReturn + 15 bytes.
        let mut modern = [0u8; 16];
        modern[0] = 0;
        modern[6] = 0x05;
        let modern_out = decode_gaming_led_outputs(TYPE_BUFFER, &modern).unwrap();
        assert_eq!(modern_out.value("gmReturn"), Some(0));
        assert_eq!(modern_out.bytes("gmOutput"), Some(&modern[1..]));
    }
}
