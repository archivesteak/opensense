//! The settings files: the machine's (the engine's, `%ProgramData%\OpenSense\settings.json`), what the engine is in
//! the middle of (`state.json` next to it) and each user's (the app's, `%APPDATA%\OpenSense\settings.json`), written as
//! the C# OpenSense writes them: indented, enums by name, nulls left out.

use std::io;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::bios::BiosAccess;
use crate::control::{ControlProfile, KeyboardSettings, PowerSettings};
use crate::hardware::{CapabilityOverrides, GpuClockLimits};
use crate::lighting::LightingConfig;
use crate::wire::{DateTime, DateTimeOffset, Guid};

/// How the app looks and behaves for one Windows user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UiSettings {
    pub close_to_tray: bool,
    /// The notification that says closing the window leaves OpenSense in the notification area has been shown once.
    pub tray_hint_shown: bool,
    pub use_fahrenheit: bool,
    /// The laptop's NitroSense key opens OpenSense, as it opened NitroSense.
    pub open_with_nitro_sense_key: bool,
    /// Another key or combination that opens OpenSense from anywhere; `None` for none.
    pub open_shortcut: Option<KeyShortcut>,
    /// 0 = follow Windows, 1 = light, 2 = dark.
    pub theme: i32,
    /// The app's language (a Strings folder name such as "de-DE"), or `None` to follow Windows.
    pub language: Option<String>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            tray_hint_shown: false,
            use_fahrenheit: false,
            open_with_nitro_sense_key: true,
            open_shortcut: None,
            theme: 0,
            language: None,
        }
    }
}

/// A key (Windows virtual-key code) and the modifier keys held with it, as RegisterHotKey takes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct KeyShortcut {
    pub key: i32,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub windows: bool,
}

/// Update checks against GitHub Releases, per user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UpdateSettings {
    /// Check once a day.
    pub check_automatically: bool,
    /// When updates were last looked for, with the offset of the time zone then (C#'s `DateTimeOffset`).
    pub last_check: Option<DateTimeOffset>,
    /// A release tag the user chose to skip; automatic checks stay quiet about it.
    pub skipped_version: Option<String>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_automatically: true,
            last_check: None,
            skipped_version: None,
        }
    }
}

/// Per-user settings, kept by the app in `%APPDATA%\OpenSense`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserSettings {
    pub version: i32,
    pub ui: UiSettings,
    pub updates: UpdateSettings,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            version: 1,
            ui: UiSettings::default(),
            updates: UpdateSettings::default(),
        }
    }
}

/// What the laptop should do, for every user: kept by the OpenSense service (or the portable app) in
/// `%ProgramData%\OpenSense` and applied from boot, before anyone signs in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MachineSettings {
    /// 2: lighting per light in `lighting` (version 1 kept the keyboard's in `keyboard`).
    /// 3: GPU offsets apply only while overclocking is switched on ([`crate::control::GpuClockSettings::enabled`]).
    pub version: i32,
    pub profile: ControlProfile,
    pub keyboard: KeyboardSettings,
    pub lighting: LightingConfig,
    pub power: PowerSettings,
    pub overrides: CapabilityOverrides,
    /// Whether BIOS settings may be changed (the engine refuses otherwise).
    pub bios: BiosAccess,
}

impl Default for MachineSettings {
    fn default() -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            profile: ControlProfile::default(),
            keyboard: KeyboardSettings::default(),
            lighting: LightingConfig::default(),
            power: PowerSettings::default(),
            overrides: CapabilityOverrides::default(),
            bios: BiosAccess::default(),
        }
    }
}

impl MachineSettings {
    /// What [`MachineSettings::upgrade`] brings settings to.
    pub const CURRENT_VERSION: i32 = 3;

    /// The keyboard backlight's id in [`LightingConfig::devices`].
    pub const KEYBOARD_LIGHT_ID: &'static str = "Keyboard";

