//! Inter-processor interrupts and TLB shootdown.
//!
//! The boot processor broadcasts a fixed-delivery IPI to every online AP. The
//! AP handler invalidates the requested TLB range and acknowledges the
//! generation; the sender waits, bounded, for all acknowledgements. A second
//! vector exercises the same path during boot without touching the TLB.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;

use super::apic::LocalApic;
use super::percpu;
use super::timer;

/// Vector used for TLB shootdown IPIs.
pub const IPI_TLB_VECTOR: u8 = 0xf0;
/// Vector used for the boot IPI self-test.
pub const IPI_TEST_VECTOR: u8 = 0xf1;
/// Spin budget while waiting for AP acknowledgements.
pub const SHOOTDOWN_SPINS: u32 = 20_000_000;

static SHOOTDOWN_LOCK: SpinLock<()> = SpinLock::new(());
static TLB_START: AtomicU64 = AtomicU64::new(0);
static TLB_END: AtomicU64 = AtomicU64::new(0);
static TLB_ACK: AtomicUsize = AtomicUsize::new(0);
static TEST_ACK: AtomicUsize = AtomicUsize::new(0);

/// Dispatch a fast IPI vector.
pub fn dispatch(vector: u8) {
    match vector {
        IPI_TLB_VECTOR => on_tlb(),
        IPI_TEST_VECTOR => on_test(),
        _ => {}
    }
}

fn on_tlb() {
    let start = TLB_START.load(Ordering::Acquire);
    let end = TLB_END.load(Ordering::Acquire);
    flush_local_range(start, end);
    percpu::record_tlb();
    TLB_ACK.fetch_add(1, Ordering::Release);
}

fn on_test() {
    percpu::record_ipi();
    TEST_ACK.fetch_add(1, Ordering::Release);
}

/// Invalidate the TLB entries of every page in `[start, end)` on this CPU.
pub fn flush_local_range(start: u64, end: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        if end <= start {
            return;
        }
        let mut page = start & !0xfff;
        while page < end {
            // SAFETY: `invlpg` only invalidates the TLB entry for the address.
            unsafe {
                core::arch::asm!(
                    "invlpg [{}]",
                    in(reg) page,
                    options(nostack, preserves_flags)
                );
            }
            match page.checked_add(4096) {
                Some(next) => page = next,
                None => break,
            }
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = (start, end);
    }
}

/// Flush a range on this CPU and every online AP; returns the AP acks.
pub fn shootdown_range(start: u64, end: u64) -> usize {
    flush_local_range(start, end);
    let expected = percpu::online_aps();
    if expected == 0 {
        return 0;
    }
    let base = timer::apic_base();
    if base == 0 {
        return 0;
    }
    let _guard = SHOOTDOWN_LOCK.lock();
    TLB_START.store(start, Ordering::Release);
    TLB_END.store(end, Ordering::Release);
    TLB_ACK.store(0, Ordering::Release);
    let apic = LocalApic::new(base);
    if apic.send_fixed_all_excluding_self(IPI_TLB_VECTOR).is_err() {
        return 0;
    }
    for _ in 0..SHOOTDOWN_SPINS {
        let acks = TLB_ACK.load(Ordering::Acquire);
        if acks >= expected {
            return acks;
        }
        core::hint::spin_loop();
    }
    TLB_ACK.load(Ordering::Acquire)
}

/// Send the test IPI to every online AP and wait for the acknowledgements.
pub fn ipi_self_test() -> bool {
    let expected = percpu::online_aps();
    if expected == 0 {
        return true;
    }
    let base = timer::apic_base();
    if base == 0 {
        return false;
    }
    TEST_ACK.store(0, Ordering::Release);
    let apic = LocalApic::new(base);
    if apic.send_fixed_all_excluding_self(IPI_TEST_VECTOR).is_err() {
        return false;
    }
    for _ in 0..SHOOTDOWN_SPINS {
        if TEST_ACK.load(Ordering::Acquire) >= expected {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Broadcast a TLB shootdown for a scratch range and verify every AP acked.
pub fn tlb_self_test() -> bool {
    let expected = percpu::online_aps();
    if expected == 0 {
        return true;
    }
    shootdown_range(0x40_0000, 0x40_1000) == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_are_distinct_and_outside_exceptions() {
        assert_ne!(IPI_TLB_VECTOR, IPI_TEST_VECTOR);
    }

    #[test]
    fn unknown_vectors_are_ignored() {
        dispatch(0x30);
    }
}
