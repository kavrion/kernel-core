//! Exception entry stubs, the interrupt frame, and exception dispatch.
//!
//! The assembly stubs are generated for all 32 architectural vectors. Vectors
//! whose CPU-pushed exception has an error code do not push a dummy; the rest
//! push zero so the frame has a uniform layout. The common stub saves the
//! general-purpose registers, calls [`exception_dispatch`], and returns with
//! `iretq`.

/// Number of architectural exception vectors.
pub const EXCEPTION_COUNT: usize = 32;

/// Double fault (`#DF`), the only vector that uses IST1.
pub const DOUBLE_FAULT_VECTOR: u64 = 8;
/// Page fault (`#PF`).
pub const PAGE_FAULT_VECTOR: u64 = 14;

/// Register and interrupt frame pushed by the entry stubs.
///
/// Field order matches the stack from the lowest to the highest address after
/// the register pushes in `isr_common`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

/// Human-readable name for an architectural exception vector.
pub const fn exception_name(vector: u64) -> &'static str {
    match vector {
        0 => "divide error",
        1 => "debug",
        2 => "non-maskable interrupt",
        3 => "breakpoint",
        4 => "overflow",
        5 => "bound range exceeded",
        6 => "invalid opcode",
        7 => "device not available",
        8 => "double fault",
        9 => "coprocessor segment overrun",
        10 => "invalid TSS",
        11 => "segment not present",
        12 => "stack-segment fault",
        13 => "general protection fault",
        14 => "page fault",
        15 => "reserved",
        16 => "x87 floating-point exception",
        17 => "alignment check",
        18 => "machine check",
        19 => "SIMD floating-point exception",
        20 => "virtualization exception",
        21 => "control protection exception",
        22..=31 => "reserved",
        _ => "unknown exception",
    }
}

/// Whether the CPU pushes an error code for `vector`.
pub const fn has_error_code(vector: u64) -> bool {
    matches!(vector, 8 | 10 | 11 | 12 | 13 | 14 | 17 | 21 | 29 | 30)
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .text

    .macro isr_noerr vector
    .global isr\vector
isr\vector:
    push 0
    push \vector
    jmp isr_common
    .endm

    .macro isr_err vector
    .global isr\vector
isr\vector:
    push \vector
    jmp isr_common
    .endm

    isr_noerr 0
    isr_noerr 1
    isr_noerr 2
    isr_noerr 3
    isr_noerr 4
    isr_noerr 5
    isr_noerr 6
    isr_noerr 7
    isr_err   8
    isr_noerr 9
    isr_err   10
    isr_err   11
    isr_err   12
    isr_err   13
    isr_err   14
    isr_noerr 15
    isr_noerr 16
    isr_err   17
    isr_noerr 18
    isr_noerr 19
    isr_noerr 20
    isr_err   21
    isr_noerr 22
    isr_noerr 23
    isr_noerr 24
    isr_noerr 25
    isr_noerr 26
    isr_noerr 27
    isr_noerr 28
    isr_err   29
    isr_err   30
    isr_noerr 31

isr_common:
    cld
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

    mov rdi, rsp
    mov rbx, rsp
    and rsp, -16
    call exception_dispatch

    mov rsp, rbx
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
    "#
);

