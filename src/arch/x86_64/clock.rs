//! Monotonic clock source based on the timestamp counter (TSC).
//!
//! The LAPIC tick counter (`timer::ticks`) only advances when maskable
//! interrupts are enabled, so long syscalls or other `IF=0` windows freeze it.
//! The TSC is readable with interrupts masked and advances at a fixed
//! frequency. [`init`] measures it once against PIT channel 2 (8253/8254) and
//! publishes the result atomically; [`elapsed_nanos`] and [`elapsed_duration`]
//! convert a wrapping cycle delta through the pure helpers in [`crate::time`].
//! The public monotonic API with the nominal tick fallback lives in
//! [`super::timer`], which keeps this module free of timer dependencies.
//!
//! Limits: the kernel is single-CPU for scheduling and does not probe CPUID
//! for `invariant_tsc`; the TSC frequency is assumed constant for the boot
//! session. Calibration runs once during `timer::init` with interrupts masked
//! and takes about ten milliseconds.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::time::{self, Duration};

/// Input clock of the 8253/8254 PIT in hertz.
pub const PIT_HZ: u64 = 1_193_182;
/// Calibration window in microseconds.
pub const CALIBRATION_MICROS: u32 = 10_000;
/// Lower bound accepted for a calibrated TSC frequency (1 MHz).
pub const MIN_TSC_HZ: u64 = 1_000_000;
/// Upper bound accepted for a calibrated TSC frequency (100 GHz).
pub const MAX_TSC_HZ: u64 = 100_000_000_000;

/// Clock calibration error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    /// PIT channel 2 did not signal completion within the spin budget.
    CalibrationTimeout,
    /// A sample had zero cycles, zero elapsed time, or an overflowing ratio.
    InvalidSample,
    /// The derived frequency is outside [`MIN_TSC_HZ`]..=[`MAX_TSC_HZ`].
    ImplausibleFrequency(u64),
    /// Host builds have no TSC/PIT and calibration is not available.
    Unsupported,
}

static TSC_HZ: AtomicU64 = AtomicU64::new(0);
static TSC_ORIGIN: AtomicU64 = AtomicU64::new(0);

/// Read the timestamp counter with a load fence before it.
///
/// Host builds return 0. `lfence` prevents later instructions from executing
/// before the read and keeps successive readings ordered.
pub fn read_tsc() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let low: u32;
        let high: u32;
        // SAFETY: `lfence` and `rdtsc` are unprivileged, only read the
        // timestamp counter and do not touch memory or the stack.
        unsafe {
            core::arch::asm!(
                "lfence",
                "rdtsc",
                out("eax") low,
                out("edx") high,
                options(nostack, preserves_flags)
            );
        }
        ((high as u64) << 32) | low as u64
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Validate two TSC samples taken over `elapsed_nanos`.
///
/// Pure helper used by [`init`] and host tests. A sample pair may cross the
/// 64-bit wrap; the unsigned modular delta is used.
pub fn frequency_from_samples(start: u64, end: u64, elapsed_nanos: u64) -> Result<u64, ClockError> {
    let cycles = time::elapsed_cycles(start, end);
    if cycles == 0 || elapsed_nanos == 0 {
        return Err(ClockError::InvalidSample);
    }
    let hz = time::frequency_from_cycles(cycles, elapsed_nanos).ok_or(ClockError::InvalidSample)?;
    if !(MIN_TSC_HZ..=MAX_TSC_HZ).contains(&hz) {
        return Err(ClockError::ImplausibleFrequency(hz));
    }
    Ok(hz)
}

/// Calibrate the TSC against PIT channel 2 and publish the result.
///
/// Idempotent: once a frequency is published, later calls return it without
/// touching the PIT. Must run with interrupts masked on the boot processor.
/// A failure leaves the clock uncalibrated so the nominal tick fallback stays
/// active; the timer path treats calibration as best-effort.
pub fn init() -> Result<u64, ClockError> {
    let existing = TSC_HZ.load(Ordering::Acquire);
    if existing != 0 {
        return Ok(existing);
    }
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let start = read_tsc();
        let elapsed_nanos = u64::from(CALIBRATION_MICROS) * 1_000;
        if !pit_wait_us(CALIBRATION_MICROS) {
            return Err(ClockError::CalibrationTimeout);
        }
        let end = read_tsc();
        let hz = frequency_from_samples(start, end, elapsed_nanos)?;
        TSC_ORIGIN.store(start, Ordering::Release);
        TSC_HZ.store(hz, Ordering::Release);
        Ok(hz)
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        Err(ClockError::Unsupported)
    }
}

