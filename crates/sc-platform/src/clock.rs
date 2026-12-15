//! Clocks: real monotonic and deterministic per-swap stepping.

use std::time::Instant;

/// Nanoseconds per second.
const NANOS_PER_SEC: u64 = 1_000_000_000;

/// Time source for the main loop.
pub trait Clock {
    /// Nanoseconds since clock start.
    fn now_nanos(&self) -> u64;
    /// Called once per buffer swap / frame.
    fn on_swap(&mut self);
    /// Frames counted so far.
    fn frame(&self) -> u64;
    /// Nanoseconds elapsed in the last completed frame.
    fn delta_nanos(&self) -> u64;
    /// Seconds since start.
    fn now_seconds(&self) -> f64 {
        self.now_nanos() as f64 / NANOS_PER_SEC as f64
    }
}

/// Wall-clock monotonic clock.
#[derive(Debug, Clone)]
pub struct MonotonicClock {
    start: Instant,
    last_swap_nanos: u64,
    delta: u64,
    frames: u64,
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MonotonicClock {
    /// Starts a clock now.
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            last_swap_nanos: 0,
            delta: 0,
            frames: 0,
        }
    }
}

impl Clock for MonotonicClock {
    fn now_nanos(&self) -> u64 {
        self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64
    }

    fn on_swap(&mut self) {
        let now = self.now_nanos();
        self.delta = now.saturating_sub(self.last_swap_nanos);
        self.last_swap_nanos = now;
        self.frames += 1;
    }

    fn frame(&self) -> u64 {
        self.frames
    }

    fn delta_nanos(&self) -> u64 {
        self.delta
    }
}

/// Clock advancing exactly 1/60 s per swap, drift-free.
#[derive(Debug, Clone, Default)]
pub struct DeterministicClock {
    frames: u64,
}

impl DeterministicClock {
    /// Frames per second.
    pub const FPS: u64 = 60;

    /// Creates a clock at frame 0.
    pub fn new() -> Self {
        Self { frames: 0 }
    }

    fn nanos_at(frame: u64) -> u64 {
        (frame as u128 * NANOS_PER_SEC as u128 / Self::FPS as u128).min(u64::MAX as u128) as u64
    }
}

impl Clock for DeterministicClock {
    fn now_nanos(&self) -> u64 {
        Self::nanos_at(self.frames)
    }

    fn on_swap(&mut self) {
        self.frames = self.frames.saturating_add(1);
    }

    fn frame(&self) -> u64 {
        self.frames
    }

    fn delta_nanos(&self) -> u64 {
        if self.frames == 0 {
            0
        } else {
            Self::nanos_at(self.frames) - Self::nanos_at(self.frames - 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_starts_zero() {
        let c = DeterministicClock::new();
        assert_eq!(c.now_nanos(), 0);
        assert_eq!(c.frame(), 0);
        assert_eq!(c.delta_nanos(), 0);
    }

    #[test]
    fn deterministic_steps() {
        let mut c = DeterministicClock::new();
        c.on_swap();
        assert_eq!(c.now_nanos(), 16_666_666);
        assert_eq!(c.frame(), 1);
        assert_eq!(c.delta_nanos(), 16_666_666);
    }

    #[test]
    fn deterministic_no_drift() {
        let mut c = DeterministicClock::new();
        for _ in 0..60 {
            c.on_swap();
        }
        assert_eq!(c.now_nanos(), 1_000_000_000);
        for _ in 0..6000 - 60 {
            c.on_swap();
        }
        assert_eq!(c.now_nanos(), 100_000_000_000);
    }

    #[test]
    fn deterministic_delta_sums() {
        let mut c = DeterministicClock::new();
        let mut sum = 0;
        for _ in 0..1234 {
            c.on_swap();
            sum += c.delta_nanos();
        }
        assert_eq!(sum, c.now_nanos());
    }

    #[test]
    fn deterministic_seconds() {
        let mut c = DeterministicClock::new();
        for _ in 0..30 {
            c.on_swap();
        }
        assert!((c.now_seconds() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn deterministic_replay_identical() {
        let run = || {
            let mut c = DeterministicClock::new();
            (0..100)
                .map(|_| {
                    c.on_swap();
                    c.now_nanos()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn monotonic_non_decreasing() {
        let c = MonotonicClock::new();
        let a = c.now_nanos();
        let b = c.now_nanos();
        assert!(b >= a);
    }

    #[test]
    fn monotonic_swap_counts() {
        let mut c = MonotonicClock::default();
        c.on_swap();
        c.on_swap();
        assert_eq!(c.frame(), 2);
        assert!(c.now_nanos() >= c.delta_nanos());
    }

    #[test]
    fn trait_object_usable() {
        let mut c: Box<dyn Clock> = Box::new(DeterministicClock::new());
        c.on_swap();
        assert_eq!(c.frame(), 1);
    }
}
