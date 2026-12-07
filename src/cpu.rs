//! CPU primitives.

use crate::arch;

/// Logical CPU identifier.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CpuId(pub u32);

impl CpuId {
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Current CPU. SMP support replaces this with a per-CPU lookup.
pub fn current() -> CpuId {
    CpuId(0)
}

/// Halt the CPU until the next interrupt.
pub fn halt() {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `hlt` is privileged and only executed in kernel context.
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        core::hint::spin_loop();
    }
}

/// Read the timestamp counter.
pub fn rdtsc() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let lo: u32;
        let hi: u32;
        // SAFETY: `rdtsc` is unprivileged and has no memory side effects.
        unsafe {
            core::arch::asm!(
                "rdtsc",
                out("eax") lo,
                out("edx") hi,
                options(nomem, nostack, preserves_flags)
            );
        }
        ((hi as u64) << 32) | lo as u64
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Read the current stack pointer.
pub fn read_rsp() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let value: u64;
        // SAFETY: reading RSP has no side effects and is unprivileged.
        unsafe {
            core::arch::asm!("mov {}, rsp", out(reg) value, options(nomem, nostack, preserves_flags));
        }
        value
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Read CR3 (current page table root).
pub fn read_cr3() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let value: u64;
        // SAFETY: reading CR3 has no side effects.
        unsafe {
            core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
        }
        value
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Write CR3 (switch address space).
///
/// # Safety
/// `value` must be a valid, page-aligned PML4 physical address.
pub unsafe fn write_cr3(value: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: the caller guarantees a valid PML4.
        unsafe {
            core::arch::asm!("mov cr3, {}", in(reg) value, options(nostack, preserves_flags));
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = value;
    }
}

/// CPU feature flags relevant to the kernel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuFeatures {
    pub nx: bool,
    pub smep: bool,
    pub smap: bool,
    pub fsgsbase: bool,
    pub invariant_tsc: bool,
    pub x2apic: bool,
}

impl CpuFeatures {
    /// Feature detection placeholder; CPUID parsing lands in F0.
    pub fn detect() -> Self {
        Self::default()
    }

    pub fn has_memory_protections(&self) -> bool {
        self.nx && self.smep && self.smap
    }
}

/// Address-space base for the current CPU.
pub const fn kernel_base() -> u64 {
    arch::x86_64::KERNEL_BASE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_id_and_features() {
        assert_eq!(current().get(), 0);
        let f = CpuFeatures::detect();
        assert!(!f.has_memory_protections());
    }

    #[test]
    fn cr3_is_readable() {
        let _ = read_cr3();
    }
}
