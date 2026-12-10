//! The discrete GPU's clock offsets (NVIDIA), per operating mode like Acer's software (C#'s `GpuClocksViewModel`): shown
//! once its driver has said it takes them, and editable within the limits it reported. Where the firmware has its own
//! overclock for the modes (2024+ Predators), that is added to them unless turned off.

use std::collections::BTreeMap;

use opensense_contract::control::Telemetry;
use opensense_contract::hardware::{ClockOffsets, GpuClockLimits, OperatingMode};

use crate::app::Model;
use crate::dialogs::DialogKind;
use crate::format;
use crate::localization::{self as l10n, names};
use crate::session::Session;
use crate::viewmodels::fans::ALL_MODES;

/// One operating mode's offsets, or the only set on laptops without operating modes.
pub struct GpuClockRow {
    pub mode: Option<OperatingMode>,
    pub name: String,
    pub core: f64,
    pub memory: f64,
    /// What the driver accepts, once it has said.
    pub limits: Option<GpuClockLimits>,
    /// The firmware's overclock for the mode, where it is followed, and "In use now" on the mode in force.
    pub status: Option<String>,
    /// "Acer's: core +100 MHz, memory +200 MHz" where the firmware's overclock for the mode is followed.
    firmware: Option<String>,
}

impl GpuClockRow {
    fn new(mode: Option<OperatingMode>, name: String, offsets: ClockOffsets) -> Self {
        Self {
            mode,
            name,
            core: f64::from(offsets.core_mhz),
            memory: f64::from(offsets.memory_mhz),
            limits: None,
            status: None,
            firmware: None,
        }
    }

    pub fn offsets(&self) -> ClockOffsets {
        ClockOffsets::new(self.core as i32, self.memory as i32)
    }

    fn show_status(&mut self, in_use: bool) {
        let parts: Vec<&str> = [self.firmware.as_deref(), in_use.then(|| l10n::get("GpuClocks_InUse"))]
            .into_iter()
            .flatten()
            .collect();
        self.status = (!parts.is_empty()).then(|| parts.join("\n"));
    }
}

#[derive(Default)]
pub struct GpuClocksViewModel {
    pub rows: Vec<GpuClockRow>,
    pub available: bool,
    pub status: String,
    /// Some offset is set (so there is something to reset).
    pub overclocked: bool,
    /// The firmware has its own overclock for some operating modes.
    pub firmware_overclock: bool,
    /// The firmware's overclock is added to the offsets set here.
    pub follow_firmware: bool,
    /// Overclocking is switched on: the offsets set here apply, and can be edited.
    pub enabled: bool,
    /// The engine switched overclocking off because Windows stopped while it was on.
    pub turned_off_after_crash: bool,
    /// The offsets can be changed: overclocking is on, and its warning was answered.
    unlocked: bool,
    per_mode: bool,
    firmware: Option<BTreeMap<OperatingMode, ClockOffsets>>,
}

impl GpuClocksViewModel {
    /// The offsets can be edited: overclocking is on and the driver's limits are known.
    pub fn editable(&self, row: &GpuClockRow) -> bool {
        self.unlocked && row.limits.is_some()
    }

    fn attach(&mut self, session: &Session) {
        let caps = session.capabilities();
        let settings = &session.settings().profile.gpu_clocks;
        self.per_mode = caps.has_operating_modes();
        self.firmware = if self.per_mode {
            caps.ec_hid.as_ref().map(|e| e.gpu_offsets.clone())
        } else {
            None
        };
        self.firmware_overclock = self.firmware.as_ref().is_some_and(|f| !f.is_empty());
        self.follow_firmware = settings.follow_firmware;
        self.enabled = settings.enabled;
        self.unlocked = settings.enabled;
        self.turned_off_after_crash = settings.turned_off_after_crash;
        self.rows = if self.per_mode {
            ALL_MODES
                .iter()
                .filter(|m| caps.operating_modes.contains(m))
                .map(|m| {
                    GpuClockRow::new(
                        Some(*m),
                        names::operating_mode(*m).into(),
                        settings.modes.get(m).copied().unwrap_or_default(),
                    )
                })
                .collect()
        } else {
            vec![GpuClockRow::new(
                None,
                l10n::get("GpuClocks_Always").into(),
                settings.fixed,
            )]
        };
        self.overclocked = self.rows.iter().any(|r| !r.offsets().is_none());
        self.show_firmware();
        self.show(session.latest.as_ref());
    }

    /// Each mode's own overclock from the firmware, while it is followed.
    fn show_firmware(&mut self) {
        for row in &mut self.rows {
            row.firmware = match (self.follow_firmware, row.mode, &self.firmware) {
                (true, Some(mode), Some(firmware)) => firmware.get(&mode).map(|acer| {
                    l10n::format(
                        "GpuClocks_Firmware",
                        &[&signed(acer.core_mhz), &signed(acer.memory_mhz)],
                    )
                }),
                _ => None,
            };
        }
    }

