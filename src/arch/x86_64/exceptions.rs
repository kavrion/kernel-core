//! Exception entry stubs, the canonical interrupt frame, and dispatch.
//!
//! The assembly stubs are generated for all 32 architectural vectors. Vectors
//! whose CPU-pushed exception has an error code do not push a dummy; the rest
//! push zero so the frame has a uniform layout. The common stub saves the
//! general-purpose registers, calls [`exception_dispatch`], and returns with
//! `iretq`.
//!
//! [`InterruptFrame`] is the canonical kernel context. The native `syscall`
//! entry builds the same 22-word frame, so exceptions, IRQs and syscalls all
//! resume through one `iretq` path. This is what makes timer preemption
//! possible: an interrupted task keeps its real `rcx` and `r11` registers,
//! unlike the old `sysret` frame where they aliased RIP/RFLAGS, and the timer
//! hook can replace the whole frame to resume another task.

use core::sync::atomic::{AtomicUsize, Ordering};

/// Number of architectural exception vectors.
pub const EXCEPTION_COUNT: usize = 32;

/// Double fault (`#DF`), the only vector that uses IST1.
pub const DOUBLE_FAULT_VECTOR: u64 = 8;
/// Page fault (`#PF`).
pub const PAGE_FAULT_VECTOR: u64 = 14;

/// Ring-3 page-fault hook installed by the process layer.
///
/// The hook receives the canonical interrupt frame, the faulting linear
/// address (CR2) and the hardware error code, and returns the frame the
/// assembly restore path must resume. It resolves demand-paged mappings or
/// turns the fault into `SIGSEGV` delivery/termination; a kernel fault never
/// reaches it.
pub type PageFaultHook = fn(*mut InterruptFrame, u64, u64) -> *mut InterruptFrame;

/// Registered ring-3 page-fault hook, stored as a function address.
static PAGE_FAULT_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Ring-3 non-page-fault exception hook installed by the process layer.
///
/// Receives the canonical frame of a synchronous exception raised in ring 3
/// (`#GP`, `#UD`, `#BP`, `#DE`, ...) and converts it into signal delivery just
/// like the page-fault hook does. Kernel-mode exceptions never reach it.
pub type UserExceptionHook = fn(*mut InterruptFrame) -> *mut InterruptFrame;

/// Registered ring-3 non-page-fault exception hook.
static USER_EXCEPTION_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Install the ring-3 non-page-fault exception hook.
pub fn set_user_exception_hook(hook: UserExceptionHook) {
    USER_EXCEPTION_HOOK.store(hook as usize, Ordering::Release);
}

/// Install the ring-3 page-fault hook.
///
/// The hook must remain valid for the kernel lifetime. It is only called for
/// faults taken with `CS & 3 == 3`.
pub fn set_page_fault_hook(hook: PageFaultHook) {
    PAGE_FAULT_HOOK.store(hook as usize, Ordering::Release);
}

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

impl InterruptFrame {
    /// All-zero frame, valid because every field is a plain `u64`.
    pub const fn zeroed() -> Self {
        Self {
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            r11: 0,
            r10: 0,
            r9: 0,
            r8: 0,
            rbp: 0,
            rdi: 0,
            rsi: 0,
            rdx: 0,
            rcx: 0,
            rbx: 0,
            rax: 0,
            vector: 0,
            error_code: 0,
            rip: 0,
            cs: 0,
            rflags: 0,
            rsp: 0,
            ss: 0,
        }
    }

    /// Syscall number (`rax`).
    pub const fn number(&self) -> u64 {
        self.rax
    }

    /// Argument registers in Linux order: rdi, rsi, rdx, r10, r8, r9.
    pub const fn args(&self) -> [u64; 6] {
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9]
    }

    /// Store the signed syscall result in `rax`.
    pub fn set_result(&mut self, result: i64) {
        self.rax = result as u64;
    }

    /// User instruction pointer restored by `iretq`.
    pub const fn user_rip(&self) -> u64 {
        self.rip
    }

    /// User stack pointer restored by `iretq`.
    pub const fn user_rsp(&self) -> u64 {
        self.rsp
    }

    /// User flags restored by `iretq`.
    pub const fn user_rflags(&self) -> u64 {
        self.rflags
    }

    /// Whether the frame was interrupted in ring 3.
    pub const fn is_user(&self) -> bool {
        self.cs & 3 == 3
    }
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
    isr_noerr 32
    isr_noerr 128

isr_common:
    cld
    /* Re-establish RFLAGS.AC for kernel-mode user copies when SMAP is active;
       iretq restores the interrupted user RFLAGS afterwards. */
    pushfq
    or qword ptr [rsp], 0x40000
    popfq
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

    /* Save the interrupted FPU/SSE state before Rust can touch SSE. Ring-3
       entries use the user scratch, ring-0 entries the kernel scratch. CS is
       the 18th word of the canonical frame at this point. */
    mov rcx, [rsp + 144]
    test cl, 3
    jz 1f
    fxsave [rip + fpu_user_scratch]
    jmp 2f
1:
    fxsave [rip + fpu_kernel_scratch]
2:

    mov rdi, rsp
    mov rbx, rsp
    and rsp, -16
    call exception_dispatch

    mov rsp, rax
    /* Restore the destination FPU/SSE state. Ring 0 always uses the kernel
       scratch. A ring-3 int 0x80 (vector 128) has no scheduling and reloads
       the user scratch. A ring-3 timer frame (vector 32) was already restored
       by the process timer hook, which may have switched tasks. */
    mov rcx, [rsp + 144]
    test cl, 3
    jz 3f
    mov rcx, [rsp + 120]
    cmp rcx, 128
    je 4f
    jmp 5f
