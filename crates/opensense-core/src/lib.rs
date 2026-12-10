//! The OpenSense engine: everything that talks to the laptop's hardware. Owned by the core agent (see rust-port/PLAN.md).
//!
//! The types that cross the pipe or live on disk, with their pure logic, are in `opensense-contract`; this crate is
//! what acts on them. [`engine::OpenSenseEngine`] is the whole of it as one [`opensense_contract::ipc::OpenSenseService`]:
//! the service hosts it, and so does a portable copy of the app.

mod com;
pub mod control;
pub mod engine;
pub mod error;
pub mod hardware;
pub mod lighting;
pub mod logging;
pub mod monitoring;
pub mod settings;
pub mod task;
pub mod time;
mod wmi_query;

pub use error::{Error, Result};
