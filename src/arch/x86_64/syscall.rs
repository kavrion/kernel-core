//! System call entry: native `syscall` plus the legacy `int 0x80` bridge.
//!
//! The native path follows the Linux x86_64 ABI: the number is in `rax`, the
//! arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8` and `r9`, and the result is
//! returned in `rax`. [`init`] prepares the per-CPU GS area, the static kernel
//! stack, and (on bare metal) programs the MSRs used by the entry stub.
//!
//! The entry builds the canonical [`InterruptFrame`] (22 words) and resumes
//! with `iretq`, exactly like [`super::exceptions::exception_dispatch`]. Using
//! one return path keeps the real `rcx`/`r11` registers of an interrupted task
//! instead of aliasing them with RIP/RFLAGS as `sysret` did, which is the
//! prerequisite for timer preemption.
//!
//! The `int 0x80` gate is kept for the L0 fixture. It calls the same registered
//! handler with the i386-style registers (`rax` = number, `rbx`/`rcx`/`rdx` =
//! arguments) and falls back to the original console behavior when no handler
//! has been registered.

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};

use kernel_abi::Errno;

use super::exceptions::InterruptFrame;
use super::gdt::{USER_CODE_SELECTOR, USER_DATA_SELECTOR};
use crate::sync::{Once, SpinLock};

/// Start of the low user virtual window.
pub const USER_BASE: u64 = 0x0040_0000;
/// End of the low user virtual window (1 GiB).
///
/// Fixed-address `ET_EXEC` binaries such as GCC's `cc1` (~54 MiB) and their
/// `brk` need more than the original 4 MiB; the window uses the full first
/// PDPT slot (1 GiB) so `malloc`/`brk` of large compilers (rustc-LLVM, C++),
/// including high-`ET_DYN` mains that keep `brk = USER_BASE`, has headroom
/// without changing the page-table depth. The high region at
/// [`crate::user_space::USER_HIGH_BASE`] remains the primary address space
/// for PIE/anonymous mappings.
pub const USER_LIMIT: u64 = 0x4000_0000;

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_EXIT: u64 = 60;

/// Size of the static kernel stack used by the native syscall entry.
pub const SYSCALL_STACK_SIZE: usize = 16 * 1024;

/// `STAR` value for this GDT.
///
/// Bits 47..32 hold the ring-0 code selector (`0x08`); bits 63..48 hold the
/// ring-0 data selector (`0x10`). The CPU uses the low half when `syscall`
/// enters the kernel. The high half (which `sysret` would use to derive user
/// selectors) is kept consistent but is no longer the return path.
pub const STAR_VALUE: u64 = (0x10 << 48) | (0x08 << 32);

/// `FMASK` value programmed on bare metal.
///
/// This is the mask used by Linux-style x86_64 syscall setup (`0x257fd5`). It
/// clears TF, IF, DF, IOPL, NT, RF, AC and ID on entry, so the kernel starts
/// with interrupts and the trap/direction flags masked. Bits that are not
/// defined by the ABI are harmless in `FMASK`: the CPU only clears them.
pub const FMASK_VALUE: u64 = 0x0025_7fd5;

/// Initial user `RFLAGS` for a program entered through `iretq`.
///
/// Bit 1 is reserved and must stay set; bit 9 (IF) enables interrupts.
const USER_RFLAGS_IF: u64 = 0x202;

/// Signature of the registered syscall handler.
pub type SyscallHandler = fn(u64, u64, u64, u64, u64, u64, u64) -> i64;

/// Signature of the hook invoked on the way out of the native syscall entry.
///
/// The hook receives the frame whose `rax` already holds the handler result and
/// returns the frame the assembly stub must resume from. Returning a different
/// frame lets the scheduler switch tasks before `iretq`.
pub type SyscallExitHook = fn(*mut InterruptFrame) -> *mut InterruptFrame;

/// Registered handler; zero means "none".
static HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Registered exit hook; zero means identity.
static EXIT_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Frame currently inside the dispatcher; zero outside a syscall.
static CURRENT_FRAME: AtomicUsize = AtomicUsize::new(0);

/// Serializes Rust access to the mutable part of the GS area.
static STACK_LOCK: SpinLock<()> = SpinLock::new(());

/// Register the handler used by both the native entry and the `int 0x80`
/// bridge. Passing a function pointer replaces any previous handler.
pub fn set_handler(handler: SyscallHandler) {
    HANDLER.store(handler as usize, Ordering::Release);
}

/// Register the hook invoked after the handler result is stored in `rax`.
///
/// Passing a function pointer replaces any previous hook. The default is the
/// identity: the native entry resumes from the frame it built.
pub fn set_exit_hook(hook: SyscallExitHook) {
    EXIT_HOOK.store(hook as usize, Ordering::Release);
}

/// Frame being dispatched, or `None` outside the native syscall entry.
///
/// The pointer is valid only while `current_frame()` returns `Some`; it is
/// cleared before the assembly stub resumes user mode.
pub fn current_frame() -> Option<*mut InterruptFrame> {
    let raw = CURRENT_FRAME.load(Ordering::Acquire);
    if raw == 0 {
        None
    } else {
        Some(raw as *mut InterruptFrame)
    }
}

