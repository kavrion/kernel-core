//! Task State Segment (TSS) and interrupt stack tables.
//!
//! One TSS is installed on the boot processor. `RSP0` is the stack the CPU
//! switches to on a ring-3 to ring-0 transition; IST1 is reserved for the
//! double-fault handler so a corrupt kernel stack cannot escalate to a triple
//! fault.

use core::cell::UnsafeCell;
use core::mem::size_of;

use crate::sync::SpinLock;

/// Size of the boot stack installed as `RSP0`.
const BOOT_STACK_SIZE: usize = 16 * 1024;
/// Size of the IST1 stack used by the double-fault handler.
const DOUBLE_FAULT_STACK_SIZE: usize = 8 * 1024;
/// TSS segment limit for the GDT descriptor.
const TSS_LIMIT: u32 = size_of::<Tss>() as u32 - 1;

/// 64-bit Task State Segment, exactly as consumed by the CPU.
#[repr(C, packed)]
pub struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

impl Tss {
    /// Zeroed TSS with no I/O bitmap (`iomap_base` past the limit).
    pub const fn new() -> Self {
        Self {
            reserved0: 0,
            rsp0: 0,
            rsp1: 0,
            rsp2: 0,
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }

    /// Set the ring-0 stack pointer.
    pub fn set_rsp0(&mut self, top: u64) {
        // SAFETY: `addr_of_mut!` avoids an unaligned reference to the packed
        // field; `write_unaligned` performs the required byte-wise store.
        unsafe {
            core::ptr::addr_of_mut!(self.rsp0).write_unaligned(top);
        }
    }

    /// Set IST1 (the double-fault stack).
    pub fn set_ist1(&mut self, top: u64) {
        // SAFETY: same as `set_rsp0`; the array pointer is byte-aligned inside
        // the packed TSS and `write_unaligned` handles it.
        unsafe {
            core::ptr::addr_of_mut!(self.ist)
                .cast::<u64>()
                .write_unaligned(top);
        }
    }

    /// Current ring-0 stack pointer.
    pub fn rsp0(&self) -> u64 {
        // SAFETY: `addr_of!` yields an unaligned raw pointer; the read is
        // byte-wise and the TSS is entirely inside a valid static.
        unsafe { core::ptr::addr_of!(self.rsp0).read_unaligned() }
    }

    /// Current IST1 stack top.
    pub fn ist1(&self) -> u64 {
        // SAFETY: same as `rsp0`.
        unsafe { core::ptr::addr_of!(self.ist).cast::<u64>().read_unaligned() }
    }

    /// I/O bitmap base offset.
    pub const fn iomap_base(&self) -> u16 {
        self.iomap_base
    }
}

impl Default for Tss {
    fn default() -> Self {
        Self::new()
    }
}

#[repr(C, align(16))]
struct Stack<const N: usize>(UnsafeCell<[u8; N]>);

// SAFETY: the bytes are only ever used by the CPU as a stack; Rust never reads
// or writes their contents, so there is nothing to synchronize.
unsafe impl<const N: usize> Sync for Stack<N> {}

static BOOT_STACK: Stack<BOOT_STACK_SIZE> = Stack(UnsafeCell::new([0; BOOT_STACK_SIZE]));
static DOUBLE_FAULT_STACK: Stack<DOUBLE_FAULT_STACK_SIZE> =
    Stack(UnsafeCell::new([0; DOUBLE_FAULT_STACK_SIZE]));

#[repr(C, align(16))]
struct TssStorage(UnsafeCell<Tss>);

// SAFETY: all Rust access goes through `TSS_LOCK`. The CPU also reads the TSS
// (and writes to the stacks it points at), which is outside Rust's memory
// model but is the architectural contract of the structure.
unsafe impl Sync for TssStorage {}

static TSS: TssStorage = TssStorage(UnsafeCell::new(Tss::new()));
static TSS_LOCK: SpinLock<()> = SpinLock::new(());

/// Reset the TSS and point RSP0/IST1 at the built-in boot stacks.
pub fn init() {
    let _guard = TSS_LOCK.lock();
    let mut tss = Tss::new();
    tss.set_rsp0(stack_top(&BOOT_STACK));
    tss.set_ist1(stack_top(&DOUBLE_FAULT_STACK));
    // SAFETY: the lock is held, the destination has static lifetime and the
    // `Tss` type is byte-aligned, so a plain write is enough.
    unsafe {
        TSS.0.get().write(tss);
    }
}

/// Linear address of the TSS (for the GDT descriptor).
pub fn base() -> u64 {
    TSS.0.get() as u64
}

/// TSS segment limit (size in bytes minus one).
pub fn limit() -> u32 {
    TSS_LIMIT
}

/// Load the task register with the TSS selector.
///
/// The GDT must already contain the TSS descriptor.
pub fn load() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: the GDT installed by `gdt::init` has a present 64-bit TSS
        // descriptor at TSS_SELECTOR and the TSS is initialized. `ltr` marks
        // the descriptor busy and reads the descriptor from the GDT.
        unsafe {
            core::arch::asm!(
                "ltr ax",
                in("ax") super::gdt::TSS_SELECTOR,
                options(nostack, preserves_flags)
            );
        }
    }
}

