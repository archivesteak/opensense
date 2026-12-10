//! Acer's ACPI-WMI classes in `root\WMI`, through the WMI COM API.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Wmi::{
    CIM_FLAG_ARRAY, CIM_SINT8, CIM_SINT16, CIM_SINT32, CIM_SINT64, CIM_STRING, CIM_UINT8, CIM_UINT16, CIM_UINT32,
    CIM_UINT64, CIMTYPE_ENUMERATION, IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices,
    WBEM_E_ACCESS_DENIED, WBEM_E_INVALID_CLASS, WBEM_E_NOT_FOUND, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_NONSYSTEM_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE, WbemLocator,
};
use windows::core::{BSTR, HRESULT, PCWSTR};

use crate::com::{Variant, in_mta};
use crate::error::{Error, Result};

/// The result of a WMI call whose parameters include byte arrays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WmiArrayResult {
    /// The scalar output parameter (status/return code), 0 if none.
    pub status: u64,
    /// The byte-array output parameter, if the method has one.
    pub data: Option<Vec<u8>>,
}

impl WmiArrayResult {
    pub fn new(status: u64, data: Option<Vec<u8>>) -> Self {
        WmiArrayResult { status, data }
    }
}

/// A parameter's value: an integer (converted to the parameter's declared type), a byte array or a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WmiValue {
    Integer(u64),
    Bytes(Vec<u8>),
    Text(String),
}

/// A named input parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WmiArgument {
    pub name: String,
    pub value: WmiValue,
}

impl WmiArgument {
    pub fn integer(name: &str, value: u64) -> Self {
        WmiArgument {
            name: name.to_owned(),
            value: WmiValue::Integer(value),
        }
    }

    pub fn bytes(name: &str, value: Vec<u8>) -> Self {
        WmiArgument {
            name: name.to_owned(),
            value: WmiValue::Bytes(value),
        }
    }

    pub fn text(name: &str, value: &str) -> Self {
        WmiArgument {
            name: name.to_owned(),
            value: WmiValue::Text(value.to_owned()),
        }
    }
}

/// The output parameters of a method called with [`WmiTransport::invoke_named`], by name (any case).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WmiOutputs {
    values: Vec<(String, WmiValue)>,
}

impl WmiOutputs {
    pub fn new(values: impl IntoIterator<Item = (String, WmiValue)>) -> Self {
        WmiOutputs {
            values: values.into_iter().collect(),
        }
    }

    fn get(&self, name: &str) -> Option<&WmiValue> {
        self.values
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }

    /// An integer output, or None if the method has none by that name.
    pub fn value(&self, name: &str) -> Option<u64> {
        match self.get(name) {
            Some(WmiValue::Integer(value)) => Some(*value),
            _ => None,
        }
    }

    /// A byte-array output, or None if the method has none by that name.
    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        match self.get(name) {
            Some(WmiValue::Bytes(bytes)) => Some(bytes),
            _ => None,
        }
    }

    /// A string output, or None if the method has none by that name.
    pub fn text(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(WmiValue::Text(text)) => Some(text),
            _ => None,
        }
    }
}

impl fmt::Display for WmiOutputs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sorted: Vec<_> = self.values.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        let parts: Vec<String> = sorted
            .into_iter()
            .map(|(name, value)| match value {
                WmiValue::Bytes(bytes) => format!("{name}=[{}]", hex(bytes)),
                WmiValue::Text(text) => format!("{name}=\"{text}\""),
                WmiValue::Integer(value) => format!("{name}=0x{value:X}"),
            })
            .collect();
        f.write_str(&parts.join(" "))
    }
}

/// Upper-case hex without separators (.NET's `Convert.ToHexString`).
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Invokes methods on the Acer ACPI-WMI classes.
pub trait WmiTransport: Send + Sync {
    /// Fails only when access is denied.
    fn is_class_available(&self, class: &str) -> Result<bool>;

    /// Calls a method with one integer input and returns its integer output.
    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64>;

    /// Calls a method whose input is a byte array (or that has no input) and returns its outputs.
    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult>;

    /// Calls a method that takes several parameters, by name, and returns all of its outputs.
    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs>;

    /// The string property `property` of every instance of a data class, in instance order (a class with one string per
    /// setting, such as `ListBIOSSettings`). Empty when the class is missing.
    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>>;

