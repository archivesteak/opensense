//! C#'s ProtocolTests and GpuAdapterTests: the firmware's encodings, the serial number's SNID and the GPUs DXGI lists.

use opensense_contract::hardware::{FanBehavior, FanChannel, GpuMode, OperatingMode, SensorId};
use opensense_core::hardware::acer_protocol::{self, MiscSetting};
use opensense_core::hardware::system_info;
use opensense_core::monitoring::adapters::{self, GpuAdapter};

#[test]
fn both_fans_behaviour_matches_documented_encoding() {
    for (behavior, expected) in [
        (FanBehavior::Auto, 0x410009),
        (FanBehavior::Max, 0x820009),
        (FanBehavior::Custom, 0xC30009),
    ] {
        let input = acer_protocol::fan_behavior_input(&[(FanChannel::CPU, behavior), (FanChannel::GPU, behavior)]);
        assert_eq!(expected, input, "{behavior:?}");
    }
}

#[test]
fn single_fan_behaviour_only_sets_its_own_bits() {
    assert_eq!(
        0x1 | (3 << 16),
        acer_protocol::fan_behavior_input(&[(FanChannel::CPU, FanBehavior::Custom)])
    );
    assert_eq!(
        0x8 | (3 << 22),
        acer_protocol::fan_behavior_input(&[(FanChannel::GPU, FanBehavior::Custom)])
    );
}

#[test]
fn fan_speed_is_clamped_and_packed() {
    for (percent, expected) in [(55, 0x3701), (150, 0x6401), (-5, 0x0001)] {
        assert_eq!(
            expected,
            acer_protocol::fan_speed_input(&FanChannel::CPU, percent),
            "{percent}"
        );
    }
}

#[test]
fn gpu_fan_speed_uses_id_4() {
    assert_eq!(0x3204, acer_protocol::fan_speed_input(&FanChannel::GPU, 50));
}

#[test]
fn a_boost_goes_to_the_nearest_ten_the_firmware_does() {
    let cases = [
        (0, 0),
        (4, 0),
        (5, 10),
        (14, 10),
        (24, 20),
        (25, 30),
        (95, 100),
        (100, 100),
        (-5, 0),
        (130, 100),
    ];
    for (percent, expected) in cases {
        assert_eq!(expected, acer_protocol::nearest_fan_speed(percent), "{percent}");
    }
}

#[test]
fn sensor_read_encoding() {
    assert_eq!(0x0101, acer_protocol::sensor_read_input(SensorId::CpuTemperature));
    assert_eq!(0x0A01, acer_protocol::sensor_read_input(SensorId::GpuTemperature));
    assert_eq!(3150, acer_protocol::sensor_value(0x0C4E00));
    assert!(acer_protocol::is_ok(0x0C4E00));
    assert!(!acer_protocol::is_ok(0x0C4E01));
}

#[test]
fn cool_boost_and_misc_encoding() {
    assert_eq!(0x10007, acer_protocol::cool_boost_set_input(true));
    assert_eq!(0x7, acer_protocol::cool_boost_set_input(false));
    assert!(acer_protocol::cool_boost_value(0x100));
    assert_eq!(
        0x040B,
        acer_protocol::misc_set_input(MiscSetting::OperatingMode, OperatingMode::Performance as u8)
    );
    assert_eq!(
        0x0202,
        acer_protocol::misc_set_input(MiscSetting::GpuMode, GpuMode::Discrete as u8)
    );
}

#[test]
fn operating_mode_mask_decodes_by_bit_position() {
    let output = ((1 << 0) | (1 << 1) | (1 << 4)) << 8;
    assert_eq!(
        vec![
            OperatingMode::Quiet,
            OperatingMode::Balanced,
            OperatingMode::Performance
        ],
        acer_protocol::decode_operating_mode_mask(output)
    );
}

// Made-up serials in the format of an Acer label: 10-character part number, then 123 | 0ABCD (hex) | 7 | 6 | 00.
#[test]
fn snid_is_derived_from_the_serial_number() {
    let cases = [
        (Some("NHQ7PEU00A1230ABCD7600"), Some("12304398176")),
        (Some("NHQ7PEU00A1230abcd7600"), Some("12304398176")),
        (Some("NHQ7PEU00A1230ABCD7B00"), Some("123043981711")),
        (Some("NHQ7PEU00A1230000017600"), None),
        (Some("NHQ7PEU00A123XYZWV7600"), None),
        (Some("To be filled by O.E.M."), None),
        (None, None),
    ];
    for (serial, snid) in cases {
        assert_eq!(snid.map(str::to_owned), system_info::snid(serial), "{serial:?}");
    }
}

fn adapter(name: &str, vendor_id: u32, dedicated_memory: u64, luid_low: u32, device_id: u32) -> GpuAdapter {
    GpuAdapter {
        name: name.to_owned(),
        vendor_id,
        dedicated_memory,
        luid_low,
        luid_high: 0,
        device_id,
        subsystem_id: 0,
        revision: 0,
    }
}

#[test]
fn hardware_id_matches_the_device_instance_id_windows_gives_the_gpu() {
    // The AN515-57's RTX 3070 Laptop GPU: PCI\VEN_10DE&DEV_249D&SUBSYS_153A1025&REV_A1\4&27C18CFB&0&0008
    let gpu = GpuAdapter {
        subsystem_id: 0x153A1025,
        revision: 0xA1,
        ..adapter("NVIDIA GeForce RTX 3070 Laptop GPU", 0x10DE, 8 << 30, 0x19AC3, 0x249D)
    };
    assert_eq!(r"PCI\VEN_10DE&DEV_249D&SUBSYS_153A1025&REV_A1", gpu.pnp_hardware_id());
}

#[test]
fn the_discrete_gpu_is_the_one_with_the_most_memory_even_when_both_are_amd() {
    // A Ryzen laptop with a Radeon GPU (AN515-42): the same vendor for both.
    let integrated = adapter("AMD Radeon(TM) Vega 8 Graphics", 0x1002, 512 << 20, 1, 0x15DD);
    let discrete = adapter("Radeon RX 560X Series", 0x1002, 4 << 30, 2, 0x67EF);
    let adapters = [integrated, discrete.clone()];
    assert_eq!(Some(&discrete), adapters::find_discrete(&adapters));
}
