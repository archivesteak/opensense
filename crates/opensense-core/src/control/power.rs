//! Battery and USB power. Applies [`PowerSettings`] where they differ from what the firmware has, at start and again
//! after resume (Acer's software writes its own choice then), and runs battery calibrations: the firmware charges the
//! battery full, runs it down on the adapter and charges it again, over several hours, and a sleep can end it.
//! Meanwhile Windows is kept awake and the lid and low-battery actions do nothing; everything is put back when it ends,
//! also after a crash (the calibration is recorded in `RuntimeState`).

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use opensense_contract::Guid;
use opensense_contract::control::{
    BatteryTelemetry, CalibrationResult, ControlNotice, NoticeKind, PowerSettings, UsbChargingSettings,
};
use opensense_contract::hardware::{BatteryCapabilities, DeviceCapabilities, UsbChargingState};
use opensense_contract::settings::CalibrationRecord;

use super::dispatcher::DeviceDispatcher;
use super::keyboard::NoticeHandler;
use crate::error::{Error, Result};
use crate::hardware::acer_device::AcerDevice;
use crate::hardware::battery_protocol::BatteryFunction;
use crate::hardware::firmware_events::{FirmwareEvent, FirmwareEventKind};
use crate::hardware::system_info::PowerSource;
use crate::hardware::system_power::{PowerOverride, SystemPower};
use crate::lock;
use crate::task::{CancelToken, Lifetime, Task};
use crate::time::TimeProvider;

const RESUME_DELAY: Duration = Duration::from_secs(6);
const CALIBRATION_POLL: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const DO_NOTHING: u32 = 0;

/// GUID_SYSTEM_BUTTON_SUBGROUP (winnt.h).
const SYSTEM_BUTTON_SUBGROUP: Guid = Guid(0x4f971e89_eebd_4455_a8de_9e59040e7347);
/// GUID_LIDSWITCH_ACTION (winnt.h), missing from the Win32 metadata.
const LID_SWITCH_ACTION: Guid = Guid(0x5ca83367_6e45_459f_a27b_476b1d01c936);
/// GUID_BATTERY_SUBGROUP (winnt.h).
const BATTERY_SUBGROUP: Guid = Guid(0xe73a048d_bf27_4f12_9731_8b2076e8891f);
/// GUID_BATTERY_DISCHARGE_ACTION_0 (winnt.h): the critical-battery action.
const CRITICAL_BATTERY_ACTION: Guid = Guid(0x637ea02f_bbcb_4015_8e2c_a1c7b9c0b546);
/// GUID_BATTERY_DISCHARGE_ACTION_1 (winnt.h): the low-battery action.
const LOW_BATTERY_ACTION: Guid = Guid(0xd8742dcb_3e6a_4b3c_b3fe_374623cdcf06);

const CALIBRATION_OVERRIDES: [PowerOverride; 3] = [
    PowerOverride {
        subgroup: SYSTEM_BUTTON_SUBGROUP,
        setting: LID_SWITCH_ACTION,
        value: DO_NOTHING,
    },
    PowerOverride {
        subgroup: BATTERY_SUBGROUP,
        setting: CRITICAL_BATTERY_ACTION,
        value: DO_NOTHING,
    },
    PowerOverride {
        subgroup: BATTERY_SUBGROUP,
        setting: LOW_BATTERY_ACTION,
        value: DO_NOTHING,
    },
];

/// Stores the running calibration (`None` when none runs).
pub type SaveCalibration = Arc<dyn Fn(Option<CalibrationRecord>) + Send + Sync>;

#[derive(Default)]
struct State {
    current: PowerSettings,
    pending: Option<PowerSettings>,
    pumping: bool,
    pump: Option<Task<()>>,
    calibration: Option<CalibrationRecord>,
    slept: bool,
    disposed: bool,
    /// The running poll's token; cancelling it stops that poll.
    poll: Option<CancelToken>,
}

/// What the firmware was last told (only touched on the dispatcher thread).
#[derive(Default)]
struct Applied {
    charge_limit: Option<bool>,
    usb: Option<UsbChargingSettings>,
}