/// Per-CPU area addressed through `GS` after the entry `swapgs`.
///
/// Offset 0 holds the user stack pointer saved on entry; offset 8 holds the
/// kernel stack top. The assembly stub reads and writes these fields directly.
#[repr(C)]
struct SyscallArea {
    user_rsp: UnsafeCell<u64>,
    kernel_rsp: u64,
}

#[repr(C, align(16))]
struct SyscallAreaStorage(UnsafeCell<SyscallArea>);

// SAFETY: the area has static lifetime. Rust only initializes it while `Once`
// excludes concurrent callers and never reads `user_rsp` outside host tests;
// the CPU assembly stub writes `user_rsp` and reads `kernel_rsp` during a
// syscall. No Rust reference to the area survives a syscall.
unsafe impl Sync for SyscallAreaStorage {}

static SYSCALL_AREA: SyscallAreaStorage = SyscallAreaStorage(UnsafeCell::new(SyscallArea {
    user_rsp: UnsafeCell::new(0),
    kernel_rsp: 0,
}));

#[repr(C, align(16))]
struct SyscallStack(UnsafeCell<[u8; SYSCALL_STACK_SIZE]>);

// SAFETY: the bytes are only used by the CPU as a stack. Rust never reads or
// writes them, so there is nothing to synchronize.
unsafe impl Sync for SyscallStack {}

static SYSCALL_STACK: SyscallStack = SyscallStack(UnsafeCell::new([0; SYSCALL_STACK_SIZE]));

/// Number of stacks in the static early child process pool.
///
/// The early layout assigns the static syscall stack to slot 0 (PID 1) and one
/// pool stack to each early child slot `1..=CHILD_STACK_COUNT`. The full
/// scheduler in `kernel` heap-allocates a private 128 KiB stack lazily for
/// every slot up to [`CHILD_STACK_PROCESS_LIMIT`]; this fixed pool stays small
/// as a fallback for the early entry instead of scaling the static BSS with
/// the process table. Callers must treat [`child_stack_top`] returning `None`
/// (index `>= CHILD_STACK_COUNT`) as a normal out-of-range condition.
pub const CHILD_STACK_COUNT: usize = 31;
/// Maximum number of process slots the scheduler supports, including PID 1.
///
/// Must stay in sync with `kernel::process::MAX_PROCESSES` (256 slots); the
/// assert in both crates enforces the match. Only `CHILD_STACK_COUNT` of the
/// child slots have a static early stack; the rest are heap-backed.
pub const CHILD_STACK_PROCESS_LIMIT: usize = 256;
/// Size of each child process kernel stack.
pub const CHILD_STACK_SIZE: usize = 16 * 1024;

const _: () = assert!(CHILD_STACK_PROCESS_LIMIT > CHILD_STACK_COUNT);
const _: () = assert!(CHILD_STACK_PROCESS_LIMIT >= 128);

#[repr(C, align(16))]
struct ChildStack(UnsafeCell<[u8; CHILD_STACK_SIZE]>);

// SAFETY: the bytes are only used by the CPU as a stack. Rust never reads or
// writes them, so there is nothing to synchronize; `UnsafeCell` keeps the pool
// in writable memory instead of read-only `.rodata`.
unsafe impl Sync for ChildStack {}

static CHILD_STACKS: [ChildStack; CHILD_STACK_COUNT] =
    [const { ChildStack(UnsafeCell::new([0; CHILD_STACK_SIZE])) }; CHILD_STACK_COUNT];

static INIT: Once = Once::new();

/// Top of the static kernel stack used by the native syscall entry.
pub fn stack_top() -> u64 {
    SYSCALL_STACK.0.get() as u64 + SYSCALL_STACK_SIZE as u64
}

/// Top of child process stack `index`, or `None` when out of range.
///
/// The returned address is 16-byte aligned and points one past a writable
/// stack of at least [`CHILD_STACK_SIZE`] bytes.
pub fn child_stack_top(index: usize) -> Option<u64> {
    CHILD_STACKS
        .get(index)
        .map(|stack| stack.0.get() as u64 + CHILD_STACK_SIZE as u64)
}

/// Set the kernel stack top loaded from `GS:8` on the next syscall.
///
/// Single-CPU only: the caller must ensure no syscall is in flight on this CPU.
/// Normally used during boot or from a context switch with interrupts disabled.
pub fn set_kernel_stack(top: u64) {
    let _guard = STACK_LOCK.lock();
    // SAFETY: the lock serializes Rust access, the area has static lifetime,
    // and the caller guarantees no syscall is using it concurrently.
    unsafe {
        let area = &mut *SYSCALL_AREA.0.get();
        area.kernel_rsp = top;
    }
}

/// Kernel stack top currently advertised through `GS:8`.
pub fn kernel_stack_top() -> u64 {
    let _guard = STACK_LOCK.lock();
    // SAFETY: the lock is held and the area has static lifetime.
    unsafe { (*SYSCALL_AREA.0.get()).kernel_rsp }
}

fn area_address() -> u64 {
    SYSCALL_AREA.0.get() as u64
}

