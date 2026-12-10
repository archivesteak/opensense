//! Turns a fan's curve-step temperatures into a steady boost.

use opensense_contract::control::FanCurve;

/// Changes under this are not sent.
const MIN_CHANGE_PERCENT: i32 = 2;

/// Follows the higher of the last two readings, so the fans speed up at once but only slow down when the next reading
/// confirms the drop (95 then 89 holds 95's boost; a following 88 moves to 89's). Changes under 2 % are not sent.
#[derive(Clone, Debug, Default)]
pub struct CurveFollower {
    previous: Option<f64>,
    current: Option<i32>,
}

impl CurveFollower {
    pub fn current(&self) -> Option<i32> {
        self.current
    }

    pub fn reset(&mut self) {
        self.previous = None;
        self.current = None;
    }

    pub fn update(&mut self, temperature: f64, curve: &FanCurve) -> i32 {
        let effective = self.previous.map_or(temperature, |previous| previous.max(temperature));
        self.previous = Some(temperature);

        let mut target = curve.evaluate(effective).clamp(0, 100);
        if let Some(current) = self.current
            && (target - current).abs() < MIN_CHANGE_PERCENT
            && target != 0
            && target != 100
        {
            target = current;
        }

        self.current = Some(target);
        target
    }
}
