//! Enter ring 3 at `entry` with `stack_top`.
//!
//! The GDT user selectors, TSS RSP0 and the user page mappings must already be
//! installed. `int 0x80` is the syscall gate used by the L0 fixture.

use super::gdt::{USER_CODE_SELECTOR, USER_DATA_SELECTOR};

/// # Safety
/// The entry point and stack must be mapped user pages, and the IDT must have
/// a DPL-3 gate for vector 0x80.
pub unsafe fn enter(entry: u64, stack_top: u64) -> ! {
    // SAFETY: the caller guarantees the user mappings and descriptor tables.
    unsafe {
        core::arch::asm!(
            "mov ax, {udata:x}",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "push {udata}",
            "push {stack}",
            "push {rflags}",
            "push {ucode}",
            "push {entry}",
            "iretq",
            udata = in(reg) USER_DATA_SELECTOR as u64,
            ucode = in(reg) USER_CODE_SELECTOR as u64,
            stack = in(reg) stack_top,
            rflags = in(reg) 0x202u64,
            entry = in(reg) entry,
            options(noreturn)
        );
    }
}
