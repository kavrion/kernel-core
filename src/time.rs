//! Time primitives, timer contracts and the wall-clock epoch.

use core::sync::atomic::{AtomicI64, Ordering};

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

/// Fallback wall-clock epoch: 2026-01-01T00:00:00Z.
///
/// Used until the boot code installs the time read from the CMOS RTC (and
/// forever when the RTC is missing or invalid). The value keeps userspace
/// timestamps plausible on hosts that cannot read civil time.
pub const FALLBACK_REALTIME_EPOCH: i64 = 1_767_225_600;

/// Unix seconds at boot, when the wall clock was last sampled.
///
/// The monotonic tick counter advances from there, so a realtime timestamp is
/// always `epoch + uptime`. `CLOCK_MONOTONIC` never consults this value.
static REALTIME_EPOCH: AtomicI64 = AtomicI64::new(FALLBACK_REALTIME_EPOCH);

/// Install the wall-clock epoch read from the RTC at boot.
///
/// Values above `i64::MAX` saturate; the conversion never wraps into the past.
pub fn set_realtime_epoch(unix_seconds: u64) {
    let epoch = unix_seconds.min(i64::MAX as u64) as i64;
    REALTIME_EPOCH.store(epoch, Ordering::Release);
}

/// Current wall-clock epoch in Unix seconds (civil time at boot).
pub fn realtime_epoch() -> i64 {
    REALTIME_EPOCH.load(Ordering::Acquire)
}

/// Add monotonic `seconds` to a wall-clock `epoch`, saturating at `i64::MAX`.
///
/// Realtime syscalls call this with the epoch and the uptime so an
/// overflowing or corrupt clock never wraps to a negative timestamp.
pub fn realtime_seconds(epoch: i64, monotonic_seconds: u64) -> i64 {
    let monotonic = monotonic_seconds.min(i64::MAX as u64) as i64;
    epoch.saturating_add(monotonic)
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

    #[test]
    fn realtime_add_saturates_at_i64_max() {
        assert_eq!(realtime_seconds(1_000, 5), 1_005);
        assert_eq!(realtime_seconds(0, 0), 0);
        assert_eq!(realtime_seconds(i64::MAX - 1, 1), i64::MAX);
        assert_eq!(realtime_seconds(i64::MAX, 1), i64::MAX);
        assert_eq!(realtime_seconds(i64::MAX, u64::MAX), i64::MAX);
        assert_eq!(realtime_seconds(0, u64::MAX), i64::MAX);
    }
}