    /// Settings written by an older version, in today's form.
    pub fn upgrade(self) -> MachineSettings {
        if self.version >= Self::CURRENT_VERSION {
            return self;
        }
        let mut settings = self;
        if settings.version < 2
            && let Some(keyboard) = settings.keyboard.legacy_lighting.take()
        {
            settings.lighting = settings.lighting.with(Self::KEYBOARD_LIGHT_ID, keyboard);
        }
        if settings.version < 3 {
            // Offsets set then were applied (the user had confirmed the warning), so overclocking stays on with them.
            let clocks = &mut settings.profile.gpu_clocks;
            clocks.enabled = !clocks.fixed.is_none() || clocks.modes.values().any(|o| !o.is_none());
        }
        settings.version = Self::CURRENT_VERSION;
        settings
    }
}

/// What the engine is in the middle of, kept next to the machine settings (state.json) so it survives a restart or a
/// crash. Not user settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RuntimeState {
    pub calibration: Option<CalibrationRecord>,
    pub gpu_clocks: Option<GpuClockRecord>,
    /// OpenSense's GPU clock offsets are in the driver. Still set when the engine starts, the last run never stopped
    /// while they were (Windows crashed, froze or lost power), so overclocking is switched off instead of applied again.
    pub gpu_overclock_applied: bool,
    /// The laptop's Mode key has been pressed once, so it has one.
    pub mode_key_seen: bool,
    /// The firmware's battery-boost flag has been seen on once, so its 0 means something: from then on it holds the
    /// performance modes back on AC from the start.
    pub battery_boost_seen: bool,
}

/// What the discrete GPU's driver said about clock offsets when last asked (asking needs the GPU awake).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GpuClockRecord {
    /// The GPU (its PCI hardware id).
    pub device: String,
    /// The driver's version then, for diagnostics.
    pub driver: Option<String>,
    /// The offsets it accepts; `None` when it has none for this GPU.
    pub limits: Option<GpuClockLimits>,
}

/// A battery calibration OpenSense started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CalibrationRecord {
    pub started_utc: DateTime,
    /// The 80 % limit was on, and is turned on again afterwards.
    #[serde(default)]
    pub charge_limit_before: bool,
    /// The power plan settings changed meanwhile; `None` while none are changed.
    #[serde(default)]
    pub power_scheme: Option<SavedPowerScheme>,
}

/// What a power setting was before OpenSense changed it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SavedPowerValue {
    pub subgroup: Guid,
    pub setting: Guid,
    pub ac: u32,
    pub dc: u32,
}

/// The settings OpenSense changed on a power plan, with their earlier values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SavedPowerScheme {
    pub scheme: Guid,
    pub values: Vec<SavedPowerValue>,
}

/// JSON as the settings files hold it: indented by two spaces with Windows line endings, enums by name, null members
/// left out (a missing member reads as its default, which is what null means for every optional setting).
pub mod disk_json {
    use std::fmt;
    use std::io::{self, Write};

    use serde::ser::{
        self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
        SerializeTupleStruct, SerializeTupleVariant,
    };

    use super::*;

    pub fn to_string<T: Serialize>(value: &T) -> serde_json::Result<String> {
        let mut out = CrlfWriter(Vec::with_capacity(1024));
        let mut ser = serde_json::Serializer::pretty(&mut out);
        value.serialize(SkipNulls(&mut ser))?;
        // serde_json writes valid UTF-8.
        Ok(String::from_utf8(out.0).expect("serde_json emits valid UTF-8"))
    }

