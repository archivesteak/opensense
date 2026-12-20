//! The laptop's firmware and devices: Acer's WMI interface, its encodings, the HID interfaces, and what each model is
//! known to do.

pub mod acer_device;
pub mod acer_protocol;
pub mod acpi;
pub mod battery_health;
pub mod battery_protocol;
pub mod boot;
pub mod capabilities;
pub mod firmware_events;
pub mod firmware_profile;
pub mod firmware_state;
pub mod hid;
pub mod keyboard_protocol;
pub mod light_bar_protocol;
pub mod logo_protocol;
pub mod model_profile;
pub mod operating_mode_channel;
pub mod smbios;
pub mod system_info;
pub mod system_power;
#[cfg(windows)]
pub mod windows_settings;
pub mod wmi;
