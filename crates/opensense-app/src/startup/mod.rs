//! What happens before the window: command-line switches and the one-instance rule.

pub mod launch_options;
pub mod single_instance;

pub use launch_options::{LaunchOptions, MaintenanceCommand};