/// Set the ring-0 stack used on privilege transitions.
pub fn set_rsp0(top: u64) {
    let _guard = TSS_LOCK.lock();
    // SAFETY: the lock is held and the TSS has static lifetime.
    unsafe {
        (*TSS.0.get()).set_rsp0(top);
    }
}

/// Alias for [`set_rsp0`] used by the scheduler API.
pub fn set_kernel_stack(top: u64) {
    set_rsp0(top);
}

/// Set IST1 (the double-fault stack top).
pub fn set_ist1(top: u64) {
    let _guard = TSS_LOCK.lock();
    // SAFETY: the lock is held and the TSS has static lifetime.
    unsafe {
        (*TSS.0.get()).set_ist1(top);
    }
}

/// Current ring-0 stack pointer.
pub fn rsp0() -> u64 {
    let _guard = TSS_LOCK.lock();
    // SAFETY: the lock is held and the TSS has static lifetime.
    unsafe { (*TSS.0.get()).rsp0() }
}

/// Current IST1 stack top.
pub fn ist1() -> u64 {
    let _guard = TSS_LOCK.lock();
    // SAFETY: the lock is held and the TSS has static lifetime.
    unsafe { (*TSS.0.get()).ist1() }
}

fn stack_top<const N: usize>(stack: &'static Stack<N>) -> u64 {
    stack.0.get() as u64 + N as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn layout_matches_the_architectural_tss() {
        assert_eq!(size_of::<Tss>(), 104);
        assert_eq!(offset_of!(Tss, rsp0), 4);
        assert_eq!(offset_of!(Tss, rsp1), 12);
        assert_eq!(offset_of!(Tss, rsp2), 20);
        assert_eq!(offset_of!(Tss, ist), 36);
        assert_eq!(offset_of!(Tss, iomap_base), 102);
        assert_eq!(Tss::new().iomap_base(), 104);
    }

    #[test]
    fn setters_roundtrip() {
        let mut tss = Tss::new();
        assert_eq!(tss.rsp0(), 0);
        assert_eq!(tss.ist1(), 0);
        tss.set_rsp0(0x1234_5000);
        tss.set_ist1(0x5678_9000);
        assert_eq!(tss.rsp0(), 0x1234_5000);
        assert_eq!(tss.ist1(), 0x5678_9000);
    }

    #[test]
    fn built_in_stacks_are_aligned_and_distinct() {
        let boot = stack_top(&BOOT_STACK);
        let double_fault = stack_top(&DOUBLE_FAULT_STACK);
        assert_eq!(boot % 16, 0);
        assert_eq!(double_fault % 16, 0);
        assert_ne!(boot, double_fault);
        assert_eq!(limit(), 103);
        assert_ne!(base(), 0);
    }
}
