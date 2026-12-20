//! Reads the running OpenSense service through the Rust pipe client, with read-only calls only, and checks that every
//! answer and event reads into the Rust types and writes back member for member. Changes nothing.
//!
//! `cargo run -p opensense-contract --example live_check`

use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
use opensense_contract::ipc::{OpenSenseService, unix};
#[cfg(windows)]
use opensense_contract::ipc::pipe;
use opensense_contract::ipc::ServiceEvent;
use opensense_contract::ipc::rpc::RpcClient;
use serde_json::Value;

fn same(left: &Value, right: &Value, path: &str, problems: &mut Vec<String>) {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys()) {
                match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => same(x, y, &format!("{path}.{key}"), problems),
                    _ => problems.push(format!("{path}.{key}: only on one side")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                same(x, y, &format!("{path}[{i}]"), problems);
            }
        }
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        _ if left == right => {}
        _ => problems.push(format!("{path}: {left} vs {right}")),
    }
}

fn check<T: serde::Serialize + serde::de::DeserializeOwned>(rpc: &RpcClient, method: &str) {
    let raw: Value = rpc.call(method, [(); 0]).expect(method);
    let typed: T = serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{method}: {e}"));
    let mut problems = Vec::new();
    same(&serde_json::to_value(&typed).unwrap(), &raw, "$", &mut problems);
    println!(
        "{method}: {} bytes, {}",
        raw.to_string().len(),
        if problems.is_empty() {
            "identical".into()
        } else {
            problems.join("; ")
        }
    );
}

fn main() {
    #[cfg(windows)]
    let connection = pipe::connect(Duration::from_secs(5))
        .expect("the service's pipe")
        .expect("the service answers");
    #[cfg(windows)]
    let service = connection.service();
    #[cfg(windows)]
    let rpc = connection.rpc().as_ref();

    #[cfg(unix)]
    let client = Arc::new(unix::connect(Duration::from_secs(5)).expect("the service's socket"));
    #[cfg(unix)]
    let service: Arc<dyn OpenSenseService> = client.clone();
    #[cfg(unix)]
    let rpc = client.as_ref();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = events.clone();
    let _subscription = service.subscribe(Arc::new(move |event: &ServiceEvent| {
        seen.lock().unwrap().push(event.name().to_owned());
    }));

    let snapshot = service.get_snapshot().expect("GetSnapshotAsync");
    println!(
        "snapshot: protocol {}, engine {}, {:?}, {} fans, {} lights",
        snapshot.protocol_version,
        snapshot.engine_version,
        snapshot.state,
        snapshot.capabilities.fans.len(),
        snapshot.capabilities.lights.len()
    );
    check::<opensense_contract::ipc::EngineSnapshot>(rpc, "GetSnapshotAsync");
    check::<Option<opensense_contract::control::KeyboardState>>(rpc, "ReadKeyboardAsync");
    check::<Option<std::collections::BTreeMap<String, opensense_contract::lighting::LightingSettings>>>(
        rpc,
        "ReadLightingAsync",
    );
    check::<Option<opensense_contract::hardware::BatteryHealth>>(rpc, "ReadBatteryHealthAsync");
    check::<opensense_contract::boot::BootLogoState>(rpc, "GetBootLogoAsync");
    check::<Vec<opensense_contract::bios::BiosSetting>>(rpc, "ReadBiosSettingsAsync");
    let diagnostics = service.get_diagnostics().expect("GetDiagnosticsAsync");
    println!("GetDiagnosticsAsync: {} lines", diagnostics.lines().count());

    std::thread::sleep(Duration::from_secs(3));
    let latest = service.get_snapshot().unwrap().latest;
    println!(
        "events in 3 s: {:?}; latest CPU {:?} °C",
        events.lock().unwrap(),
        latest.and_then(|t| t.cpu_temperature)
    );
    #[cfg(windows)]
    {
        connection.close();
        connection.wait_closed();
    }
    #[cfg(unix)]
    {
        client.close();
        client.wait_closed();
    }
    println!("closed");
}
