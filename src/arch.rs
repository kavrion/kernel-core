//! Architecture abstraction.
//!
//! v1 targets x86_64. ARM64 is planned; code outside `arch/` must not assume
//! x86-specific details.

pub mod x86_64;

/// Initialize the current architecture.
///
/// On x86_64 this installs the GDT, TSS and IDT. Kept as the original entry
/// point for the boot sequence.
pub fn early_init() {
    x86_64::early_init();
}

/// Initialize the current architecture.
pub fn init() {
    x86_64::init();
}

/// Enable maskable interrupts on the current CPU.
pub fn enable_interrupts() {
    x86_64::enable_interrupts();
}

/// Disable maskable interrupts and return the previous state.
pub fn disable_interrupts() -> crate::irq::InterruptState {
    x86_64::disable_interrupts()
}