/// Prepare the per-CPU GS area and the syscall stack, then program the MSRs on
/// bare metal: `EFER.SCE`, `STAR`, `LSTAR`, `FMASK`, `GS_BASE = 0` and
/// `KERNEL_GS_BASE = &area`.
///
/// Must run after the GDT and TSS are installed, because `STAR` names their
/// selectors. Safe to call more than once; only the first call has an effect.
pub fn init() {
    INIT.call_once(|| {
        {
            let _guard = STACK_LOCK.lock();
            // SAFETY: the lock serializes Rust access to the area, `Once`
            // guarantees this runs once, and the storage has static lifetime.
            unsafe {
                let area = &mut *SYSCALL_AREA.0.get();
                *area.user_rsp.get() = 0;
            }
        }
        set_kernel_stack(stack_top());
        #[cfg(all(target_arch = "x86_64", not(test)))]
        {
            // SAFETY: bare-metal boot context after the GDT/TSS exist; the
            // area address is a valid static and the MSR writes are legal at
            // CPL0.
            unsafe {
                program_msrs(area_address());
            }
        }
    });
}

/// Address of the native entry stub, or zero on host/test builds.
pub fn entry_address() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // The symbol is defined by the `global_asm!` block below; the cast
        // only observes its address.
        x86_64_syscall_entry as *const () as usize as u64
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        0
    }
}

/// Deprecated name kept while the kernel migrates to [`InterruptFrame`].
///
/// The native `syscall` entry now builds the canonical 22-word interrupt frame,
/// so `rcx` and `r11` are real registers and RIP/RFLAGS live in their own
/// fields.
pub type SyscallFrame = InterruptFrame;

/// Call the registered handler, or `None` when there is none.
fn call_registered(number: u64, args: [u64; 6]) -> Option<i64> {
    let raw = HANDLER.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    // SAFETY: only `set_handler` writes this atomic and it always stores a
    // valid `SyscallHandler` converted from a function pointer. The acquire
    // load pairs with the release store, so the pointed-to code is visible.
    let handler: SyscallHandler = unsafe { core::mem::transmute(raw) };
    Some(handler(
        number, args[0], args[1], args[2], args[3], args[4], args[5],
    ))
}

/// Common Rust entry called by the assembly stub.
///
/// The frame is published through [`current_frame`] for the handler, the result
/// is stored in `rax`, the registered exit hook runs and `CURRENT_FRAME` is
/// cleared. The returned pointer is the frame the stub must resume from; a hook
/// may return a different frame whose context was copied onto this stack.
///
/// # Safety
/// `frame` must point to a valid [`InterruptFrame`] built by
/// `x86_64_syscall_entry` and must remain valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn x86_64_syscall_dispatch(
    frame: *mut InterruptFrame,
) -> *mut InterruptFrame {
    if frame.is_null() {
        halt();
    }
    CURRENT_FRAME.store(frame as usize, Ordering::Release);

    {
        // SAFETY: the caller is the assembly entry, which builds the frame on
        // the kernel stack and passes its address in RDI; the pointer stays
        // valid for the whole call and is not aliased.
        let current = unsafe { &mut *frame };
        let result = match call_registered(current.number(), current.args()) {
            Some(result) => result,
            None => Errno::ENOSYS.as_i64(),
        };
        current.set_result(result);
    }

    let raw_hook = EXIT_HOOK.load(Ordering::Acquire);
    let next = if raw_hook == 0 {
        frame
    } else {
        // SAFETY: only `set_exit_hook` writes this atomic and it always stores
        // a valid `SyscallExitHook` converted from a function pointer. The
        // acquire load pairs with the release store.
        let hook: SyscallExitHook = unsafe { core::mem::transmute(raw_hook) };
        hook(frame)
    };

    CURRENT_FRAME.store(0, Ordering::Release);
    next
}

/// Store the syscall result in a frame returned by [`current_frame`] or a hook.
///
/// A null pointer is ignored. Otherwise the pointer must come from the syscall
/// entry and stay valid for the duration of the call.
///
/// The signature stays safe on purpose so `kernel` never needs `unsafe`; the
/// pointer contract is enforced by the entry and the other helpers here.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn set_frame_result(frame: *mut InterruptFrame, result: i64) {
    if frame.is_null() {
        return;
    }
    // SAFETY: the caller passes a non-null frame produced by the syscall entry
    // or a hook; writing `rax` does not move or alias the frame.
    unsafe {
        (*frame).set_result(result);
    }
}

/// Size in bytes of [`InterruptFrame`] (22 words).
pub const fn frame_size() -> usize {
    size_of::<InterruptFrame>()
}

/// Read only the saved `cs` of a frame built by an interrupt or syscall entry.
///
/// Returns `None` for a null pointer. `cs` belongs to the part the CPU always
/// pushes, so this is valid even for a ring-0 frame whose trailing `rsp`/`ss`
/// slots do not exist; callers use it to decide whether the full 22-word frame
/// can be read safely.
///
/// The signature stays safe on purpose so `kernel` never needs `unsafe`; the
/// pointer contract is the same as [`read_frame`].
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn read_frame_cs(frame: *mut InterruptFrame) -> Option<u64> {
    if frame.is_null() {
        return None;
    }
    // SAFETY: every entry stub initializes RIP, CS and RFLAGS; CS sits before
    // the optional RSP/SS slots, so reading this one field is always valid.
    Some(unsafe { core::ptr::addr_of!((*frame).cs).read() })
}

