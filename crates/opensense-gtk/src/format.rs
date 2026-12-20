//! Formatting helpers (°C/°F, RPM, %, timestamps), temperature color ramp, and rolling history buffers.

use crate::localization as l10n;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub fn to_f64(self) -> (f64, f64, f64, f64) {
        (
            f64::from(self.r) / 255.0,
            f64::from(self.g) / 255.0,
            f64::from(self.b) / 255.0,
            f64::from(self.a) / 255.0,
        )
    }
}

pub fn round_i64(value: f64) -> i64 {
    value.round() as i64
}

pub fn grouped(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('−');
    }
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn integer(value: i64) -> String {
    if value < 0 {
        format!("−{}", value.unsigned_abs())
    } else {
        value.to_string()
    }
}

pub fn signed(value: i32) -> String {
    if value > 0 {
        format!("+{}", integer(i64::from(value)))
    } else {
        integer(i64::from(value))
    }
}

pub fn decimal(value: f64, decimals: usize) -> String {
    format!("{value:.decimals$}")
}

pub fn to_display(celsius: f64, fahrenheit: bool) -> f64 {
    if fahrenheit {
        celsius * 9.0 / 5.0 + 32.0
    } else {
        celsius
    }
}

pub fn temperature(celsius: Option<f64>, fahrenheit: bool) -> String {
    match celsius {
        Some(c) => format!("{}°", integer(round_i64(to_display(c, fahrenheit)))),
        None => "--".into(),
    }
}

pub fn temperature_with_unit(celsius: f64, fahrenheit: bool) -> String {
    format!(
        "{} °{}",
        integer(round_i64(to_display(celsius, fahrenheit))),
        if fahrenheit { 'F' } else { 'C' }
    )
}

pub fn temperature_opt_with_unit(celsius: Option<f64>, fahrenheit: bool) -> String {
    match celsius {
        Some(c) => temperature_with_unit(c, fahrenheit),
        None => "--".into(),
    }
}

pub fn percent(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{}%", grouped(round_i64(v))),
        None => "--".into(),
    }
}

pub fn rpm(rpm: Option<i32>) -> String {
    l10n::format("Unit_RpmValue", &[&rpm_number(rpm)])
}

pub fn rpm_number(rpm: Option<i32>) -> String {
    rpm.map(|r| grouped(i64::from(r))).unwrap_or_else(|| "--".into())
}

pub fn rpm_suffix() -> String {
    l10n::get("Unit_Rpm").to_owned()
}

pub fn short_time(instant: opensense_contract::DateTime) -> String {
    let local = instant.0.to_zoned_datetime(jiff::tz::TimeZone::system());
    format!("{:02}:{:02}", local.hour(), local.minute())
}

/// Cool -> warm -> hot -> critical color scale matching `opensense-app`.
pub mod temperature_scale {
    use super::Rgba;

    const STOPS: [(f64, Rgba); 4] = [
        (35.0, Rgba::rgb(0x3D, 0xB8, 0xF5)),
        (55.0, Rgba::rgb(0x3D, 0xD6, 0x8C)),
        (75.0, Rgba::rgb(0xFF, 0xB2, 0x24)),
        (92.0, Rgba::rgb(0xFF, 0x4D, 0x4D)),
    ];

    pub fn color_for(celsius: f64) -> Rgba {
        if celsius <= STOPS[0].0 {
            return STOPS[0].1;
        }
        for pair in STOPS.windows(2) {
            let (t0, c0) = pair[0];
            let (t1, c1) = pair[1];
            if celsius <= t1 {
                return lerp(c0, c1, (celsius - t0) / (t1 - t0));
            }
        }
        STOPS[STOPS.len() - 1].1
    }

    pub fn css_class(celsius: f64) -> &'static str {
        if celsius < 55.0 {
            "temp-cool"
        } else if celsius < 75.0 {
            "temp-warm"
        } else {
            "temp-hot"
        }
    }

    pub fn lerp(a: Rgba, b: Rgba, t: f64) -> Rgba {
        let t = t.clamp(0.0, 1.0);
        let mix = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t) as u8;
        Rgba {
            a: mix(a.a, b.a),
            r: mix(a.r, b.r),
            g: mix(a.g, b.g),
            b: mix(a.b, b.b),
        }
    }
}

/// Fixed-capacity ring buffer of telemetry samples (oldest first when indexed).
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryBuffer {
    values: Vec<Option<f64>>,
    next: usize,
    count: usize,
}

impl HistoryBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            values: vec![None; capacity],
            next: 0,
            count: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.values.len()
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn add(&mut self, value: Option<f64>) {
        let capacity = self.values.len();
        if capacity == 0 {
            return;
        }
        self.values[self.next] = value;
        self.next = (self.next + 1) % capacity;
        self.count = (self.count + 1).min(capacity);
    }

    pub fn get(&self, index: usize) -> Option<f64> {
        let capacity = self.values.len();
        if capacity == 0 || index >= self.count {
            return None;
        }
        self.values[(self.next + capacity * 2 - self.count + index) % capacity]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_temperatures_format_cleanly() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(1234567), "1,234,567");
        assert_eq!(grouped(-4200), "−4,200");
        assert_eq!(signed(150), "+150");
        assert_eq!(signed(0), "0");
        assert_eq!(signed(-50), "−50");
        assert_eq!(temperature(None, false), "--");
        assert_eq!(temperature(Some(60.4), false), "60°");
        assert_eq!(temperature_with_unit(100.0, true), "212 °F");
        assert_eq!(percent(Some(42.6)), "43%");
        assert_eq!(percent(None), "--");
    }

    #[test]
    fn short_time_formats_hh_mm() {
        let ts: opensense_contract::DateTime = "2026-12-19T12:05:00Z".parse().unwrap();
        let text = short_time(ts);
        assert_eq!(text.len(), 5);
        assert_eq!(&text[2..3], ":");
        assert!(text[..2].chars().all(|c| c.is_ascii_digit()));
        assert!(text[3..].chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn temperature_scale_clamps_and_classifies() {
        assert_eq!(temperature_scale::css_class(40.0), "temp-cool");
        assert_eq!(temperature_scale::css_class(60.0), "temp-warm");
        assert_eq!(temperature_scale::css_class(85.0), "temp-hot");
        assert_eq!(temperature_scale::color_for(10.0), temperature_scale::color_for(35.0));
        assert_eq!(temperature_scale::color_for(120.0), temperature_scale::color_for(92.0));
    }

    #[test]
    fn history_buffer_wraps_oldest_first() {
        let mut empty = HistoryBuffer::new(0);
        empty.add(Some(1.0));
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.get(0), None);

        let mut buf = HistoryBuffer::new(3);
        buf.add(Some(10.0));
        buf.add(None);
        buf.add(Some(30.0));
        buf.add(Some(40.0));
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.capacity(), 3);
        assert_eq!(buf.get(0), None);
        assert_eq!(buf.get(1), Some(30.0));
        assert_eq!(buf.get(2), Some(40.0));
        assert_eq!(buf.get(3), None);
    }
}