pub struct PowerService {
    dispatcher: Arc<dyn DeviceDispatcher>,
    battery: BatteryCapabilities,
    usb_charging: bool,
    power: Arc<dyn PowerSource>,
    system: Arc<dyn SystemPower>,
    save_calibration: SaveCalibration,
    time: Arc<dyn TimeProvider>,
    state: Mutex<State>,
    lifetime: Lifetime,
    /// One calibration step at a time.
    calibration_gate: Mutex<()>,
    applied: Mutex<Applied>,
    notice: RwLock<Option<NoticeHandler>>,
}

impl PowerService {
    /// `calibration`: a calibration that was running when the engine last stopped.
    pub fn new(
        dispatcher: Arc<dyn DeviceDispatcher>,
        capabilities: &DeviceCapabilities,
        power: Arc<dyn PowerSource>,
        system: Arc<dyn SystemPower>,
        calibration: Option<CalibrationRecord>,
        save_calibration: SaveCalibration,
        time: Option<Arc<dyn TimeProvider>>,
    ) -> Arc<PowerService> {
        Arc::new(PowerService {
            dispatcher,
            battery: capabilities.battery,
            usb_charging: capabilities.usb_charging,
            power,
            system,
            save_calibration,
            time: time.unwrap_or_else(crate::time::system),
            state: Mutex::new(State {
                calibration,
                ..State::default()
            }),
            lifetime: Lifetime::new(),
            calibration_gate: Mutex::new(()),
            applied: Mutex::new(Applied::default()),
            notice: RwLock::new(None),
        })
    }

    pub fn current(&self) -> PowerSettings {
        lock(&self.state).current
    }

    /// Who hears (on a worker thread) when the firmware rejects a change or a calibration ends.
    pub fn set_notice_handler(&self, handler: Option<NoticeHandler>) {
        *self.notice.write().unwrap_or_else(|p| p.into_inner()) = handler;
    }

    fn notice(&self, notice: ControlNotice) {
        let handler = self.notice.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(handler) = handler {
            handler(notice);
        }
    }

    fn failure_notice(&self, error: &Error) {
        if self.lifetime.stopped() {
            return;
        }
        let kind = if matches!(error, Error::AccessDenied(_)) {
            NoticeKind::FirmwareAccessDenied
        } else {
            NoticeKind::ControlLoopError
        };
        self.notice(ControlNotice::with_detail(kind, error.to_string()));
    }

    pub fn calibration(&self) -> Option<CalibrationRecord> {
        lock(&self.state).calibration.clone()
    }

    /// The battery for telemetry; `None` on machines without one.
    pub fn telemetry(&self) -> Option<BatteryTelemetry> {
        let status = self.power.read();
        let started = self.calibration().map(|c| c.started_utc);
        if status.battery_percent.is_none() && status.charging.is_none() && started.is_none() {
            return None;
        }
        Some(BatteryTelemetry {
            percent: status.battery_percent,
            charging: status.charging,
            calibration_started: started,
        })
    }

    /// Applies `settings` and picks up a calibration that was running when the engine last stopped.
    pub fn start(self: &Arc<Self>, settings: PowerSettings) -> Task<()> {
        let this = self.clone();
        self.lifetime.run("OpenSense power start", move |_| {
            let resumed = if this.calibration().is_some() {
                this.resume_calibration()
            } else {
                Ok(())
            };
            let applied = this.apply(settings).join();
            resumed.and(applied)
        })
    }

    /// Applies the members of `settings` that differ from what the firmware has.
    pub fn apply(self: &Arc<Self>, settings: PowerSettings) -> Task<()> {
        let mut state = lock(&self.state);
        if self.lifetime.stopped() {
            return Task::completed(());
        }
        state.current = settings;
        state.pending = Some(settings);
        if !state.pumping {
            state.pumping = true;
            let this = self.clone();
            state.pump = Some(self.lifetime.run("OpenSense power", move |_| this.run_pump()));
        }
        state.pump.clone().unwrap_or_else(|| Task::completed(()))
    }

    /// The machine is going to sleep. The poll stops until the resume, so that a poll overdue at wake-up can't report
    /// a calibration the sleep ended as finished.
    pub fn on_suspend(&self) {
        let mut state = lock(&self.state);
        if state.disposed || state.calibration.is_none() {
            return;
        }
        state.slept = true;
        Self::stop_poll(&mut state);
    }