/// Read the saved register frame behind `frame`.
///
/// Returns `None` for a null pointer. Otherwise `frame` must come from the
/// syscall entry or the exit hook, and the pointed task must still be saved.
/// The returned value is a plain copy, so later writes through the pointer do
/// not affect it.
///
/// The signature stays safe on purpose so `kernel` never needs `unsafe`; the
/// pointer contract is the same as [`set_frame_result`].
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn read_frame(frame: *mut InterruptFrame) -> Option<InterruptFrame> {
    if frame.is_null() {
        return None;
    }
    // SAFETY: the caller passes a non-null frame produced by the syscall entry
    // or the exit hook; it stays valid while the task is saved.
    // `InterruptFrame` is `Copy`, so reading through the pointer neither moves
    // nor aliases the stored value.
    Some(unsafe { core::ptr::read(frame) })
}

/// Overwrite the saved register frame behind `frame` with `value`.
///
/// Returns `false` for a null pointer, otherwise `true`. Same pointer contract
/// as [`read_frame`]; `value` is copied, so the caller keeps ownership.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn write_frame(frame: *mut InterruptFrame, value: &InterruptFrame) -> bool {
    if frame.is_null() {
        return false;
    }
    // SAFETY: the caller passes a non-null frame produced by the syscall entry
    // or the exit hook; it stays valid while the task is saved. Writing the
    // frame in place does not move or alias it, and `value` is a fully
    // initialized `InterruptFrame`.
    unsafe {
        core::ptr::write(frame, *value);
    }
    true
}

/// Reset a saved frame so `iretq` enters a new program image.
///
/// Clears every general-purpose register plus `vector`/`error_code`, then sets
/// `rip = entry`, `rsp = stack_top` (user RSP), `rflags = 0x202` (IF plus the
/// reserved bit), the user CS/SS selectors and `rax = 0`. This is the context
/// `execve` resumes from after replacing the user window; it is also the
/// initial frame of a fresh user task.
///
/// `frame` must be non-null, `entry` and `stack_top` must be non-zero, and
/// `stack_top` must be 16-byte aligned as required by the user ABI. Returns
/// `false` and leaves the frame untouched when a check fails.
///
/// The signature stays safe on purpose so `kernel` never needs `unsafe`; the
/// pointer contract is the same as [`set_frame_result`].
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn reset_frame_for_exec(frame: *mut InterruptFrame, entry: u64, stack_top: u64) -> bool {
    if frame.is_null() || entry == 0 || stack_top == 0 || !stack_top.is_multiple_of(16) {
        return false;
    }
    // SAFETY: `frame` is non-null and comes from the syscall entry or the exit
    // hook (caller contract); writing the whole frame does not move or alias
    // it.
    unsafe {
        *frame = InterruptFrame {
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
            rip: entry,
            cs: USER_CODE_SELECTOR as u64,
            rflags: USER_RFLAGS_IF,
            rsp: stack_top,
            ss: USER_DATA_SELECTOR as u64,
        };
    }
    true
}

/// Legacy `int 0x80` bridge for the L0 fixture.
///
/// The handler receives (`rax`, `rbx`, `rcx`, `rdx`, 0, 0, 0) and the result
/// is written back to `rax`. Without a registered handler the original console
/// syscalls keep working.
pub fn dispatch_int80(frame: &mut InterruptFrame) {
    let args = [frame.rbx, frame.rcx, frame.rdx, 0, 0, 0];
    match call_registered(frame.rax, args) {
        Some(result) => frame.rax = result as u64,
        None => legacy_int80(frame),
    }
}

fn legacy_int80(frame: &mut InterruptFrame) {
    match frame.rax {
        SYS_READ => {
            let fd = frame.rbx;
            let ptr = frame.rcx;
            let len = frame.rdx as usize;
            if fd != 0 {
                frame.rax = Errno::EBADF.as_i64() as u64;
                return;
            }
            if len == 0 {
                frame.rax = 0;
                return;
            }
            let Some(buffer) = user_slice_mut(ptr, len) else {
                frame.rax = Errno::EFAULT.as_i64() as u64;
                return;
            };
            let byte = serial_read();
            buffer[0] = byte;
            frame.rax = 1;
        }
        SYS_WRITE => {
            let fd = frame.rbx;
            let ptr = frame.rcx;
            let len = frame.rdx as usize;
            if fd != 1 && fd != 2 {
                frame.rax = Errno::EBADF.as_i64() as u64;
                return;
            }
            match user_slice(ptr, len) {
                Some(bytes) => {
                    serial_write(bytes);
                    frame.rax = len as u64;
                }
                None => frame.rax = Errno::EFAULT.as_i64() as u64,
            }
        }
        SYS_EXIT => halt(),
        _ => frame.rax = Errno::ENOSYS.as_i64() as u64,
    }
}

fn user_slice(ptr: u64, len: usize) -> Option<&'static [u8]> {
    let end = ptr.checked_add(len as u64)?;
    if !(USER_BASE..USER_LIMIT).contains(&ptr) || end > USER_LIMIT || len == 0 {
        return None;
    }
    // SAFETY: the pointer is inside the mapped user window and the length was
    // bounds-checked. The user pages remain mapped for the process lifetime.
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