    /// Whether the method's input parameter is declared as an array (firmware-version dependent for some methods).
    fn has_array_input(&self, class: &str, method: &str) -> Result<bool>;
}

pub fn access_denied() -> Error {
    Error::AccessDenied("Administrator rights are required to access the Acer firmware interface.".to_owned())
}

/// ManagementStatus names for the codes the C# messages showed.
fn status_name(code: HRESULT) -> String {
    match code.0 as u32 {
        0x8004_1001 => "Failed".to_owned(),
        0x8004_1002 => "NotFound".to_owned(),
        0x8004_1003 => "AccessDenied".to_owned(),
        0x8004_1008 => "InvalidParameter".to_owned(),
        0x8004_1010 => "InvalidClass".to_owned(),
        0x8004_1013 => "ProviderLoadFailure".to_owned(),
        0x8004_1017 => "InvalidQuery".to_owned(),
        0x8004_1024 => "NotSupported".to_owned(),
        0x8004_102F => "InvalidMethod".to_owned(),
        0x8004_1030 => "InvalidMethodParameters".to_owned(),
        other => format!("0x{other:08X}"),
    }
}

fn is_access_denied(error: &windows::core::Error) -> bool {
    error.code() == HRESULT(WBEM_E_ACCESS_DENIED.0) || error.code() == E_ACCESSDENIED
}

fn is_missing(error: &windows::core::Error) -> bool {
    error.code() == HRESULT(WBEM_E_INVALID_CLASS.0) || error.code() == HRESULT(WBEM_E_NOT_FOUND.0)
}

/// An output value with its CIM type taken into account (WMI hands 64-bit integers over as strings, 32-bit ones as
/// signed).
enum Cim {
    Unsigned(u64),
    Signed(i64),
    Bytes(Vec<u8>),
    Text(String),
    Other,
    Null,
}

fn from_variant(variant: &Variant, cim_type: i32) -> Cim {
    if variant.is_empty() {
        return Cim::Null;
    }
    let base = CIMTYPE_ENUMERATION(cim_type & !CIM_FLAG_ARRAY.0);
    if cim_type & CIM_FLAG_ARRAY.0 != 0 {
        return match (base, variant.bytes()) {
            (CIM_UINT8, Some(bytes)) => Cim::Bytes(bytes),
            _ => Cim::Other,
        };
    }
    let integer = variant.integer();
    match base {
        CIM_UINT8 => integer.map_or(Cim::Other, |v| Cim::Unsigned(v as u8 as u64)),
        CIM_UINT16 => integer.map_or(Cim::Other, |v| Cim::Unsigned(v as u16 as u64)),
        CIM_UINT32 => integer.map_or(Cim::Other, |v| Cim::Unsigned(v as u32 as u64)),
        CIM_SINT8 | CIM_SINT16 | CIM_SINT32 => integer.map_or(Cim::Other, |v| Cim::Signed(v as i64)),
        CIM_UINT64 => variant
            .text()
            .and_then(|t| t.parse().ok())
            .map_or(Cim::Other, Cim::Unsigned),
        CIM_SINT64 => variant
            .text()
            .and_then(|t| t.parse().ok())
            .map_or(Cim::Other, Cim::Signed),
        CIM_STRING => variant.text().map_or(Cim::Other, Cim::Text),
        _ => Cim::Other,
    }
}

/// The integer a method answers, by name rather than by the order WMI lists its parameters in: `gmOutput` for the payload,
/// `gmReturn` for the status where the payload is an array; otherwise its only scalar output. None when it has none (only
/// `ReturnValue`).
fn scalar(outputs: &[(String, Cim)], status_only: bool) -> Result<Option<u64>> {
    let candidates: Vec<&(String, Cim)> = outputs
        .iter()
        .filter(|(n, v)| !matches!(v, Cim::Null) && !n.eq_ignore_ascii_case("ReturnValue"))
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let wanted = if status_only { "gmReturn" } else { "gmOutput" };
    let chosen = match candidates.iter().find(|(n, _)| n.eq_ignore_ascii_case(wanted)) {
        Some(named) => named,
        None if candidates.len() > 1 => {
            let names: Vec<&str> = candidates.iter().map(|(n, _)| n.as_str()).collect();
            return Err(Error::wmi(format!("Ambiguous firmware outputs: {}.", names.join(", "))));
        }
        None => candidates[0],
    };
    match chosen.1 {
        Cim::Unsigned(value) => Ok(Some(value)),
        Cim::Signed(value) if value >= 0 => Ok(Some(value as u64)),
        _ => Err(Error::wmi(format!("Firmware output {} is not an integer.", chosen.0))),
    }
}

