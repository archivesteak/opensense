//! OS power management, as far as a battery calibration needs it.

use opensense_contract::Guid;
use opensense_contract::settings::SavedPowerScheme;

/// A power setting of the active Windows power plan, and the value (index) to use on AC and on battery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerOverride {
    pub subgroup: Guid,
    pub setting: Guid,
    pub value: u32,
}

/// OS power management, as far as a battery calibration needs it.
pub trait SystemPower: Send + Sync {
    /// Keeps the OS from sleeping or hibernating on its own until [`SystemPower::release_awake`].
    fn hold_awake(&self);

    fn release_awake(&self);

    /// Changes settings of the active power plan; None when the OS refused. The result undoes it.
    fn override_settings(&self, changes: &[PowerOverride]) -> Option<SavedPowerScheme>;

    fn restore(&self, saved: &SavedPowerScheme) -> bool;
}

#[cfg(windows)]
mod windows_impl {
    use std::sync::Mutex;

    use opensense_contract::settings::{SavedPowerScheme, SavedPowerValue};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WIN32_ERROR};
    use windows::Win32::System::Power::{
        PowerClearRequest, PowerCreateRequest, PowerReadACValueIndex, PowerReadDCValueIndex,
        PowerRequestSystemRequired, PowerSetActiveScheme, PowerSetRequest, PowerWriteACValueIndex,
        PowerWriteDCValueIndex,
    };
    use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
    use windows::core::{GUID, PWSTR};

    use super::{PowerOverride, SystemPower};
    use crate::hardware::windows_settings::power_plans;

    /// Windows' power management (works from a service).
    #[derive(Default)]
    pub struct WindowsSystemPower {
        request: Mutex<Option<isize>>,
    }

    const REASON: &str = "OpenSense is calibrating the battery";

    fn ok(result: WIN32_ERROR) -> bool {
        result == ERROR_SUCCESS
    }

    /// The battery-power (DC) functions are declared as returning a plain DWORD.
    fn ok_dc(result: u32) -> bool {
        result == ERROR_SUCCESS.0
    }

    impl WindowsSystemPower {
        pub fn new() -> Self {
            WindowsSystemPower::default()
        }
    }

    impl SystemPower for WindowsSystemPower {
        fn hold_awake(&self) {
            let mut request = self.request.lock().unwrap_or_else(|p| p.into_inner());
            if request.is_some() {
                return;
            }
            let mut reason: Vec<u16> = REASON.encode_utf16().chain(std::iter::once(0)).collect();
            let context = REASON_CONTEXT {
                Version: POWER_REQUEST_CONTEXT_VERSION,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    SimpleReasonString: PWSTR(reason.as_mut_ptr()),
                },
            };
            // SAFETY: the reason string outlives the call, which copies it.
            unsafe {
                let Ok(handle) = PowerCreateRequest(&context) else {
                    return;
                };
                if PowerSetRequest(handle, PowerRequestSystemRequired).is_err() {
                    let _ = CloseHandle(handle);
                    return;
                }
                // Kept open until release_awake.
                *request = Some(handle.0 as isize);
            }
        }

        fn release_awake(&self) {
            let mut request = self.request.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(raw) = request.take() {
                let handle = HANDLE(raw as *mut _);
                // SAFETY: the handle was opened by hold_awake and is closed once.
                unsafe {
                    let _ = PowerClearRequest(handle, PowerRequestSystemRequired);
                    let _ = CloseHandle(handle);
                }
            }
        }

        fn override_settings(&self, changes: &[PowerOverride]) -> Option<SavedPowerScheme> {
            let scheme = power_plans::active()?;
            let scheme_guid = GUID::from_u128(scheme.0);
            let mut saved = Vec::new();
            for change in changes {
                let subgroup = GUID::from_u128(change.subgroup.0);
                let setting = GUID::from_u128(change.setting.0);
                let (mut ac, mut dc) = (0u32, 0u32);
                // SAFETY: pointers to local GUIDs and integers.
                let read = unsafe {
                    ok(PowerReadACValueIndex(
                        None,
                        Some(&scheme_guid),
                        Some(&subgroup),
                        Some(&setting),
                        &mut ac,
                    )) && ok_dc(PowerReadDCValueIndex(
                        None,
                        Some(&scheme_guid),
                        Some(&subgroup),
                        Some(&setting),
                        &mut dc,
                    ))
                };
                if !read {
                    continue; // a setting this plan lacks
                }
                saved.push(SavedPowerValue {
                    subgroup: change.subgroup,
                    setting: change.setting,
                    ac,
                    dc,
                });
                // SAFETY: as above.
                let written = unsafe {
                    ok(PowerWriteACValueIndex(
                        None,
                        &scheme_guid,
                        Some(&subgroup),
                        Some(&setting),
                        change.value,
                    )) && ok_dc(PowerWriteDCValueIndex(
                        None,
                        &scheme_guid,
                        Some(&subgroup),
                        Some(&setting),
                        change.value,
                    ))
                };
                if !written {
                    self.restore(&SavedPowerScheme { scheme, values: saved });
                    return None;
                }
            }
            let result = SavedPowerScheme { scheme, values: saved };
            // Settings of the active plan take effect when the plan is made active again.
            // SAFETY: a pointer to a local GUID.
            if !ok(unsafe { PowerSetActiveScheme(None, Some(&scheme_guid)) }) {
                self.restore(&result);
                return None;
            }
            Some(result)
        }

        fn restore(&self, saved: &SavedPowerScheme) -> bool {
            let scheme = GUID::from_u128(saved.scheme.0);
            let mut all = true;
            for value in &saved.values {
                let subgroup = GUID::from_u128(value.subgroup.0);
                let setting = GUID::from_u128(value.setting.0);
                // SAFETY: pointers to local GUIDs.
                unsafe {
                    all &= ok(PowerWriteACValueIndex(
                        None,
                        &scheme,
                        Some(&subgroup),
                        Some(&setting),
                        value.ac,
                    ));
                    all &= ok_dc(PowerWriteDCValueIndex(
                        None,
                        &scheme,
                        Some(&subgroup),
                        Some(&setting),
                        value.dc,
                    ));
                }
            }
            if power_plans::active() == Some(saved.scheme) {
                // SAFETY: as above.
                all &= ok(unsafe { PowerSetActiveScheme(None, Some(&scheme)) });
            }
            all
        }
    }

    impl Drop for WindowsSystemPower {
        fn drop(&mut self) {
            self.release_awake();
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WindowsSystemPower;
