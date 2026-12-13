//! COM plumbing for WMI: the apartment, and VARIANTs.

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, SAFEARRAY};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayGetDim, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_EMPTY, VT_I1, VT_I2, VT_I4, VT_NULL, VT_UI1, VT_UI2, VT_UI4,
    VariantClear,
};
use windows::core::BSTR;

thread_local! {
    static MTA: bool = {
        // SAFETY: plain call; a thread that is already in the MTA gets S_FALSE, which is fine.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        result != RPC_E_CHANGED_MODE && result.is_ok()
    };
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balanced with CoInitializeEx on this short-lived worker thread (never in a TLS destructor).
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Runs `work` in the multithreaded apartment: here if this thread is (or can join) it, else on a short-lived thread
/// (a caller on a UI thread, which is single-threaded). WMI's interfaces are created and used in the MTA only.
pub(crate) fn in_mta<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    if MTA.with(|mta| *mta) {
        return work();
    }
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: short-lived fallback thread joins the MTA and uninitializes before exiting.
                let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let _guard = ComGuard(hr == S_OK || hr == S_FALSE);
                work()
            })
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// A VARIANT that is cleared when dropped.
#[derive(Default)]
pub(crate) struct Variant(pub VARIANT);

impl Drop for Variant {
    fn drop(&mut self) {
        // SAFETY: the VARIANT is either empty or owns what it points to.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl Variant {
    fn with(vt: VARENUM, fill: impl FnOnce(&mut windows::Win32::System::Variant::VARIANT_0_0_0)) -> Variant {
        let mut variant = Variant::default();
        // SAFETY: writing the tag and the matching member of a zeroed VARIANT.
        unsafe {
            let inner = &mut *variant.0.Anonymous.Anonymous;
            inner.vt = vt;
            fill(&mut inner.Anonymous);
        }
        variant
    }

    pub fn from_u8(value: u8) -> Variant {
        Variant::with(VT_UI1, |v| v.bVal = value)
    }

    /// WMI wants 16- and 32-bit integers as VT_I4, whatever their CIM type.
    pub fn from_i32(value: i32) -> Variant {
        Variant::with(VT_I4, |v| v.lVal = value)
    }

    /// WMI wants 64-bit integers as strings.
    pub fn from_text(text: &str) -> Variant {
        Variant::with(VT_BSTR, |v| v.bstrVal = ManuallyDrop::new(BSTR::from(text)))
    }

    pub fn from_bytes(bytes: &[u8]) -> Variant {
        let len = u32::try_from(bytes.len()).expect("WMI byte array length exceeds u32::MAX");
        // SAFETY: the array is created with room for the bytes, filled while accessed, and owned by the VARIANT.
        unsafe {
            let array = SafeArrayCreateVector(VT_UI1, 0, len);
            if !array.is_null() && !bytes.is_empty() {
                let mut data = std::ptr::null_mut();
                if SafeArrayAccessData(array, &mut data).is_ok() {
                    if !data.is_null() {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
                    }
                    let _ = SafeArrayUnaccessData(array);
                }
            }
            Variant::with(VARENUM(VT_ARRAY.0 | VT_UI1.0), |v| v.parray = array)
        }
    }

    pub fn vt(&self) -> VARENUM {
        // SAFETY: reading the tag.
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.vt(), VT_EMPTY | VT_NULL)
    }

    /// The value as a signed integer, for the integer types; None for others.
    pub fn integer(&self) -> Option<i128> {
        // SAFETY: each member is read only under its tag.
        unsafe {
            let v = &self.0.Anonymous.Anonymous.Anonymous;
            Some(match self.vt() {
                VT_UI1 => v.bVal as i128,
                VT_I1 => v.cVal as i128,
                VT_I2 => v.iVal as i128,
                VT_UI2 => v.uiVal as i128,
                VT_I4 => v.lVal as i128,
                VT_UI4 => v.ulVal as i128,
                VT_BOOL => (v.boolVal.0 != 0) as i128,
                _ => return None,
            })
        }
    }

    pub fn text(&self) -> Option<String> {
        if self.vt() != VT_BSTR {
            return None;
        }
        // SAFETY: a BSTR under its tag.
        unsafe {
            let text: &BSTR = &self.0.Anonymous.Anonymous.Anonymous.bstrVal;
            Some(String::from_utf16_lossy(text))
        }
    }

    /// A byte array (VT_ARRAY | VT_UI1).
    pub fn bytes(&self) -> Option<Vec<u8>> {
        if self.vt().0 != VT_ARRAY.0 | VT_UI1.0 {
            return None;
        }
        // SAFETY: a one-dimensional byte array under its tag, read while accessed.
        unsafe { Some(read_bytes(self.0.Anonymous.Anonymous.Anonymous.parray)) }
    }
}

unsafe fn read_bytes(array: *mut SAFEARRAY) -> Vec<u8> {
    if array.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller hands a valid byte array.
    unsafe {
        if SafeArrayGetDim(array) != 1 {
            return Vec::new();
        }
        let (Ok(low), Ok(high)) = (SafeArrayGetLBound(array, 1), SafeArrayGetUBound(array, 1)) else {
            return Vec::new();
        };
        let length = (i64::from(high) - i64::from(low) + 1).max(0) as usize;
        let mut data = std::ptr::null_mut();
        if length == 0 || SafeArrayAccessData(array, &mut data).is_err() {
            return Vec::new();
        }
        let bytes = if data.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(data.cast::<u8>(), length).to_vec()
        };
        let _ = SafeArrayUnaccessData(array);
        bytes
    }
}
