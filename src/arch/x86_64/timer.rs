//! Local APIC timer and IRQ vector 32.
//!
//! The legacy 8259 PIC is masked during init. The LAPIC timer is programmed
//! periodic, sends EOI from the IRQ handler, and drives the tick counter used
//! by early boot tests.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::apic::LocalApic;
use super::exceptions::InterruptFrame;
use crate::time::{self, Duration};

pub use crate::time::{FALLBACK_REALTIME_EPOCH, realtime_epoch, set_realtime_epoch};

/// Timer IRQ vector.
pub const TIMER_VECTOR: u8 = 32;
/// Initial count for the periodic timer (QEMU-friendly, not calibrated).
///
/// With the divide-by-16 LAPIC clock this value keeps the preemption quantum
/// short (tens of milliseconds on QEMU/TCG) so a CPU-bound ring-3 task is
/// descheduled reliably even when a smoke run is much faster than the tick.
/// The LAPIC tick rate is still nominal; `TIMER_TICKS_PER_SEC` in the kernel
/// syscall layer remains nominal. Wall/monotonic time uses the calibrated TSC
/// clock in [`super::clock`].
pub const TIMER_INITIAL_COUNT: u32 = 100_000;
/// LAPIC divide configuration for divide-by-16.
pub const TIMER_DIVIDE: u8 = 0b0011;
/// Nominal LAPIC tick rate used by the fallback monotonic conversion.
///
/// Must match `kernel::syscall::TIMER_TICKS_PER_SEC`; `kernel-core` cannot
/// depend on `kernel`, so the value is duplicated and documented.
pub const NOMINAL_TICKS_PER_SEC: u64 = 100;

/// Timer initialization error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerError;

static APIC_BASE: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);

/// Hook invoked for a timer IRQ that interrupted user mode.
///
/// The hook receives the live interrupt frame and returns the frame the
/// assembly restore path must use. It can replace it to switch tasks; the
/// kernel registers `process::on_timer`, which preempts ring-3 tasks.
pub type TimerHook = fn(*mut InterruptFrame) -> *mut InterruptFrame;

/// Registered timer hook; zero means identity.
static TIMER_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Register the timer hook used for ring-3 interrupts.
///
/// Passing a function pointer replaces any previous hook.
pub fn set_timer_hook(hook: TimerHook) {
    TIMER_HOOK.store(hook as usize, Ordering::Release);
}

/// Run the registered timer hook, or return `frame` unchanged.
///
/// # Safety
/// `frame` must be a valid [`InterruptFrame`] for the duration of the call,
/// and the returned pointer must name a frame the assembly can restore.
pub unsafe fn run_hook(frame: *mut InterruptFrame) -> *mut InterruptFrame {
    let raw = TIMER_HOOK.load(Ordering::Acquire);
    if raw == 0 {
        return frame;
    }
    // SAFETY: only `set_timer_hook` writes this atomic and it always stores a
    // valid `TimerHook` converted from a function pointer. The acquire load
    // pairs with the release store, so the pointed-to code is visible. The
    // caller guarantees the frame contract.
    let hook: TimerHook = unsafe { core::mem::transmute(raw) };
    hook(frame)
}

/// Initialize the LAPIC timer using the MADT base address.
pub fn init(local_apic_base: u32) -> Result<(), TimerError> {
    if local_apic_base == 0 {
        return Err(TimerError);
    }
    APIC_BASE.store(local_apic_base as u64, Ordering::Release);
    TICKS.store(0, Ordering::Release);

    enable_apic_msr();
    let lapic = LocalApic::new(local_apic_base as u64);
    lapic.enable();
    mask_pic();
    // Best-effort TSC calibration with interrupts still masked (PIT channel 2
    // one-shot). Failure keeps the nominal tick fallback in `clock`.
    let _ = super::clock::init();
    lapic.set_timer_periodic(TIMER_VECTOR, TIMER_INITIAL_COUNT, TIMER_DIVIDE);
    Ok(())
}

/// Called from the common exception stub for vector 32.
pub fn on_timer() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    let base = APIC_BASE.load(Ordering::Acquire);
    if base != 0 {
        LocalApic::new(base).eoi();
    }
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Acquire)
}

