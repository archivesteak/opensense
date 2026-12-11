//! The C# OpenSense.Core.Tests, ported: the engine's parts against scripted firmware, fake HID devices and a simulated
//! laptop. Nothing here touches this PC's hardware.

mod fake_hid;
mod fakes;
mod simulated;
mod support;

mod battery;
mod bios;
mod boot;
mod control;
mod cooling;
mod darfon_keyboard;
mod ec_hid;
mod foundation;
mod gpu_clocks;
mod hid_lighting;
mod ipc;
mod keyboard;
mod keyboard_animation;
mod lighting;
mod models;
mod modes;
mod nitro_v16_lighting;
mod protocol;
mod recovery;
