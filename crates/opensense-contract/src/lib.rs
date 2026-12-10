//! What crosses the OpenSense pipe or is stored on disk, and the pipe itself. Owned by the core agent (see
//! rust-port/PLAN.md).
//!
//! Every type here serializes exactly as the C# OpenSense's does (System.Text.Json: PascalCase members, enums by name,
//! computed properties written too), so the Rust and C# apps and services can talk to each other and read each other's
//! settings files. The pure rules both the engine and the app follow live next to their types: fan curves and
//! Anti-throttle ([`control::anti_throttle`]), the operating-mode policy ([`control::mode_policy`]), GPU clock settings,
//! lighting adaptation, BIOS settings text ([`bios`]) and boot logo checks ([`boot::rules`]).

pub mod wire;

pub mod bios;
pub mod boot;
pub mod control;
pub mod hardware;
pub mod ipc;
pub mod lighting;
pub mod monitoring;
pub mod settings;

pub use wire::{DateTime, DateTimeOffset, Guid};
