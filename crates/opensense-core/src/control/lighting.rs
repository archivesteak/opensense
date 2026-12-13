//! Applies [`LightingConfig`] to every light: only the lights whose settings changed, latest request wins, and
//! everything again after resume (Acer's agent restores its own lighting when the machine wakes, and USB lights lose
//! theirs in sleep).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use opensense_contract::control::{ControlNotice, NoticeKind};
use opensense_contract::lighting::{LightingConfig, LightingDeviceInfo, LightingSettings};

use super::keyboard::NoticeHandler;
use crate::error::{Error, Result};
use crate::lighting::LightingBackend;
use crate::lock;
use crate::task::{Lifetime, Task};
use crate::time::TimeProvider;

const RESUME_DELAY: Duration = Duration::from_secs(6);

/// Acer's lighting service sends one light no more often than this.
const MIN_INTERVAL: Duration = Duration::from_millis(150);

const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Pump {
    current: LightingConfig,
    pending: Option<LightingConfig>,
    forget: bool,
    pumping: bool,
    task: Option<Task<()>>,
}

/// What each light was last told, and when (only touched by the pump, which runs one at a time).
#[derive(Default)]
struct Sent {
    applied: BTreeMap<String, LightingSettings>,
    at: BTreeMap<String, Instant>,
}

pub struct LightingService {
    backends: Vec<Arc<dyn LightingBackend>>,
    devices: Vec<LightingDeviceInfo>,
    time: Arc<dyn TimeProvider>,
    lifetime: Lifetime,
    pump: Mutex<Pump>,
    sent: Mutex<Sent>,
    notice: RwLock<Option<NoticeHandler>>,
}

impl LightingService {
    pub fn new(backends: Vec<Arc<dyn LightingBackend>>, time: Option<Arc<dyn TimeProvider>>) -> Arc<LightingService> {
        Arc::new(LightingService {
            devices: backends.iter().map(|b| b.device().clone()).collect(),
            backends,
            time: time.unwrap_or_else(crate::time::system),
            lifetime: Lifetime::new(),
            pump: Mutex::new(Pump::default()),
            sent: Mutex::new(Sent::default()),
            notice: RwLock::new(None),
        })
    }

    pub fn devices(&self) -> &[LightingDeviceInfo] {
        &self.devices
    }

    pub fn current(&self) -> LightingConfig {
        lock(&self.pump).current.clone()
    }

    /// Who hears (on a worker thread) when a light rejects a change.
    pub fn set_notice_handler(&self, handler: Option<NoticeHandler>) {
        *self.notice.write().unwrap_or_else(|p| p.into_inner()) = handler;
    }

    fn notice(&self, notice: ControlNotice) {
        let handler = self.notice.read().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(handler) = handler {
            handler(notice);
        }
    }

    /// Applies the lights in `config` whose settings differ from what they were last sent.
    pub fn apply(self: &Arc<Self>, config: LightingConfig) -> Task<()> {
        let mut pump = lock(&self.pump);
        if self.lifetime.stopped() {
            return Task::completed(());
        }
        pump.current = config.clone();
        pump.pending = Some(config);
        if !pump.pumping {
            pump.pumping = true;
            let this = self.clone();
            pump.task = Some(self.lifetime.run("OpenSense lighting", move |_| this.run_pump()));
        }
        pump.task.clone().unwrap_or_else(|| Task::completed(()))
    }

    /// Forgets what was applied and sends every configured light again.
    pub fn reapply(self: &Arc<Self>) -> Task<()> {
        let current = {
            let mut pump = lock(&self.pump);
            pump.forget = true;
            pump.current.clone()
        };
        self.apply(current)
    }

    /// What each light shows now, where it can be read.
    pub fn read(self: &Arc<Self>) -> Task<BTreeMap<String, LightingSettings>> {
        let this = self.clone();
        self.lifetime.run_for("OpenSense lighting read", move |token| {
            let mut states = BTreeMap::new();
            for backend in &this.backends {
                if token.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if let Some(state) = backend.read().wait()? {
                    states.insert(backend.device().id.clone(), state);
                }
            }
            Ok(states)
        })
    }

    /// The machine woke up: send ours again after Acer's agent has restored its own. Done once they are sent (the
    /// engine doesn't wait).
    pub fn on_resume(self: &Arc<Self>) -> Task<()> {
        let this = self.clone();
        let delay = self.time.delay(RESUME_DELAY);
        self.lifetime.run("OpenSense lighting resume", move |token| {
            if !delay.wait(&token) {
                return Err(Error::Cancelled);
            }
            this.reapply().join()
        })
    }

    pub fn stop(&self) -> Task<()> {
        self.lifetime.stop()
    }

    pub fn dispose(&self) -> Result<()> {
        let stopped = self.stop();
        if !stopped.wait_done(STOP_TIMEOUT) {
            return Err(Error::Timeout(
                "Device work is still stopping; its cancellation source remains in use.".to_owned(),
            ));
        }
        stopped.join()
    }

    fn run_pump(&self) -> Result<()> {
        let result = self.pump_loop();
        if result.is_err() {
            // A light that fails must not leave the pump marked as running forever.
            lock(&self.pump).pumping = false;
        }
        result
    }

    fn pump_loop(&self) -> Result<()> {
        loop {
            let next = {
                let mut pump = lock(&self.pump);
                let Some(next) = pump.pending.take().filter(|_| !self.lifetime.stopped()) else {
                    pump.pumping = false;
                    return Ok(());
                };
                if pump.forget {
                    lock(&self.sent).applied.clear();
                }
                pump.forget = false;
                next
            };

            for backend in &self.backends {
                if self.lifetime.stopped() {
                    lock(&self.pump).pumping = false;
                    return Ok(());
                }
                let id = &backend.device().id;
                let Some(settings) = next.get(id) else { continue };
                let wait = {
                    let sent = lock(&self.sent);
                    if sent.applied.get(id) == Some(settings) {
                        continue;
                    }
                    sent.at.get(id).and_then(|at| MIN_INTERVAL.checked_sub(at.elapsed()))
                };
                if let Some(wait) = wait.filter(|w| !w.is_zero())
                    && !self.lifetime.token().sleep(wait)
                {
                    lock(&self.pump).pumping = false;
                    return Ok(());
                }
                if self.lifetime.stopped() {
                    lock(&self.pump).pumping = false;
                    return Ok(());
                }
                lock(&self.sent).at.insert(id.clone(), Instant::now());
                match backend.apply(settings).wait() {
                    Ok(true) => {
                        lock(&self.sent).applied.insert(id.clone(), settings.clone());
                    }
                    Ok(false) => {
                        lock(&self.sent).applied.remove(id);
                        self.notice(ControlNotice {
                            light: Some(backend.device().location),
                            ..ControlNotice::new(NoticeKind::LightingRejected)
                        });
                    }
                    Err(Error::Cancelled | Error::Stopped) if self.lifetime.stopped() => {
                        lock(&self.pump).pumping = false;
                        return Ok(());
                    }
                    Err(error) => {
                        lock(&self.sent).applied.remove(id);
                        log::warn!("Lighting backend '{id}' failed: {error}");
                        if !self.lifetime.stopped() {
                            let kind = if matches!(error, Error::AccessDenied(_)) {
                                NoticeKind::FirmwareAccessDenied
                            } else {
                                NoticeKind::ControlLoopError
                            };
                            self.notice(ControlNotice::with_detail(kind, error.to_string()));
                        }
                    }
                }
            }
        }
    }
}
