//! Messages captured from the C# service (0.3.6, read-only calls; the serial number replaced) read into the Rust types
//! and written back the same, member for member: what the Rust app reads from the C# service and the C# app from the
//! Rust service.

use std::collections::BTreeMap;

use opensense_contract::boot::BootLogoState;
use opensense_contract::control::{KeyboardState, Telemetry};
use opensense_contract::hardware::BatteryHealth;
use opensense_contract::ipc::EngineSnapshot;
use opensense_contract::lighting::LightingSettings;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/wire/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The same JSON, numbers compared by value (System.Text.Json writes 92.0 as 92).
fn same(left: &Value, right: &Value, path: &str) {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            let keys_a: Vec<_> = a.keys().collect();
            let keys_b: Vec<_> = b.keys().collect();
            assert_eq!(keys_a, keys_b, "members of {path}");
            for (key, value) in a {
                same(value, &b[key], &format!("{path}.{key}"));
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "length of {path}");
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                same(x, y, &format!("{path}[{i}]"));
            }
        }
        (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64(), "{path}"),
        _ => assert_eq!(left, right, "{path}"),
    }
}

fn round_trip<T: Serialize + DeserializeOwned>(json: &Value) -> T {
    let value: T = serde_json::from_value(json.clone()).unwrap();
    same(&serde_json::to_value(&value).unwrap(), json, "$");
    value
}

#[test]
fn the_csharp_services_answers_read_and_write_back_the_same() {
    let snapshot: EngineSnapshot = round_trip(&fixture("GetSnapshotAsync")["result"]);
    assert_eq!(snapshot.protocol_version, 5);
    assert_eq!(snapshot.serial_number.as_deref(), Some("NHQ7PEU00A1230ABCD7600"));
    assert!(snapshot.capabilities.firmware_present);

    round_trip::<Option<KeyboardState>>(&fixture("ReadKeyboardAsync")["result"]);
    round_trip::<Option<BTreeMap<String, LightingSettings>>>(&fixture("ReadLightingAsync")["result"]);
    round_trip::<Option<BatteryHealth>>(&fixture("ReadBatteryHealthAsync")["result"]);
    let logo: BootLogoState = round_trip(&fixture("GetBootLogoAsync")["result"]);
    assert!(logo.image.is_some_and(|i| i.starts_with(b"GIF89a")));
    round_trip::<Vec<opensense_contract::bios::BiosSetting>>(&fixture("ReadBiosSettingsAsync")["result"]);

    let event = fixture("event-TelemetryUpdated");
    assert_eq!(event["method"], "TelemetryUpdated");
    let telemetry: Telemetry = round_trip(&event["params"][0]);
    assert_eq!(telemetry.timestamp.to_string(), "2026-12-09T10:33:40.4776119Z");
}