/// A declared parameter of a method.
struct Parameter {
    name: String,
    cim_type: i32,
}

impl Parameter {
    fn is_array(&self) -> bool {
        self.cim_type & CIM_FLAG_ARRAY.0 != 0
    }

    fn base(&self) -> CIMTYPE_ENUMERATION {
        CIMTYPE_ENUMERATION(self.cim_type & !CIM_FLAG_ARRAY.0)
    }

    fn type_name(&self) -> &'static str {
        match self.base() {
            CIM_UINT8 => "UInt8",
            CIM_UINT16 => "UInt16",
            CIM_UINT32 => "UInt32",
            CIM_UINT64 => "UInt64",
            CIM_STRING => "String",
            _ => "Object",
        }
    }

    /// A value for this parameter: integers in range, byte arrays copied.
    fn to_variant(&self, value: &WmiValue) -> Result<Variant> {
        let does_not_fit =
            |shown: String| Error::wmi(format!("{shown} does not fit a {} parameter.", self.type_name()));
        match (self.base(), self.is_array(), value) {
            (CIM_STRING, false, WmiValue::Text(text)) => Ok(Variant::from_text(text)),
            (CIM_UINT8, true, WmiValue::Bytes(bytes)) => Ok(Variant::from_bytes(bytes)),
            (_, true, _) => Err(Error::wmi(format!(
                "Cannot pass {} as a {} array.",
                kind(value),
                self.type_name()
            ))),
            (base, false, WmiValue::Integer(v)) => match base {
                CIM_UINT8 => u8::try_from(*v)
                    .map(Variant::from_u8)
                    .map_err(|_| does_not_fit(v.to_string())),
                CIM_UINT16 => u16::try_from(*v)
                    .map(|v| Variant::from_i32(v as i32))
                    .map_err(|_| does_not_fit(v.to_string())),
                // WMI takes a uint32 as VT_I4 with the same bits.
                CIM_UINT32 => u32::try_from(*v)
                    .map(|v| Variant::from_i32(v as i32))
                    .map_err(|_| does_not_fit(v.to_string())),
                CIM_UINT64 => Ok(Variant::from_text(&v.to_string())),
                _ => Err(Error::wmi(format!(
                    "Parameters of type {} are not supported.",
                    self.type_name()
                ))),
            },
            (_, false, value) => Err(does_not_fit(kind(value).to_owned())),
        }
    }
}

fn kind(value: &WmiValue) -> &'static str {
    match value {
        WmiValue::Integer(_) => "UInt64",
        WmiValue::Bytes(_) => "Byte[]",
        WmiValue::Text(_) => "String",
    }
}

/// The COM objects, used in the multithreaded apartment only (see [`in_mta`]).
struct Connection {
    services: IWbemServices,
    /// Each class's first instance's path, or None when the class isn't there.
    instances: HashMap<String, Option<BSTR>>,
    classes: HashMap<String, IWbemClassObject>,
}

// SAFETY: WMI's proxies live in the multithreaded apartment, where any of its threads may call them; every use goes
// through `in_mta` and the transport's lock.
unsafe impl Send for Connection {}

/// The real transport. Calls are serialised: the firmware is not re-entrant.
#[derive(Default)]
pub struct WindowsWmi {
    connection: Mutex<Option<Connection>>,
}

impl WindowsWmi {
    pub fn new() -> Self {
        WindowsWmi::default()
    }

    fn with<T: Send>(&self, work: impl FnOnce(&mut Connection) -> Result<T> + Send) -> Result<T> {
        in_mta(|| {
            let mut guard = self.connection.lock().unwrap_or_else(|p| p.into_inner());
            if guard.is_none() {
                *guard = Some(connect().map_err(|e| {
                    if is_access_denied(&e) {
                        access_denied()
                    } else {
                        Error::wmi(format!("root\\WMI: {}", e.message()))
                    }
                })?);
            }
            work(guard.as_mut().expect("connected"))
        })
    }
}

