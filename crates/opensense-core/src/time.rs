//! Clocks the engine waits on, so tests can move time on by hand (C#'s `TimeProvider`, `Func<DateTime>`).

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use opensense_contract::DateTime;

use crate::task::CancelToken;

/// What delays (the resume delays of the keyboard, lighting and power services) sleep on.
pub trait TimeProvider: Send + Sync {
    /// A delay of `duration` that starts now, when it is asked for (as C#'s `Task.Delay(duration, timeProvider)`),
    /// not when it is waited on.
    fn delay(&self, duration: Duration) -> Delay;

    /// Now, on this clock.
    fn now(&self) -> DateTime;
}

/// A delay that has started; see [`TimeProvider::delay`].
pub struct Delay(Box<dyn FnOnce(&CancelToken) -> bool + Send>);

impl Delay {
    pub fn new(wait: impl FnOnce(&CancelToken) -> bool + Send + 'static) -> Delay {
        Delay(Box::new(wait))
    }

    /// Waits for the rest of the delay, or until `token` is cancelled; true when the whole time passed.
    pub fn wait(self, token: &CancelToken) -> bool {
        (self.0)(token)
    }
}

/// Real time.
pub struct SystemTime;

impl TimeProvider for SystemTime {
    fn delay(&self, duration: Duration) -> Delay {
        let until = std::time::Instant::now() + duration;
        Delay::new(move |token| token.sleep(until.saturating_duration_since(std::time::Instant::now())))
    }

    fn now(&self) -> DateTime {
        DateTime::now()
    }
}

pub fn system() -> Arc<dyn TimeProvider> {
    Arc::new(SystemTime)
}

/// The control loop's clock (UTC).
pub type Clock = Arc<dyn Fn() -> DateTime + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(DateTime::now)
}

/// `time + by`, saturating at the ends of time.
pub fn add(time: DateTime, by: Duration) -> DateTime {
    let by = SignedDuration::try_from(by).unwrap_or(SignedDuration::MAX);
    DateTime(time.0.checked_add(by).unwrap_or(Timestamp::MAX))
}

/// `later - earlier`, negative when `later` is before `earlier`.
pub fn between(earlier: DateTime, later: DateTime) -> SignedDuration {
    later.0.duration_since(earlier.0)
}

/// Whether `later - earlier >= duration` (C#'s `now - last >= Interval`).
pub fn elapsed_at_least(earlier: DateTime, later: DateTime, duration: Duration) -> bool {
    match SignedDuration::try_from(duration) {
        Ok(duration) => between(earlier, later) >= duration,
        Err(_) => false,
    }
}

/// The earliest time there is (C#'s `DateTime.MinValue`), for "never".
pub const NEVER: DateTime = DateTime(Timestamp::MIN);
