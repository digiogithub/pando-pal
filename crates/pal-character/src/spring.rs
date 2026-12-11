//! Damped springs used for every animated parameter.

/// A damped harmonic spring driving `value` towards `target`.
///
/// `omega` is the natural angular frequency (rad/s) and `zeta` the damping ratio:
/// `zeta = 1` is critically damped (fastest approach without overshoot), `zeta < 1`
/// bounces. Integration is semi-implicit Euler with fixed sub-steps, so it is stable for
/// any frame `dt` and fully deterministic.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    /// Current value.
    pub value: f32,
    /// Current velocity (units per second).
    pub velocity: f32,
    /// Value the spring is pulled towards.
    pub target: f32,
    /// Natural angular frequency in rad/s.
    pub omega: f32,
    /// Damping ratio (1 = critical).
    pub zeta: f32,
}

/// Largest integration sub-step in seconds.
const MAX_SUBSTEP: f32 = 1.0 / 240.0;
/// Distance and speed below which a spring counts as settled.
const SETTLE_EPS: f32 = 1e-3;

impl Spring {
    /// Critically damped spring at rest on `value`.
    pub fn critical(value: f32, omega: f32) -> Self {
        Self::new(value, omega, 1.0)
    }

    /// Spring at rest on `value` with an explicit damping ratio.
    pub fn new(value: f32, omega: f32, zeta: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            omega,
            zeta,
        }
    }

    /// Advances the spring by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let n = (dt / MAX_SUBSTEP).ceil().max(1.0) as u32;
        let h = dt / n as f32;
        let k = self.omega * self.omega;
        let c = 2.0 * self.zeta * self.omega;
        for _ in 0..n {
            let accel = k * (self.target - self.value) - c * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }
    }

    /// Adds an instantaneous velocity kick.
    pub fn kick(&mut self, dv: f32) {
        self.velocity += dv;
    }

    /// True when the value sits on the target and the spring has stopped.
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < SETTLE_EPS && self.velocity.abs() < SETTLE_EPS
    }

    /// Jumps straight to the target and stops.
    pub fn snap(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_converges_without_overshoot() {
        let mut s = Spring::critical(0.0, 10.0);
        s.target = 1.0;
        let mut max = f32::MIN;
        for _ in 0..120 {
            s.step(1.0 / 60.0);
            max = max.max(s.value);
        }
        assert!((s.value - 1.0).abs() < 1e-3, "value {}", s.value);
        assert!(max <= 1.0 + 1e-4, "overshoot {max}");
        // A little longer and it is fully settled.
        for _ in 0..60 {
            s.step(1.0 / 60.0);
        }
        assert!(s.is_settled());
    }

    #[test]
    fn large_dt_is_stable() {
        let mut s = Spring::critical(0.0, 30.0);
        s.target = 5.0;
        s.step(2.0);
        assert!((s.value - 5.0).abs() < 1e-2);
    }

    #[test]
    fn underdamped_overshoots_then_settles() {
        let mut s = Spring::new(0.0, 16.0, 0.35);
        s.kick(3.0);
        let mut max = 0.0f32;
        let mut min = 0.0f32;
        for _ in 0..600 {
            s.step(1.0 / 60.0);
            max = max.max(s.value);
            min = min.min(s.value);
        }
        assert!(max > 0.05 && min < 0.0, "max {max} min {min}");
        assert!(s.is_settled());
    }

    #[test]
    fn zero_or_negative_dt_is_noop() {
        let mut s = Spring::critical(0.0, 10.0);
        s.target = 1.0;
        s.step(0.0);
        s.step(-1.0);
        s.step(f32::NAN);
        assert_eq!(s.value, 0.0);
    }
}
