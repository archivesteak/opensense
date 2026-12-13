//! Owns the firmware: polls sensors, applies the user's [`ControlProfile`], runs fan curves and enforces safety rules.
//! All WMI traffic happens on its single worker thread.
//!
//! Fan speeds are boosts on top of the firmware's Auto (see `acer_protocol::fan_speed_input`), sent in the firmware's
//! steps of [`fan_speed::STEP`] %. Where they are the fans' own speeds instead
//! ([`DeviceCapabilities::fixed_fan_speeds`]), a fan goes to full speed wherever Anti-throttle would boost it.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use opensense_contract::DateTime;
use opensense_contract::control::{
    ControlNotice, ControlProfile, FanControlMode, FanCurve, FanLock, FanTelemetry, ModeKeyPress, NoticeKind,
    PowerLimit, Telemetry, anti_throttle, fan_speed, mode_policy,
};
use opensense_contract::hardware::{
    DeviceCapabilities, DustDefenderStart, FanBehavior, FanChannel, FanChip, FanId, FanTable, GpuClockLimits,
    OperatingMode, SensorId,
};
use opensense_contract::monitoring::{TemperatureOrigin, ThermalLimits, plausible_temperature};
use opensense_contract::settings::GpuClockRecord;

use super::curve_follower::CurveFollower;
use super::dispatcher::{DeviceDispatcher, DeviceWork};
use super::gpu_clocks::{GpuClockController, GpuClockEvent};
use crate::error::{Error, Result, catch_panic, panic_message};
use crate::hardware::acer_device::AcerDevice;
use crate::hardware::hid::ec_hid::EcHidStatus;
use crate::hardware::operating_mode_channel::OperatingModeChannel;
use crate::hardware::system_info::PowerSource;
use crate::lock;
use crate::monitoring::LoadMonitor;
use crate::monitoring::direct::DirectSensors;
use crate::task::{Completer, Task};
use crate::time::{self, Clock, NEVER};

const REASSERT_INTERVAL: Duration = Duration::from_secs(30);

/// Curves are re-evaluated this often, on the average temperature since the last time.
pub const CURVE_INTERVAL: Duration = Duration::from_secs(3);
const FAILSAFE_AFTER_MISSES: i32 = 3;

/// How often a Dust Defender run is checked on, and how long one is waited for at most.
const DUST_DEFENDER_POLL: Duration = Duration::from_secs(5);
const DUST_DEFENDER_LONGEST: Duration = Duration::from_secs(10 * 60);

/// How often the battery-boost flag (and the embedded controller's adapter state) is read on AC, besides when the
/// adapter comes or goes and on their events.
const BATTERY_BOOST_INTERVAL: Duration = Duration::from_secs(30);

/// How long [`FanControlService::dispose`] waits for the loop to stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

type Handler<T> = Option<Arc<dyn Fn(T) + Send + Sync>>;

/// What the telemetry handler is called with; see [`FanControlHandlers::telemetry`].
pub type TelemetryHandler = Arc<dyn Fn(&Telemetry) + Send + Sync>;

/// Who hears what the control loop has to say. Everything is raised on the control thread.
#[derive(Clone, Default)]
pub struct FanControlHandlers {
    /// After every sample.
    pub telemetry: Option<TelemetryHandler>,
    /// Things the user should know about.
    pub notice: Handler<ControlNotice>,
    /// The GPU's driver reports new clock offset limits (None: it has none).
    pub gpu_clock_limits: Handler<Option<GpuClockLimits>>,
    /// OpenSense's GPU clock offsets went into the driver (true) or were put back to 0 (false, also when the loop
    /// stops), for state.json to remember.
    pub gpu_overclock_applied: Handler<bool>,
    /// The battery-boost flag was seen on for the first time, for state.json to remember.
    pub battery_boost_seen: Handler<()>,
}

/// The rest of what the loop can be given; `Default` is what the engine leaves out.
#[derive(Default)]
pub struct FanControlOptions {
    pub direct: Option<Arc<DirectSensors>>,
    pub clock: Option<Clock>,
    /// What the GPU's driver said about clock offsets last time, for this GPU.
    pub known_gpu_clocks: Option<GpuClockRecord>,
    /// Where the operating mode is set; unless given, [`OperatingModeChannel::for_device`].
    pub modes: Option<OperatingModeChannel>,
    /// The battery-boost flag has been seen on before (state.json), so its 0 counts from the start.
    pub battery_boost_seen: bool,
}

type Job = Box<dyn FnOnce(&FanControlService, &mut Control) + Send>;

struct Queue {
    started: bool,
    stopping: bool,
    /// Set like an auto-reset event: the next wait returns at once.
    woken: bool,
    jobs: VecDeque<Job>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Curve,
    /// Anti-throttle's curve in Custom, where speeds are the fans' own: past its start a fan runs at full speed.
    Limit,
}

/// The loop's own state, which only the thread that ticks touches.
pub struct Control {
    pub device: AcerDevice,
    modes: OperatingModeChannel,
    load: Arc<dyn LoadMonitor>,
    power: Arc<dyn PowerSource>,
    direct: Arc<DirectSensors>,
    followers: BTreeMap<FanId, CurveFollower>,
    limit_followers: BTreeMap<FanId, CurveFollower>,
    target_scratch: Vec<(FanId, (FanBehavior, Option<i32>))>,

    // Last sensor sample.
    last_sample: DateTime,
    cpu_temp: Option<f64>,
    gpu_temp: Option<f64>,
    system_temp: Option<f64>,
    cpu_load: Option<f64>,
    gpu_load: Option<f64>,
    gpu_asleep: bool,
    gpu_on: Option<bool>,
    cpu_origin: TemperatureOrigin,
    gpu_origin: TemperatureOrigin,
    limits: ThermalLimits,
    rpm: BTreeMap<FanId, Option<i32>>,

