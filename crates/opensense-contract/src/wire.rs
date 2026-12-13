//! How values look in JSON, the same as .NET's System.Text.Json writes them for the C# OpenSense: enums by name,
//! dates in ISO 8601 (`2026-12-09T10:33:40.4776119Z`), GUIDs in their dashed form, byte arrays in base64, and the
//! computed (get-only) properties C# records write next to their own.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Declares an enum stored by name, as .NET's `JsonStringEnumConverter` writes it. Reading accepts the name in any case,
/// or the number (the converter writes a value without a name as its number).
macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident $(: $repr:ident)? {
            $( $(#[$vmeta:meta])* $variant:ident $(= $value:expr)? ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $(#[repr($repr)])?
        $vis enum $name {
            $( $(#[$vmeta])* $variant $(= $value)? ),*
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),*];

            /// The value's name, as stored.
            pub const fn name(self) -> &'static str {
                match self {
                    $($name::$variant => stringify!($variant)),*
                }
            }

            /// The value with this name, in any case.
            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.name().eq_ignore_ascii_case(name))
            }

            /// The value with this number (its firmware encoding, where it has one).
            pub fn from_number(number: i64) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| *v as i64 == number)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.name())
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.name())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserializer.deserialize_any($crate::wire::EnumVisitor::<$name>::new(
                    stringify!($name),
                    $name::from_name,
                    $name::from_number,
                ))
            }
        }
    };
}
pub(crate) use wire_enum;

/// Reads an enum from its name or number (see [`wire_enum`]).
pub struct EnumVisitor<T> {
    type_name: &'static str,
    by_name: fn(&str) -> Option<T>,
    by_number: fn(i64) -> Option<T>,
}

impl<T> EnumVisitor<T> {
    pub fn new(type_name: &'static str, by_name: fn(&str) -> Option<T>, by_number: fn(i64) -> Option<T>) -> Self {
        Self {
            type_name,
            by_name,
            by_number,
        }
    }
}

impl<T> de::Visitor<'_> for EnumVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a {} name or number", self.type_name)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<T, E> {
        (self.by_name)(v.trim())
            .or_else(|| v.trim().parse::<i64>().ok().and_then(self.by_number))
            .ok_or_else(|| E::custom(format!("{v:?} is not a {}", self.type_name)))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<T, E> {
        (self.by_number)(v).ok_or_else(|| E::custom(format!("{v} is not a {}", self.type_name)))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<T, E> {
        i64::try_from(v)
            .ok()
            .and_then(self.by_number)
            .ok_or_else(|| E::custom(format!("{v} is not a {}", self.type_name)))
    }
}

/// Serializes a type's own fields (derived with `#[serde(remote = "Self")]`) followed by the computed properties its C#
/// record writes too (get-only properties System.Text.Json serializes; readers ignore them). Deserializing takes the
/// fields alone.
macro_rules! with_computed {
    ($ty:ty, $this:ident { $($field:ident : $fty:ty = $name:literal => $value:expr),* $(,)? }) => {
        impl ::serde::Serialize for $ty {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                struct Fields<'a>(&'a $ty);
                impl ::serde::Serialize for Fields<'_> {
                    fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                        <$ty>::serialize(self.0, serializer)
                    }
                }
                #[derive(::serde::Serialize)]
                struct Full<'a> {
                    #[serde(flatten)]
                    fields: Fields<'a>,
                    $(
                        #[serde(rename = $name)]
                        $field: $fty,
                    )*
                }
                let $this = self;
                Full { fields: Fields($this), $($field: $value),* }.serialize(serializer)
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $ty {
            fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                <$ty>::deserialize(deserializer)
            }
        }
    };
}
pub(crate) use with_computed;

/// A moment in UTC, as .NET's `DateTime` (UTC) and `DateTimeOffset` cross the pipe and sit on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime(pub jiff::Timestamp);

impl DateTime {
    pub fn now() -> Self {
        Self(jiff::Timestamp::now())
    }

    /// Whole seconds since the Unix epoch, and the 100 ns ticks within the second (.NET's resolution).
    fn parts(self) -> (i64, u32) {
        let ts = self.0;
        let nanos = ts.subsec_nanosecond();
        let (seconds, nanos) = if nanos < 0 {
            (ts.as_second() - 1, nanos + 1_000_000_000)
        } else {
            (ts.as_second(), nanos)
        };
        (seconds, (nanos / 100) as u32)
    }
}

impl From<jiff::Timestamp> for DateTime {
    fn from(value: jiff::Timestamp) -> Self {
        Self(value)
    }
}