3:
    fxrstor [rip + fpu_kernel_scratch]
    jmp 5f
4:
    fxrstor [rip + fpu_user_scratch]
5:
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
    isr32 => 32,
    isr128 => 128,
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn stub_address(vector: usize) -> u64 {
    0x1000 + vector as u64
}

/// Common Rust exception entry called by the assembly stubs.
///
/// Returns the frame the assembly restore path must use. Exceptions that cannot
/// be recovered halt the CPU instead; the timer and `int 0x80` paths return the
/// (possibly replaced) frame.
///
/// # Safety
/// `frame` must point to a valid [`InterruptFrame`] built by `isr_common` and
/// must remain valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn exception_dispatch(
    frame: *mut InterruptFrame,
) -> *mut InterruptFrame {
    if frame.is_null() {
        halt_forever();
    }
    // SAFETY: the stub always pushes the vector and the CPU always pushes CS,
    // so those two fields are initialized for ring-0 and ring-3 entries. The
    // trailing `rsp`/`ss` fields only exist when the CPU changed privilege, so
    // no reference to the whole frame is formed until that is known.
    let vector = unsafe { core::ptr::addr_of!((*frame).vector).read() };
    match vector {
        DOUBLE_FAULT_VECTOR => double_fault(),
        PAGE_FAULT_VECTOR => {
            // SAFETY: CS is part of the CPU-pushed frame on every entry.
            let cs = unsafe { core::ptr::addr_of!((*frame).cs).read() };
            if cs & 3 == 3 {
                let address = PAGE_FAULT_HOOK.load(Ordering::Acquire);
                if address != 0 {
                    // SAFETY: `set_page_fault_hook` only stores this function
                    // pointer and the hook lives for the kernel lifetime.
                    let hook: PageFaultHook = unsafe { core::mem::transmute(address) };
                    // CR2 holds the faulting linear address; the CPU-pushed
                    // error code is the first field after the vector slot.
                    let fault_address = read_cr2();
                    // SAFETY: `frame` is non-null and was built by the stub;
                    // a ring-3 entry always has the full 22-word frame.
                    let error_code = unsafe { core::ptr::addr_of!((*frame).error_code).read() };
                    // The hook contract returns a frame the restore path can
                    // use; a ring-3 entry has the full 22-word frame.
                    return hook(frame, fault_address, error_code);
                }
            }
            page_fault()
        }
        32 => {
            super::timer::on_timer();
            // SAFETY: CS is part of the CPU-pushed frame on every entry.
            let cs = unsafe { core::ptr::addr_of!((*frame).cs).read() };
            if cs & 3 == 3 {
                // The hook decides whether the IRQ resumes the same task or
                // switches to another ring-3 process.
                // SAFETY: a ring-3 entry has the full 22-word frame, the
                // pointer is valid for this call, and the hook contract
                // requires returning a frame the assembly restore path can use.
                return unsafe { super::timer::run_hook(frame) };
            }
            frame
        }
        128 => {
            // SAFETY: CS is part of the CPU-pushed frame on every entry.
            let cs = unsafe { core::ptr::addr_of!((*frame).cs).read() };
            if cs & 3 == 3 {
                // SAFETY: a ring-3 `int 0x80` has the full 22-word frame and
                // `dispatch_int80` only touches the saved GPR slots.
                super::syscall::dispatch_int80(unsafe { &mut *frame });
            }
            frame
        }
        _ => {
            // Synchronous faults taken in ring 3 (#GP, #UD, #BP, #DE, ...)
            // are process signals on Linux, not kernel halts.
            let cs = unsafe { core::ptr::addr_of!((*frame).cs).read() };
            if cs & 3 == 3 {
                let address = USER_EXCEPTION_HOOK.load(Ordering::Acquire);
                if address != 0 {
                    // SAFETY: `set_user_exception_hook` only stores this
                    // function pointer and the hook lives for the kernel
                    // lifetime; `frame` is a valid stub-built frame.
                    let hook: UserExceptionHook = unsafe { core::mem::transmute(address) };
                    return hook(frame);
                }
            }
            unknown_exception()
        }
    }
}

fn double_fault() -> ! {
    halt_forever()
}

fn page_fault() -> ! {
    // CR2 holds the faulting linear address; keep the read so a debugger sees
    // it before the CPU is parked.
    let _address = read_cr2();
    halt_forever()
}

fn unknown_exception() -> ! {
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
    fn frame_accessors_and_user_check() {
        let mut frame = InterruptFrame::zeroed();
        frame.rax = 60;
        frame.rdi = 1;
        frame.rsi = 2;
        frame.rdx = 3;
        frame.r10 = 4;
        frame.r8 = 5;
        frame.r9 = 6;
        frame.rip = 0x0040_1234;
        frame.rsp = 0x007f_0000;
        frame.rflags = 0x202;
        frame.cs = super::super::gdt::USER_CODE_SELECTOR as u64;

        assert_eq!(frame.number(), 60);
        assert_eq!(frame.args(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(frame.user_rip(), 0x0040_1234);
        assert_eq!(frame.user_rsp(), 0x007f_0000);
        assert_eq!(frame.user_rflags(), 0x202);
        assert!(frame.is_user());

        frame.set_result(-38);
        assert_eq!(frame.rax, (-38i64) as u64);

        frame.cs = super::super::gdt::KERNEL_CODE_SELECTOR as u64;
        assert!(!frame.is_user());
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
        assert_ne!(stub_address(EXCEPTION_COUNT), 0, "timer vector");
        assert_eq!(stub_address(EXCEPTION_COUNT + 1), 0);
    }
}
