//! MSI/MSI-X vector dispatch.
//!
//! MSI-X devices deliver a message to the local APIC; the APIC raises the
//! programmed vector. Vectors `0x50..0x60` are reserved for MSI handlers and
//! all share one interrupt-gate stub. The stub saves the general-purpose
//! registers and the FPU/SSE state, calls [`handle_interrupt`], restores them
//! and returns with `iretq`.
//!
//! The in-service vector is read from the local APIC ISR instead of being
//! pushed by sixteen separate stubs. Interrupt gates clear `IF`, so no nested
//! interrupt can replace the ISR entry before the handler reads it.

use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{KernelError, KernelResult};

use super::apic::LocalApic;
use super::timer;

/// First vector reserved for MSI handlers.
pub const MSI_VECTOR_BASE: u8 = 0x50;
/// Number of vectors reserved for MSI handlers.
pub const MSI_VECTOR_COUNT: usize = 16;
/// First vector outside the MSI window.
pub const MSI_VECTOR_END: u8 = MSI_VECTOR_BASE + MSI_VECTOR_COUNT as u8;

static HANDLERS: [AtomicUsize; MSI_VECTOR_COUNT] =
    [const { AtomicUsize::new(0) }; MSI_VECTOR_COUNT];

/// Whether `vector` belongs to the MSI window.
pub const fn is_msi_vector(vector: u8) -> bool {
    vector >= MSI_VECTOR_BASE && vector < MSI_VECTOR_END
}

/// Address of the shared MSI interrupt-gate stub.
pub fn stub_address() -> u64 {
    core::ptr::addr_of!(msi_stub) as u64
}

/// Register a handler for one MSI vector.
///
/// Handlers run with interrupts disabled and must not use the FPU/SSE state
/// beyond what the stub saves, sleep or take unbounded locks.
pub fn register(vector: u8, handler: fn()) -> KernelResult<()> {
    if !is_msi_vector(vector) {
        return Err(KernelError::InvalidArgument);
    }
    let index = usize::from(vector - MSI_VECTOR_BASE);
    HANDLERS[index]
        .compare_exchange(0, handler as usize, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| ())
        .map_err(|_| KernelError::Busy)
}

/// Remove a handler previously installed with [`register`].
pub fn unregister(vector: u8) {
    if is_msi_vector(vector) {
        HANDLERS[usize::from(vector - MSI_VECTOR_BASE)].store(0, Ordering::Release);
    }
}

/// Run the handler registered for `vector`, if any.
pub fn dispatch(vector: u8) {
    if !is_msi_vector(vector) {
        return;
    }
    let address = HANDLERS[usize::from(vector - MSI_VECTOR_BASE)].load(Ordering::Acquire);
    if address == 0 {
        return;
    }
    // SAFETY: `register` only stores addresses produced by `handler as usize`
    // for `fn()` items with the default Rust ABI, and `unregister` restores 0.
    let handler: fn() = unsafe { core::mem::transmute(address) };
    handler();
}

/// Retrieve the vector currently in service and run its handler, then EOI.
///
/// This is called from the assembly stub with the interrupted state saved.
#[unsafe(no_mangle)]
pub extern "C" fn handle_interrupt() {
    let base = timer::apic_base();
    if base == 0 {
        return;
    }
    let apic = LocalApic::new(base);
    if let Some(vector) = apic.in_service_vector() {
        if is_msi_vector(vector) {
            dispatch(vector);
        } else {
            super::ipi::dispatch(vector);
        }
    }
    apic.eoi();
}

core::arch::global_asm!(
    r#"
    .global msi_stub
msi_stub:
    push 0
    push 0
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    sub rsp, 512
    fxsave [rsp]

    mov rbp, rsp
    and rsp, -16
    call {handler}
    mov rsp, rbp

    fxrstor [rsp]
    add rsp, 512

    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    iretq
    "#,
    handler = sym handle_interrupt,
);

unsafe extern "C" {
    static msi_stub: u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn handler() {
        TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn vector_window_is_bounded() {
        assert!(is_msi_vector(0x50));
        assert!(is_msi_vector(0x5f));
        assert!(!is_msi_vector(0x4f));
        assert!(!is_msi_vector(0x60));
    }

    #[test]
    fn register_and_dispatch() {
        let vector = 0x5e;
        unregister(vector);
        register(vector, handler).unwrap();
        dispatch(vector);
        assert_eq!(TEST_COUNTER.load(Ordering::Relaxed), 1);
        unregister(vector);
        dispatch(vector);
        assert_eq!(TEST_COUNTER.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn rejects_out_of_window_vector() {
        assert_eq!(register(0x40, handler), Err(KernelError::InvalidArgument));
    }

    #[test]
    fn rejects_duplicate_handler() {
        let vector = 0x5d;
        unregister(vector);
        register(vector, handler).unwrap();
        assert_eq!(register(vector, handler), Err(KernelError::Busy));
        unregister(vector);
    }
}