fn user_slice_mut(ptr: u64, len: usize) -> Option<&'static mut [u8]> {
    let end = ptr.checked_add(len as u64)?;
    if !(USER_BASE..USER_LIMIT).contains(&ptr) || end > USER_LIMIT || len == 0 {
        return None;
    }
    // SAFETY: the pointer is inside the mapped user window and the length was
    // bounds-checked. The user pages remain mapped for the process lifetime.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) })
}

fn serial_read() -> u8 {
    loop {
        let status: u8;
        // SAFETY: COM1 LSR is a read-only UART register.
        unsafe {
            core::arch::asm!(
                "in al, dx",
                in("dx") 0x3fdu16,
                out("al") status,
                options(nomem, nostack, preserves_flags)
            );
        }
        if status & 1 != 0 {
            let byte: u8;
            // SAFETY: data is ready in the COM1 receive register.
            unsafe {
                core::arch::asm!(
                    "in al, dx",
                    in("dx") 0x3f8u16,
                    out("al") byte,
                    options(nomem, nostack, preserves_flags)
                );
            }
            return byte;
        }
        core::hint::spin_loop();
    }
}

fn serial_write(bytes: &[u8]) {
    for &byte in bytes {
        // SAFETY: COM1 is the kernel debug console in L0.
        unsafe {
            core::arch::asm!(
                "out dx, al",
                in("dx") 0x3f8u16,
                in("al") byte,
                options(nomem, nostack, preserves_flags)
            );
        }
    }
}