    /// The machine woke up: check the calibration, and put back what Acer's software may have changed. Done once that
    /// is sent (the engine doesn't wait).
    pub fn on_resume(self: &Arc<Self>) -> Task<()> {
        let this = self.clone();
        let delay = self.time.delay(RESUME_DELAY);
        self.lifetime.run("OpenSense power resume", move |token| {
            if !delay.wait(&token) {
                return Err(Error::Cancelled);
            }
            this.reapply()
        })
    }

    pub fn stop(&self) -> Task<()> {
        {
            let mut state = lock(&self.state);
            if !state.disposed {
                Self::stop_poll(&mut state);
            }
        }
        self.lifetime.stop()
    }

    /// The adapter or the battery changed: look at the calibration now rather than at the next poll.
    pub fn on_firmware_event(self: &Arc<Self>, event: &FirmwareEvent) {
        if [
            FirmwareEventKind::AC_ADAPTER,
            FirmwareEventKind::BATTERY_CALIBRATION,
            FirmwareEventKind::BATTERY_CHARGING,
        ]
        .contains(&event.kind)
        {
            self.observe_calibration();
        }
    }

    fn observe_calibration(self: &Arc<Self>) {
        let check = self.check_calibration();
        let observed = check.clone();
        let this = self.clone();
        check.on_completed(move || match observed.error() {
            None | Some(Error::Cancelled) | Some(Error::Stopped) => {}
            Some(error) => this.failure_notice(&error),
        });
    }

    pub fn start_calibration(self: &Arc<Self>) -> Task<CalibrationResult> {
        let this = self.clone();
        self.lifetime
            .run_for("OpenSense calibration", move |_| this.start_calibration_core())
    }

    fn start_calibration_core(self: &Arc<Self>) -> Result<CalibrationResult> {
        if !self.battery.calibration {
            return Ok(CalibrationResult::Unsupported);
        }
        let _gate = lock(&self.calibration_gate);
        if lock(&self.state).disposed || self.lifetime.stopped() {
            return Ok(CalibrationResult::Rejected);
        }
        if self.calibration().is_some() {
            return Ok(CalibrationResult::AlreadyRunning);
        }
        if !self.power.read().on_ac {
            return Ok(CalibrationResult::NeedsAc);
        }
        let (result, limit_was_on) = self.dispatcher.invoke(begin_calibration).wait()?;
        if result != CalibrationResult::Started {
            return Ok(result);
        }
        let scheme = self.system.override_settings(&CALIBRATION_OVERRIDES);
        self.system.hold_awake();
        self.set_calibration(CalibrationRecord {
            started_utc: self.time.now(),
            charge_limit_before: limit_was_on,
            power_scheme: scheme,
        });
        Ok(CalibrationResult::Started)
    }

    /// Stops a running calibration at the user's request.
    pub fn stop_calibration(self: &Arc<Self>) -> Task<()> {
        let this = self.clone();
        self.lifetime.run("OpenSense calibration stop", move |_| {
            let _gate = lock(&this.calibration_gate);
            let Some(record) = this.calibration() else {
                return Ok(());
            };
            if lock(&this.state).disposed || this.lifetime.stopped() {
                return Ok(());
            }
            this.dispatcher
                .invoke(|d| d.set_battery_function(BatteryFunction::Calibration, false))
                .wait()?;
            this.finish(record, None)
        })
    }

    /// Looks at a running calibration: ended by the firmware (finished, or interrupted if the machine slept since the
    /// last look), or to be stopped because the adapter is out.
    pub fn check_calibration(self: &Arc<Self>) -> Task<()> {
        let this = self.clone();
        self.lifetime
            .run("OpenSense calibration check", move |_| this.check_calibration_core())
    }

