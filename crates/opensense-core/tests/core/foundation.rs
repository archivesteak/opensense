//! C#'s FoundationTests: named WMI outputs and firmware events. (Its parameter conversions are private to the WMI
//! transport in Rust: they are tested there.)

use opensense_contract::ipc::OpenSenseService;
use opensense_core::engine::OpenSenseEngine;
use opensense_core::hardware::firmware_events::{FirmwareEvent, FirmwareEventKind};
use opensense_core::hardware::hid::bus::HidDeviceInfo;
use opensense_core::hardware::wmi::{WmiOutputs, WmiValue};

use crate::fake_hid::FakeHidDevice;
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::TempDir;

#[test]
fn outputs_read_as_integers_byte_arrays_and_strings() {
    let outputs = WmiOutputs::new([
        ("uFunctionList".to_owned(), WmiValue::Integer(3)),
        ("uReturn".to_owned(), WmiValue::Bytes(vec![0, 0])),
        (
            "Return".to_owned(),
            WmiValue::Text("0x00 - Success and no error".to_owned()),
        ),
    ]);
    assert_eq!(Some(3), outputs.value("ufunctionlist"));
    assert_eq!(Some(&[0u8, 0][..]), outputs.bytes("uReturn"));
    assert_eq!(Some("0x00 - Success and no error"), outputs.text("return"));
    assert_eq!(None, outputs.value("uReturn"));
    assert_eq!(None, outputs.text("uReturn"));
    assert_eq!(None, outputs.bytes("missing"));
}

#[test]
fn event_detail_decodes_kind_and_value() {
    // Unplugging and plugging in the adapter on the AN515-57.
    let unplugged = FirmwareEvent::decode(Some(&[0x08, 0x00, 0, 0, 0, 0, 0, 0])).unwrap();
    let plugged = FirmwareEvent::decode(Some(&[0x08, 0x01, 0, 0, 0, 0, 0, 0])).unwrap();

    assert_eq!(FirmwareEventKind::AC_ADAPTER, unplugged.kind);
    assert_eq!(0, unplugged.value);
    assert_eq!(1, plugged.value);
    assert!(
        FirmwareEvent::decode(Some(&[0x07, 0x04, 0x01]))
            .unwrap()
            .mode_key_pressed()
    );
    assert!(
        !FirmwareEvent::decode(Some(&[0x07, 0x01, 0x02]))
            .unwrap()
            .mode_key_pressed()
    ); // the PH717-71's lighting profile key
    assert_eq!(None, FirmwareEvent::decode(Some(&[])));
    assert_eq!(None, FirmwareEvent::decode(None));
}

#[test]
fn diagnostics_list_recent_events_and_hid_devices() {
    let dir = TempDir::new();
    let machine = SimulatedMachine::new(SimulatedModel::Nitro2022).share();
    // A USB keyboard's lighting interface: listed, not probed (the embedded controller's has tests of its own).
    machine.hid.put(FakeHidDevice::new(HidDeviceInfo::new(
        r"\\?\hid#test",
        0x04F2,
        0x1516,
        1,
        0xFF02,
        1,
        0,
        0,
        9,
    )));
    {
        let engine = OpenSenseEngine::new(machine.boxed(), dir.join("settings.json"));
        engine.start();
        assert!(machine.events.started());

        machine.events.raise(&[0x08, 0x00, 0, 0, 0, 0, 0, 0]);
        let diagnostics = (&*engine as &dyn OpenSenseService).get_diagnostics().unwrap();

        assert!(diagnostics.contains("AcAdapter 0800000000000000"), "{diagnostics}");
        assert!(
            diagnostics.contains("04F2:1516 rev 0001 usage page FF02 usage 0001"),
            "{diagnostics}"
        );
        engine.shutdown();
    }
    assert!(!machine.events.started());
}