#[cfg(target_arch = "x86_64")]
macro_rules! declare_exception_stubs {
    ($($name:ident => $vector:literal),+ $(,)?) => {
        // SAFETY: each symbol is defined by the `global_asm!` block above as a
        // code label; declaring it as a `u8` static lets Rust take its address.
        unsafe extern "C" {
            $(static $name: u8;)+
        }

        pub(crate) fn stub_address(vector: usize) -> u64 {
            match vector {
                $($vector => core::ptr::addr_of!($name) as u64,)+
                _ => 0,
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
declare_exception_stubs! {
    isr0 => 0,
    isr1 => 1,
    isr2 => 2,
    isr3 => 3,
    isr4 => 4,
    isr5 => 5,
    isr6 => 6,
    isr7 => 7,
    isr8 => 8,
    isr9 => 9,
    isr10 => 10,
    isr11 => 11,
    isr12 => 12,
    isr13 => 13,
    isr14 => 14,
    isr15 => 15,
    isr16 => 16,
    isr17 => 17,
    isr18 => 18,
    isr19 => 19,
    isr20 => 20,
    isr21 => 21,
    isr22 => 22,
    isr23 => 23,
    isr24 => 24,
    isr25 => 25,
    isr26 => 26,
    isr27 => 27,
    isr28 => 28,
    isr29 => 29,
    isr30 => 30,
    isr31 => 31,
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn stub_address(vector: usize) -> u64 {
    0x1000 + vector as u64
}

/// Common Rust exception entry called by the assembly stubs.
///
/// # Safety
/// `frame` must point to a valid [`InterruptFrame`] built by `isr_common` and
/// must remain valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn exception_dispatch(frame: *mut InterruptFrame) {
    if frame.is_null() {
        halt_forever();
    }
    // SAFETY: the caller guarantees a valid frame; the stub constructs it on
    // the interrupted stack and passes its address in RDI.
    let frame = unsafe { &*frame };
    match frame.vector {
        DOUBLE_FAULT_VECTOR => double_fault(frame),
        PAGE_FAULT_VECTOR => page_fault(frame),
        _ => unknown_exception(frame),
    }
}

fn double_fault(_frame: &InterruptFrame) -> ! {
    halt_forever()
}

fn page_fault(_frame: &InterruptFrame) -> ! {
    // CR2 holds the faulting linear address; keep the read so a debugger sees
    // it before the CPU is parked.
    let _address = read_cr2();
    halt_forever()
}

fn unknown_exception(_frame: &InterruptFrame) -> ! {
    halt_forever()
}

fn halt_forever() -> ! {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    loop {
        // SAFETY: `cli`/`hlt` are privileged kernel instructions. Disabling
        // interrupts before halting prevents a wake-up storm.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack));
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(all(target_arch = "x86_64", not(test)))]
fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: reading CR2 has no side effects and is privileged.
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

#[cfg(not(all(target_arch = "x86_64", not(test))))]
fn read_cr2() -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    #[test]
    fn interrupt_frame_layout() {
        assert_eq!(size_of::<InterruptFrame>(), 22 * 8);
        assert_eq!(offset_of!(InterruptFrame, r15), 0);
        assert_eq!(offset_of!(InterruptFrame, rax), 14 * 8);
        assert_eq!(offset_of!(InterruptFrame, vector), 15 * 8);
        assert_eq!(offset_of!(InterruptFrame, error_code), 16 * 8);
        assert_eq!(offset_of!(InterruptFrame, rip), 17 * 8);
        assert_eq!(offset_of!(InterruptFrame, cs), 18 * 8);
        assert_eq!(offset_of!(InterruptFrame, rflags), 19 * 8);
        assert_eq!(offset_of!(InterruptFrame, rsp), 20 * 8);
        assert_eq!(offset_of!(InterruptFrame, ss), 21 * 8);
    }

    #[test]
    fn names_and_error_codes() {
        assert_eq!(exception_name(0), "divide error");
        assert_eq!(exception_name(8), "double fault");
        assert_eq!(exception_name(13), "general protection fault");
        assert_eq!(exception_name(14), "page fault");
        assert_eq!(exception_name(31), "reserved");
        assert_eq!(exception_name(32), "unknown exception");
        assert_eq!(exception_name(255), "unknown exception");

        for vector in [8, 10, 11, 12, 13, 14, 17, 21, 29, 30] {
            assert!(has_error_code(vector), "vector {vector}");
        }
        assert!(!has_error_code(0));
        assert!(!has_error_code(31));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn stubs_are_distinct_and_present() {
        for vector in 0..EXCEPTION_COUNT {
            let address = stub_address(vector);
            assert_ne!(address, 0, "vector {vector}");
            if vector > 0 {
                assert_ne!(address, stub_address(vector - 1), "vector {vector}");
            }
        }
        assert_eq!(stub_address(EXCEPTION_COUNT), 0);
    }
}
