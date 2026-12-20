//! Native GTK4 / libadwaita desktop app for OpenSense on Linux.

#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod autostart;
#[cfg(target_os = "linux")]
mod dialogs;
#[cfg(target_os = "linux")]
mod format;
#[cfg(target_os = "linux")]
mod localization;
#[cfg(target_os = "linux")]
mod notices;
#[cfg(target_os = "linux")]
mod pages;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod widgets;
#[cfg(target_os = "linux")]
mod window;

#[cfg(target_os = "linux")]
fn main() -> gtk4::glib::ExitCode {
    app::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("opensense-gtk is only supported on Linux.");
}