/// Calibrated TSC frequency in hertz, or `None` when calibration failed.
pub fn frequency_hz() -> Option<u64> {
    let hz = TSC_HZ.load(Ordering::Acquire);
    (hz != 0).then_some(hz)
}

/// Whether [`init`] published a calibrated TSC frequency.
pub fn is_calibrated() -> bool {
    TSC_HZ.load(Ordering::Acquire) != 0
}

/// Monotonic nanoseconds since clock initialization, or `None` when the TSC
/// has not been calibrated.
pub fn elapsed_nanos() -> Option<u64> {
    let hz = TSC_HZ.load(Ordering::Acquire);
    if hz == 0 {
        return None;
    }
    let origin = TSC_ORIGIN.load(Ordering::Acquire);
    let cycles = time::elapsed_cycles(origin, read_tsc());
    Some(time::cycles_to_nanos(cycles, hz))
}

/// Monotonic time since clock initialization as a [`Duration`], or `None` when
/// the TSC has not been calibrated.
pub fn elapsed_duration() -> Option<Duration> {
    let hz = TSC_HZ.load(Ordering::Acquire);
    if hz == 0 {
        return None;
    }
    let origin = TSC_ORIGIN.load(Ordering::Acquire);
    let cycles = time::elapsed_cycles(origin, read_tsc());
    Some(time::cycles_to_duration(cycles, hz))
}

/// Wait for `micros` microseconds using one PIT channel 2 one-shot.
///
/// Returns `false` when the output bit does not rise within the spin budget.
/// Channel 2 is not owned by the kernel timer; interrupts stay masked during
/// calibration.
#[cfg(all(target_arch = "x86_64", not(test)))]
fn pit_wait_us(micros: u32) -> bool {
    use super::port::{inb, outb};

    const PIT_CHANNEL2: u16 = 0x42;
    const PIT_COMMAND: u16 = 0x43;
    const PORT_61: u16 = 0x61;
    const WAIT_SPINS: u32 = 2_000_000;

    if micros == 0 {
        return true;
    }
    let ticks = ((u64::from(micros) * PIT_HZ) / 1_000_000).clamp(1, 0xffff) as u16;

    // Speaker off, gate on. Mode 0 keeps OUT2 low until the counter expires.
    let mut control = inb(PORT_61);
    control = (control & !0x02) | 0x01;
    outb(PORT_61, control);
    outb(PIT_COMMAND, 0xb0);
    outb(PIT_CHANNEL2, ticks as u8);
    outb(PIT_CHANNEL2, (ticks >> 8) as u8);

    let mut spins = 0u32;
    while inb(PORT_61) & 0x20 == 0 {
        spins += 1;
        if spins >= WAIT_SPINS {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_derive_frequency_and_handle_wrap() {
        assert_eq!(
            frequency_from_samples(1_000, 2_000_001_000, 1_000_000_000),
            Ok(2_000_000_000)
        );
        // 120000 cycles over 1 ms is 120 MHz.
        assert_eq!(
            frequency_from_samples(50, 120_050, 1_000_000),
            Ok(120_000_000)
        );
        // Start near the wrap and finish after it.
        let start = 0u64.wrapping_sub(1_500_000_000);
        let end = start.wrapping_add(3_000_000_000);
        assert_eq!(
            frequency_from_samples(start, end, 1_000_000_000),
            Ok(3_000_000_000)
        );
    }

    #[test]
    fn samples_reject_empty_and_implausible_measurements() {
        assert_eq!(
            frequency_from_samples(10, 10, 1_000_000),
            Err(ClockError::InvalidSample)
        );
        assert_eq!(
            frequency_from_samples(10, 20, 0),
            Err(ClockError::InvalidSample)
        );
        assert_eq!(
            frequency_from_samples(0, 1, 1_000_000_000),
            Err(ClockError::ImplausibleFrequency(1))
        );
        assert_eq!(
            frequency_from_samples(0, u64::MAX, 1),
            Err(ClockError::InvalidSample)
        );
    }

    #[test]
    fn host_clock_is_uncalibrated() {
        // Host builds never program PIT/TSC; `init` reports Unsupported.
        assert_eq!(init(), Err(ClockError::Unsupported));
        assert!(!is_calibrated());
        assert_eq!(frequency_hz(), None);
        assert_eq!(elapsed_nanos(), None);
        assert_eq!(elapsed_duration(), None);
        assert_eq!(read_tsc(), 0);
    }
}
