//! C#'s BiosSettingsTests: the BIOS's list and answers, and the engine's BIOS settings behind the real JSON-RPC stack on a
//! laptop whose BIOS has the interface.

use opensense_contract::bios::{self, BiosAccess, BiosChangeResult, BiosRisk, BiosSettingKind};
use opensense_contract::ipc::OpenSenseService;

use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::Harness;

#[test]
fn the_bios_list_and_its_answers_are_read_as_the_bios_writes_them() {
    // As the PHN16-73's SMM code builds them; a setting the laptop lacks is an empty string.
    let settings = bios::parse_list([
        "Intel VTX, Enabled[Disabled;Enabled;]",
        "Battery Threshold, 20%[10%;20%;30%;]",
        "Type C, Enabled[Disabled;Enabled;]",
        "Set Supervisor Password, Unsupported",
        "Camera, ",
        "",
        "Something New, A[A;B;]",
    ]);

    let names: Vec<&str> = settings.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        vec![
            "Intel VTX",
            "Battery Threshold",
            "Type C",
            "Set Supervisor Password",
            "Something New"
        ],
        names
    );
    assert_eq!("20%", settings[1].current);
    assert_eq!(vec!["10%", "20%", "30%"], settings[1].options);
    assert_eq!(BiosSettingKind::Password, settings[3].kind);
    assert!(settings[3].options.is_empty());
    // What can cut the laptop off from its ports, or that the BIOS added after this list was made, is not treated as
    // safe.
    let risks: Vec<BiosRisk> = settings.iter().map(|s| s.risk).collect();
    assert_eq!(
        vec![
            BiosRisk::Normal,
            BiosRisk::Normal,
            BiosRisk::Dangerous,
            BiosRisk::Normal,
            BiosRisk::Dangerous
        ],
        risks
    );

    assert_eq!(
        BiosChangeResult::Done,
        bios::result(Some("0x00 - Success and no error"))
    );
    assert_eq!(
        BiosChangeResult::RestartNeeded,
        bios::result(Some("0x08 - Success and Reboot required to make function works"))
    );
    assert_eq!(
        BiosChangeResult::WrongPassword,
        bios::result(Some("0x02 - Incorrect Password"))
    );
    assert_eq!(
        BiosChangeResult::TooManyAttempts,
        bios::result(Some("0x07 - Password retry count exceeded"))
    );
    assert_eq!(BiosChangeResult::Failed, bios::result(Some("")));
    assert_eq!(BiosChangeResult::Failed, bios::result(None));
}

fn predator() -> Harness {
    Harness::start(SimulatedMachine::new(SimulatedModel::Predator2024))
}

fn access(enabled: bool, dangerous: bool) -> BiosAccess {
    BiosAccess { enabled, dangerous }
}

#[test]
fn changes_only_go_through_what_the_user_allowed() {
    let h = predator();
    let service: &dyn OpenSenseService = h.service();
    let laptop = h.machine.laptop();
    let set = |name: &str, value: &str| service.set_bios_setting(name, value, "").unwrap();

    let snapshot = service.get_snapshot().unwrap();
    assert!(snapshot.capabilities.bios_settings);
    assert!(!snapshot.settings.bios.enabled);

    // Nothing goes to the BIOS while the switch is off, whoever asks.
    assert_eq!(BiosChangeResult::NotAllowed, set("Wi-Fi", "Disabled"));
    assert_eq!("Enabled", laptop.bios_value("Wi-Fi"));

    service.set_bios_access(&access(true, false)).unwrap();
    let listed = service.read_bios_settings().unwrap();
    let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        vec![
            "Wi-Fi",
            "Lid Open Resume",
            "Battery Threshold",
            "Type C",
            "Set Supervisor Password"
        ],
        names
    );
    let threshold = listed.iter().find(|s| s.name == "Battery Threshold").unwrap();
    assert_eq!(vec!["10%", "20%", "30%"], threshold.options);

    assert_eq!(BiosChangeResult::RestartNeeded, set("Wi-Fi", "Disabled"));
    assert_eq!("Disabled", laptop.bios_value("Wi-Fi"));
    let wifi = service
        .read_bios_settings()
        .unwrap()
        .into_iter()
        .find(|s| s.name == "Wi-Fi")
        .unwrap();
    assert_eq!("Disabled", wifi.current);
    assert_eq!(BiosChangeResult::Rejected, set("Wi-Fi", "Sometimes"));

    // A dangerous one, and loading defaults, wait for their own switch, which follows the first.
    assert_eq!(BiosChangeResult::NotAllowed, set("Type C", "Disabled"));
    assert_eq!(BiosChangeResult::NotAllowed, service.load_bios_defaults("").unwrap());
    service.set_bios_access(&access(false, true)).unwrap();
    assert!(!service.get_snapshot().unwrap().settings.bios.dangerous);

    service.set_bios_access(&access(true, true)).unwrap();
    assert_eq!(BiosChangeResult::RestartNeeded, set("Type C", "Disabled"));
    assert_eq!("Disabled", laptop.bios_value("Type C"));
    assert_eq!(BiosChangeResult::RestartNeeded, service.load_bios_defaults("").unwrap());
    assert_eq!(
        ("Enabled".to_owned(), "30%".to_owned()),
        (laptop.bios_value("Wi-Fi"), laptop.bios_value("Battery Threshold"))
    );
    assert_eq!(
        BiosChangeResult::Unsupported,
        service.load_bios_user_defaults("").unwrap()
    );
}

#[test]
fn the_supervisor_password_is_asked_for_and_text_the_bios_would_garble_is_turned_away() {
    let h = predator();
    let service: &dyn OpenSenseService = h.service();
    let laptop = h.machine.laptop();
    let set = |name: &str, value: &str, password: &str| service.set_bios_setting(name, value, password).unwrap();
    service.set_bios_access(&access(true, false)).unwrap();

    assert_eq!(
        BiosChangeResult::RestartNeeded,
        set(bios::SUPERVISOR_PASSWORD, "Secret 42", "")
    );
    assert_eq!("Secret 42", laptop.bios_password());

    assert_eq!(BiosChangeResult::WrongPassword, set("Wi-Fi", "Disabled", ""));
    assert_eq!(BiosChangeResult::WrongPassword, set("Wi-Fi", "Disabled", "wrong"));
    assert_eq!("Enabled", laptop.bios_value("Wi-Fi"));
    assert_eq!(BiosChangeResult::RestartNeeded, set("Wi-Fi", "Disabled", "Secret 42"));

    // The BIOS keeps one byte of each character, so anything else is turned away before it could arrive as another
    // one.
    assert_eq!(BiosChangeResult::Rejected, set("Wi-Fi", "Enabled", "Geheimnis ü"));
    assert_eq!(BiosChangeResult::Rejected, set("Wi-Fi", "", "Secret 42"));

    // An empty new password takes the password away, but only for whoever knows the one in use.
    assert_eq!(
        BiosChangeResult::WrongPassword,
        set(bios::SUPERVISOR_PASSWORD, "", "wrong")
    );
    assert_eq!("Secret 42", laptop.bios_password());
    assert_eq!(
        BiosChangeResult::RestartNeeded,
        set(bios::SUPERVISOR_PASSWORD, "", "Secret 42")
    );
    assert_eq!("", laptop.bios_password());
}