    // Curve steps: each fan's temperature summed since the last step.
    curve_temps: BTreeMap<FanId, (f64, i32)>,
    last_curve_step: DateTime,
    curve_profile: Option<Arc<ControlProfile>>,
    curve_mode: Option<FanControlMode>,

    // What the firmware was last told.
    applied_behavior: Option<BTreeMap<FanId, FanBehavior>>,
    applied_percent: BTreeMap<FanId, i32>,
    applied_mode: Option<OperatingMode>,
    refused_mode: Option<OperatingMode>,
    applied_cool_boost: Option<bool>,
    refused_cool_boost: Option<bool>,
    applied_fan_table: Option<FanTable>,
    refused_fan_table: Option<FanTable>,
    last_assert: DateTime,
    touched_fans: bool,
    default_mode_checked: bool,

    // Safety state.
    failsafe: bool,
    cpu_misses: i32,

    // Dust Defender: while the firmware runs the fans backwards, OpenSense leaves them alone.
    dust_since: Option<DateTime>,
    dust_next_check: DateTime,
    dust_checked: bool,

    // What the power supply allows. The battery-boost flag counts once it has been seen on: one that never is (the
    // NL16-71G's constant 0) would hold the performance modes back on AC for good.
    battery_boost: Option<bool>,
    battery_boost_seen: bool,
    weak_adapter: Option<bool>,
    next_boost_read: DateTime,
    last_on_ac: Option<bool>,
    limit: PowerLimit,
    last_limit: Option<PowerLimit>,

    gpu_clocks: Option<GpuClockController>,
}

impl Control {
    fn follower(&mut self, which: Which, fan: FanId) -> &mut CurveFollower {
        match which {
            Which::Curve => self.followers.entry(fan).or_default(),
            Which::Limit => self.limit_followers.entry(fan).or_default(),
        }
    }
}