fn halt() -> ! {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    loop {
        // SAFETY: ending a user process parks the CPU with interrupts masked.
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
core::arch::global_asm!(
    r#"
    .text

    .global x86_64_syscall_entry
x86_64_syscall_entry:
    swapgs
    mov qword ptr gs:[0], rsp
    mov rsp, qword ptr gs:[8]

    /* FMASK clears AC on entry; restore it while SMAP is enabled so the
       existing user-copy helpers can access validated user pages. */
    pushfq
    or qword ptr [rsp], 0x40000
    popfq

    /* Save the user FPU/SSE state before any Rust code can use SSE. The
       destination is a 16-byte aligned image in .bss; no GPR is touched. */
    fxsave [rip + fpu_user_scratch]

    /* Build the canonical InterruptFrame, highest address first:
       ss, rsp, rflags, cs, rip, error, vector, rax, rbx, rcx, rdx, rsi,
       rdi, rbp, r8, r9, r10, r11, r12, r13, r14, r15.
       The original r11 (user RFLAGS) and rcx (user RIP) go into their own
       fields before the register slots are zeroed. 22 pushes = 176 bytes. */
    push 0x1b                 /* USER_DATA_SELECTOR (ss) */
    push qword ptr gs:[0]     /* user RSP */
    push r11                  /* user RFLAGS */
    push 0x23                 /* USER_CODE_SELECTOR (cs) */
    push rcx                  /* user RIP */
    push 0                    /* error code */
    push 128                  /* syscall vector */
    push rax                  /* syscall number */
    push rbx
    push 0                    /* rcx clobbered by syscall */
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push 0                    /* r11 clobbered by syscall */
    push r12
    push r13
    push r14
    push r15

    mov rdi, rsp
    call x86_64_syscall_dispatch
    mov rsp, rax
    swapgs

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
    add rsp, 16               /* skip vector and error code */
    iretq
    "#
);

// SAFETY: the symbol is defined by the `global_asm!` block above; this
// declaration only names it so Rust can take its address.
#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe extern "C" {
    fn x86_64_syscall_entry();
}

#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_EFER: u32 = 0xc000_0080;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_STAR: u32 = 0xc000_0081;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_LSTAR: u32 = 0xc000_0082;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_FMASK: u32 = 0xc000_0084;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_GS_BASE: u32 = 0xc000_0101;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_KERNEL_GS_BASE: u32 = 0xc000_0102;
#[cfg(all(target_arch = "x86_64", not(test)))]
const EFER_SCE: u64 = 1 << 0;

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn program_msrs(area: u64) {
    // SAFETY: `rdmsr`/`wrmsr` are privileged instructions executed at CPL0
    // during boot. `EFER` is read back before setting SCE so unrelated feature
    // bits (NX, long mode, ...) are preserved.
    unsafe {
        let efer = read_msr(MSR_EFER);
        write_msr(MSR_EFER, efer | EFER_SCE);
        write_msr(MSR_STAR, STAR_VALUE);
        write_msr(MSR_LSTAR, entry_address());
        write_msr(MSR_FMASK, FMASK_VALUE);
        // User GS base is zero; the kernel area lives in KERNEL_GS_BASE and is
        // selected by `swapgs` on entry and exit.
        write_msr(MSR_GS_BASE, 0);
        write_msr(MSR_KERNEL_GS_BASE, area);
    }
}

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: `rdmsr` reads the MSR selected by ECX into EDX:EAX. Reading these
    // architectural MSRs has no side effects.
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

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    fn zeroed_frame() -> InterruptFrame {
        // SAFETY: `InterruptFrame` is `repr(C)` and contains only `u64`
        // fields, so an all-zero bit pattern is a valid value.
        unsafe { core::mem::zeroed() }
    }

    /// Serializes tests that touch the global handler, hook or GS area.
    static TEST_LOCK: SpinLock<()> = SpinLock::new(());

    static HOOK_FRAME: AtomicUsize = AtomicUsize::new(0);
    static HOOK_ARG: AtomicUsize = AtomicUsize::new(0);
    static PROBE_FRAME: AtomicUsize = AtomicUsize::new(0);

    fn reset_globals() {
        HANDLER.store(0, Ordering::Release);
        EXIT_HOOK.store(0, Ordering::Release);
        CURRENT_FRAME.store(0, Ordering::Release);
    }

    fn sum_handler(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64) -> i64 {
        (nr + a1 + a2 + a3 + a4 + a5 + a6) as i64
    }

    fn recording_exit_hook(frame: *mut InterruptFrame) -> *mut InterruptFrame {
        HOOK_ARG.store(frame as usize, Ordering::Release);
        HOOK_FRAME.load(Ordering::Acquire) as *mut InterruptFrame
    }

    fn frame_probe_handler(
        _nr: u64,
        _a1: u64,
        _a2: u64,
        _a3: u64,
        _a4: u64,
        _a5: u64,
        _a6: u64,
    ) -> i64 {
        PROBE_FRAME.store(
            current_frame().map_or(0, |frame| frame as usize),
            Ordering::Release,
        );
        7
    }

    #[test]
    fn syscall_frame_layout_matches_the_canonical_interrupt_frame() {
        assert_eq!(size_of::<SyscallFrame>(), 22 * 8);
        assert_eq!(frame_size(), 22 * 8);
        assert_eq!(offset_of!(SyscallFrame, r15), 0);
        assert_eq!(offset_of!(SyscallFrame, r14), 8);
        assert_eq!(offset_of!(SyscallFrame, r13), 16);
        assert_eq!(offset_of!(SyscallFrame, r12), 24);
        assert_eq!(offset_of!(SyscallFrame, r11), 32);
        assert_eq!(offset_of!(SyscallFrame, r10), 40);
        assert_eq!(offset_of!(SyscallFrame, r9), 48);
        assert_eq!(offset_of!(SyscallFrame, r8), 56);
        assert_eq!(offset_of!(SyscallFrame, rbp), 64);
        assert_eq!(offset_of!(SyscallFrame, rdi), 72);
        assert_eq!(offset_of!(SyscallFrame, rsi), 80);
        assert_eq!(offset_of!(SyscallFrame, rdx), 88);
        assert_eq!(offset_of!(SyscallFrame, rcx), 96);
        assert_eq!(offset_of!(SyscallFrame, rbx), 104);
        assert_eq!(offset_of!(SyscallFrame, rax), 112);
        assert_eq!(offset_of!(SyscallFrame, vector), 120);
        assert_eq!(offset_of!(SyscallFrame, error_code), 128);
        assert_eq!(offset_of!(SyscallFrame, rip), 136);
        assert_eq!(offset_of!(SyscallFrame, cs), 144);
        assert_eq!(offset_of!(SyscallFrame, rflags), 152);
        assert_eq!(offset_of!(SyscallFrame, rsp), 160);
        assert_eq!(offset_of!(SyscallFrame, ss), 168);
    }

    #[test]
    fn frame_accessors_use_rip_rflags_and_real_rcx_r11() {
        let mut frame = zeroed_frame();
        frame.rax = 42;
        frame.rdi = 1;
        frame.rsi = 2;
        frame.rdx = 3;
        frame.r10 = 4;
        frame.r8 = 5;
        frame.r9 = 6;
        // The syscall entry stores the real user RIP/RFLAGS in their own
        // fields and zeroes the clobbered register slots. A frame fabricated
        // with non-zero rcx/r11 models an interrupted task, not a syscall.
        frame.rcx = 0x1111;
        frame.r11 = 0x2222;
        frame.rip = 0x0040_1234;
        frame.rflags = 0x202;
        frame.rsp = 0x007f_0000;
        frame.cs = USER_CODE_SELECTOR as u64;
        frame.ss = USER_DATA_SELECTOR as u64;
        frame.vector = 128;

        assert_eq!(frame.number(), 42);
        assert_eq!(frame.args(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(frame.user_rip(), 0x0040_1234);
        assert_eq!(frame.user_rflags(), 0x202);
        assert_eq!(frame.user_rsp(), 0x007f_0000);
        assert!(frame.is_user());

        frame.set_result(Errno::ENOSYS.as_i64());
        assert_eq!(frame.rax, (-38i64) as u64);
    }

    #[test]
    fn star_and_fmask_encoding() {
        assert_eq!(STAR_VALUE, 0x0010_0008_0000_0000);
        // The high half is still consistent with the user selectors even though
        // the return path is `iretq`.
        let user_cs = (((STAR_VALUE >> 48) as u16) + 16) | 3;
        let user_ss = (((STAR_VALUE >> 48) as u16) + 8) | 3;
        assert_eq!(user_cs, USER_CODE_SELECTOR);
        assert_eq!(user_ss, USER_DATA_SELECTOR);

        assert_eq!(FMASK_VALUE, 0x0025_7fd5);
        let defined = 0x100 | 0x200 | 0x400 | 0x3000 | 0x4000 | 0x1_0000 | 0x4_0000 | 0x20_0000;
        assert_eq!(FMASK_VALUE & defined, defined);
    }

    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    #[test]
    fn entry_address_is_zero_on_host() {
        assert_eq!(entry_address(), 0);
    }

    #[test]
    fn init_prepares_the_gs_area_and_stack() {
        let _guard = TEST_LOCK.lock();
        init();
        init();

        let top = stack_top();
        assert_eq!(top % 16, 0);
        assert_eq!(
            top,
            SYSCALL_STACK.0.get() as u64 + SYSCALL_STACK_SIZE as u64
        );
        assert_eq!(SYSCALL_STACK_SIZE, 16 * 1024);

        // SAFETY: `init` completed and host tests never execute the assembly
        // entry, so the area is stable while it is inspected.
        let area = unsafe { &*SYSCALL_AREA.0.get() };
        assert_eq!(area.kernel_rsp, top);
        assert_eq!(area_address(), SYSCALL_AREA.0.get() as u64);
        // SAFETY: same as above; only the host test reads `user_rsp`.
        assert_eq!(unsafe { *area.user_rsp.get() }, 0);
    }

    #[test]
    fn handler_registration_and_dispatch() {
        let _guard = TEST_LOCK.lock();
        reset_globals();

        // Without a handler both paths report ENOSYS.
        let mut int80 = zeroed_frame();
        int80.rax = 0xdead;
        dispatch_int80(&mut int80);
        assert_eq!(int80.rax as i64, Errno::ENOSYS.as_i64());

        set_handler(sum_handler);

        // int 0x80: number = rax, args = rbx, rcx, rdx, rest zero.
        let mut int80 = zeroed_frame();
        int80.rax = 1;
        int80.rbx = 2;
        int80.rcx = 3;
        int80.rdx = 4;
        dispatch_int80(&mut int80);
        assert_eq!(int80.rax, 10);

        // Native path: number = rax, args = rdi, rsi, rdx, r10, r8, r9.
        let mut native = zeroed_frame();
        native.rax = 10;
        native.rdi = 1;
        native.rsi = 2;
        native.rdx = 3;
        native.r10 = 4;
        native.r8 = 5;
        native.r9 = 6;
        native.rip = 0x0040_0000;
        native.rflags = 0x202;
        native.rsp = 0x007f_f000;
        native.cs = USER_CODE_SELECTOR as u64;
        native.ss = USER_DATA_SELECTOR as u64;
        native.vector = 128;
        // SAFETY: the frame has the exact layout produced by the entry stub
        // and stays alive for the duration of the call.
        let returned = unsafe { x86_64_syscall_dispatch(&mut native) };
        assert_eq!(returned, &mut native as *mut InterruptFrame);
        assert_eq!(native.rax, 31);
        assert_eq!(native.user_rip(), 0x0040_0000);
        assert_eq!(native.user_rflags(), 0x202);
        assert_eq!(native.user_rsp(), 0x007f_f000);

        reset_globals();
    }

    #[test]
    fn default_exit_hook_is_identity() {
        let _guard = TEST_LOCK.lock();
        reset_globals();
        init();

        let mut frame = zeroed_frame();
        frame.rax = 0xdead;
        // SAFETY: the frame has the exact layout produced by the entry stub
        // and stays alive for the duration of the call.
        let returned = unsafe { x86_64_syscall_dispatch(&mut frame) };
        assert_eq!(returned, &mut frame as *mut InterruptFrame);
        assert_eq!(frame.rax as i64, Errno::ENOSYS.as_i64());
        assert!(current_frame().is_none());

        reset_globals();
    }

    #[test]
    fn exit_hook_can_return_another_frame() {
        let _guard = TEST_LOCK.lock();
        reset_globals();
        init();

        let mut frame = zeroed_frame();
        frame.rax = 0xdead;
        let mut replacement = zeroed_frame();
        replacement.rip = 0x0040_1234;
        replacement.rcx = 0x55;

        HOOK_FRAME.store(
            &mut replacement as *mut InterruptFrame as usize,
            Ordering::Release,
        );
        set_exit_hook(recording_exit_hook);

        // SAFETY: the source frame has the exact layout produced by the entry
        // stub and both frames stay alive for the duration of the call.
        let returned = unsafe { x86_64_syscall_dispatch(&mut frame) };

        assert_eq!(returned, &mut replacement as *mut InterruptFrame);
        assert_eq!(
            HOOK_ARG.load(Ordering::Acquire),
            &mut frame as *mut InterruptFrame as usize
        );
        assert_eq!(frame.rax as i64, Errno::ENOSYS.as_i64());
        assert!(current_frame().is_none());

        reset_globals();
    }

    #[test]
    fn current_frame_is_visible_to_the_handler() {
        let _guard = TEST_LOCK.lock();
        reset_globals();
        init();
        assert!(current_frame().is_none());

        set_handler(frame_probe_handler);
        let mut frame = zeroed_frame();
        frame.rax = 1;
        // SAFETY: the frame has the exact layout produced by the entry stub
        // and stays alive for the duration of the call.
        let returned = unsafe { x86_64_syscall_dispatch(&mut frame) };

        assert_eq!(returned, &mut frame as *mut InterruptFrame);
        assert_eq!(
            PROBE_FRAME.load(Ordering::Acquire),
            &mut frame as *mut InterruptFrame as usize
        );
        assert_eq!(frame.rax, 7);
        assert!(current_frame().is_none());

        reset_globals();
    }

    #[test]
    fn set_frame_result_ignores_null_and_updates_rax() {
        let mut frame = zeroed_frame();
        frame.rax = 1;
        frame.rdi = 0x11;
        frame.rip = 0x0040_1234;
        frame.rflags = 0x202;
        frame.rsp = 0x007f_0000;

        set_frame_result(&mut frame, Errno::ENOSYS.as_i64());
        assert_eq!(frame.rax, (-38i64) as u64);
        set_frame_result(core::ptr::null_mut(), 0);
    }

    #[test]
    fn frame_cs_is_read_without_the_full_frame() {
        let mut frame = zeroed_frame();
        frame.cs = USER_CODE_SELECTOR as u64;
        assert_eq!(read_frame_cs(&mut frame), Some(frame.cs));
        assert_eq!(read_frame_cs(core::ptr::null_mut()), None);
    }

    #[test]
    fn read_and_write_frame_roundtrip() {
        let mut frame = zeroed_frame();
        frame.rdi = 0x11;
        frame.rdx = 0x33;
        frame.rcx = 0x44;
        frame.r11 = 0x55;
        frame.rip = 0x0040_1234;
        frame.rflags = 0x202;
        frame.rsp = 0x007f_0000;

        let copy = read_frame(&mut frame).expect("read_frame");
        assert_eq!(copy, frame);

        let mut replacement = zeroed_frame();
        replacement.rax = 0x55;
        replacement.rip = 0x0040_2000;
        replacement.rsp = 0x007f_f000;
        assert!(write_frame(&mut frame, &replacement));
        assert_eq!(frame, replacement);

        assert!(read_frame(core::ptr::null_mut()).is_none());
        assert!(!write_frame(core::ptr::null_mut(), &replacement));
    }

    #[test]
    fn reset_frame_for_exec_builds_a_clean_user_context() {
        let mut frame = InterruptFrame {
            r15: 0x1,
            r14: 0x2,
            r13: 0x3,
            r12: 0x4,
            r11: 0x5,
            r10: 0x6,
            r9: 0x7,
            r8: 0x8,
            rbp: 0x9,
            rdi: 0xa,
            rsi: 0xb,
            rdx: 0xc,
            rcx: 0xd,
            rbx: 0xe,
            rax: 0xf,
            vector: 128,
            error_code: 0x10,
            rip: 0x11,
            cs: 0x12,
            rflags: 0x13,
            rsp: 0x14,
            ss: 0x15,
        };
        let entry = 0x0040_1000;
        let stack_top = 0x007f_f000;

        assert!(reset_frame_for_exec(&mut frame, entry, stack_top));
        assert_eq!(
            frame,
            InterruptFrame {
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
                rip: entry,
                cs: USER_CODE_SELECTOR as u64,
                rflags: 0x202,
                rsp: stack_top,
                ss: USER_DATA_SELECTOR as u64,
            }
        );
    }

    #[test]
    fn reset_frame_for_exec_rejects_invalid_arguments() {
        let mut frame = zeroed_frame();
        frame.rax = 0x55;

        assert!(!reset_frame_for_exec(
            core::ptr::null_mut(),
            0x0040_1000,
            0x007f_f000
        ));
        assert!(!reset_frame_for_exec(&mut frame, 0, 0x007f_f000));
        assert!(!reset_frame_for_exec(&mut frame, 0x0040_1000, 0));
        assert!(!reset_frame_for_exec(&mut frame, 0x0040_1000, 0x007f_f008));
        assert_eq!(frame.rax, 0x55);
    }

    #[test]
    fn child_stack_pool_is_aligned_and_distinct() {
        assert_eq!(CHILD_STACK_COUNT, 31);
        assert_eq!(CHILD_STACK_PROCESS_LIMIT, 256);
        let first = child_stack_top(0).expect("first child stack");
        let second = child_stack_top(1).expect("second child stack");
        assert_eq!(first % 16, 0);
        assert_eq!(second % 16, 0);
        assert_eq!(second - first, CHILD_STACK_SIZE as u64);
        let last = child_stack_top(CHILD_STACK_COUNT - 1).expect("last child stack");
        assert_eq!(last % 16, 0);
        let mut previous = first;
        for index in 1..CHILD_STACK_COUNT {
            let top = child_stack_top(index).expect("child stack in range");
            assert_eq!(top - previous, CHILD_STACK_SIZE as u64);
            previous = top;
        }
        assert_eq!(child_stack_top(CHILD_STACK_COUNT), None);
    }

    #[test]
    fn kernel_stack_roundtrip() {
        let _guard = TEST_LOCK.lock();
        init();

        let original = kernel_stack_top();
        assert_eq!(original, stack_top());
        set_kernel_stack(0x1234_5000);
        assert_eq!(kernel_stack_top(), 0x1234_5000);
        set_kernel_stack(original);
        assert_eq!(kernel_stack_top(), original);
    }
}