fn connect() -> windows::core::Result<Connection> {
    // SAFETY: plain COM calls in the MTA.
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let services = locator.ConnectServer(
            &BSTR::from("ROOT\\WMI"),
            &BSTR::new(),
            &BSTR::new(),
            &BSTR::new(),
            0,
            &BSTR::new(),
            None,
        )?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        Ok(Connection {
            services,
            instances: HashMap::new(),
            classes: HashMap::new(),
        })
    }
}

/// Every non-system property of `object` with its value and CIM type, in order.
fn properties(object: &IWbemClassObject) -> windows::core::Result<Vec<(String, Variant, i32)>> {
    let mut found = Vec::new();
    // SAFETY: enumeration of a live object; each name and value is owned by the loop.
    unsafe {
        object.BeginEnumeration(WBEM_FLAG_NONSYSTEM_ONLY.0)?;
        loop {
            let mut name = BSTR::new();
            let mut value = Variant::default();
            let mut cim_type = 0i32;
            object.Next(0, &mut name, &mut value.0, &mut cim_type, std::ptr::null_mut())?;
            // WBEM_S_NO_MORE_DATA is a success code: the end shows as no name.
            if name.is_empty() {
                break;
            }
            found.push((String::from_utf16_lossy(&name), value, cim_type));
        }
        let _ = object.EndEnumeration();
    }
    Ok(found)
}

fn query(services: &IWbemServices, text: &str) -> windows::core::Result<IEnumWbemClassObject> {
    // SAFETY: plain COM call.
    unsafe {
        services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(text),
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
            None,
        )
    }
}

/// The next object of a query, None at its end.
fn next(objects: &IEnumWbemClassObject) -> windows::core::Result<Option<IWbemClassObject>> {
    let mut found = [None];
    let mut returned = 0u32;
    // SAFETY: one slot for one object.
    let status = unsafe { objects.Next(WBEM_INFINITE, &mut found, &mut returned) };
    status.ok()?;
    Ok(if returned == 0 { None } else { found[0].take() })
}

fn get_text(object: &IWbemClassObject, name: &str) -> Option<String> {
    let mut value = Variant::default();
    let name = windows::core::HSTRING::from(name);
    // SAFETY: reading a property into an owned VARIANT.
    unsafe { object.Get(PCWSTR(name.as_ptr()), 0, &mut value.0, None, None).ok()? };
    value.text()
}

impl Connection {
    /// The path of the class's first instance; None when the class is missing.
    fn instance(&mut self, class: &str) -> Result<Option<BSTR>> {
        if let Some(cached) = self.instances.get(class) {
            return Ok(cached.clone());
        }
        let found = match query(&self.services, &format!("SELECT * FROM {class}")).and_then(|objects| next(&objects)) {
            Ok(object) => object.and_then(|o| get_text(&o, "__PATH")).map(BSTR::from),
            Err(e) if is_access_denied(&e) => return Err(access_denied()),
            Err(e) if is_missing(&e) => None,
            Err(e) => {
                return Err(Error::wmi(format!(
                    "WMI class {class} could not be queried: {}",
                    status_name(e.code())
                )));
            }
        };
        self.instances.insert(class.to_owned(), found.clone());
        Ok(found)
    }

    fn class(&mut self, class: &str) -> windows::core::Result<IWbemClassObject> {
        if let Some(cached) = self.classes.get(class) {
            return Ok(cached.clone());
        }
        let mut object = None;
        // SAFETY: plain COM call with an out slot.
        unsafe {
            self.services.GetObject(
                &BSTR::from(class),
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                Some(&mut object),
                None,
            )?;
        }
        let object = object.ok_or_else(|| windows::core::Error::from_hresult(HRESULT(WBEM_E_NOT_FOUND.0)))?;
        self.classes.insert(class.to_owned(), object.clone());
        Ok(object)
    }

