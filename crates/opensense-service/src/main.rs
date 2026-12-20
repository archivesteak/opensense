//! The OpenSense service: owns the laptop's firmware and serves local clients over IPC (a named pipe on Windows, a
//! Unix domain socket on Linux), so the desktop app needs no elevated rights.

#[cfg(target_os = "linux")]
mod linux_daemon;
#[cfg(windows)]
mod windows_service;

fn main() {
    #[cfg(windows)]
    windows_service::run();
    #[cfg(target_os = "linux")]
    linux_daemon::run();
    #[cfg(not(any(windows, target_os = "linux")))]
    compile_error!("opensense-service only supports Windows and Linux");
}
