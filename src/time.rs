//! Time primitives, timer contracts and the wall-clock epoch.

use core::sync::atomic::{AtomicI64, Ordering};

/// Nanoseconds in one second used by the counter conversions.
pub const NANOS_PER_SEC: u64 = 1_000_000_000;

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

/// Convert a free-running counter delta to a [`Duration`].
///
/// A zero `frequency` returns [`Duration::ZERO`]. Results that do not fit in
/// `u64` nanoseconds saturate instead of wrapping.
pub fn cycles_to_duration(cycles: u64, frequency: u64) -> Duration {
    if frequency == 0 {
        return Duration::ZERO;
    }
    let nanos = (cycles as u128 * NANOS_PER_SEC as u128) / frequency as u128;
    Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
}

/// Convert a free-running counter delta to nanoseconds, saturating at `u64::MAX`.
pub fn cycles_to_nanos(cycles: u64, frequency: u64) -> u64 {
    if frequency == 0 {
        return 0;
    }
    let nanos = (cycles as u128 * NANOS_PER_SEC as u128) / frequency as u128;
    nanos.min(u64::MAX as u128) as u64
}

/// Delta between two readings of a wrapping 64-bit counter.
///
/// The subtraction is modulo `2^64`, so a pair that crosses the counter wrap
/// still yields the true elapsed count provided the delta is below `2^63`
/// cycles.
pub const fn elapsed_cycles(previous: u64, current: u64) -> u64 {
    current.wrapping_sub(previous)
}

/// Derive a frequency in hertz from a counter delta over `elapsed_nanos`.
///
/// Returns `None` when the sample is empty, the frequency rounds to zero or
/// the result does not fit in `u64`.
pub fn frequency_from_cycles(cycles: u64, elapsed_nanos: u64) -> Option<u64> {
    if cycles == 0 || elapsed_nanos == 0 {
        return None;
    }
    let hz = (cycles as u128 * NANOS_PER_SEC as u128) / elapsed_nanos as u128;
    if hz == 0 || hz > u64::MAX as u128 {
        None
    } else {
        Some(hz as u64)
    }
}

/// Software extension of a wrapping 64-bit hardware counter.
///
/// The first [`observe`](Self::observe) call establishes the baseline and
/// returns zero. Later calls accumulate the unsigned modular delta.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtendedCounter {
    last: Option<u64>,
    total: u64,
}

impl ExtendedCounter {
    /// Empty counter with no baseline.
    pub const fn new() -> Self {
        Self {
            last: None,
            total: 0,
        }
    }

    /// Record a raw reading and return the extended total.
    pub fn observe(&mut self, raw: u64) -> u64 {
        let Some(last) = self.last else {
            self.last = Some(raw);
            return self.total;
        };
        self.total = self.total.wrapping_add(raw.wrapping_sub(last));
        self.last = Some(raw);
        self.total
    }

    /// Accumulated total observed so far.
    pub const fn total(&self) -> u64 {
        self.total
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

    /// Duration since an earlier instant of a wrapping hardware counter.
    pub fn wrapping_duration_since(self, earlier: Self, frequency: u64) -> Duration {
        cycles_to_duration(elapsed_cycles(earlier.0, self.0), frequency)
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

    #[test]
    fn cycle_conversions_scale_and_saturate() {
        assert_eq!(cycles_to_nanos(0, 1_000_000_000), 0);
        assert_eq!(cycles_to_nanos(2_500_000_000, 2_500_000_000), 1_000_000_000);
        assert_eq!(cycles_to_nanos(2500, 1_000_000_000), 2_500);
        assert_eq!(cycles_to_nanos(42, 0), 0);
        assert_eq!(
            cycles_to_duration(3_000_000_000, 1_000_000_000),
            Duration::from_nanos(3_000_000_000)
        );
        assert_eq!(
            cycles_to_duration(1_500, 1_000),
            Duration::from_nanos(1_500_000_000)
        );
        assert_eq!(cycles_to_duration(1, 0), Duration::ZERO);
        assert_eq!(
            cycles_to_duration(u64::MAX, 1),
            Duration::from_nanos(u64::MAX)
        );
        assert_eq!(cycles_to_nanos(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn frequency_and_wrapping_deltas_are_consistent() {
        assert_eq!(
            frequency_from_cycles(2_000_000_000, 1_000_000_000),
            Some(2_000_000_000)
        );
        assert_eq!(frequency_from_cycles(120_000, 1_000_000), Some(120_000_000));
        assert_eq!(frequency_from_cycles(0, 1_000), None);
        assert_eq!(frequency_from_cycles(1_000, 0), None);
        assert_eq!(frequency_from_cycles(1, u64::MAX), None);
        assert_eq!(frequency_from_cycles(u64::MAX, 1), None);
        assert_eq!(frequency_from_cycles(20_000_000_000, 1), None);

        // Crossing the 64-bit wrap keeps the true delta.
        let start = 0u64.wrapping_sub(2_000_000_000);
        assert_eq!(elapsed_cycles(start, 0), 2_000_000_000);
        assert_eq!(
            Instant::from_ticks(0)
                .wrapping_duration_since(Instant::from_ticks(start), 2_000_000_000),
            Duration::from_nanos(1_000_000_000)
        );
        assert_eq!(elapsed_cycles(10, 10), 0);
    }

    #[test]
    fn extended_counter_accumulates_across_wrap() {
        let mut counter = ExtendedCounter::new();
        assert_eq!(counter.total(), 0);
        assert_eq!(counter.observe(u64::MAX - 4), 0);
        assert_eq!(counter.observe(5), 10);
        assert_eq!(counter.observe(8), 13);
        assert_eq!(counter.total(), 13);

        let mut fresh = ExtendedCounter::default();
        assert_eq!(fresh.observe(100), 0);
        assert_eq!(fresh.observe(100), 0);
    }
}