impl From<std::time::SystemTime> for DateTime {
    fn from(value: std::time::SystemTime) -> Self {
        Self(jiff::Timestamp::try_from(value).unwrap_or(jiff::Timestamp::UNIX_EPOCH))
    }
}

fn write_fraction(f: &mut fmt::Formatter<'_>, mut ticks: u32) -> fmt::Result {
    if ticks == 0 {
        return Ok(());
    }
    let mut digits = [b'0'; 7];
    for slot in digits.iter_mut().rev() {
        *slot = b'0' + (ticks % 10) as u8;
        ticks /= 10;
    }
    let len = digits.iter().rposition(|&b| b != b'0').map_or(0, |last| last + 1);
    let text = std::str::from_utf8(&digits[..len]).expect("ASCII digits");
    write!(f, ".{text}")
}

fn parse_offset_seconds(offset: &str) -> Option<i32> {
    if !offset.is_ascii() || offset.len() < 2 {
        return None;
    }
    let (sign, rest) = offset.split_at(1);
    let sign = match sign {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let (hours, minutes, seconds) = if rest.contains(':') {
        let mut parts = rest.split(':');
        let h: i32 = parts.next()?.parse().ok()?;
        let m: i32 = parts.next()?.parse().ok()?;
        let s: i32 = match parts.next() {
            Some(s) => s.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        (h, m, s)
    } else {
        match rest.len() {
            2 => (rest.parse().ok()?, 0, 0),
            4 => (rest[..2].parse().ok()?, rest[2..4].parse().ok()?, 0),
            6 => (
                rest[..2].parse().ok()?,
                rest[2..4].parse().ok()?,
                rest[4..6].parse().ok()?,
            ),
            _ => return None,
        }
    };
    if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) || !(0..=59).contains(&seconds) {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

impl fmt::Display for DateTime {
    /// `2026-12-09T10:33:40.4776119Z`: .NET's round-trip format, with trailing zeros of the fraction left out.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (seconds, ticks) = self.parts();
        let whole = jiff::Timestamp::from_second(seconds).map_err(|_| fmt::Error)?;
        write!(f, "{}", whole.strftime("%Y-%m-%dT%H:%M:%S"))?;
        write_fraction(f, ticks)?;
        f.write_str("Z")
    }
}

impl FromStr for DateTime {
    type Err = String;

    /// With an offset or `Z`; a time without one (.NET's unspecified kind) counts as UTC.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Ok(ts) = s.parse::<jiff::Timestamp>() {
            return Ok(Self(ts));
        }
        s.parse::<jiff::civil::DateTime>()
            .ok()
            .and_then(|dt| jiff::tz::TimeZone::UTC.to_timestamp(dt).ok())
            .map(Self)
            .ok_or_else(|| format!("{s:?} is not a date and time"))
    }
}

impl Serialize for DateTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DateTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

/// A moment and the UTC offset it was taken at, as .NET's `DateTimeOffset` sits on disk:
/// `2026-12-08T18:11:52.0470677+03:00` (the user settings' last update check keeps the local offset it was written with).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTimeOffset {
    pub instant: DateTime,
    /// Ahead of UTC, in seconds.
    pub offset_seconds: i32,
}

impl DateTimeOffset {
    /// Now, with this machine's offset (C#'s `DateTimeOffset.Now`).
    pub fn now() -> Self {
        Self::local(DateTime::now())
    }

    /// `instant` with this machine's offset at that moment.
    pub fn local(instant: DateTime) -> Self {
        Self {
            instant,
            offset_seconds: jiff::tz::TimeZone::system().to_offset(instant.0).seconds(),
        }
    }
}

impl From<DateTimeOffset> for DateTime {
    fn from(value: DateTimeOffset) -> Self {
        value.instant
    }
}

impl fmt::Display for DateTimeOffset {
    /// As System.Text.Json writes it: the local time, the fraction without trailing zeros, the offset as `+hh:mm`
    /// (`+00:00` for UTC).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (seconds, ticks) = self.instant.parts();
        // The civil time at the offset, written as if it were UTC.
        let local = jiff::Timestamp::from_second(seconds + i64::from(self.offset_seconds)).map_err(|_| fmt::Error)?;
        write!(f, "{}", local.strftime("%Y-%m-%dT%H:%M:%S"))?;
        write_fraction(f, ticks)?;
        let sign = if self.offset_seconds < 0 { '-' } else { '+' };
        let minutes = self.offset_seconds.unsigned_abs() / 60;
        write!(f, "{sign}{:02}:{:02}", minutes / 60, minutes % 60)
    }
}

impl FromStr for DateTimeOffset {
    type Err = String;

