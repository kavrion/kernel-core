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

/// Whether maskable interrupts are enabled (RFLAGS.IF).
pub fn interrupts_enabled() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let flags: u64;
        // SAFETY: pushfq is unprivileged and has no memory side effects.
        unsafe {
            core::arch::asm!("pushfq", "pop {}", out(reg) flags, options(nomem, nostack, preserves_flags));
        }
        flags & (1 << 9) != 0
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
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

/// MSR holding the user FS base (`IA32_FS_BASE`).
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_FS_BASE: u32 = 0xc000_0100;

/// Read the user FS base (TLS pointer) from `IA32_FS_BASE`.
///
/// Host builds return 0: the MSR only exists on bare metal.
pub fn read_fs_base() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: `rdmsr` is privileged, executes at CPL0 and only reads an
        // architectural MSR with no side effects.
        unsafe { read_msr(MSR_FS_BASE) }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Write the user FS base (TLS pointer) to `IA32_FS_BASE`.
///
/// Host builds ignore the value: the MSR only exists on bare metal.
pub fn write_fs_base(base: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: `wrmsr` is privileged and executes at CPL0. The FS base is a
        // free-form 64-bit canonical address chosen by the process; the MSR
        // accepts any value.
        unsafe { write_msr(MSR_FS_BASE, base) }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = base;
    }
}

/// Switch to an address space built by the paging code.
///
/// `root` must be a 4 KiB-aligned PML4 produced by
/// [`crate::paging::PageTableBuilder`] or [`crate::paging::clone_user_window`],
/// so it keeps the kernel image, the current stacks, the direct map and every
/// kernel static mapped. The alignment and non-zero checks here are defensive;
/// the mapping contract is the caller's responsibility. Host builds ignore the
/// switch.
pub fn switch_address_space(root: crate::mem::Frame) -> crate::KernelResult<()> {
    let value = root.start().get();
    if value == 0 || !value.is_multiple_of(crate::mem::PAGE_SIZE as u64) {
        return Err(crate::KernelError::InvalidArgument);
    }
    // SAFETY: the caller contract restricts `root` to address spaces built by
    // the paging code, which keep the current execution context reachable.
    unsafe {
        write_cr3(value);
    }
    Ok(())
}

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: `rdmsr` reads the MSR selected by ECX into EDX:EAX. Reading an
    // architectural MSR has no side effects.
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | low as u64
}

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: `wrmsr` writes EDX:EAX into the MSR selected by ECX. The caller
    // only passes architectural MSRs with valid values for the current CPU.
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags)
        );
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

    #[test]
    fn fs_base_access_is_a_no_op_on_host() {
        assert_eq!(read_fs_base(), 0);
        write_fs_base(0x1234_5678_9abc_def0);
        assert_eq!(read_fs_base(), 0);
    }

    #[test]
    fn switch_address_space_rejects_invalid_roots() {
        use crate::mem::{Frame, PhysAddr};
        assert_eq!(
            switch_address_space(Frame::default()),
            Err(crate::KernelError::InvalidArgument)
        );
        assert_eq!(
            switch_address_space(Frame(PhysAddr::new(0x1234))),
            Err(crate::KernelError::InvalidArgument)
        );
        // Host builds do not touch CR3, so a valid root is a no-op.
        assert_eq!(switch_address_space(Frame::from_number(0x100)), Ok(()));
    }
}
