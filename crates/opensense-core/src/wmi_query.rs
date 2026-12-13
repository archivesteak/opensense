//! Reading Windows' own WMI classes and watching for WMI events. Acer's firmware methods are
//! [`crate::hardware::wmi`]'s.

use std::collections::HashMap;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VT_ARRAY, VT_BSTR, VT_UNKNOWN};
use windows::Win32::System::Wmi::{
    CIM_BOOLEAN, CIM_FLAG_ARRAY, CIM_OBJECT, CIM_SINT8, CIM_SINT16, CIM_SINT32, CIM_SINT64, CIM_STRING, CIM_UINT8,
    CIM_UINT16, CIM_UINT32, CIM_UINT64, CIMTYPE_ENUMERATION, IEnumWbemClassObject, IWbemClassObject, IWbemLocator,
    IWbemServices, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_NONSYSTEM_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE, WbemLocator,
};
use windows::core::{BSTR, IUnknown, Interface};

use crate::com::{Variant, in_mta};

/// A property's value, by its CIM type.
#[derive(Clone, Debug, PartialEq)]
pub enum WmiProperty {
    Null,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    Text(String),
    Bytes(Vec<u8>),
    Texts(Vec<String>),
    Objects(Vec<WmiObject>),
    /// A type nothing here reads.
    Other,
}

/// An object's non-system properties by name (case-insensitive, as WMI's names are).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WmiObject {
    properties: HashMap<String, WmiProperty>,
}

impl WmiObject {
    pub fn get(&self, name: &str) -> &WmiProperty {
        self.properties
            .get(&name.to_ascii_lowercase())
            .unwrap_or(&WmiProperty::Null)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            WmiProperty::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn unsigned(&self, name: &str) -> Option<u64> {
        match self.get(name) {
            WmiProperty::Unsigned(value) => Some(*value),
            _ => None,
        }
    }

    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        match self.get(name) {
            WmiProperty::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn texts(&self, name: &str) -> Option<&[String]> {
        match self.get(name) {
            WmiProperty::Texts(texts) => Some(texts),
            _ => None,
        }
    }

    pub fn objects(&self, name: &str) -> Option<&[WmiObject]> {
        match self.get(name) {
            WmiProperty::Objects(objects) => Some(objects),
            _ => None,
        }
    }

    /// The value as .NET's `ToString()` would show it (empty for null).
    pub fn display(&self, name: &str) -> Option<String> {
        match self.get(name) {
            WmiProperty::Null | WmiProperty::Other | WmiProperty::Objects(_) | WmiProperty::Texts(_) => None,
            WmiProperty::Bool(b) => Some(if *b { "True" } else { "False" }.to_owned()),
            WmiProperty::Unsigned(v) => Some(v.to_string()),
            WmiProperty::Signed(v) => Some(v.to_string()),
            WmiProperty::Text(t) => Some(t.clone()),
            WmiProperty::Bytes(_) => Some("System.Byte[]".to_owned()),
        }
    }
}

/// Connects to a namespace (e.g. `root\cimv2`), impersonating the caller. Call in the MTA.
pub(crate) fn connect(namespace: &str) -> windows::core::Result<IWbemServices> {
    // SAFETY: plain COM calls in the MTA.
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let services = locator.ConnectServer(
            &BSTR::from(namespace),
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
        Ok(services)
    }
}

/// Every object `wql` selects in `namespace`; the error WMI gave when it can't be read.
pub fn query(namespace: &str, wql: &str) -> windows::core::Result<Vec<WmiObject>> {
    in_mta(|| {
        let services = connect(namespace)?;
        // SAFETY: plain COM call.
        let objects = unsafe {
            services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(wql),
                WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
                None,
            )?
        };
        let mut found = Vec::new();
        while let Some(object) = next(&objects, WBEM_INFINITE)? {
            found.push(read_object(&object)?);
        }
        Ok(found)
    })
}

/// The next object, None at the end (or, with a timeout, when none came in time: see [`next_status`]).
pub(crate) fn next(objects: &IEnumWbemClassObject, timeout: i32) -> windows::core::Result<Option<IWbemClassObject>> {
    next_status(objects, timeout).map(|(object, _)| object)
}

/// The next object and the status `Next` answered (WBEM_S_TIMEDOUT when none came in time).
pub(crate) fn next_status(
    objects: &IEnumWbemClassObject,
    timeout: i32,
) -> windows::core::Result<(Option<IWbemClassObject>, windows::core::HRESULT)> {
    let mut found = [None];
    let mut returned = 0u32;
    // SAFETY: one slot for one object.
    let status = unsafe { objects.Next(timeout, &mut found, &mut returned) };
    status.ok()?;
    Ok((if returned == 0 { None } else { found[0].take() }, status))
}

struct EnumerationGuard<'a>(&'a IWbemClassObject);

impl Drop for EnumerationGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: paired with BeginEnumeration on a live WMI object.
        unsafe {
            let _ = self.0.EndEnumeration();
        }
    }
}

