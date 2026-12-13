//! Numbers as the user's regional format writes them, the temperature colour scale, and the graphs' sample history.

use std::cell::{Ref, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserDefaultLocaleName, LOCALE_IPOSITIVEPERCENT, LOCALE_RETURN_NUMBER, LOCALE_SDECIMAL,
    LOCALE_SGROUPING, LOCALE_SNEGATIVESIGN, LOCALE_SPERCENT, LOCALE_STHOUSAND, U_ZERO_ERROR, UNUM_PERCENT, unum_close,
    unum_formatDouble, unum_open,
};

use crate::controls::canvas::Color;
use crate::localization as l10n;

/// The user's number format (Windows' regional settings, with their own changes).
struct NumberFormat {
    decimal: String,
    group: String,
    /// Digits per group, the last repeating ("3;0" is 3, "3;2;0" is 3 then 2s).
    grouping: Vec<usize>,
    negative: String,
    percent: String,
    /// 0 "# %", 1 "#%", 2 "%#", 3 "% #".
    percent_pattern: u32,
}

fn locale_text(kind: u32) -> String {
    let mut buffer = [0u16; 32];
    let length = unsafe { GetLocaleInfoEx(windows_core::PCWSTR::null(), kind, Some(&mut buffer)) };
    if length <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length as usize - 1])
}

fn locale_number(kind: u32) -> u32 {
    let mut value = 0u32;
    let length = unsafe {
        let buffer = std::slice::from_raw_parts_mut((&raw mut value).cast::<u16>(), 2);
        GetLocaleInfoEx(windows_core::PCWSTR::null(), kind | LOCALE_RETURN_NUMBER, Some(buffer))
    };
    if length == 0 { 1 } else { value }
}

fn number_format() -> &'static NumberFormat {
    static FORMAT: OnceLock<NumberFormat> = OnceLock::new();
    FORMAT.get_or_init(|| {
        let grouping = locale_text(LOCALE_SGROUPING)
            .split(';')
            .filter_map(|g| g.trim().parse::<usize>().ok())
            .collect::<Vec<_>>();
        NumberFormat {
            decimal: Some(locale_text(LOCALE_SDECIMAL))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".into()),
            group: locale_text(LOCALE_STHOUSAND),
            grouping: if grouping.is_empty() { vec![3] } else { grouping },
            negative: Some(locale_text(LOCALE_SNEGATIVESIGN))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".into()),
            percent: Some(locale_text(LOCALE_SPERCENT))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "%".into()),
            percent_pattern: locale_number(LOCALE_IPOSITIVEPERCENT),
        }
    })
}

/// Rounds half away from zero, as .NET's numeric formats do.
fn round(value: f64) -> i64 {
    value.round() as i64
}

/// An integer with the user's digit grouping ("N0").
pub fn grouped(value: i64) -> String {
    let format = number_format();
    let digits = value.unsigned_abs().to_string();
    let mut groups = Vec::new();
    let mut rest = digits.as_str();
    let mut sizes = format.grouping.iter().copied().peekable();
    let mut size = sizes.next().unwrap_or(3);
    loop {
        if size == 0 || rest.len() <= size {
            groups.push(rest);
            break;
        }
        let (head, tail) = rest.split_at(rest.len() - size);
        groups.push(tail);
        rest = head;
        if let Some(next) = sizes.next()
            && next != 0
        {
            size = next;
        }
    }
    groups.reverse();
    let text = groups.join(&format.group);
    if value < 0 {
        format!("{}{text}", format.negative)
    } else {
        text
    }
}

/// An integer with the user's minus sign ("0").
pub fn integer(value: i64) -> String {
    if value < 0 {
        format!("{}{}", number_format().negative, value.unsigned_abs())
    } else {
        value.to_string()
    }
}

/// A number with `decimals` digits after the user's decimal separator.
pub fn decimal(value: f64, decimals: usize) -> String {
    let text = format!("{:.*}", decimals, value.abs());
    let text = text.replace('.', &number_format().decimal);
    if value < 0.0 && text.chars().any(|c| c.is_ascii_digit() && c != '0') {
        format!("{}{text}", number_format().negative)
    } else {
        text
    }
}

pub fn to_display(celsius: f64, fahrenheit: bool) -> f64 {
    if fahrenheit {
        celsius * 9.0 / 5.0 + 32.0
    } else {
        celsius
    }
}

/// "45°", or "--" when unknown.
pub fn temperature(celsius: Option<f64>, fahrenheit: bool) -> String {
    match celsius {
        Some(c) => format!("{}°", integer(round(to_display(c, fahrenheit)))),
        None => "--".into(),
    }
}