    /// A fresh instance of the method's input parameters (None when it takes none) and their declarations.
    fn method_parameters(
        &mut self,
        class: &str,
        method: &str,
    ) -> windows::core::Result<Option<(IWbemClassObject, Vec<Parameter>)>> {
        let definition = self.class(class)?;
        let mut input = None;
        let name = windows::core::HSTRING::from(method);
        // SAFETY: plain COM calls; the signature objects are owned.
        unsafe {
            definition.GetMethod(PCWSTR(name.as_ptr()), 0, &mut input, std::ptr::null_mut())?;
            let Some(signature) = input else {
                return Ok(None);
            };
            let parameters = properties(&signature)?
                .into_iter()
                .map(|(name, _, cim_type)| Parameter { name, cim_type })
                .collect();
            Ok(Some((signature.SpawnInstance(0)?, parameters)))
        }
    }

    /// Calls `method` on the class's instance with what `fill` puts in, returning every output with its CIM type.
    fn call(
        &mut self,
        class: &str,
        method: &str,
        fill: impl FnOnce(Option<&IWbemClassObject>, &[Parameter]) -> Result<()>,
    ) -> Result<Vec<(String, Cim)>> {
        let path = self
            .instance(class)?
            .ok_or_else(|| Error::wmi(format!("WMI class {class} is not present on this machine.")))?;
        let failed = |e: windows::core::Error| {
            if is_access_denied(&e) {
                access_denied()
            } else {
                Error::wmi(format!("{class}.{method} failed: {}", status_name(e.code())))
            }
        };
        let parameters = self.method_parameters(class, method).map_err(failed)?;
        let (input, declared) = match &parameters {
            Some((input, declared)) => (Some(input), declared.as_slice()),
            None => (None, &[][..]),
        };
        fill(input, declared)?;
        let mut output = None;
        // SAFETY: plain COM call with an out slot.
        unsafe {
            self.services
                .ExecMethod(
                    &path,
                    &BSTR::from(method),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None,
                    input,
                    Some(&mut output),
                    None,
                )
                .map_err(failed)?;
        }
        let Some(output) = output else {
            return Ok(Vec::new());
        };
        let values = properties(&output).map_err(failed)?;
        Ok(values
            .into_iter()
            .map(|(name, value, cim_type)| (name, from_variant(&value, cim_type)))
            .collect())
    }
}

fn put(input: &IWbemClassObject, name: &str, value: &Variant) -> Result<()> {
    let wide = windows::core::HSTRING::from(name);
    // SAFETY: the value is a valid VARIANT for the call's duration.
    unsafe { input.Put(PCWSTR(wide.as_ptr()), 0, &value.0, 0) }
        .map_err(|e| Error::wmi(format!("{} could not be set: {}", name, status_name(e.code()))))
}

impl WmiTransport for WindowsWmi {
    fn is_class_available(&self, class: &str) -> Result<bool> {
        self.with(|c| Ok(c.instance(class)?.is_some()))
    }

    fn invoke(&self, class: &str, method: &str, input: u64) -> Result<u64> {
        self.with(|c| {
            let outputs = c.call(class, method, |parameters, declared| {
                let (Some(parameters), [parameter]) = (parameters, declared) else {
                    return Err(Error::wmi(format!("{class}.{method} does not take one value.")));
                };
                // As the C# transport did: the input is cut to the parameter's width.
                let value = match parameter.base() {
                    CIM_UINT8 => Variant::from_u8(input as u8),
                    CIM_UINT16 => Variant::from_i32(input as u16 as i32),
                    CIM_UINT32 => Variant::from_i32(input as u32 as i32),
                    _ => Variant::from_text(&input.to_string()),
                };
                put(parameters, &parameter.name, &value)
            })?;
            let scalars: Vec<(String, Cim)> = outputs
                .into_iter()
                .filter(|(_, v)| !matches!(v, Cim::Bytes(_)))
                .collect();
            scalar(&scalars, false)?.ok_or_else(|| Error::wmi(format!("{class}.{method} returned no output value.")))
        })
    }

    fn invoke_array(&self, class: &str, method: &str, input: Option<&[u8]>) -> Result<WmiArrayResult> {
        self.with(|c| {
            let outputs = c.call(class, method, |parameters, declared| {
                match (input, parameters, declared) {
                    (Some(bytes), Some(parameters), [parameter]) => {
                        put(parameters, &parameter.name, &Variant::from_bytes(bytes))
                    }
                    (Some(_), Some(_), _) => Err(Error::wmi(format!("{class}.{method} does not take one value."))),
                    _ => Ok(()),
                }
            })?;
            let mut data = None;
            let mut scalars = Vec::new();
            for (name, value) in outputs {
                match value {
                    Cim::Bytes(bytes) => {
                        data.get_or_insert(bytes);
                    }
                    other => scalars.push((name, other)),
                }
            }
            Ok(WmiArrayResult {
                status: scalar(&scalars, true)?.unwrap_or(0),
                data,
            })
        })
    }

