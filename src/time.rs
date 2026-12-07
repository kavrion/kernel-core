//! Time primitives and timer contracts.

/// A duration with nanosecond resolution.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Duration {
    pub secs: u64,
    pub nanos: u32,
}

impl Duration {
    pub const ZERO: Self = Self { secs: 0, nanos: 0 };

    pub const fn from_nanos(nanos: u64) -> Self {
        Self {
            secs: nanos / 1_000_000_000,
            nanos: (nanos % 1_000_000_000) as u32,
        }
    }

    pub const fn from_millis(millis: u64) -> Self {
        Self::from_nanos(millis.saturating_mul(1_000_000))
    }

    pub const fn as_nanos(self) -> u128 {
        (self.secs as u128) * 1_000_000_000 + (self.nanos as u128)
    }
}

/// Monotonic instant in clock ticks.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Instant(pub u64);

impl Instant {
    pub const fn from_ticks(ticks: u64) -> Self {
        Self(ticks)
    }

    pub const fn ticks(self) -> u64 {
        self.0
    }

    pub fn saturating_duration_since(self, earlier: Self, frequency: u64) -> Duration {
        if frequency == 0 {
            return Duration::ZERO;
        }
        let ticks = self.0.saturating_sub(earlier.0);
        let nanos = (ticks as u128 * 1_000_000_000) / frequency as u128;
        Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
    }
}

/// Monotonic clock source.
pub trait ClockSource {
    fn now(&self) -> Instant;
    fn frequency(&self) -> u64;
}

/// One-shot or periodic timer.
pub trait Timer {
    fn set_deadline(&mut self, deadline: Instant);
    fn cancel(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_math() {
        let d = Duration::from_nanos(1_500_000_001);
        assert_eq!(d.secs, 1);
        assert_eq!(d.nanos, 500_000_001);
        assert_eq!(d.as_nanos(), 1_500_000_001);
        assert_eq!(Duration::from_millis(2).as_nanos(), 2_000_000);
    }

    #[test]
    fn instant_delta() {
        let a = Instant::from_ticks(100);
        let b = Instant::from_ticks(200);
        let d = b.saturating_duration_since(a, 1000);
        assert_eq!(d, Duration::from_nanos(100_000_000));
    }
}