/// Every non-system property of `object` with its value and CIM type, in order.
pub(crate) fn properties(object: &IWbemClassObject) -> windows::core::Result<Vec<(String, Variant, i32)>> {
    let mut found = Vec::new();
    // SAFETY: enumeration of a live object; each name and value is owned by the loop.
    unsafe {
        object.BeginEnumeration(WBEM_FLAG_NONSYSTEM_ONLY.0)?;
        let _guard = EnumerationGuard(object);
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
    }
    Ok(found)
}

/// Every non-system property of `object`.
pub(crate) fn read_object(object: &IWbemClassObject) -> windows::core::Result<WmiObject> {
    let mut map = HashMap::new();
    for (name, value, cim_type) in properties(object)? {
        map.insert(name.to_ascii_lowercase(), convert(&value, cim_type));
    }
    Ok(WmiObject { properties: map })
}

fn convert(variant: &Variant, cim_type: i32) -> WmiProperty {
    if variant.is_empty() {
        return WmiProperty::Null;
    }
    let base = CIMTYPE_ENUMERATION(cim_type & !CIM_FLAG_ARRAY.0);
    if cim_type & CIM_FLAG_ARRAY.0 != 0 {
        return match base {
            CIM_UINT8 => variant.bytes().map_or(WmiProperty::Other, WmiProperty::Bytes),
            CIM_OBJECT => embedded_objects(variant).map_or(WmiProperty::Other, WmiProperty::Objects),
            CIM_STRING => texts(variant).map_or(WmiProperty::Other, WmiProperty::Texts),
            _ => WmiProperty::Other,
        };
    }
    let integer = variant.integer();
    match base {
        CIM_BOOLEAN => integer.map_or(WmiProperty::Other, |v| WmiProperty::Bool(v != 0)),
        CIM_UINT8 => integer.map_or(WmiProperty::Other, |v| WmiProperty::Unsigned(v as u8 as u64)),
        CIM_UINT16 => integer.map_or(WmiProperty::Other, |v| WmiProperty::Unsigned(v as u16 as u64)),
        // WMI hands a uint32 over as VT_I4 with the same bits.
        CIM_UINT32 => integer.map_or(WmiProperty::Other, |v| WmiProperty::Unsigned(v as u32 as u64)),
        CIM_SINT8 | CIM_SINT16 | CIM_SINT32 => integer.map_or(WmiProperty::Other, |v| WmiProperty::Signed(v as i64)),
        // And 64-bit integers as strings.
        CIM_UINT64 => variant
            .text()
            .and_then(|t| t.parse().ok())
            .map_or(WmiProperty::Other, WmiProperty::Unsigned),
        CIM_SINT64 => variant
            .text()
            .and_then(|t| t.parse().ok())
            .map_or(WmiProperty::Other, WmiProperty::Signed),
        CIM_STRING => variant.text().map_or(WmiProperty::Other, WmiProperty::Text),
        _ => WmiProperty::Other,
    }
}

/// An array of strings (VT_ARRAY | VT_BSTR).
fn texts(variant: &Variant) -> Option<Vec<String>> {
    if variant.vt().0 != VT_ARRAY.0 | VT_BSTR.0 {
        return None;
    }
    // SAFETY: a one-dimensional array of BSTRs under its tag; each element is copied into an owned BSTR.
    unsafe {
        let array = variant.0.Anonymous.Anonymous.Anonymous.parray;
        if array.is_null() {
            return Some(Vec::new());
        }
        let low = SafeArrayGetLBound(array, 1).ok()?;
        let high = SafeArrayGetUBound(array, 1).ok()?;
        let mut texts = Vec::new();
        for index in low..=high {
            let mut element = BSTR::new();
            SafeArrayGetElement(array, &index, (&raw mut element).cast()).ok()?;
            texts.push(String::from_utf16_lossy(&element));
        }
        Some(texts)
    }
}

/// An array of embedded objects (VT_ARRAY | VT_UNKNOWN).
fn embedded_objects(variant: &Variant) -> Option<Vec<WmiObject>> {
    if variant.vt().0 != VT_ARRAY.0 | VT_UNKNOWN.0 {
        return None;
    }
    // SAFETY: a one-dimensional array of interfaces under its tag; each element is AddRef'd into an owned IUnknown.
    unsafe {
        let array = variant.0.Anonymous.Anonymous.Anonymous.parray;
        if array.is_null() {
            return Some(Vec::new());
        }
        let low = SafeArrayGetLBound(array, 1).ok()?;
        let high = SafeArrayGetUBound(array, 1).ok()?;
        let mut objects = Vec::new();
        for index in low..=high {
            let mut element: Option<IUnknown> = None;
            SafeArrayGetElement(array, &index, (&raw mut element).cast()).ok()?;
            let object = element?.cast::<IWbemClassObject>().ok()?;
            objects.push(read_object(&object).ok()?);
        }
        Some(objects)
    }
}