    fn check_calibration_core(&self) -> Result<()> {
        let _gate = lock(&self.calibration_gate);
        let Some(record) = self.calibration() else {
            return Ok(());
        };
        if lock(&self.state).disposed || self.lifetime.stopped() {
            return Ok(());
        }
        let Some(health) = self.dispatcher.invoke(|d| d.get_battery_health()).wait()? else {
            return Ok(()); // asked again at the next poll
        };
        let slept = std::mem::take(&mut lock(&self.state).slept);
        if !health.calibrating {
            let kind = if slept {
                NoticeKind::CalibrationInterrupted
            } else {
                NoticeKind::CalibrationFinished
            };
            self.finish(record, Some(kind))?;
        } else if !self.power.read().on_ac {
            self.dispatcher
                .invoke(|d| d.set_battery_function(BatteryFunction::Calibration, false))
                .wait()?;
            self.finish(record, Some(NoticeKind::CalibrationStoppedUnplugged))?;
        }
        Ok(())
    }

    fn resume_calibration(self: &Arc<Self>) -> Result<()> {
        let _gate = lock(&self.calibration_gate);
        let Some(record) = self.calibration() else {
            return Ok(());
        };
        if lock(&self.state).disposed || self.lifetime.stopped() {
            return Ok(());
        }
        match self.dispatcher.invoke(|d| d.get_battery_health()).wait()? {
            Some(health) if health.calibrating => {
                let scheme = record
                    .power_scheme
                    .clone()
                    .or_else(|| self.system.override_settings(&CALIBRATION_OVERRIDES));
                self.system.hold_awake();
                self.set_calibration(CalibrationRecord {
                    power_scheme: scheme,
                    ..record
                });
            }
            // It ended while OpenSense was not running (a restart, a crash).
            Some(_) => self.finish(record, Some(NoticeKind::CalibrationInterrupted))?,
            None => self.set_calibration(record), // asked again at the next poll
        }
        Ok(())
    }

    fn finish(&self, record: CalibrationRecord, notice: Option<NoticeKind>) -> Result<()> {
        {
            let mut state = lock(&self.state);
            state.calibration = None;
            state.slept = false;
            Self::stop_poll(&mut state);
        }
        self.system.release_awake();
        if let Some(scheme) = &record.power_scheme {
            self.system.restore(scheme);
        }
        (self.save_calibration)(None);

        // The 80 % limit comes back as it was, or as the user set it meanwhile.
        if self.battery.charge_limit && self.current().charge_limit.unwrap_or(record.charge_limit_before) {
            let restored = self
                .dispatcher
                .invoke(|d| d.set_battery_function(BatteryFunction::HealthMode, true))
                .wait()?;
            if restored {
                lock(&self.applied).charge_limit = Some(true);
            } else {
                self.notice(ControlNotice::new(NoticeKind::ChargeLimitRejected));
            }
        }
        if let Some(kind) = notice {
            self.notice(ControlNotice {
                important: true,
                ..ControlNotice::new(kind)
            });
        }
        Ok(())
    }

    fn set_calibration(self: &Arc<Self>, record: CalibrationRecord) {
        {
            let mut state = lock(&self.state);
            state.calibration = Some(record.clone());
            self.start_poll(&mut state);
        }
        (self.save_calibration)(Some(record));
    }

    /// (Re)starts the calibration poll: a look every minute until stopped.
    fn start_poll(self: &Arc<Self>, state: &mut State) {
        Self::stop_poll(state);
        if self.lifetime.stopped() {
            return;
        }
        let token = CancelToken::new();
        state.poll = Some(token.clone());
        let this = Arc::downgrade(self);
        let time = self.time.clone();
        // A plain thread rather than lifetime work: stopping cancels it through `stop_poll`, and it holds the service
        // only while it looks.
        let spawned = std::thread::Builder::new()
            .name("OpenSense calibration poll".to_owned())
            .spawn(move || {
                while time.delay(CALIBRATION_POLL).wait(&token) {
                    let Some(this) = this.upgrade() else { return };
                    if token.is_cancelled() {
                        return;
                    }
                    this.observe_calibration();
                }
            });
        if spawned.is_err() {
            state.poll = None;
        }
    }

    fn stop_poll(state: &mut State) {
        if let Some(token) = state.poll.take() {
            token.cancel();
        }
    }

