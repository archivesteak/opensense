//! Applies the GPU clock settings ([`opensense_contract::control::GpuClockSettings`]) on the control thread.

use std::sync::Arc;

use opensense_contract::control::GpuClockTelemetry;
use opensense_contract::hardware::{ClockOffsets, GpuClock, GpuClockLimits};
use opensense_contract::settings::GpuClockRecord;

use crate::monitoring::GpuClockControl;

/// What the controller has to tell the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuClockEvent {
    /// The driver said something new about its limits: None when it has no clock offsets for this GPU.
    LimitsChanged(Option<GpuClockLimits>),
    /// The driver refused offsets it had reported it accepts.
    Refused,
    /// OpenSense's offsets went into the driver (true), or it put them back to 0 (false).
    OwnedChanged(bool),
}

/// Applies the GPU clock settings:
/// - never asks the driver while the GPU is off, which would wake it: what it knew is forgotten when the GPU goes off or
///   the laptop resumes, and read again before any write once the GPU is back;
/// - never writes while OpenSense has nothing to set, so other tools' offsets stay; after its own it writes 0 once;
/// - keeps within the driver's limits, and puts its own offsets back to 0 when the engine stops.
pub struct GpuClockController {
    clocks: Arc<dyn GpuClockControl>,
    limits: Option<GpuClockLimits>,
    unsupported: bool,
    /// None: not read since the GPU came on.
    in_driver: Option<ClockOffsets>,
    read_tried: bool,
    /// Offsets OpenSense wrote may be in the driver.
    owned: bool,
    refused: Option<ClockOffsets>,
}

pub type Emit<'a> = &'a mut dyn FnMut(GpuClockEvent);

impl GpuClockController {
    /// `known`: what the GPU's driver said about clock offsets last time, for this GPU.
    pub fn new(clocks: Arc<dyn GpuClockControl>, known: Option<&GpuClockRecord>) -> Self {
        GpuClockController {
            clocks,
            limits: known.and_then(|k| k.limits),
            unsupported: known.is_some_and(|k| k.limits.is_none()),
            in_driver: None,
            read_tried: false,
            owned: false,
            refused: None,
        }
    }

    /// `wanted`: what the settings ask for in the operating mode in force. `gpu_on`: whether the GPU is on; None when
    /// that can't be told, which counts as off. `reread`: read the driver again (after a resume, when another program
    /// may have changed it). None while the driver has no clock offsets for the GPU.
    pub fn step(
        &mut self,
        wanted: ClockOffsets,
        gpu_on: Option<bool>,
        reread: bool,
        emit: Emit,
    ) -> Option<GpuClockTelemetry> {
        let on = gpu_on == Some(true);
        if !on || reread {
            self.in_driver = None;
            self.read_tried = false;
            self.refused = None;
        }
        if on && !self.read_tried {
            self.read_tried = true;
            self.read(emit);
        }
        if self.unsupported {
            return None;
        }

        let target = if wanted.is_none() {
            None
        } else {
            Some(self.limits.map_or(wanted, |l| l.clamp(wanted)))
        };
        // OpenSense's own offsets, else 0 to undo them, else nothing.
        let goal = target.or(if self.owned { Some(ClockOffsets::NONE) } else { None });
        if let (Some(goal), Some(current), Some(_)) = (goal, self.in_driver, self.limits)
            && goal != current
            && Some(goal) != self.refused
        {
            self.write(goal, current, emit);
        }
        if let Some(goal) = goal
            && self.in_driver == Some(goal)
        {
            self.own(!goal.is_none(), emit);
        }
        Some(GpuClockTelemetry {
            limits: self.limits,
            applied: if on { self.in_driver } else { None },
            target,
        })
    }

    /// The engine stops: OpenSense's offsets back to 0, as the driver would otherwise keep them until it restarts.
    pub fn restore(&mut self, emit: Emit) {
        if !self.owned {
            return;
        }
        // Even with the GPU off: waking it for a moment beats leaving it overclocked without OpenSense.
        self.clocks.write(GpuClock::Core, 0);
        self.clocks.write(GpuClock::Memory, 0);
        self.own(false, emit); // the engine stopped normally either way
    }

    fn own(&mut self, owned: bool, emit: Emit) {
        if owned == self.owned {
            return;
        }
        self.owned = owned;
        emit(GpuClockEvent::OwnedChanged(owned));
    }

    fn read(&mut self, emit: Emit) {
        let Some(reading) = self.clocks.read() else {
            if self.clocks.unsupported() && !self.unsupported {
                self.unsupported = true;
                self.limits = None;
                emit(GpuClockEvent::LimitsChanged(None));
            }
            return;
        };
        self.in_driver = Some(reading.offsets);
        if self.unsupported || Some(reading.limits) != self.limits {
            self.unsupported = false;
            self.limits = Some(reading.limits);
            emit(GpuClockEvent::LimitsChanged(self.limits));
        }
    }

    fn write(&mut self, goal: ClockOffsets, current: ClockOffsets, emit: Emit) {
        // Persist ownership before writing to the driver: if an unstable overclock hangs or crashes Windows
        // mid-call, state.json already records gpu_overclock_applied so the next boot resets it.
        if !goal.is_none() {
            self.own(true, emit);
        }
        let core_wrote = goal.core_mhz != current.core_mhz && self.clocks.write(GpuClock::Core, goal.core_mhz);
        let core = goal.core_mhz == current.core_mhz || core_wrote;
        let memory_wrote =
            goal.memory_mhz != current.memory_mhz && self.clocks.write(GpuClock::Memory, goal.memory_mhz);
        let memory = goal.memory_mhz == current.memory_mhz || memory_wrote;
        let in_driver = ClockOffsets::new(
            if core { goal.core_mhz } else { current.core_mhz },
            if memory { goal.memory_mhz } else { current.memory_mhz },
        );
        self.in_driver = Some(in_driver);
        if !core_wrote && !memory_wrote && in_driver.is_none() {
            self.own(false, emit);
        }
        if core && memory {
            return;
        }
        self.refused = Some(goal); // not again until the goal changes or the GPU comes back
        emit(GpuClockEvent::Refused);
    }
}
