//! HID interfaces: Acer's embedded-controller interface on newer models, and USB lighting devices.

pub mod bus;
pub mod channel;
pub mod darfon;
pub mod darfon_keyboard;
pub mod ec_hid;
pub mod hotkey_input;
pub mod kyd100;
pub mod usb_keyboard;
pub mod usb_keyboard_leds;
pub mod usb_keyboard_protocol;