    fn reapply(self: &Arc<Self>) -> Result<()> {
        let this = self.clone();
        self.dispatcher
            .invoke(move |_| {
                *lock(&this.applied) = Applied::default();
                Ok(())
            })
            .wait()?;
        if let Err(error) = self.check_calibration().join()
            && !matches!(error, Error::Cancelled | Error::Stopped)
        {
            log::warn!("Power resume calibration check failed: {error}");
            self.failure_notice(&error);
        }
        {
            let mut state = lock(&self.state);
            if !state.disposed && state.calibration.is_some() {
                self.start_poll(&mut state);
            }
        }
        let current = self.current();
        self.apply(current).join()
    }

    fn run_pump(self: &Arc<Self>) -> Result<()> {
        loop {
            let next = {
                let mut state = lock(&self.state);
                match state.pending.take() {
                    Some(next) if !self.lifetime.stopped() => next,
                    _ => {
                        state.pumping = false;
                        return Ok(());
                    }
                }
            };
            let this = self.clone();
            let result = self
                .dispatcher
                .invoke(move |d| {
                    if this.lifetime.stopped() {
                        Ok(Vec::new())
                    } else {
                        this.apply_changes(d, next)
                    }
                })
                .wait();
            match result {
                Ok(failures) => failures
                    .into_iter()
                    .for_each(|kind| self.notice(ControlNotice::new(kind))),
                Err(error) => self.failure_notice(&error),
            }
        }
    }

    fn apply_changes(&self, device: &AcerDevice, settings: PowerSettings) -> Result<Vec<NoticeKind>> {
        let mut failures = Vec::new();
        let mut applied = lock(&self.applied);

        // A calibration turns the limit off until it ends.
        if self.battery.charge_limit
            && let Some(limit) = settings.charge_limit
            && Some(limit) != applied.charge_limit
            && self.calibration().is_none()
        {
            let already = device.get_battery_health()?.map(|h| h.health_mode) == Some(limit);
            if already || device.set_battery_function(BatteryFunction::HealthMode, limit)? {
                applied.charge_limit = Some(limit);
            } else {
                failures.push(NoticeKind::ChargeLimitRejected);
            }
        }

        if self.usb_charging
            && let Some(usb) = settings.usb_charging
            && Some(usb) != applied.usb
        {
            let wanted = UsbChargingState {
                on: usb.on,
                floor: Some(usb.floor),
            };
            if device.get_usb_charging()? == Some(wanted) || device.set_usb_charging(usb.on, usb.floor)? {
                applied.usb = Some(usb);
            } else {
                failures.push(NoticeKind::UsbChargingRejected);
            }
        }

        Ok(failures)
    }

    /// Stops watching. A running calibration goes on in the firmware: Windows' settings are put back now and changed
    /// again when the engine starts (the record keeps the calibration, without the settings).
    pub fn dispose(&self) -> Result<()> {
        let stopped = self.stop();
        if !stopped.wait_done(STOP_TIMEOUT) {
            return Err(Error::Timeout(
                "Power settings are still stopping; their resources remain in use.".to_owned(),
            ));
        }
        let _gate = lock(&self.calibration_gate);
        let record = {
            let mut state = lock(&self.state);
            if state.disposed {
                return Ok(());
            }
            state.disposed = true;
            Self::stop_poll(&mut state);
            state.calibration.clone()
        };
        if let Some(record) = record {
            self.system.release_awake();
            if let Some(scheme) = &record.power_scheme {
                self.system.restore(scheme);
            }
            (self.save_calibration)(Some(CalibrationRecord {
                power_scheme: None,
                ..record
            }));
        }
        Ok(())
    }
}

/// Acer's order: the 80 % limit off, then the calibration on. Returns whether the limit was on.
fn begin_calibration(device: &AcerDevice) -> Result<(CalibrationResult, bool)> {
    let Some(health) = device.get_battery_health()? else {
        return Ok((CalibrationResult::Rejected, false));
    };
    if health.calibrating {
        return Ok((CalibrationResult::AlreadyRunning, health.health_mode));
    }
    if health.health_mode && !device.set_battery_function(BatteryFunction::HealthMode, false)? {
        return Ok((CalibrationResult::Rejected, true));
    }
    if device.set_battery_function(BatteryFunction::Calibration, true)? {
        return Ok((CalibrationResult::Started, health.health_mode));
    }
    if health.health_mode {
        device.set_battery_function(BatteryFunction::HealthMode, true)?;
    }
    Ok((CalibrationResult::Rejected, health.health_mode))
}
