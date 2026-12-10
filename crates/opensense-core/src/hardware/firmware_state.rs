//! Reading what the firmware is currently set to (e.g. by NitroSense before OpenSense was installed).

use std::collections::BTreeMap;

use opensense_contract::hardware::{DeviceCapabilities, FirmwareState};

use super::acer_device::AcerDevice;
use super::operating_mode_channel::OperatingModeChannel;
use crate::error::Result;

pub fn read(device: &AcerDevice, caps: &DeviceCapabilities) -> Result<FirmwareState> {
    let mut fan_behaviors = BTreeMap::new();
    let mut fan_boosts = BTreeMap::new();
    for fan in caps.controllable_fans() {
        fan_behaviors.insert(fan.id, device.get_fan_behavior(&fan)?);
    }
    for fan in caps.controllable_fans() {
        fan_boosts.insert(fan.id, device.get_fan_boost(&fan)?);
    }
    Ok(FirmwareState {
        fan_behaviors,
        fan_boosts,
        operating_mode: if caps.has_operating_modes() {
            OperatingModeChannel::for_device(device, caps).read(device)?
        } else {
            None
        },
        cool_boost: if caps.cool_boost {
            device.get_cool_boost()?
        } else {
            None
        },
        gpu_mode: if caps.gpu_mode_switch {
            device.get_gpu_mode()?
        } else {
            None
        },
        charge_limit: if caps.battery.charge_limit {
            device.get_battery_health()?.map(|h| h.health_mode)
        } else {
            None
        },
        usb_charging: if caps.usb_charging {
            device.get_usb_charging()?
        } else {
            None
        },
        boot_animation: if caps.boot_animation {
            device.get_boot_animation()?
        } else {
            None
        },
        fan_table: if caps.fan_table { device.get_fan_table()? } else { None },
    })
}
