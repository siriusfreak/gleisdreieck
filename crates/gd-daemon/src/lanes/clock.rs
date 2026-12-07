//! Clocks of the scheduler. Every scheduling rule of §5.3.2/§5.3.3 is evaluated against a [`Clock`], so the pure
//! state machine is tested with a [`ManualClock`] (exact thresholds) and the threaded scheduler with the real clock or
//! a [`ScaledClock`] (a fake clock that runs faster than wall time, for the long waits such as the 15 s P2 requeue).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Monotonic scheduler time.
pub trait Clock: Send + Sync {
    /// Time since the clock's origin.
    fn now(&self) -> Duration;
    /// Wall time to wait for `d` of this clock's time to pass.
    fn real(&self, d: Duration) -> Duration {
        d
    }
}

/// The monotonic wall clock.
#[derive(Debug)]
pub struct RealClock {
    origin: Instant,
}

impl RealClock {
    /// Starts now.
    pub fn new() -> RealClock {
        RealClock { origin: Instant::now() }
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// A fake clock running `factor` times faster than wall time (tests: policy waits of seconds take a fraction).
#[derive(Debug)]
pub struct ScaledClock {
    origin: Instant,
    factor: u32,
}

impl ScaledClock {
    /// `factor` ≥ 1.
    pub fn new(factor: u32) -> ScaledClock {
        ScaledClock { origin: Instant::now(), factor: factor.max(1) }
    }
}

impl Clock for ScaledClock {
    fn now(&self) -> Duration {
        self.origin.elapsed().saturating_mul(self.factor)
    }

    fn real(&self, d: Duration) -> Duration {
        d / self.factor
    }
}

/// A clock that moves only when told (pure state-machine tests).
#[derive(Debug, Default)]
pub struct ManualClock {
    now: Mutex<Duration>,
}

impl ManualClock {
    /// At 0.
    pub fn new() -> ManualClock {
        ManualClock::default()
    }

    /// Moves the clock forward.
    pub fn advance(&self, d: Duration) {
        let mut n = self.now.lock().unwrap_or_else(|e| e.into_inner());
        *n += d;
    }

    /// Sets the clock.
    pub fn set(&self, t: Duration) {
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) = t;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        let m = ManualClock::new();
        assert_eq!(m.now(), Duration::ZERO);
        m.advance(Duration::from_millis(1500));
        assert_eq!(m.now(), Duration::from_millis(1500));
        m.set(Duration::from_secs(9));
        assert_eq!(m.now(), Duration::from_secs(9));
        assert_eq!(m.real(Duration::from_secs(2)), Duration::from_secs(2));
        let s = ScaledClock::new(10);
        assert_eq!(s.real(Duration::from_secs(5)), Duration::from_millis(500));
        let a = s.now();
        std::thread::sleep(Duration::from_millis(20));
        assert!(s.now() - a >= Duration::from_millis(200));
        let r = RealClock::default();
        assert!(r.now() < Duration::from_secs(5));
        assert_eq!(ScaledClock::new(0).real(Duration::from_secs(1)), Duration::from_secs(1));
    }
}
