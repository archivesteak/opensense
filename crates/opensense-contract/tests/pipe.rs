//! The pipe between the service (LocalSystem) and the apps: who may use it, and how the app knows it is the
//! service's.

#![cfg(windows)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opensense_contract::ipc::pipe::{ConnectError, access_rules, connect_to};
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::core::HSTRING;

// The pipe access rights, as .NET's `PipeAccessRights` names them.
const READ_WRITE: u32 = 0x2019B;
const FULL_CONTROL: u32 = 0x1F019F;
const CREATE_NEW_INSTANCE: u32 = 0x4;
const CHANGE_PERMISSIONS: u32 = 0x40000;
const TAKE_OWNERSHIP: u32 = 0x80000;

const NETWORK: &str = "S-1-5-2";
const AUTHENTICATED_USERS: &str = "S-1-5-11";

#[test]
fn signed_in_users_may_talk_over_the_pipe_and_nobody_from_the_network() {
    let rules = access_rules().unwrap();
    let rule_for = |sid: &str| {
        let matching: Vec<_> = rules.iter().filter(|r| r.sid == sid).collect();
        assert_eq!(1, matching.len(), "rules for {sid}: {rules:?}");
        matching[0].clone()
    };

    let network = rule_for(NETWORK);
    assert!(!network.allow);
    assert_eq!(FULL_CONTROL, network.mask);

    // Users talk to the service but can't add pipe instances of their own (which would carry the service's owner) or
    // change who may connect.
    let users = rule_for(AUTHENTICATED_USERS);
    assert!(users.allow);
    assert_eq!(READ_WRITE, users.mask & READ_WRITE);
    assert_eq!(
        0,
        users.mask & (CREATE_NEW_INSTANCE | CHANGE_PERMISSIONS | TAKE_OWNERSHIP)
    );
}

/// A pipe this (unprivileged) test process creates: owned by the user, not by LocalSystem.
struct Impostor(HANDLE);

impl Drop for Impostor {
    fn drop(&mut self) {
        // SAFETY: the handle CreateNamedPipeW returned, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[test]
fn the_app_refuses_a_pipe_another_program_created() {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let name = format!("OpenSense.Tests.{}.{unique}", std::process::id());
    let path = HSTRING::from(format!(r"\\.\pipe\{name}"));
    // SAFETY: creates a pipe by name, with the default security (this user's).
    let impostor = Impostor(unsafe {
        CreateNamedPipeW(
            &path,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            4096,
            4096,
            0,
            None,
        )
    });
    assert!(!impostor.0.is_invalid());
    let handle = impostor.0.0 as isize;
    let connected = std::thread::spawn(move || {
        // SAFETY: waits for the client on the pipe, which outlives the thread (joined below).
        let result = unsafe { ConnectNamedPipe(HANDLE(handle as *mut _), None) };
        result.is_ok()
            || result
                .is_err_and(|e| e.code() == ERROR_PIPE_CONNECTED.to_hresult() || e.code() == ERROR_NO_DATA.to_hresult())
    });

    let refused = connect_to(&name, Duration::from_secs(10));
    assert!(
        matches!(refused, Err(ConnectError::Untrusted(_))),
        "{:?}",
        refused.err()
    );
    assert!(connected.join().unwrap());
}