    /// The driver's answers, from the latest telemetry.
    pub fn show(&mut self, telemetry: Option<&Telemetry>) {
        let clocks = telemetry.and_then(|t| t.gpu_clocks);
        self.available = clocks.is_some();
        let (Some(clocks), Some(telemetry)) = (clocks, telemetry) else {
            return;
        };
        for row in &mut self.rows {
            if let Some(limits) = clocks.limits {
                row.limits = Some(limits);
            }
            row.show_status(self.per_mode && row.mode.is_some() && row.mode == telemetry.operating_mode);
        }
        self.status = match (clocks.limits, clocks.target, clocks.applied) {
            (None, _, _) => l10n::get("GpuClocks_WaitingForLimits").into(),
            (_, None, _) => l10n::get("GpuClocks_Description").into(),
            (_, _, None) => l10n::get("GpuClocks_Pending").into(),
            (_, Some(target), Some(applied)) if applied == target => l10n::format(
                "GpuClocks_Applied",
                &[&signed(target.core_mhz), &signed(target.memory_mhz)],
            ),
            _ => l10n::get("GpuClocks_NotApplied").into(),
        };
    }
}

/// +150, −100 or 0, in the user's number format.
pub fn signed(mhz: i32) -> String {
    if mhz > 0 {
        format!("+{}", format::integer(i64::from(mhz)))
    } else {
        format::integer(i64::from(mhz))
    }
}

impl Model {
    pub(crate) fn attach_gpu_clocks(&mut self) {
        self.gpu_clocks.attach(&self.session);
    }

    /// The settings as shown, to the engine.
    fn push_gpu_clocks(&mut self) {
        let vm = &mut self.gpu_clocks;
        let mut profile = self.session.settings().profile.clone();
        let clocks = &mut profile.gpu_clocks;
        if vm.per_mode {
            // Modes this laptop doesn't list keep whatever they had.
            for row in &vm.rows {
                let Some(mode) = row.mode else { continue };
                if row.offsets().is_none() {
                    clocks.modes.remove(&mode);
                } else {
                    clocks.modes.insert(mode, row.offsets());
                }
            }
        } else if let Some(row) = vm.rows.first() {
            clocks.fixed = row.offsets();
        }
        // Switching either back on answers the warning about the crash.
        vm.turned_off_after_crash &= !vm.enabled && !vm.follow_firmware;
        clocks.enabled = vm.enabled;
        clocks.follow_firmware = vm.follow_firmware;
        clocks.turned_off_after_crash = vm.turned_off_after_crash;
        self.session.set_profile(profile);
    }

    pub(crate) fn set_follow_firmware(&mut self, on: bool) {
        if on == self.gpu_clocks.follow_firmware {
            return;
        }
        self.gpu_clocks.follow_firmware = on;
        self.gpu_clocks.show_firmware();
        let latest = self.session.latest.clone();
        self.gpu_clocks.show(latest.as_ref());
        self.push_gpu_clocks();
    }

    /// Only after the warning do the offsets unlock and reach the engine; otherwise the switch goes back off. Only the
    /// switch asks: a dialog opened by an offset's spin button leaves the button pressed, and it then steps on its own
    /// whenever the pointer is over it (issue #17).
    pub(crate) fn set_overclocking(&mut self, on: bool) {
        if on == self.gpu_clocks.enabled {
            return;
        }
        if !on {
            self.gpu_clocks.enabled = false;
            self.gpu_clocks.unlocked = false;
            self.push_gpu_clocks();
            return;
        }
        self.gpu_clocks.enabled = true;
        self.dialogs.ask(DialogKind::Overclock, |model, answer| {
            if answer.confirmed() {
                model.gpu_clocks.unlocked = true;
                model.push_gpu_clocks();
            } else {
                model.gpu_clocks.enabled = false;
            }
        });
    }

    /// An offset typed or stepped; whole MHz only, and an emptied box means no offset.
    pub(crate) fn set_gpu_offset(&mut self, row: usize, memory: bool, value: Option<f64>) {
        let Some(item) = self.gpu_clocks.rows.get_mut(row) else {
            return;
        };
        let value = value.filter(|v| v.is_finite()).map_or(0.0, f64::round);
        let field = if memory { &mut item.memory } else { &mut item.core };
        if *field == value {
            return;
        }
        *field = value;
        self.gpu_clocks.overclocked = self.gpu_clocks.rows.iter().any(|r| !r.offsets().is_none());
        self.push_gpu_clocks();
    }

    pub(crate) fn reset_gpu_clocks(&mut self) {
        for row in &mut self.gpu_clocks.rows {
            row.core = 0.0;
            row.memory = 0.0;
        }
        self.gpu_clocks.overclocked = false;
        self.push_gpu_clocks();
    }
}