/// "45 °C" or "113 °F".
pub fn temperature_with_unit(celsius: f64, fahrenheit: bool) -> String {
    format!(
        "{} °{}",
        integer(round(to_display(celsius, fahrenheit))),
        if fahrenheit { 'F' } else { 'C' }
    )
}

/// A percentage (0–100), rounded, as the user's format writes it: "45%", "45 %", "%45"; "--" when unknown.
pub fn percent(value: Option<f64>) -> String {
    static ICU: OnceLock<Option<(String, String)>> = OnceLock::new();
    let Some(value) = value else { return "--".into() };
    let number = grouped(round(value));
    if let Some((before, after)) = ICU.get_or_init(icu_percent_affixes) {
        return format!("{before}{number}{after}");
    }
    let format = number_format();
    match format.percent_pattern {
        0 => format!("{number}\u{a0}{}", format.percent),
        2 => format!("{}{number}", format.percent),
        3 => format!("{}\u{a0}{number}", format.percent),
        _ => format!("{number}{}", format.percent),
    }
}

/// What goes before and after the number in a percentage, from ICU's percent format for the user's locale. .NET
/// formats percentages with ICU's patterns and symbols on Windows, and they differ from Windows' own (ru-RU: "45 %"
/// against "45%"). None where ICU can't be asked.
fn icu_percent_affixes() -> Option<(String, String)> {
    let mut name = [0u16; 85];
    let length = unsafe { GetUserDefaultLocaleName(&mut name) };
    if length <= 1 {
        return None;
    }
    let locale = String::from_utf16_lossy(&name[..length as usize - 1]).replace('-', "_");
    let locale = std::ffi::CString::new(locale).ok()?;
    let mut status = U_ZERO_ERROR;
    let mut buffer = [0u16; 64];
    let length = unsafe {
        let format = unum_open(
            UNUM_PERCENT,
            std::ptr::null(),
            0,
            windows_core::PCSTR(locale.as_ptr().cast()),
            std::ptr::null_mut(),
            &mut status,
        );
        if format.is_null() {
            return None;
        }
        let length = if status.0 <= 0 {
            unum_formatDouble(
                format.cast(),
                0.0,
                buffer.as_mut_ptr(),
                buffer.len() as i32,
                std::ptr::null_mut(),
                &mut status,
            )
        } else {
            0
        };
        unum_close(format);
        length
    };
    if status.0 > 0 || length <= 0 || length as usize > buffer.len() {
        return None;
    }
    // ICU writes the locale's own zero where it has native digits; .NET writes Latin digits whatever the locale.
    let text = String::from_utf16_lossy(&buffer[..length as usize]);
    let (start, zero) = text.char_indices().find(|(_, c)| c.is_numeric())?;
    Some((text[..start].to_owned(), text[start + zero.len_utf8()..].to_owned()))
}

/// A moment in local time, as the user's short time format writes it ("14:05", "2:05 PM").
pub fn short_time(instant: opensense_contract::DateTime) -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS, TIME_NOSECONDS};

    let local = instant.0.to_zoned_datetime(jiff::tz::TimeZone::system());
    let time = SYSTEMTIME {
        wYear: local.year() as u16,
        wMonth: local.month() as u16,
        wDay: local.day() as u16,
        wHour: local.hour() as u16,
        wMinute: local.minute() as u16,
        wSecond: local.second() as u16,
        ..Default::default()
    };
    let pattern = windows_core::HSTRING::from(locale_text(LOCALE_SSHORTTIME));
    // Without a short time pattern, the long one without its seconds.
    let (flags, format) = if pattern.is_empty() {
        (TIME_NOSECONDS, windows_core::PCWSTR::null())
    } else {
        (TIME_FORMAT_FLAGS(0), windows_core::PCWSTR(pattern.as_ptr()))
    };
    let mut buffer = [0u16; 64];
    let length = unsafe {
        GetTimeFormatEx(
            windows_core::PCWSTR::null(),
            flags,
            Some(&time),
            format,
            Some(&mut buffer),
        )
    };
    if length <= 1 {
        return format!("{:02}:{:02}", local.hour(), local.minute());
    }
    String::from_utf16_lossy(&buffer[..length as usize - 1])
}