pub struct FanControlService {
    capabilities: DeviceCapabilities,
    controllable: Vec<FanChannel>,
    clock: Clock,
    interval: Mutex<Duration>,
    queue: Mutex<Queue>,
    wake: Condvar,
    profile: Mutex<Arc<ControlProfile>>,
    reapply_at: Mutex<Vec<DateTime>>,
    latest: Mutex<Option<Telemetry>>,
    handlers: RwLock<FanControlHandlers>,
    control: Mutex<Control>,
    completion: Task<()>,
    completer: Mutex<Option<Completer<()>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl FanControlService {
    pub fn new(
        device: AcerDevice,
        capabilities: DeviceCapabilities,
        load: Arc<dyn LoadMonitor>,
        power: Arc<dyn PowerSource>,
        initial_profile: ControlProfile,
        options: FanControlOptions,
    ) -> Arc<FanControlService> {
        let modes = options
            .modes
            .unwrap_or_else(|| OperatingModeChannel::for_device(&device, &capabilities));
        let controllable = capabilities.controllable_fans();
        let direct = options.direct.unwrap_or_else(|| Arc::new(DirectSensors::none()));
        let gpu_clocks = direct
            .gpu_clocks
            .clone()
            .map(|clocks| GpuClockController::new(clocks, options.known_gpu_clocks.as_ref()));
        let control = Control {
            device,
            modes,
            followers: controllable.iter().map(|f| (f.id, CurveFollower::default())).collect(),
            limit_followers: controllable.iter().map(|f| (f.id, CurveFollower::default())).collect(),
            target_scratch: Vec::with_capacity(controllable.len()),
            load,
            power,
            direct,
            last_sample: NEVER,
            cpu_temp: None,
            gpu_temp: None,
            system_temp: None,
            cpu_load: None,
            gpu_load: None,
            gpu_asleep: false,
            gpu_on: None,
            cpu_origin: TemperatureOrigin::Firmware,
            gpu_origin: TemperatureOrigin::Firmware,
            limits: ThermalLimits::DEFAULT,
            rpm: BTreeMap::new(),
            curve_temps: BTreeMap::new(),
            last_curve_step: NEVER,
            curve_profile: None,
            curve_mode: None,
            applied_behavior: None,
            applied_percent: BTreeMap::new(),
            applied_mode: None,
            refused_mode: None,
            applied_cool_boost: None,
            refused_cool_boost: None,
            applied_fan_table: None,
            refused_fan_table: None,
            last_assert: NEVER,
            touched_fans: false,
            default_mode_checked: false,
            failsafe: false,
            cpu_misses: 0,
            dust_since: None,
            dust_next_check: NEVER,
            dust_checked: false,
            battery_boost: None,
            battery_boost_seen: options.battery_boost_seen,
            weak_adapter: None,
            next_boost_read: NEVER,
            last_on_ac: None,
            limit: PowerLimit::None,
            last_limit: None,
            gpu_clocks,
        };
        let (completion, completer) = Task::new();
        Arc::new(FanControlService {
            capabilities,
            controllable,
            clock: options.clock.unwrap_or_else(time::system_clock),
            interval: Mutex::new(Duration::from_secs(1)),
            queue: Mutex::new(Queue {
                started: false,
                stopping: false,
                woken: false,
                jobs: VecDeque::new(),
            }),
            wake: Condvar::new(),
            profile: Mutex::new(Arc::new(initial_profile)),
            reapply_at: Mutex::new(Vec::new()),
            latest: Mutex::new(None),
            handlers: RwLock::new(FanControlHandlers::default()),
            control: Mutex::new(control),
            completion,
            completer: Mutex::new(Some(completer)),
            thread: Mutex::new(None),
        })
    }

    pub fn capabilities(&self) -> &DeviceCapabilities {
        &self.capabilities
    }

    /// How often sensors are read: fixed at a second (curves act every [`CURVE_INTERVAL`]); tests shorten it.
    pub fn set_interval(&self, interval: Duration) {
        *lock(&self.interval) = interval;
    }

    fn interval(&self) -> Duration {
        *lock(&self.interval)
    }

    pub fn latest(&self) -> Option<Telemetry> {
        lock(&self.latest).clone()
    }

    /// Replaces who hears what the loop has to say.
    pub fn set_handlers(&self, handlers: FanControlHandlers) {
        *self.handlers.write().unwrap_or_else(|p| p.into_inner()) = handlers;
    }

    fn handlers(&self) -> FanControlHandlers {
        self.handlers.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn notice(&self, notice: ControlNotice) {
        if let Some(handler) = self.handlers().notice {
            handler(notice);
        }
    }

    fn gpu_clock_event(&self, event: GpuClockEvent) {
        let handlers = self.handlers();
        match event {
            GpuClockEvent::LimitsChanged(limits) => {
                if let Some(handler) = handlers.gpu_clock_limits {
                    handler(limits);
                }
            }
            GpuClockEvent::Refused => self.notice(ControlNotice::new(NoticeKind::GpuClocksRejected)),
            GpuClockEvent::OwnedChanged(applied) => {
                if let Some(handler) = handlers.gpu_overclock_applied {
                    handler(applied);
                }
            }
        }
    }

    /// The loop's result: done once it has stopped and handed the fans back.
    pub fn completion(&self) -> Task<()> {
        self.completion.clone()
    }

    pub fn start(self: &Arc<Self>) -> Result<()> {
        let mut queue = lock(&self.queue);
        if queue.stopping {
            return Err(Error::Stopped);
        }
        if queue.started {
            return Err(Error::other("The control loop has already started."));
        }
        queue.started = true;
        let this = self.clone();
        let thread = std::thread::Builder::new()
            .name("OpenSense control loop".to_owned())
            .spawn(move || this.run())
            .map_err(|e| Error::other(e.to_string()))?;
        *lock(&self.thread) = Some(thread);
        Ok(())
    }

    pub fn profile(&self) -> Arc<ControlProfile> {
        lock(&self.profile).clone()
    }

    pub fn update(&self, profile: ControlProfile) {
        *lock(&self.profile) = Arc::new(profile);
        self.wake();
    }

    /// Queues `job` for the control thread; drops it (failing its task) once the loop is stopping.
    fn enqueue(&self, job: Job) {
        let mut queue = lock(&self.queue);
        if queue.stopping {
            drop(queue);
            drop(job);
            return;
        }
        queue.jobs.push_back(job);
        queue.woken = true;
        self.wake.notify_all();
    }

    fn wake(&self) {
        let mut queue = lock(&self.queue);
        if !queue.stopping {
            queue.woken = true;
            self.wake.notify_all();
        }
    }

    /// Runs `action` on the control thread with the loop's own state.
    fn invoke_control<T: Send + 'static>(
        &self,
        action: impl FnOnce(&FanControlService, &mut Control) -> Result<T> + Send + 'static,
    ) -> Task<T> {
        let (task, completer) = Task::new();
        // A job that panics fails its own task, not the loop's tick.
        self.enqueue(Box::new(move |service, control| {
            completer.complete(catch_panic(|| action(service, control)))
        }));
        task
    }

    /// Re-sends the full state to the firmware after each delay (e.g. after resume, when Acer's agent may overwrite
    /// it).
    pub fn reapply_after(&self, delays: &[Duration]) {
        let now = (self.clock)();
        lock(&self.reapply_at).extend(delays.iter().map(|d| time::add(now, *d)));
        self.wake();
    }

    /// The machine woke up: Acer's agent may restore its own settings, so send ours again after it.
    pub fn on_resume(&self) {
        self.enqueue(Box::new(|_, c| c.next_boost_read = NEVER)); // the battery may have run down meanwhile
        self.reapply_after(&[Duration::from_secs(4), Duration::from_secs(12)]);
    }

    /// AC power was connected or removed (or, as its event says, another adapter plugged in): re-evaluate the
    /// operating mode right away.
    pub fn on_power_source_changed(&self) {
        self.enqueue(Box::new(|_, c| c.next_boost_read = NEVER));
    }

    /// The firmware's battery-boost flag changed (its event 9): read it again. The event's own byte doesn't count: the
    /// AN515-57 V1.17 always sends 0 there, and where the embedded controller's HID interface keeps the flag, Acer's
    /// software reads it from there.
    pub fn on_battery_boost_event(&self) {
        if !self.capabilities.battery_boost_flag {
            return;
        }
        self.enqueue(Box::new(|_, c| c.next_boost_read = NEVER));
    }

    /// Works out where the Mode key goes from the mode in force (on the control thread, which knows the power supply);
    /// the engine stores the choice in the profile.
    pub fn press_mode_key(&self, profile: ControlProfile) -> Task<ModeKeyPress> {
        self.invoke_control(move |service, c| {
            let current = match c.applied_mode {
                Some(mode) => Some(mode),
                None => c.modes.read(&c.device)?,
            };
            let caps = &service.capabilities;
            let next = mode_policy::next_for_key(&profile, current, &caps.operating_modes, c.limit, caps.mode_rules());
            Ok(ModeKeyPress {
                current,
                next,
                limit: c.limit,
            })
        })
    }

    /// Asks the firmware to run the fans backwards for a moment to blow the dust out (Dust Defender).
    pub fn start_dust_defender(&self) -> Task<DustDefenderStart> {
        self.invoke_control(|service, c| {
            if !service.capabilities.dust_defender {
                return Ok(DustDefenderStart::Failed);
            }
            if c.dust_since.is_some() {
                return Ok(DustDefenderStart::Running);
            }
            let result = c.device.start_dust_defender()?;
            if result == DustDefenderStart::Started {
                dust_defender_started(c, (service.clock)());
            }
            Ok(result)
        })
    }

    /// The firmware reported a Dust Defender run starting or ending (it also starts some by itself).
    pub fn on_dust_defender_event(&self, running: bool) {
        if !self.capabilities.dust_defender {
            return;
        }
        self.enqueue(Box::new(move |service, c| {
            if running {
                dust_defender_started(c, (service.clock)());
            } else {
                service.dust_defender_ended(c);
            }
        }));
    }

    fn run(self: Arc<Self>) {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            while !self.stopping() {
                let result = catch_unwind(AssertUnwindSafe(|| self.tick()));
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(Error::AccessDenied(_))) => {
                        self.notice(ControlNotice::new(NoticeKind::FirmwareAccessDenied))
                    }
                    Ok(Err(error)) => self.notice(ControlNotice::with_detail(
                        NoticeKind::ControlLoopError,
                        error.to_string(),
                    )),
                    Err(panic) => self.notice(ControlNotice::with_detail(
                        NoticeKind::ControlLoopError,
                        panic_message(&*panic),
                    )),
                }
                self.wait(self.interval());
            }
        }));
        // A subscriber or unexpected worker failure must not escape the thread unreported.
        let failure = outcome.err().map(|panic| Error::other(panic_message(&*panic)));
        let _ = catch_unwind(AssertUnwindSafe(|| self.restore_on_exit()));
        self.finish_stopping(failure);
    }

    fn stopping(&self) -> bool {
        lock(&self.queue).stopping
    }

    fn wait(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        let mut queue = lock(&self.queue);
        while !queue.woken && !queue.stopping {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            queue = self
                .wake
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        queue.woken = false;
    }

    /// One control step. Public so tests can drive the loop deterministically.
    pub fn tick(&self) -> Result<()> {
        let mut control = lock(&self.control);
        self.tick_with(&mut control)
    }

    fn tick_with(&self, c: &mut Control) -> Result<()> {
        loop {
            let job = {
                let mut queue = lock(&self.queue);
                if queue.stopping {
                    let rejected = std::mem::take(&mut queue.jobs);
                    drop(queue);
                    drop(rejected);
                    return Ok(());
                }
                queue.jobs.pop_front()
            };
            match job {
                Some(job) => job(self, c),
                None => break,
            }
        }

        let now = (self.clock)();
        let reapply = {
            let mut at = lock(&self.reapply_at);
            let before = at.len();
            at.retain(|t| *t > now);
            at.len() < before
        };

        let profile = self.profile();

        // Profile changes wake the loop early; don't hammer the sensors when that happens.
        let sampled = time::elapsed_at_least(c.last_sample, now, self.interval().mul_f64(0.8));
        if sampled {
            self.sample(c)?;
            c.last_sample = now;
        }
        let on_ac = c.power.read().on_ac;
        c.limit = self.read_power_limit(c, now, on_ac)?;

        self.apply_operating_mode(c, &profile, reapply)?;
        self.apply_cool_boost(c, &profile, reapply)?;
        self.apply_fan_table(c, &profile, reapply)?;
        // After the mode: the offsets follow the mode in force (Balanced's, on battery).
        let caps = &self.capabilities;
        let wanted = profile.gpu_clocks.offsets_for(
            caps.has_operating_modes(),
            c.applied_mode,
            caps.ec_hid.as_ref().map(|h| &h.gpu_offsets),
        );
        let gpu_on = c.gpu_on;
        let gpu_clocks = c
            .gpu_clocks
            .as_mut()
            .and_then(|clocks| clocks.step(wanted, gpu_on, reapply, &mut |event| self.gpu_clock_event(event)));
        self.track_dust_defender(c, now)?;
        let (effective, fan_lock, _boosting) = self.apply_fans(c, &profile, now, reapply, sampled)?;

        let telemetry = Telemetry {
            timestamp: now,
            cpu_temperature: c.cpu_temp,
            cpu_temperature_origin: c.cpu_origin,
            gpu_temperature: c.gpu_temp,
            gpu_temperature_origin: c.gpu_origin,
            gpu_asleep: c.gpu_asleep,
            limits: c.limits,
            system_temperature: c.system_temp,
            cpu_load: c.cpu_load,
            gpu_load: c.gpu_load,
            // Fans OpenSense can't drive are always on the firmware's own control.
            fans: caps
                .fans
                .iter()
                .map(|f| FanTelemetry {
                    id: f.id,
                    rpm: c.rpm.get(&f.id).copied().flatten(),
                    behavior: c
                        .applied_behavior
                        .as_ref()
                        .and_then(|b| b.get(&f.id).copied())
                        .unwrap_or(FanBehavior::Auto),
                    boost_percent: c.applied_percent.get(&f.id).copied(),
                })
                .collect(),
            requested_mode: profile.mode,
            effective_mode: effective,
            fan_lock,
            operating_mode: c.applied_mode,
            cool_boost: c.applied_cool_boost,
            on_ac_power: on_ac,
            power_limit: c.limit,
            failsafe: c.failsafe,
            battery: None,
            gpu_clocks,
            dust_defender_running: caps.dust_defender.then_some(c.dust_since.is_some()),
        };
        *lock(&self.latest) = Some(telemetry.clone());
        if let Some(handler) = self.handlers().telemetry {
            handler(&telemetry);
        }
        Ok(())
    }

    fn sample(&self, c: &mut Control) -> Result<()> {
        let caps = &self.capabilities;
        // Prefer the chips' own sensors; the embedded controller's copy lags and is rounded.
        let cpu = c.direct.read_cpu();
        c.cpu_origin = if cpu.is_none() {
            TemperatureOrigin::Firmware
        } else {
            TemperatureOrigin::Processor
        };
        c.cpu_temp = match cpu {
            Some(cpu) => Some(cpu),
            None if caps.has(SensorId::CpuTemperature) => {
                plausible_temperature(c.device.read_sensor(SensorId::CpuTemperature)?.map(f64::from))
            }
            None => None,
        };

        let firmware_gpu = caps.has(SensorId::GpuTemperature);
        if firmware_gpu || c.direct.gpu.is_some() {
            let raw_gpu = if firmware_gpu {
                c.device.read_sensor(SensorId::GpuTemperature)?
            } else {
                None
            };
            let g = plausible_temperature(raw_gpu.map(f64::from));
            // Is the discrete GPU on? Windows knows where it powers the GPU down itself. The firmware reads 0 while the
            // GPU is off, but after a resume from sleep it can go on reading 0 with the GPU back on (AN515-57).
            let on = c.direct.read_gpu_power().or(if g.is_some() {
                Some(true)
            } else if raw_gpu == Some(0) {
                Some(false)
            } else {
                None
            });
            c.gpu_on = on;
            // Asking the driver while the GPU is off could wake it.
            let gpu = if on == Some(true) { c.direct.read_gpu() } else { None };
            c.gpu_origin = if gpu.is_none() {
                TemperatureOrigin::Firmware
            } else {
                TemperatureOrigin::GpuDriver
            };
            c.gpu_temp = gpu.or(g.filter(|g| *g > 0.0));
            c.gpu_asleep = on == Some(false) && c.gpu_temp.is_none();
        }
        // After the readings, which is when the sensors learn their chips' limits.
        c.limits = c.direct.limits();

        c.system_temp = if caps.has(SensorId::SystemTemperature) {
            plausible_temperature(c.device.read_sensor(SensorId::SystemTemperature)?.map(f64::from))
        } else {
            None
        };

        // Only the RPM is real: the firmware's speed read-back echoes the last boost written.
        for fan in &caps.fans {
            let rpm = c.device.read_sensor(fan.rpm_sensor)?;
            c.rpm.insert(fan.id, rpm);
        }

        for fan in &self.controllable {
            if let Some(t) = self.curve_temperature(c, fan.chip) {
                let entry = c.curve_temps.entry(fan.id).or_insert((0.0, 0));
                *entry = (entry.0 + t, entry.1 + 1);
            }
        }

        (c.cpu_load, c.gpu_load) = c.load.sample();
        Ok(())
    }

    /// What the power supply allows. The battery-boost flag, and the adapter where the embedded controller reports it,
    /// are read on AC: at start, when the adapter changes, every 30 s, and from the flag's event. The flag's 0 holds
    /// the modes back only once the flag has been seen on, here or before (it may be a constant).
    fn read_power_limit(&self, c: &mut Control, now: DateTime, on_ac: bool) -> Result<PowerLimit> {
        let caps = &self.capabilities;
        let live_hid_power = c.device.firmware_profile.ec_hid_power_status_live;
        let boost_hid = if live_hid_power && caps.ec_hid.as_ref().is_some_and(|h| h.battery_boost) {
            c.device.ec_hid.clone()
        } else {
            None
        };
        // Only the embedded controller's rules hold modes back for the adapter.
        let adapter_hid = if caps.ec_hid.as_ref().is_some_and(|h| h.adapter)
            && caps.mode_rules() == opensense_contract::control::ModeRules::EmbeddedController
        {
            c.device.ec_hid.clone()
        } else {
            None
        };
        if on_ac
            && caps.has_operating_modes()
            && (caps.battery_boost_flag || adapter_hid.is_some())
            && (Some(on_ac) != c.last_on_ac || now >= c.next_boost_read)
        {
            if let Some(hid) = &boost_hid {
                if let Some(boost) = hid.read_status(EcHidStatus::BatteryBoost) {
                    c.battery_boost = Some(boost == 1);
                }
            } else if caps.battery_boost_flag {
                if let Some(boost) = c.device.get_battery_boost()? {
                    c.battery_boost = Some(boost);
                } else if let Some(hid) = &c.device.ec_hid
                    && caps.ec_hid.as_ref().is_some_and(|h| h.battery_boost)
                    && let Some(boost) = hid.read_status(EcHidStatus::BatteryBoost)
                {
                    c.battery_boost = Some(boost == 1);
                }
            }
            if c.battery_boost == Some(true) && !c.battery_boost_seen {
                c.battery_boost_seen = true;
                if let Some(handler) = self.handlers().battery_boost_seen {
                    handler(());
                }
            }
            if let Some(hid) = &adapter_hid {
                let mode_limit = if live_hid_power {
                    hid.read_status(EcHidStatus::ModeLimit)
                } else {
                    None
                };
                c.weak_adapter = Some(mode_policy::weak_adapter(
                    hid.read_status(EcHidStatus::Adapter),
                    mode_limit,
                    hid.read_status(EcHidStatus::UsbCAdapter),
                ));
            }
            c.next_boost_read = time::add(now, BATTERY_BOOST_INTERVAL);
        }
        c.last_on_ac = Some(on_ac);
        Ok(mode_policy::limit(
            on_ac,
            if caps.battery_boost_flag && c.battery_boost_seen {
                c.battery_boost
            } else {
                None
            },
            if adapter_hid.is_some() { c.weak_adapter } else { None },
        ))
    }

    /// The mode for the power supply ([`mode_policy::target`]); says so when a change of supply changed it.
    fn apply_operating_mode(&self, c: &mut Control, profile: &ControlProfile, reapply: bool) -> Result<()> {
        let caps = &self.capabilities;
        let supply_changed = c.last_limit.is_some_and(|last| last != c.limit);
        c.last_limit = Some(c.limit);
        if !caps.has_operating_modes() {
            return self.restore_default_mode(c);
        }
        if reapply {
            c.refused_mode = None;
        }
        let Some(target) = mode_policy::target(profile, &caps.operating_modes, c.limit, caps.mode_rules()) else {
            c.refused_mode = None;
            return Ok(());
        };
        if c.refused_mode != Some(target) {
            c.refused_mode = None;
        }
        if !reapply && (Some(target) == c.applied_mode || Some(target) == c.refused_mode) {
            return Ok(());
        }

        let before = c.applied_mode;
        if c.modes.write(&c.device, target)? {
            c.applied_mode = Some(target);
            c.refused_mode = None;
            if supply_changed && before.is_some() && before != Some(target) {
                self.notice(ControlNotice {
                    operating_mode: Some(target),
                    power_limit: Some(c.limit),
                    ..ControlNotice::new(NoticeKind::OperatingModeChangedByPower)
                });
            }
        } else {
            c.refused_mode = Some(target);
            self.notice(ControlNotice {
                operating_mode: Some(target),
                ..ControlNotice::new(NoticeKind::OperatingModeRejected)
            });
        }
        Ok(())
    }

    /// Operating modes are off on firmware that lists them: leave it in its default mode (NitroSense's "Default", our
    /// Balanced), not whichever mode was chosen while they were on.
    fn restore_default_mode(&self, c: &mut Control) -> Result<()> {
        if c.default_mode_checked || self.capabilities.firmware_operating_modes.is_empty() {
            return Ok(());
        }
        c.default_mode_checked = true;
        if let Some(current) = c.modes.read(&c.device)?
            && current != OperatingMode::Balanced
        {
            c.modes.write(&c.device, OperatingMode::Balanced)?;
        }
        Ok(())
    }

    fn apply_cool_boost(&self, c: &mut Control, profile: &ControlProfile, reapply: bool) -> Result<()> {
        if reapply {
            c.refused_cool_boost = None;
        }
        let Some(wanted) = profile.cool_boost.filter(|_| self.capabilities.cool_boost) else {
            c.refused_cool_boost = None;
            return Ok(());
        };
        if c.refused_cool_boost != Some(wanted) {
            c.refused_cool_boost = None;
        }
        if !reapply && (Some(wanted) == c.applied_cool_boost || Some(wanted) == c.refused_cool_boost) {
            return Ok(());
        }
        if c.device.set_cool_boost(wanted)? {
            c.applied_cool_boost = Some(wanted);
            c.refused_cool_boost = None;
        } else {
            c.refused_cool_boost = Some(wanted);
            self.notice(ControlNotice::new(NoticeKind::CoolBoostRejected));
        }
        Ok(())
    }

    fn apply_fan_table(&self, c: &mut Control, profile: &ControlProfile, reapply: bool) -> Result<()> {
        if reapply {
            c.refused_fan_table = None;
        }
        let Some(wanted) = profile.fan_table.filter(|_| self.capabilities.fan_table) else {
            c.refused_fan_table = None;
            return Ok(());
        };
        if c.refused_fan_table != Some(wanted) {
            c.refused_fan_table = None;
        }
        if !reapply && (Some(wanted) == c.applied_fan_table || Some(wanted) == c.refused_fan_table) {
            return Ok(());
        }
        if c.device.set_fan_table(wanted)? {
            c.applied_fan_table = Some(wanted);
            c.refused_fan_table = None;
        } else {
            c.refused_fan_table = Some(wanted);
            self.notice(ControlNotice::new(NoticeKind::FanTableRejected));
        }
        Ok(())
    }

    /// The mode in force, why fan control is locked, and whether OpenSense is boosting the fans.
    fn apply_fans(
        &self,
        c: &mut Control,
        profile: &Arc<ControlProfile>,
        now: DateTime,
        reapply: bool,
        sampled: bool,
    ) -> Result<(FanControlMode, Option<FanLock>, bool)> {
        // The firmware is running the fans backwards to clear dust: leave them alone until it is done.
        if c.dust_since.is_some() {
            return Ok((FanControlMode::Auto, Some(FanLock::DustDefender), false));
        }

        let mut effective = profile.mode;
        let mut boosting = profile.boosts(effective);
        let mut fan_lock = None;

        // Quiet (NitroSense) and Eco (PredatorSense) keep the fans on Auto.
        if matches!(c.applied_mode, Some(OperatingMode::Quiet | OperatingMode::Eco))
            && (effective != FanControlMode::Auto || boosting)
        {
            effective = FanControlMode::Auto;
            boosting = false;
            fan_lock = Some(if c.applied_mode == Some(OperatingMode::Quiet) {
                FanLock::QuietMode
            } else {
                FanLock::EcoMode
            });
        }

        // Failsafe: boosting without a CPU temperature is flying blind.
        if boosting && c.cpu_temp.is_none() {
            if sampled {
                c.cpu_misses += 1;
                if c.cpu_misses >= FAILSAFE_AFTER_MISSES && !c.failsafe {
                    c.failsafe = true;
                    self.notice(ControlNotice {
                        important: true,
                        ..ControlNotice::new(NoticeKind::FansHandedBack)
                    });
                }
            }
        } else {
            c.cpu_misses = 0;
            c.failsafe = false;
        }
        if c.failsafe {
            effective = FanControlMode::Auto;
            boosting = false;
        }

        // Curves step every CURVE_INTERVAL, and at once when the profile or the mode changes.
        if Some(effective) != c.curve_mode {
            c.followers
                .values_mut()
                .chain(c.limit_followers.values_mut())
                .for_each(CurveFollower::reset);
        }
        let curve_step = time::elapsed_at_least(c.last_curve_step, now, CURVE_INTERVAL.mul_f64(0.9))
            || Some(effective) != c.curve_mode
            || !c.curve_profile.as_ref().is_some_and(|p| Arc::ptr_eq(p, profile));

        let mut targets = std::mem::take(&mut c.target_scratch);
        targets.clear();
        for fan in &self.controllable {
            targets.push((fan.id, self.target(c, fan, effective, boosting, profile, curve_step)));
        }
        if curve_step {
            c.curve_temps.clear();
            c.last_curve_step = now;
            c.curve_profile = Some(profile.clone());
            c.curve_mode = Some(effective);
        }
        let assert = reapply
            || (time::elapsed_at_least(c.last_assert, now, REASSERT_INTERVAL)
                && targets.iter().any(|(_, t)| t.0 == FanBehavior::Custom));
        let behavior_due = match &c.applied_behavior {
            None => true,
            Some(applied) => assert || targets.iter().any(|(id, t)| applied.get(id) != Some(&t.0)),
        };

        // Where speeds are the fans' own, Custom runs a fan at the last speed set (none after a start: stopped), and
        // setting one acts at once: the speeds go first.
        let fixed_speeds = self.capabilities.fixed_fan_speeds;
        if fixed_speeds {
            apply_fan_speeds(c, &self.controllable, &targets, behavior_due)?;
        }

        if behavior_due && !self.controllable.is_empty() {
            let settings: Vec<(FanChannel, FanBehavior)> = self
                .controllable
                .iter()
                .zip(targets.iter())
                .map(|(f, (_, t))| (f.clone(), t.0))
                .collect();
            if c.device.set_fan_behavior(&settings)? {
                c.applied_behavior = Some(targets.iter().map(|(id, t)| (*id, t.0)).collect());
                if !fixed_speeds {
                    c.applied_percent.clear();
                }
                c.touched_fans = true;
            }
        }

        if !fixed_speeds {
            apply_fan_speeds(c, &self.controllable, &targets, assert)?;
        }

        if assert {
            c.last_assert = now;
        }
        c.target_scratch = targets;
        Ok((effective, fan_lock, boosting))
    }

    fn target(
        &self,
        c: &mut Control,
        fan: &FanChannel,
        mode: FanControlMode,
        boosting: bool,
        profile: &ControlProfile,
        curve_step: bool,
    ) -> (FanBehavior, Option<i32>) {
        if mode == FanControlMode::Max {
            return (FanBehavior::Max, None);
        }
        if !boosting {
            return (FanBehavior::Auto, None);
        }

        let caps = &self.capabilities;
        let manual = profile.manual_for(fan.id);
        let mut percent = if mode == FanControlMode::Auto {
            self.follow_curve(c, fan, curve_step, Which::Curve, |limits| {
                anti_throttle::for_chip(fan.chip, limits)
            })
        } else if manual.use_curve {
            self.follow_curve(c, fan, curve_step, Which::Curve, |_| profile.curve_for(fan.id).curve)
        } else {
            c.follower(Which::Curve, fan.id).reset();
            manual.percent
        };

        // The firmware only boosts in tens: send the nearest one it does, not one it would round down.
        percent = fan_speed::nearest(percent);

        // Where speeds are the fans' own, a part of full speed could be slower than Auto: Anti-throttle goes to full
        // speed instead, and so does Custom once the chip is as hot as Anti-throttle would boost at.
        if caps.fixed_fan_speeds {
            let limit_boost = if mode == FanControlMode::Auto {
                percent
            } else {
                fan_speed::nearest(self.follow_curve(c, fan, curve_step, Which::Limit, |limits| {
                    anti_throttle::for_chip(fan.chip, limits)
                }))
            };
            if limit_boost > 0 {
                return (FanBehavior::Max, None);
            }
        }

        // A lower duty could leave a fan stopped, and nothing in such firmware speeds it up again.
        if caps.fixed_fan_speeds && percent > 0 {
            percent = percent.max(caps.minimum_fixed_fan_speed);
        }

        // A boost of 0 % is exactly Auto: leave the fan on the firmware's own behaviour then.
        if percent > 0 {
            (FanBehavior::Custom, Some(percent))
        } else {
            (FanBehavior::Auto, None)
        }
    }

    fn follow_curve(
        &self,
        c: &mut Control,
        fan: &FanChannel,
        curve_step: bool,
        which: Which,
        curve: impl FnOnce(ThermalLimits) -> FanCurve,
    ) -> i32 {
        if !curve_step && let Some(held) = c.follower(which, fan.id).current() {
            return held;
        }
        let temperature = match c.curve_temps.get(&fan.id) {
            Some((sum, count)) if *count > 0 => Some(sum / *count as f64),
            _ => self.curve_temperature(c, fan.chip),
        };
        let limits = c.limits;
        let gpu_asleep = c.gpu_asleep;
        let follower = c.follower(which, fan.id);
        if let Some(t) = temperature {
            let curve = curve(limits);
            return follower.update(t, &curve);
        }
        if fan.chip == FanChip::Gpu && gpu_asleep {
            // A sleeping GPU is cold: nothing to add.
            follower.reset();
            return 0;
        }
        follower.current().unwrap_or(100)
    }

    /// What a fan's curve follows: its own chip, so GPU fans the GPU (None while it sleeps) and the CPU fan the CPU.
    /// GPU fans fall back to the CPU on laptops whose firmware reports no GPU temperature, whenever there is no reading
    /// from the GPU's driver either.
    fn curve_temperature(&self, c: &Control, chip: FanChip) -> Option<f64> {
        match chip {
            FanChip::Gpu if self.capabilities.has(SensorId::GpuTemperature) => c.gpu_temp,
            FanChip::Gpu if c.gpu_asleep => None,
            FanChip::Gpu => c.gpu_temp.or(c.cpu_temp),
            _ => c.cpu_temp,
        }
    }

    /// Follows a Dust Defender run: checks at start whether one is going, then every few seconds while one is.
    fn track_dust_defender(&self, c: &mut Control, now: DateTime) -> Result<()> {
        if !self.capabilities.dust_defender {
            return Ok(());
        }
        if !c.dust_checked {
            // One may be going already: started before the engine, by Acer's software, or by the firmware itself.
            c.dust_checked = true;
            if c.device.get_dust_defender_running()? == Some(true) {
                dust_defender_started(c, now);
            }
            return Ok(());
        }
        let Some(since) = c.dust_since else { return Ok(()) };
        if now < c.dust_next_check {
            return Ok(());
        }
        c.dust_next_check = time::add(now, DUST_DEFENDER_POLL);
        if time::elapsed_at_least(since, now, DUST_DEFENDER_LONGEST)
            || c.device.get_dust_defender_running()? == Some(false)
        {
            self.dust_defender_ended(c);
        }
        Ok(())
    }

    /// The fans are the firmware's again: send them OpenSense's settings.
    fn dust_defender_ended(&self, c: &mut Control) {
        if c.dust_since.take().is_none() {
            return;
        }
        self.reapply_after(&[Duration::ZERO]);
    }

    fn restore_on_exit(&self) {
        let mut c = lock(&self.control);
        if let Some(clocks) = c.gpu_clocks.as_mut() {
            // Exiting anyway; the driver clears them when it restarts.
            clocks.restore(&mut |event| self.gpu_clock_event(event));
        }

        let profile = self.profile();
        let all_auto = c
            .applied_behavior
            .as_ref()
            .is_none_or(|b| b.values().all(|b| *b == FanBehavior::Auto));
        if !profile.safety.restore_auto_on_exit || !c.touched_fans || (all_auto && c.applied_percent.is_empty()) {
            return;
        }
        let settings: Vec<(FanChannel, FanBehavior)> = self
            .controllable
            .iter()
            .map(|f| (f.clone(), FanBehavior::Auto))
            .collect();
        // Exiting anyway; the firmware keeps its last state.
        let _ = c.device.set_fan_behavior(&settings);
    }

    /// Rejects queued work; hardware stays owned until the worker actually exits.
    pub fn stop(&self) -> Task<()> {
        let mut queue = lock(&self.queue);
        if queue.stopping {
            return self.completion.clone();
        }
        queue.stopping = true;
        let rejected = std::mem::take(&mut queue.jobs);
        queue.woken = true;
        self.wake.notify_all();
        let started = queue.started;
        drop(queue);
        drop(rejected);
        if !started {
            self.finish_stopping(None);
        }
        self.completion.clone()
    }

    fn finish_stopping(&self, failure: Option<Error>) {
        let rejected = {
            let mut queue = lock(&self.queue);
            queue.stopping = true;
            std::mem::take(&mut queue.jobs)
        };
        drop(rejected);
        if let Some(completer) = lock(&self.completer).take() {
            completer.complete(failure.map_or(Ok(()), Err));
        }
    }

    /// Stops the loop and waits for it (hands the fans back to the firmware if configured, resets the GPU's clocks).
    pub fn dispose(&self) -> Result<()> {
        let completion = self.stop();
        if !completion.wait_done(STOP_TIMEOUT) {
            return Err(Error::Timeout(
                "The firmware control loop is still stopping; its resources remain in use.".to_owned(),
            ));
        }
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
        completion.join()
    }
}

/// Sends each fan on Custom its speed, when it changed or `force`.
fn apply_fan_speeds(
    c: &mut Control,
    controllable: &[FanChannel],
    targets: &[(FanId, (FanBehavior, Option<i32>))],
    force: bool,
) -> Result<()> {
    for (fan, (_, (behavior, percent))) in controllable.iter().zip(targets.iter()) {
        let Some(percent) = percent.filter(|_| *behavior == FanBehavior::Custom) else {
            c.applied_percent.remove(&fan.id);
            continue;
        };
        if !force && c.applied_percent.get(&fan.id) == Some(&percent) {
            continue;
        }
        if c.device.set_fan_speed(fan, percent)? {
            c.applied_percent.insert(fan.id, percent);
            c.touched_fans = true;
        }
    }
    Ok(())
}

fn dust_defender_started(c: &mut Control, now: DateTime) {
    c.dust_since.get_or_insert(now);
    c.dust_next_check = time::add(now, DUST_DEFENDER_POLL);
}

impl DeviceDispatcher for FanControlService {
    fn post(&self, work: DeviceWork) {
        self.enqueue(Box::new(move |_, c| work(&c.device)));
    }
}