    pub fn from_str<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
        // A file saved by Notepad may start with a byte order mark.
        serde_json::from_str(text.trim_start_matches('\u{feff}'))
    }

    /// Rewrites `serde_json::ser::PrettyFormatter`'s bare `\n` separators to `\r\n` on the fly; string values never
    /// contain raw `\n` bytes (JSON escapes them as `\n`).
    struct CrlfWriter(Vec<u8>);

    impl Write for CrlfWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf == b"\n" {
                self.0.extend_from_slice(b"\r\n");
            } else if !buf.contains(&b'\n') {
                self.0.extend_from_slice(buf);
            } else {
                for &b in buf {
                    if b == b'\n' {
                        self.0.extend_from_slice(b"\r\n");
                    } else {
                        self.0.push(b);
                    }
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Probes whether a `Serialize` value serializes to JSON `null` (`None` / `()`) without allocating or recursing
    /// into compound values.
    fn is_null<T: Serialize + ?Sized>(value: &T) -> bool {
        matches!(value.serialize(IsNull), Ok(true))
    }

    #[derive(Debug)]
    struct NotNull;

    impl fmt::Display for NotNull {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("not null")
        }
    }

    impl std::error::Error for NotNull {}

    impl ser::Error for NotNull {
        fn custom<T: fmt::Display>(_msg: T) -> Self {
            NotNull
        }
    }

    struct IsNull;

    impl ser::Serializer for IsNull {
        type Ok = bool;
        type Error = NotNull;
        type SerializeSeq = ser::Impossible<bool, NotNull>;
        type SerializeTuple = ser::Impossible<bool, NotNull>;
        type SerializeTupleStruct = ser::Impossible<bool, NotNull>;
        type SerializeTupleVariant = ser::Impossible<bool, NotNull>;
        type SerializeMap = ser::Impossible<bool, NotNull>;
        type SerializeStruct = ser::Impossible<bool, NotNull>;
        type SerializeStructVariant = ser::Impossible<bool, NotNull>;

        fn serialize_bool(self, _: bool) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_i8(self, _: i8) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_i16(self, _: i16) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_i32(self, _: i32) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_i64(self, _: i64) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_u8(self, _: u8) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_u16(self, _: u16) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_u32(self, _: u32) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_u64(self, _: u64) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_f32(self, _: f32) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_f64(self, _: f64) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_char(self, _: char) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_str(self, _: &str) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_none(self) -> Result<bool, NotNull> {
            Ok(true)
        }
        fn serialize_some<T: Serialize + ?Sized>(self, _: &T) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_unit(self) -> Result<bool, NotNull> {
            Ok(true)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<bool, NotNull> {
            Ok(true)
        }
        fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<bool, NotNull> {
            Ok(false)
        }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, value: &T) -> Result<bool, NotNull> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<bool, NotNull> {
            Err(NotNull)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, NotNull> {
            Err(NotNull)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, NotNull> {
            Err(NotNull)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeTupleStruct, NotNull> {
            Err(NotNull)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, NotNull> {
            Err(NotNull)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, NotNull> {
            Err(NotNull)
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, NotNull> {
            Err(NotNull)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, NotNull> {
            Err(NotNull)
        }
    }

    struct SkipNulls<S>(S);
    struct SkipNullsValue<'a, T: Serialize + ?Sized>(&'a T);

    impl<T: Serialize + ?Sized> Serialize for SkipNullsValue<'_, T> {
        fn serialize<S: ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.0.serialize(SkipNulls(serializer))
        }
    }

    struct SkipNullsCompound<C>(C);

    impl<S: ser::Serializer> ser::Serializer for SkipNulls<S> {
        type Ok = S::Ok;
        type Error = S::Error;
        type SerializeSeq = SkipNullsCompound<S::SerializeSeq>;
        type SerializeTuple = SkipNullsCompound<S::SerializeTuple>;
        type SerializeTupleStruct = SkipNullsCompound<S::SerializeTupleStruct>;
        type SerializeTupleVariant = SkipNullsCompound<S::SerializeTupleVariant>;
        type SerializeMap = SkipNullsCompound<S::SerializeMap>;
        type SerializeStruct = SkipNullsCompound<S::SerializeStruct>;
        type SerializeStructVariant = SkipNullsCompound<S::SerializeStructVariant>;

        fn serialize_bool(self, v: bool) -> Result<S::Ok, S::Error> {
            self.0.serialize_bool(v)
        }
        fn serialize_i8(self, v: i8) -> Result<S::Ok, S::Error> {
            self.0.serialize_i8(v)
        }
        fn serialize_i16(self, v: i16) -> Result<S::Ok, S::Error> {
            self.0.serialize_i16(v)
        }
        fn serialize_i32(self, v: i32) -> Result<S::Ok, S::Error> {
            self.0.serialize_i32(v)
        }
        fn serialize_i64(self, v: i64) -> Result<S::Ok, S::Error> {
            self.0.serialize_i64(v)
        }
        fn serialize_u8(self, v: u8) -> Result<S::Ok, S::Error> {
            self.0.serialize_u8(v)
        }
        fn serialize_u16(self, v: u16) -> Result<S::Ok, S::Error> {
            self.0.serialize_u16(v)
        }
        fn serialize_u32(self, v: u32) -> Result<S::Ok, S::Error> {
            self.0.serialize_u32(v)
        }
        fn serialize_u64(self, v: u64) -> Result<S::Ok, S::Error> {
            self.0.serialize_u64(v)
        }
        fn serialize_f32(self, v: f32) -> Result<S::Ok, S::Error> {
            self.0.serialize_f32(v)
        }
        fn serialize_f64(self, v: f64) -> Result<S::Ok, S::Error> {
            self.0.serialize_f64(v)
        }
        fn serialize_char(self, v: char) -> Result<S::Ok, S::Error> {
            self.0.serialize_char(v)
        }
        fn serialize_str(self, v: &str) -> Result<S::Ok, S::Error> {
            self.0.serialize_str(v)
        }
        fn serialize_bytes(self, v: &[u8]) -> Result<S::Ok, S::Error> {
            self.0.serialize_bytes(v)
        }
        fn serialize_none(self) -> Result<S::Ok, S::Error> {
            self.0.serialize_none()
        }
        fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<S::Ok, S::Error> {
            self.0.serialize_some(&SkipNullsValue(v))
        }
        fn serialize_unit(self) -> Result<S::Ok, S::Error> {
            self.0.serialize_unit()
        }
        fn serialize_unit_struct(self, name: &'static str) -> Result<S::Ok, S::Error> {
            self.0.serialize_unit_struct(name)
        }
        fn serialize_unit_variant(
            self,
            name: &'static str,
            variant_index: u32,
            variant: &'static str,
        ) -> Result<S::Ok, S::Error> {
            self.0.serialize_unit_variant(name, variant_index, variant)
        }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(
            self,
            name: &'static str,
            value: &T,
        ) -> Result<S::Ok, S::Error> {
            self.0.serialize_newtype_struct(name, &SkipNullsValue(value))
        }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(
            self,
            name: &'static str,
            variant_index: u32,
            variant: &'static str,
            value: &T,
        ) -> Result<S::Ok, S::Error> {
            self.0
                .serialize_newtype_variant(name, variant_index, variant, &SkipNullsValue(value))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, S::Error> {
            self.0.serialize_seq(len).map(SkipNullsCompound)
        }
        fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, S::Error> {
            self.0.serialize_tuple(len).map(SkipNullsCompound)
        }
        fn serialize_tuple_struct(
            self,
            name: &'static str,
            len: usize,
        ) -> Result<Self::SerializeTupleStruct, S::Error> {
            self.0.serialize_tuple_struct(name, len).map(SkipNullsCompound)
        }
        fn serialize_tuple_variant(
            self,
            name: &'static str,
            variant_index: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<Self::SerializeTupleVariant, S::Error> {
            self.0
                .serialize_tuple_variant(name, variant_index, variant, len)
                .map(SkipNullsCompound)
        }
        fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, S::Error> {
            self.0.serialize_map(len).map(SkipNullsCompound)
        }
        fn serialize_struct(self, name: &'static str, len: usize) -> Result<Self::SerializeStruct, S::Error> {
            self.0.serialize_struct(name, len).map(SkipNullsCompound)
        }
        fn serialize_struct_variant(
            self,
            name: &'static str,
            variant_index: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<Self::SerializeStructVariant, S::Error> {
            self.0
                .serialize_struct_variant(name, variant_index, variant, len)
                .map(SkipNullsCompound)
        }
    }

    impl<C: SerializeSeq> SerializeSeq for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
            self.0.serialize_element(&SkipNullsValue(value))
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeTuple> SerializeTuple for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
            self.0.serialize_element(&SkipNullsValue(value))
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeTupleStruct> SerializeTupleStruct for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
            self.0.serialize_field(&SkipNullsValue(value))
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeTupleVariant> SerializeTupleVariant for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
            self.0.serialize_field(&SkipNullsValue(value))
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeMap> SerializeMap for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Self::Error> {
            self.0.serialize_key(key)
        }
        fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Self::Error> {
            self.0.serialize_value(&SkipNullsValue(value))
        }
        fn serialize_entry<K: Serialize + ?Sized, V: Serialize + ?Sized>(
            &mut self,
            key: &K,
            value: &V,
        ) -> Result<(), Self::Error> {
            if !is_null(value) {
                self.0.serialize_entry(key, &SkipNullsValue(value))?;
            }
            Ok(())
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeStruct> SerializeStruct for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error> {
            if !is_null(value) {
                self.0.serialize_field(key, &SkipNullsValue(value))?;
            }
            Ok(())
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }

    impl<C: SerializeStructVariant> SerializeStructVariant for SkipNullsCompound<C> {
        type Ok = C::Ok;
        type Error = C::Error;

        fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error> {
            if !is_null(value) {
                self.0.serialize_field(key, &SkipNullsValue(value))?;
            }
            Ok(())
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            self.0.end()
        }
    }
}

/// Loads and saves settings of type `T` as a JSON file.
#[derive(Clone, Debug)]
pub struct SettingsStore<T> {
    path: PathBuf,
    _type: std::marker::PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned + Default> SettingsStore<T> {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            _type: std::marker::PhantomData,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// The settings in the file, or the defaults when there is none. A corrupt file must not stop OpenSense: a copy is
    /// kept for inspection (`.bad`) and the defaults are used.
    pub fn load(&self) -> T {
        if !self.path.is_file() {
            return T::default();
        }
        let loaded = std::fs::read(&self.path)
            .map_err(|_| ())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|_| ()))
            .and_then(|text| disk_json::from_str::<Option<T>>(&text).map_err(|_| ()));
        match loaded {
            Ok(settings) => settings.unwrap_or_default(),
            Err(()) => {
                self.try_backup();
                T::default()
            }
        }
    }

    /// Writes the settings next to the file and moves them over it, so a failure never leaves half a file.
    pub fn save(&self, settings: &T) -> io::Result<()> {
        if let Some(directory) = self.path.parent()
            && !directory.as_os_str().is_empty()
        {
            std::fs::create_dir_all(directory)?;
        }
        let text = disk_json::to_string(settings).map_err(io::Error::other)?;
        let mut temp = self.path.clone().into_os_string();
        temp.push(".tmp");
        let mut file = std::fs::File::create(&temp)?;
        io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &self.path)
    }

    fn try_backup(&self) {
        let mut bad = self.path.clone().into_os_string();
        bad.push(".bad");
        let _ = std::fs::copy(&self.path, bad);
    }
}

/// Where the settings live.
pub mod paths {
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    fn folder(variable: &str) -> PathBuf {
        std::env::var_os(variable).map(PathBuf::from).unwrap_or_default()
    }

    #[cfg(not(windows))]
    fn non_empty_env(variable: &str) -> Option<PathBuf> {
        std::env::var_os(variable)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// Each user's app settings: `%APPDATA%\OpenSense\settings.json`.
    #[cfg(windows)]
    pub fn user() -> PathBuf {
        folder("APPDATA").join("OpenSense").join("settings.json")
    }

    /// Each user's app settings: `$XDG_CONFIG_HOME/opensense/settings.json` or `$HOME/.config/opensense/settings.json`.
    #[cfg(not(windows))]
    pub fn user() -> PathBuf {
        non_empty_env("XDG_CONFIG_HOME")
            .or_else(|| non_empty_env("HOME").map(|home| home.join(".config")))
            .unwrap_or_default()
            .join("opensense")
            .join("settings.json")
    }

    /// `%ProgramData%\OpenSense`: the machine settings, runtime state and the engine's logs.
    #[cfg(windows)]
    pub fn machine_directory() -> PathBuf {
        folder("ProgramData").join("OpenSense")
    }

    /// `$OPENSENSE_DATA_DIR` or `/var/lib/opensense`: the machine settings, runtime state and the engine's logs.
    #[cfg(not(windows))]
    pub fn machine_directory() -> PathBuf {
        non_empty_env("OPENSENSE_DATA_DIR").unwrap_or_else(|| PathBuf::from("/var/lib/opensense"))
    }

    /// The machine settings: `%ProgramData%\OpenSense\settings.json` on Windows, or
    /// `<machine_directory>/settings.json` elsewhere.
    pub fn machine() -> PathBuf {
        machine_directory().join("settings.json")
    }

    /// The runtime state next to the machine settings.
    pub fn state_next_to(settings: &Path) -> PathBuf {
        settings.with_file_name("state.json")
    }
}