/// A moment in local time as the user's short date and time formats write it ("09.12.2026 14:05").
pub fn short_date_time(instant: opensense_contract::DateTime) -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx};

    let local = instant.0.to_zoned_datetime(jiff::tz::TimeZone::system());
    let date = SYSTEMTIME {
        wYear: local.year() as u16,
        wMonth: local.month() as u16,
        wDay: local.day() as u16,
        ..Default::default()
    };
    let mut buffer = [0u16; 64];
    let length = unsafe {
        GetDateFormatEx(
            windows_core::PCWSTR::null(),
            DATE_SHORTDATE,
            Some(&date),
            windows_core::PCWSTR::null(),
            Some(&mut buffer),
            None,
        )
    };
    let date = if length <= 1 {
        format!("{:04}-{:02}-{:02}", local.year(), local.month(), local.day())
    } else {
        String::from_utf16_lossy(&buffer[..length as usize - 1])
    };
    format!("{date} {}", short_time(instant))
}

/// "2,300 RPM" in the app's language.
pub fn rpm(rpm: Option<i32>) -> String {
    l10n::format("Unit_RpmValue", &[&rpm_number(rpm)])
}

pub fn rpm_number(rpm: Option<i32>) -> String {
    rpm.map(|r| grouped(r as i64)).unwrap_or_else(|| "--".into())
}

/// The unit after a fan speed number, with the space before it.
pub fn rpm_suffix() -> String {
    format!(" {}", l10n::get("Unit_Rpm"))
}

/// The shared cool → warm → hot → critical colour scale.
pub mod temperature_scale {
    use super::Color;

    const STOPS: [(f64, Color); 4] = [
        (35.0, Color::rgb(0x3D, 0xB8, 0xF5)),
        (55.0, Color::rgb(0x3D, 0xD6, 0x8C)),
        (75.0, Color::rgb(0xFF, 0xB2, 0x24)),
        (92.0, Color::rgb(0xFF, 0x4D, 0x4D)),
    ];

    pub fn color_for(celsius: f64) -> Color {
        if celsius <= STOPS[0].0 {
            return STOPS[0].1;
        }
        for i in 1..STOPS.len() {
            if celsius <= STOPS[i].0 {
                let (t0, c0) = STOPS[i - 1];
                let (t1, c1) = STOPS[i];
                return lerp(c0, c1, (celsius - t0) / (t1 - t0));
            }
        }
        STOPS[STOPS.len() - 1].1
    }

    pub fn lerp(a: Color, b: Color, t: f64) -> Color {
        let t = t.clamp(0.0, 1.0);
        let mix = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * t) as u8;
        Color {
            a: mix(a.a, b.a),
            r: mix(a.r, b.r),
            g: mix(a.g, b.g),
            b: mix(a.b, b.b),
        }
    }
}

/// Fixed-size history of samples for the graphs (oldest first when read).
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
        self.values[self.next] = value;
        self.next = (self.next + 1) % capacity;
        self.count = (self.count + 1).min(capacity);
    }

    pub fn get(&self, index: usize) -> Option<f64> {
        let capacity = self.values.len();
        self.values[(self.next + capacity * 2 - self.count + index) % capacity]
    }
}

/// Owned, mutably updated history buffer paired with a monotonic sample revision so charts can share
/// it in O(1) via [`HistorySeries`] without cloning samples or comparing 300 entries per render.
pub struct SharedHistory {
    buffer: Rc<RefCell<HistoryBuffer>>,
    revision: u64,
}

impl SharedHistory {
    pub fn new(capacity: usize) -> Self {
        Self {
            buffer: Rc::new(RefCell::new(HistoryBuffer::new(capacity))),
            revision: 0,
        }
    }

    pub fn add(&mut self, value: Option<f64>) {
        self.buffer.borrow_mut().add(value);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn snapshot(&self) -> HistorySeries {
        HistorySeries {
            buffer: Rc::clone(&self.buffer),
            revision: self.revision,
        }
    }
}

/// O(1)-clonable, O(1)-comparable handle to a [`SharedHistory`] at a specific sample revision.
#[derive(Clone, Debug)]
pub struct HistorySeries {
    buffer: Rc<RefCell<HistoryBuffer>>,
    revision: u64,
}

impl PartialEq for HistorySeries {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && Rc::ptr_eq(&self.buffer, &other.buffer)
    }
}

impl HistorySeries {
    pub fn borrow(&self) -> Ref<'_, HistoryBuffer> {
        self.buffer.borrow()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_reads_oldest_first_after_wrapping() {
        let mut history = HistoryBuffer::new(3);
        for v in [1.0, 2.0, 3.0, 4.0] {
            history.add(Some(v));
        }
        assert_eq!((history.get(0), history.get(2)), (Some(2.0), Some(4.0)));
    }
}
