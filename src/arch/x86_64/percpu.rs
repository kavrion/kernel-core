//! Per-CPU bookkeeping for the online APs.
//!
//! The kernel keeps the scheduler on the boot processor, but APs are brought
//! online into an interrupt-enabled idle loop so they can service IPIs (TLB
//! shootdown and the boot self-test). This module stores the APIC ID, online
//! state and per-CPU counters without allocating.

use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::apic::LocalApic;
use super::timer;

/// Maximum number of CPUs tracked by the kernel.
pub const MAX_CPUS: usize = 16;

/// One CPU slot.
pub struct CpuState {
    apic_id: AtomicU32,
    online: AtomicU8,
    ipi_count: AtomicU64,
    tlb_count: AtomicU64,
}

impl CpuState {
    const fn new() -> Self {
        Self {
            apic_id: AtomicU32::new(0),
            online: AtomicU8::new(0),
            ipi_count: AtomicU64::new(0),
            tlb_count: AtomicU64::new(0),
        }
    }

    /// Local APIC ID of this CPU.
    pub fn apic_id(&self) -> u32 {
        self.apic_id.load(Ordering::Acquire)
    }

    /// Whether the CPU reached the online idle loop.
    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Acquire) != 0
    }

    /// Number of fixed IPIs handled by this CPU.
    pub fn ipi_count(&self) -> u64 {
        self.ipi_count.load(Ordering::Relaxed)
    }

    /// Number of TLB shootdown IPIs handled by this CPU.
    pub fn tlb_count(&self) -> u64 {
        self.tlb_count.load(Ordering::Relaxed)
    }
}

static CPUS: [CpuState; MAX_CPUS] = [const { CpuState::new() }; MAX_CPUS];
static ONLINE: AtomicUsize = AtomicUsize::new(0);
static NEXT_AP: AtomicUsize = AtomicUsize::new(1);

/// Register the boot processor in slot 0.
pub fn register_bsp(apic_id: u32) {
    CPUS[0].apic_id.store(apic_id, Ordering::Release);
    if CPUS[0].online.swap(1, Ordering::AcqRel) == 0 {
        ONLINE.fetch_add(1, Ordering::AcqRel);
    }
}

/// Register an AP; returns its CPU index.
pub fn register_ap(apic_id: u32) -> Option<usize> {
    let index = NEXT_AP.fetch_add(1, Ordering::AcqRel);
    if index >= MAX_CPUS {
        return None;
    }
    CPUS[index].apic_id.store(apic_id, Ordering::Release);
    if CPUS[index].online.swap(1, Ordering::AcqRel) == 0 {
        ONLINE.fetch_add(1, Ordering::AcqRel);
    }
    Some(index)
}

/// Index of the calling CPU, matched by local APIC ID.
pub fn current_index() -> Option<usize> {
    let base = timer::apic_base();
    if base == 0 {
        return Some(0);
    }
    let id = LocalApic::new(base).id();
    for (index, cpu) in CPUS.iter().enumerate() {
        if cpu.is_online() && cpu.apic_id() == id {
            return Some(index);
        }
    }
    None
}

/// Number of online CPUs including the BSP.
pub fn online_count() -> usize {
    ONLINE.load(Ordering::Acquire)
}

/// Number of online APs (excluding the BSP).
pub fn online_aps() -> usize {
    online_count().saturating_sub(1)
}

/// Access one slot.
pub fn cpu(index: usize) -> Option<&'static CpuState> {
    CPUS.get(index)
}

/// Record a fixed IPI on the calling CPU.
pub fn record_ipi() {
    if let Some(cpu) = current_index().and_then(|index| CPUS.get(index)) {
        cpu.ipi_count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Record a TLB shootdown IPI on the calling CPU.
pub fn record_tlb() {
    if let Some(cpu) = current_index().and_then(|index| CPUS.get(index)) {
        cpu.tlb_count.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_bsp_and_ap() {
        register_bsp(7);
        assert!(cpu(0).unwrap().is_online());
        assert_eq!(cpu(0).unwrap().apic_id(), 7);
        let index = register_ap(9).unwrap();
        assert!(index >= 1);
        assert!(cpu(index).unwrap().is_online());
        assert!(online_count() >= 2);
    }
}
