//! Interrupt controller abstraction and interrupt masking.

/// Saved interrupt state.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InterruptState {
    pub flags: u64,
}

/// Disable interrupts and return the previous state.
pub fn disable() -> InterruptState {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let flags: u64;
        // SAFETY: `cli` is privileged and only executed in kernel context.
        unsafe {
            core::arch::asm!(
                "pushfq",
                "pop {}",
                "cli",
                out(reg) flags,
                options(nomem, preserves_flags)
            );
        }
        InterruptState { flags }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        InterruptState { flags: 0 }
    }
}

/// Enable interrupts.
pub fn enable() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: `sti` is privileged and only executed in kernel context.
        unsafe {
            core::arch::asm!("sti", options(nomem, nostack));
        }
    }
}

/// Restore a previously saved state.
pub fn restore(state: InterruptState) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        if state.flags & (1 << 9) != 0 {
            enable();
        } else {
            let _ = disable();
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = state;
    }
}

/// RAII interrupt guard.
pub struct IrqGuard {
    state: InterruptState,
}

impl IrqGuard {
    /// Disable interrupts for the guard's lifetime.
    pub fn new() -> Self {
        Self { state: disable() }
    }
}

impl Default for IrqGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for IrqGuard {
    fn drop(&mut self) {
        restore(self.state);
    }
}

/// Interrupt vector number.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IrqNumber(pub u32);

impl IrqNumber {
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Controller contract implemented by LAPIC/IOAPIC/GIC drivers.
pub trait InterruptController {
    fn enable(&self, irq: IrqNumber) -> crate::KernelResult<()>;
    fn disable(&self, irq: IrqNumber) -> crate::KernelResult<()>;
    fn ack(&self, irq: IrqNumber);
    fn eoi(&self, irq: IrqNumber);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irq_guard_is_noop_on_host() {
        {
            let _guard = IrqGuard::new();
        }
        assert_eq!(IrqNumber::new(32).get(), 32);
    }
}