    fn invoke_named(&self, class: &str, method: &str, inputs: &[WmiArgument]) -> Result<WmiOutputs> {
        self.with(|c| {
            let outputs = c.call(class, method, |parameters, declared| {
                for argument in inputs {
                    let parameter = declared
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(&argument.name))
                        .ok_or_else(|| Error::wmi(format!("{class}.{method} has no parameter {}.", argument.name)))?;
                    let parameters = parameters.expect("a declared parameter has an input object");
                    put(parameters, &parameter.name, &parameter.to_variant(&argument.value)?)?;
                }
                Ok(())
            })?;
            Ok(WmiOutputs::new(
                outputs
                    .into_iter()
                    .filter(|(n, _)| n != "ReturnValue")
                    .filter_map(|(name, value)| match value {
                        Cim::Text(text) => Some((name, WmiValue::Text(text))),
                        Cim::Bytes(bytes) => Some((name, WmiValue::Bytes(bytes))),
                        Cim::Unsigned(value) => Some((name, WmiValue::Integer(value))),
                        _ => None,
                    }),
            ))
        })
    }

    fn read_strings(&self, class: &str, property: &str) -> Result<Vec<String>> {
        self.with(|c| {
            let read = || -> windows::core::Result<Vec<(usize, String)>> {
                let objects = query(&c.services, &format!("SELECT InstanceName, {property} FROM {class}"))?;
                let mut found = Vec::new();
                while let Some(object) = next(&objects)? {
                    found.push((
                        instance_index(get_text(&object, "InstanceName").as_deref()),
                        get_text(&object, property).unwrap_or_default(),
                    ));
                }
                Ok(found)
            };
            match read() {
                Ok(mut found) => {
                    // Instance names end in _<index>; the order the firmware numbered them in is the order it lists them in.
                    found.sort_by_key(|f| f.0);
                    Ok(found.into_iter().map(|f| f.1).collect())
                }
                Err(e) if is_access_denied(&e) => Err(access_denied()),
                Err(e) if is_missing(&e) => Ok(Vec::new()),
                Err(e) => Err(Error::wmi(format!(
                    "{class}.{property} could not be read: {}",
                    status_name(e.code())
                ))),
            }
        })
    }

    fn has_array_input(&self, class: &str, method: &str) -> Result<bool> {
        self.with(|c| {
            if c.instance(class)?.is_none() {
                return Ok(false);
            }
            match c.method_parameters(class, method) {
                Ok(parameters) => Ok(parameters.is_some_and(|(_, declared)| declared.iter().any(Parameter::is_array))),
                Err(e) if is_access_denied(&e) => Err(access_denied()),
                Err(e) => Err(Error::wmi(format!("{class}.{method}: {}", status_name(e.code())))),
            }
        })
    }
}

