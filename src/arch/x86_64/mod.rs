//! x86_64 CPU bring-up: GDT, TSS, IDT and exception entry.
//!
//! The descriptor tables are built at runtime because the TSS descriptor needs
//! the address of the static TSS. Table loading (`lgdt`/`lidt`/`ltr`) is
//! privileged and only compiled for bare-metal targets; host tests exercise
//! the descriptor/layout logic and never execute those instructions.

pub mod apic;
pub mod clock;
pub mod cpuid;
pub mod crash;
pub mod exceptions;
pub mod gdt;
pub mod hardening;
pub mod idt;
pub mod ipi;
pub mod msi;
pub mod percpu;
pub mod port;
pub mod smp;
pub mod syscall;
pub mod timer;
pub mod tss;
pub mod user;

/// Interrupt-mask primitives for this architecture.
pub mod interrupts {
    pub use crate::irq::{InterruptState, disable, enable, restore};
}

use crate::sync::Once;

pub use exceptions::{
    DOUBLE_FAULT_VECTOR, EXCEPTION_COUNT, InterruptFrame, PAGE_FAULT_VECTOR, exception_name,
    has_error_code,
};
pub use gdt::{
    GDT_ENTRY_COUNT, GdtEntry, GdtTable, KERNEL_CODE_SELECTOR, KERNEL_DATA_SELECTOR, TSS_SELECTOR,
    USER_CODE_SELECTOR, USER_DATA_SELECTOR,
};
pub use timer::{TIMER_VECTOR, ticks, wait_ticks};

/// Start of the kernel half of the address space.
pub const KERNEL_BASE: u64 = 0xffff_8000_0000_0000;
/// Highest userspace address.
pub const USER_TOP: u64 = 0x0000_7fff_ffff_ffff;
/// Page size.
pub const PAGE_SIZE: usize = 4096;
/// Number of page-table levels.
pub const PAGE_TABLE_LEVELS: usize = 4;

static INIT: Once = Once::new();

/// Initialize the per-CPU architectural state on the boot processor.
///
/// Installs the GDT (including the TSS descriptor), loads the task register,
/// installs the IDT and enables FXSAVE/FXRSTOR for the per-task FPU state.
/// Interrupts are masked for the duration of the setup and restored afterwards.
/// Safe to call more than once.
pub fn init() {
    INIT.call_once(|| {
        let _state = interrupts::disable();
        tss::init();
        gdt::init(tss::base(), tss::limit());
        tss::load();
        idt::init();
        // Enable EFER.NXE, CR0.WP and CPU-supported SMEP/SMAP before paging
        // and user copies. The FPU setup below preserves unrelated CR0/CR4
        // bits.
        hardening::enable_memory_protections();
        // FXSAVE/FXRSTOR must be enabled before the first ring-3 entry and
        // before any interrupt stub saves SSE state.
        crate::fpu::init();
        // Seed the kernel CSPRNG with RDRAND/RDSEED when present; timing
        // samples are always mixed as a zero-credit fallback.
        crate::rand::init_early();
        // Keep IRQs disabled: the kernel enables them only after the APIC/timer
        // handlers are installed. Enabling them here would take vectors 32-255
        // with an empty IDT.
    });
}

/// Early boot alias kept for the original architecture entry point.
pub fn early_init() {
    init();
}

/// Enable maskable interrupts on the current CPU.
pub fn enable_interrupts() {
    interrupts::enable();
}

/// Disable maskable interrupts and return the previous state.
pub fn disable_interrupts() -> interrupts::InterruptState {
    interrupts::disable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_builds_tables_without_privileged_instructions() {
        init();
        init();

        assert!(gdt::is_initialized());
        assert_ne!(tss::rsp0(), 0);
        assert_ne!(tss::ist1(), 0);

        let double_fault = idt::entry(DOUBLE_FAULT_VECTOR as usize).expect("vector 8");
        assert!(double_fault.is_present());
        assert_eq!(double_fault.ist(), 1);
        assert_eq!(double_fault.selector(), KERNEL_CODE_SELECTOR);

        let page_fault = idt::entry(PAGE_FAULT_VECTOR as usize).expect("vector 14");
        assert!(page_fault.is_present());
        assert_eq!(page_fault.ist(), 0);
    }

    #[test]
    fn constants_are_consistent() {
        let kernel_base = KERNEL_BASE;
        let user_top = USER_TOP;
        assert_eq!(kernel_base, 0xffff_8000_0000_0000);
        assert!(user_top < kernel_base);
        assert_eq!(PAGE_SIZE, crate::mem::PAGE_SIZE);
        assert_eq!(PAGE_TABLE_LEVELS, 4);
    }
}
