//! Linux hardware backend for OpenSense, wiring the kernel WMI, HID, firmware-event, system, and monitoring layers.

pub mod firmware_events;
pub mod hid;
pub mod monitoring;
pub mod simulated;
pub mod system;
pub mod wmi;

use std::sync::Arc;

use opensense_contract::boot::PixelSize;
use opensense_contract::hardware::{AcerSmbios, BatteryHealth};

use crate::engine::Machine;
use crate::error::Result;
use crate::hardware::acpi::AcpiTable;
use crate::hardware::boot::BootLogoStore;
use crate::hardware::firmware_events::FirmwareEvents;
use crate::hardware::hid::bus::HidBus;
use crate::hardware::system_info::PowerSource;
use crate::hardware::system_power::SystemPower;
use crate::hardware::wmi::WmiTransport;
use crate::monitoring::LoadMonitor;
use crate::monitoring::direct::DirectSensors;

/// This Linux laptop.
#[derive(Default)]
pub struct LinuxMachine;

impl LinuxMachine {
    pub fn new() -> Self {
        Self
    }
}

impl Machine for LinuxMachine {
    fn model(&self) -> Option<String> {
        system::model()
    }

    fn bios_version(&self) -> Option<String> {
        system::bios_version()
    }

    fn serial_number(&self) -> Option<String> {
        system::serial_number()
    }

    fn open_firmware(&self) -> Result<Arc<dyn WmiTransport>> {
        Ok(Arc::new(wmi::LinuxWmi::new()))
    }

    fn open_firmware_events(&self) -> Arc<dyn FirmwareEvents> {
        Arc::new(firmware_events::LinuxFirmwareEvents::new())
    }

    fn open_power_source(&self) -> Arc<dyn PowerSource> {
        Arc::new(system::LinuxPowerSource::new())
    }

    fn open_system_power(&self) -> Arc<dyn SystemPower> {
        Arc::new(system::LinuxSystemPower::new())
    }

    fn read_battery_health(&self) -> Option<BatteryHealth> {
        system::read_battery_health()
    }

    fn open_hid(&self) -> Result<Arc<dyn HidBus>> {
        Ok(Arc::new(hid::LinuxHidBus::new()))
    }

    fn read_smbios(&self) -> AcerSmbios {
        system::read_smbios()
    }

    fn read_acpi_tables(&self) -> Vec<AcpiTable> {
        system::read_acpi_tables()
    }

    fn open_load_monitor(&self) -> Result<Arc<dyn LoadMonitor>> {
        monitoring::open_load_monitor()
    }

    fn open_sensors(&self) -> Result<DirectSensors> {
        Ok(monitoring::open_direct_sensors())
    }

    fn open_boot_logo(&self, log: &mut dyn FnMut(&str)) -> Option<Arc<dyn BootLogoStore>> {
        system::open_boot_logo(log)
    }

    fn read_internal_screen(&self) -> Option<PixelSize> {
        system::read_internal_screen()
    }
}