fn instance_index(name: Option<&str>) -> usize {
    name.and_then(|n| {
        let digits = &n[n.rfind('_').map_or(0, |i| i + 1)..];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            digits.parse().ok()
        }
    })
    .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Variant::{VT_ARRAY, VT_BSTR, VT_I4, VT_UI1};
    use windows::Win32::System::Wmi::CIM_BOOLEAN;

    use super::*;

    fn parameter(base: CIMTYPE_ENUMERATION, array: bool) -> Parameter {
        let cim_type = if array { base.0 | CIM_FLAG_ARRAY.0 } else { base.0 };
        Parameter {
            name: "value".to_owned(),
            cim_type,
        }
    }

    fn pass(base: CIMTYPE_ENUMERATION, array: bool, value: WmiValue) -> Result<Variant> {
        parameter(base, array).to_variant(&value)
    }

    #[test]
    fn integers_take_the_declared_parameter_type() {
        let byte = pass(CIM_UINT8, false, WmiValue::Integer(1)).unwrap();
        assert_eq!((VT_UI1, Some(1)), (byte.vt(), byte.integer()));
        let word = pass(CIM_UINT16, false, WmiValue::Integer(0x1234)).unwrap();
        assert_eq!((VT_I4, Some(0x1234)), (word.vt(), word.integer()));
        let dword = pass(CIM_UINT32, false, WmiValue::Integer(4)).unwrap();
        assert_eq!((VT_I4, Some(4)), (dword.vt(), dword.integer()));
        let qword = pass(CIM_UINT64, false, WmiValue::Integer(0x1E0F04)).unwrap();
        assert_eq!((VT_BSTR, Some(0x1E0F04u64.to_string())), (qword.vt(), qword.text()));
    }

    #[test]
    fn byte_arrays_are_copied() {
        let passed = pass(CIM_UINT8, true, WmiValue::Bytes(vec![0, 0, 0, 0, 0])).unwrap();
        assert_eq!(VT_ARRAY.0 | VT_UI1.0, passed.vt().0);
        assert_eq!(Some(vec![0, 0, 0, 0, 0]), passed.bytes());
    }

    #[test]
    fn values_that_do_not_fit_are_refused() {
        let refused = |base, array, value| matches!(pass(base, array, value), Err(Error::Wmi(_)));
        assert!(refused(CIM_UINT8, false, WmiValue::Integer(256)));
        assert!(refused(CIM_UINT8, true, WmiValue::Integer(1)));
        assert!(refused(CIM_STRING, false, WmiValue::Integer(1)));
        assert!(refused(CIM_STRING, true, WmiValue::Text("x".to_owned())));
        assert!(refused(CIM_BOOLEAN, false, WmiValue::Integer(1)));
    }

    #[test]
    fn strings_go_in_as_they_are() {
        let text = pass(CIM_STRING, false, WmiValue::Text("Set Supervisor Password".to_owned())).unwrap();
        assert_eq!(Some("Set Supervisor Password".to_owned()), text.text());
    }

    #[test]
    fn outputs_read_as_integers_byte_arrays_and_strings() {
        assert!(matches!(
            from_variant(&Variant::from_u8(3), CIM_UINT8.0),
            Cim::Unsigned(3)
        ));
        assert!(matches!(
            from_variant(&Variant::from_i32(0x6400), CIM_UINT32.0),
            Cim::Unsigned(0x6400)
        ));
        let bytes = from_variant(&Variant::from_bytes(&[1, 0]), CIM_UINT8.0 | CIM_FLAG_ARRAY.0);
        assert!(matches!(bytes, Cim::Bytes(b) if b == [1, 0]));
        assert!(matches!(from_variant(&Variant::from_text("text"), CIM_STRING.0), Cim::Text(t) if t == "text"));
        assert!(matches!(from_variant(&Variant::from_u8(1), CIM_BOOLEAN.0), Cim::Other));
        assert!(matches!(from_variant(&Variant::default(), CIM_UINT8.0), Cim::Null));
    }

    fn named(values: Vec<(&str, Cim)>) -> Vec<(String, Cim)> {
        values.into_iter().map(|(n, v)| (n.to_owned(), v)).collect()
    }

    #[test]
    fn named_payload_and_array_status_are_chosen_independently_of_property_order() {
        let outputs = named(vec![
            ("Unrelated", Cim::Unsigned(999)),
            ("gmReturn", Cim::Unsigned(2)),
            ("gmOutput", Cim::Unsigned(0x123400)),
        ]);
        assert_eq!(Ok(Some(0x123400)), scalar(&outputs, false));
        assert_eq!(Ok(Some(2)), scalar(&outputs, true));
    }

    #[test]
    fn malformed_or_ambiguous_outputs_become_firmware_errors() {
        assert!(matches!(
            scalar(
                &named(vec![("gmOutput", Cim::Text("not an integer".to_owned()))]),
                false
            ),
            Err(Error::Wmi(_))
        ));
        assert!(matches!(
            scalar(
                &named(vec![("One", Cim::Unsigned(1)), ("Two", Cim::Unsigned(2))]),
                false
            ),
            Err(Error::Wmi(_))
        ));
        assert_eq!(Ok(None), scalar(&named(vec![("ReturnValue", Cim::Unsigned(0))]), false));
    }
}