/// Monotonic nanoseconds since clock initialization.
///
/// Uses the calibrated TSC in [`super::clock`] when available; otherwise
/// falls back to [`ticks`] at [`NOMINAL_TICKS_PER_SEC`], preserving the
/// historical behaviour (and its `IF=0` freeze) until calibration succeeds.
/// Both sources are readable with interrupts masked.
pub fn monotonic_nanos() -> u64 {
    match super::clock::elapsed_nanos() {
        Some(nanos) => nanos,
        None => time::cycles_to_nanos(ticks(), NOMINAL_TICKS_PER_SEC),
    }
}

/// Monotonic time since clock initialization as a [`Duration`].
pub fn monotonic_duration() -> Duration {
    match super::clock::elapsed_duration() {
        Some(duration) => duration,
        None => time::cycles_to_duration(ticks(), NOMINAL_TICKS_PER_SEC),
    }
}

pub fn apic_base() -> u64 {
    APIC_BASE.load(Ordering::Acquire)
}

pub fn apic_msr() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let low: u32;
        let high: u32;
        // SAFETY: reading IA32_APIC_BASE is privileged but has no side effects.
        unsafe {
            core::arch::asm!(
                "rdmsr",
                in("ecx") 0x1bu32,
                out("eax") low,
                out("edx") high,
                options(nomem, nostack, preserves_flags)
            );
        }
        ((high as u64) << 32) | low as u64
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Enable interrupts and wait for `count` timer ticks.
pub fn wait_ticks(count: u64) {
    let target = ticks().saturating_add(count);
    super::interrupts::enable();
    while ticks() < target {
        crate::cpu::halt();
    }
}

pub(crate) fn enable_apic_msr() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let low: u32;
        let high: u32;
        // SAFETY: IA32_APIC_BASE is a privileged MSR owned by the kernel.
        unsafe {
            core::arch::asm!(
                "rdmsr",
                in("ecx") 0x1bu32,
                out("eax") low,
                out("edx") high,
                options(nomem, nostack, preserves_flags)
            );
        }
        let base = (((high as u64) << 32) | low as u64) | (1 << 11);
        // SAFETY: writing the enable bit back with the same base is safe.
        unsafe {
            core::arch::asm!(
                "wrmsr",
                in("ecx") 0x1bu32,
                in("eax") base as u32,
                in("edx") (base >> 32) as u32,
                options(nomem, nostack, preserves_flags)
            );
        }
    }
}

fn mask_pic() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: the legacy PIC is masked while the LAPIC owns interrupts.
        unsafe {
            core::arch::asm!("out 0x21, al", in("al") 0xffu8, options(nomem, nostack, preserves_flags));
            core::arch::asm!("out 0xa1, al", in("al") 0xffu8, options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static PROBE_FRAME: AtomicUsize = AtomicUsize::new(0);

    fn probe_hook(frame: *mut InterruptFrame) -> *mut InterruptFrame {
        PROBE_FRAME.store(frame as usize, Ordering::Release);
        frame
    }

    #[test]
    fn hook_is_identity_until_registered_and_runs_after_registration() {
        // The hook is global state; this test is the only writer in this
        // crate's test binary.
        TIMER_HOOK.store(0, Ordering::Release);
        let mut frame = InterruptFrame::zeroed();
        let address = &mut frame as *mut InterruptFrame;

        // SAFETY: `address` points to a live frame for the whole call.
        assert_eq!(unsafe { run_hook(address) }, address);

        set_timer_hook(probe_hook);
        // SAFETY: same as above; the probe hook only records the pointer.
        assert_eq!(unsafe { run_hook(address) }, address);
        assert_eq!(PROBE_FRAME.load(Ordering::Acquire), address as usize);

        TIMER_HOOK.store(0, Ordering::Release);
    }

    #[test]
    fn nominal_fallback_converts_ticks_to_time() {
        assert_eq!(NOMINAL_TICKS_PER_SEC, 100);
        assert_eq!(time::cycles_to_nanos(1, NOMINAL_TICKS_PER_SEC), 10_000_000);
        assert_eq!(
            time::cycles_to_duration(100, NOMINAL_TICKS_PER_SEC),
            Duration::from_nanos(1_000_000_000)
        );
        // Host clock calibration fails, so the monotonic API uses the tick
        // fallback and never moves backwards.
        let before = monotonic_nanos();
        let after = monotonic_nanos();
        assert!(after >= before);
        assert_eq!(
            monotonic_duration(),
            time::cycles_to_duration(ticks(), NOMINAL_TICKS_PER_SEC)
        );
    }
}
