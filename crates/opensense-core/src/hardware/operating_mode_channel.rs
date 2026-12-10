//! Where the operating mode is read and set: the gaming WMI interface (misc setting 0x0B) on most models, the embedded
//! controller's HID interface on 2024+ models that have one, `APGeAction` function 7 on the NL16-71G.

use std::sync::Arc;

use opensense_contract::hardware::{DeviceCapabilities, OperatingMode};

use super::acer_device::AcerDevice;
use super::hid::ec_hid::{self, EcHidDevice};
use crate::error::Result;

#[derive(Clone)]
pub enum OperatingModeChannel {
    /// `Get/SetGamingMiscSetting(0x0B)`.
    Wmi,
    /// `APGeAction` function 7, where its own answer says it is the mode and misc 0x0B has none
    /// (`DeviceCapabilities::action_operating_modes`: the NL16-71G, which is back in Performance after every boot until
    /// a mode is written).
    Action,
    /// The embedded controller's HID interface, by the values its mode capability gives `modes`
    /// ([`ec_hid::mode_value`]). As with Acer's software there, a write goes to misc 0x0B as well, after the controller
    /// has taken it.
    EcHid {
        hid: Arc<EcHidDevice>,
        modes: Vec<OperatingMode>,
    },
}

impl OperatingModeChannel {
    /// The embedded controller's HID interface where it sets the modes, else function 7 where the modes are its, else
    /// misc 0x0B.
    pub fn for_device(device: &AcerDevice, capabilities: &DeviceCapabilities) -> OperatingModeChannel {
        match (&capabilities.ec_hid, &device.ec_hid) {
            (Some(caps), Some(hid)) if !caps.modes.is_empty() => OperatingModeChannel::EcHid {
                hid: hid.clone(),
                modes: caps.modes.clone(),
            },
            _ if capabilities.action_operating_modes => OperatingModeChannel::Action,
            _ => OperatingModeChannel::Wmi,
        }
    }

    pub fn read(&self, device: &AcerDevice) -> Result<Option<OperatingMode>> {
        match self {
            OperatingModeChannel::Wmi => device.get_operating_mode(),
            OperatingModeChannel::Action => device.get_action_operating_mode(),
            OperatingModeChannel::EcHid { hid, modes } => {
                Ok(hid.read_mode().and_then(|value| ec_hid::mode_from_value(modes, value)))
            }
        }
    }

    pub fn write(&self, device: &AcerDevice, mode: OperatingMode) -> Result<bool> {
        match self {
            OperatingModeChannel::Wmi => device.set_operating_mode(mode),
            OperatingModeChannel::Action => device.set_action_operating_mode(mode),
            OperatingModeChannel::EcHid { hid, modes } => {
                let Some(value) = ec_hid::mode_value(modes, mode) else {
                    return Ok(false);
                };
                if !hid.write_mode(value) {
                    return Ok(false);
                }
                // The controller's answer is the one that counts; the WMI copy keeps the firmware's own view in step.
                device.synchronize_hid_operating_mode(mode)?;
                Ok(true)
            }
        }
    }
}
