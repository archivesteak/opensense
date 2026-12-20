//! Custom Cairo widgets for OpenSense GTK4.

use gtk4::prelude::*;

pub mod fan_curve_editor;
pub mod fan_gauge;
pub mod history_chart;
pub mod per_key_keyboard;

/// Reads GTK's native `@accent_bg_color`, falling back to stock Adwaita blue.
#[allow(deprecated)]
pub fn accent_rgb(area: &gtk4::DrawingArea, dark: bool) -> (f64, f64, f64) {
    if let Some(c) = area.style_context().lookup_color("accent_bg_color") {
        return (f64::from(c.red()), f64::from(c.green()), f64::from(c.blue()));
    }
    if dark {
        (0x78 as f64 / 255.0, 0xAE as f64 / 255.0, 0xED as f64 / 255.0)
    } else {
        (0x35 as f64 / 255.0, 0x84 as f64 / 255.0, 0xE4 as f64 / 255.0)
    }
}