    /// With an offset or `Z`; a time without one (.NET's unspecified kind) is local time, as .NET reads it.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || format!("{s:?} is not a date and time");
        if let Ok(ts) = s.parse::<jiff::Timestamp>() {
            let offset_seconds = if s.ends_with(['Z', 'z']) {
                0
            } else {
                // The offset is the text's last `±hh`, `±hhmm`, `±hh:mm`, `±hhmmss`, or `±hh:mm:ss`.
                let at = s.rfind(['+', '-']).ok_or_else(invalid)?;
                parse_offset_seconds(&s[at..]).ok_or_else(invalid)?
            };
            return Ok(Self {
                instant: DateTime(ts),
                offset_seconds,
            });
        }
        let civil = s.parse::<jiff::civil::DateTime>().map_err(|_| invalid())?;
        let ts = jiff::tz::TimeZone::system()
            .to_timestamp(civil)
            .map_err(|_| invalid())?;
        Ok(Self::local(DateTime(ts)))
    }
}

impl Serialize for DateTimeOffset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DateTimeOffset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

/// A GUID in .NET's default form, `381b4222-f694-41f0-9685-ff5bb260df2e`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Guid(pub u128);

impl Guid {
    /// From Windows' field layout (`Data1`, `Data2`, `Data3`, `Data4`).
    pub const fn from_fields(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self(
            ((data1 as u128) << 96)
                | ((data2 as u128) << 80)
                | ((data3 as u128) << 64)
                | u64::from_be_bytes(data4) as u128,
        )
    }

    pub const fn data1(self) -> u32 {
        (self.0 >> 96) as u32
    }

    pub const fn data2(self) -> u16 {
        (self.0 >> 80) as u16
    }

    pub const fn data3(self) -> u16 {
        (self.0 >> 64) as u16
    }

    pub const fn data4(self) -> [u8; 8] {
        (self.0 as u64).to_be_bytes()
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            v & 0xFFFF_FFFF_FFFF
        )
    }
}

impl FromStr for Guid {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim().trim_start_matches(['{', '(']).trim_end_matches(['}', ')']);
        let hex: String = trimmed.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("{s:?} is not a GUID"));
        }
        u128::from_str_radix(&hex, 16).map(Guid).map_err(|e| e.to_string())
    }
}

impl Serialize for Guid {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Guid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

/// `byte[]` as .NET writes it: a base64 string.
pub mod base64_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(de::Error::custom)
    }
}

/// `byte[]?`: null, or a base64 string.
pub mod base64_bytes_opt {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => base64_bytes::serialize(b, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            Some(text) => base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .map(Some)
                .map_err(de::Error::custom),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_in_dotnet_form() {
        for text in [
            "2026-12-09T10:33:40.4776119Z",
            "2026-09-26T09:00:00Z",
            "2026-09-26T09:00:00.5Z",
        ] {
            let date: DateTime = text.parse().unwrap();
            assert_eq!(date.to_string(), text);
        }
        let offset: DateTime = "2026-09-26T12:00:00+03:00".parse().unwrap();
        assert_eq!(offset.to_string(), "2026-09-26T09:00:00Z");
    }

    #[test]
    fn date_time_offset_parses_compact_and_seconds_offsets() {
        let compact: DateTimeOffset = "2026-12-08T18:11:52.0470677+0300".parse().unwrap();
        assert_eq!(compact.offset_seconds, 3 * 3600);
        assert_eq!(compact.to_string(), "2026-12-08T18:11:52.0470677+03:00");

        let negative_compact: DateTimeOffset = "2026-12-08T09:41:52-0530".parse().unwrap();
        assert_eq!(negative_compact.offset_seconds, -(5 * 3600 + 30 * 60));
        assert_eq!(negative_compact.to_string(), "2026-12-08T09:41:52-05:30");

        let with_seconds: DateTimeOffset = "2026-12-08T18:11:52+03:00:00".parse().unwrap();
        assert_eq!(with_seconds.offset_seconds, 3 * 3600);
        assert_eq!(with_seconds.to_string(), "2026-12-08T18:11:52+03:00");

        let with_nonzero_seconds: DateTimeOffset = "2026-12-08T18:11:52+03:15:30".parse().unwrap();
        assert_eq!(with_nonzero_seconds.offset_seconds, 3 * 3600 + 15 * 60 + 30);
    }

    #[test]
    fn guids_print_as_dotnet_does() {
        let text = "381b4222-f694-41f0-9685-ff5bb260df2e";
        let guid: Guid = text.parse().unwrap();
        assert_eq!(guid.to_string(), text);
        assert_eq!(guid.data1(), 0x381b4222);
        assert_eq!(
            Guid::from_fields(guid.data1(), guid.data2(), guid.data3(), guid.data4()),
            guid
        );
    }
}
