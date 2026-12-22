//! Interrupt Descriptor Table (IDT).
//!
//! Vectors 0..=31 are installed as present, ring-0 64-bit interrupt gates.
//! Vector 8 (double fault) uses IST1; all other exception vectors use the
//! current stack. Vectors 32..=255 remain not-present until the LAPIC/IOAPIC
//! lane installs device interrupts.

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, Ordering};

use super::exceptions::{self, DOUBLE_FAULT_VECTOR, EXCEPTION_COUNT};
#[cfg(all(target_arch = "x86_64", not(test)))]
use super::gdt::DescriptorTablePointer;
use super::gdt::KERNEL_CODE_SELECTOR;
use crate::sync::SpinLock;

/// Number of IDT entries required by x86_64.
pub const IDT_ENTRY_COUNT: usize = 256;

const IDT_LIMIT: u16 = (IDT_ENTRY_COUNT * size_of::<IdtEntry>() - 1) as u16;

/// IST index reserved for the double-fault handler (TSS `ist[0]`).
pub const DOUBLE_FAULT_IST: u8 = 1;

/// One 16-byte interrupt gate descriptor.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    /// A not-present entry.
    pub const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    /// A present 64-bit interrupt gate at `handler`.
    pub const fn new(handler: u64, selector: u16, ist: u8, dpl: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector,
            ist: ist & 0x07,
            type_attr: 0x8e | ((dpl & 0x03) << 5),
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }

    /// Present bit of the type/attribute byte.
    pub const fn is_present(self) -> bool {
        self.type_attr & 0x80 != 0
    }

    /// Code selector loaded on entry.
    pub const fn selector(self) -> u16 {
        self.selector
    }

    /// Stack table index (0 = current stack, 1 = IST1, ...).
    pub const fn ist(self) -> u8 {
        self.ist
    }

    /// Gate descriptor privilege level.
    pub const fn dpl(self) -> u8 {
        (self.type_attr >> 5) & 0x03
    }

    /// Reassembled handler address.
    pub const fn handler(self) -> u64 {
        (self.offset_low as u64)
            | ((self.offset_mid as u64) << 16)
            | ((self.offset_high as u64) << 32)
    }
}

/// The complete 256-entry IDT.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdtTable {
    entries: [IdtEntry; IDT_ENTRY_COUNT],
}

impl IdtTable {
    /// All entries not-present.
    pub const EMPTY: Self = Self {
        entries: [IdtEntry::missing(); IDT_ENTRY_COUNT],
    };

    /// Install the 32 architectural exception gates.
    pub fn with_exceptions() -> Self {
        let mut table = Self::EMPTY;
        for (vector, slot) in table.entries.iter_mut().enumerate().take(EXCEPTION_COUNT) {
            let ist = if vector as u64 == DOUBLE_FAULT_VECTOR {
                DOUBLE_FAULT_IST
            } else {
                0
            };
            // Vector 3 (#BP) must be callable from ring 3 so `int3`
            // reaches the exception hook as a trap instead of raising #GP.
            let dpl = if vector == 3 { 3 } else { 0 };
            *slot = IdtEntry::new(
                exceptions::stub_address(vector),
                KERNEL_CODE_SELECTOR,
                ist,
                dpl,
            );
        }
        table
    }

    /// Install the exception gates plus the LAPIC timer vector.
    pub fn with_exceptions_and_timer() -> Self {
        let mut table = Self::with_exceptions();
        table.entries[super::timer::TIMER_VECTOR as usize] = IdtEntry::new(
            exceptions::stub_address(super::timer::TIMER_VECTOR as usize),
            KERNEL_CODE_SELECTOR,
            0,
            0,
        );
        // int 0x80: user-callable syscall gate.
        table.entries[0x80] =
            IdtEntry::new(exceptions::stub_address(0x80), KERNEL_CODE_SELECTOR, 0, 3);
        // MSI/MSI-X vectors share one FPU-aware stub.
        for vector in super::msi::MSI_VECTOR_BASE..super::msi::MSI_VECTOR_END {
            table.entries[vector as usize] =
                IdtEntry::new(super::msi::stub_address(), KERNEL_CODE_SELECTOR, 0, 0);
        }
        // IPIs use the same stub; the in-service vector selects the handler.
        for vector in [super::ipi::IPI_TLB_VECTOR, super::ipi::IPI_TEST_VECTOR] {
            table.entries[vector as usize] =
                IdtEntry::new(super::msi::stub_address(), KERNEL_CODE_SELECTOR, 0, 0);
        }
        table
    }

    /// Entry at `vector`, or `None` when out of range.
    pub fn entry(&self, vector: usize) -> Option<IdtEntry> {
        self.entries.get(vector).copied()
    }

    /// IDT limit for `lidt` (size in bytes minus one).
    pub const fn limit(&self) -> u16 {
        IDT_LIMIT
    }

    /// Linear base address of the table.
    pub fn base(&self) -> u64 {
        self.entries.as_ptr() as u64
    }
}

#[repr(C, align(16))]
struct IdtStorage(UnsafeCell<IdtTable>);

// SAFETY: every access is serialized by `IDT_LOCK`; the storage has static
// lifetime and the CPU only observes it after `lidt` installs its address.
unsafe impl Sync for IdtStorage {}

static IDT: IdtStorage = IdtStorage(UnsafeCell::new(IdtTable::EMPTY));
static IDT_LOCK: SpinLock<()> = SpinLock::new(());
static IDT_READY: AtomicBool = AtomicBool::new(false);

/// Build and install the IDT for the boot processor.
pub fn init() {
    let table = IdtTable::with_exceptions_and_timer();
    let _guard = IDT_LOCK.lock();
    // SAFETY: the lock is held, the destination is a static with the correct
    // size/alignment, and the table outlives every `lidt` that refers to it.
    unsafe {
        IDT.0.get().write(table);
        load_from(IDT.0.get());
    }
    IDT_READY.store(true, Ordering::Release);
}

/// Load the installed IDT on the current CPU.
///
/// The boot table is shared with every AP: it is immutable after [`init`] and
/// `lidt` only reads it. Does nothing before [`init`], so an AP that starts
/// unexpectedly early keeps its previous IDTR instead of loading an empty
/// table.
pub fn load() {
    if !IDT_READY.load(Ordering::Acquire) {
        return;
    }
    let _guard = IDT_LOCK.lock();
    // SAFETY: initialization completed and the table has static lifetime.
    load_from(IDT.0.get());
}

/// Whether [`init`] has installed the table.
pub fn is_initialized() -> bool {
    IDT_READY.load(Ordering::Acquire)
}

/// Copy of an installed IDT entry, mostly for introspection and tests.
pub fn entry(vector: usize) -> Option<IdtEntry> {
    let _guard = IDT_LOCK.lock();
    // SAFETY: the lock is held and the table has static lifetime.
    unsafe { (*IDT.0.get()).entry(vector) }
}

fn load_from(table: *const IdtTable) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let pointer = DescriptorTablePointer {
            limit: IDT_LIMIT,
            base: table as u64,
        };
        // SAFETY: the pointer names the 10-byte IDTR image and the table it
        // refers to was just written, has static lifetime, and is aligned to 16
        // bytes by `IdtStorage`.
        unsafe {
            core::arch::asm!(
                "lidt [{ptr}]",
                ptr = in(reg) &pointer,
                options(readonly, nostack, preserves_flags)
            );
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = table;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn entry_layout_and_encoding() {
        assert_eq!(size_of::<IdtEntry>(), 16);
        assert_eq!(offset_of!(IdtEntry, selector), 2);
        assert_eq!(offset_of!(IdtEntry, ist), 4);
        assert_eq!(offset_of!(IdtEntry, type_attr), 5);
        assert_eq!(offset_of!(IdtEntry, offset_high), 8);

        let entry = IdtEntry::new(0x0000_0001_2345_6780, 0x08, 1, 0);
        assert!(entry.is_present());
        assert_eq!(entry.handler(), 0x0000_0001_2345_6780);
        assert_eq!(entry.selector(), 0x08);
        assert_eq!(entry.ist(), 1);
        assert_eq!(entry.dpl(), 0);
        assert!(!IdtEntry::missing().is_present());
    }

    #[test]
    fn table_has_256_entries() {
        assert_eq!(size_of::<IdtTable>(), 4096);
        assert_eq!(IdtTable::EMPTY.limit(), 4095);
        assert_eq!(IdtTable::EMPTY.entry(0), Some(IdtEntry::missing()));
        assert!(IdtTable::EMPTY.entry(256).is_none());
    }

    #[test]
    fn exception_vectors_are_present() {
        let table = IdtTable::with_exceptions();
        for vector in 0..EXCEPTION_COUNT {
            let entry = table.entry(vector).expect("exception vector");
            assert!(entry.is_present(), "vector {vector} not present");
            assert_eq!(entry.selector(), KERNEL_CODE_SELECTOR);
            let expected_dpl = if vector == 3 { 3 } else { 0 };
            assert_eq!(entry.dpl(), expected_dpl);
            assert_eq!(entry.handler(), exceptions::stub_address(vector));
        }
        assert!(!table.entry(32).expect("vector 32").is_present());
        assert!(!table.entry(255).expect("vector 255").is_present());
    }

    #[test]
    fn timer_vector_is_present() {
        let table = IdtTable::with_exceptions_and_timer();
        let timer = table.entry(32).expect("timer vector");
        assert!(timer.is_present());
        assert_eq!(timer.selector(), KERNEL_CODE_SELECTOR);
        assert_eq!(timer.dpl(), 0);
        assert_eq!(timer.handler(), exceptions::stub_address(32));
    }

    #[test]
    fn double_fault_uses_ist1() {
        let table = IdtTable::with_exceptions();
        let double_fault = table
            .entry(DOUBLE_FAULT_VECTOR as usize)
            .expect("double fault");
        assert_eq!(double_fault.ist(), 1);
        let page_fault = table.entry(14).expect("page fault");
        assert_eq!(page_fault.ist(), 0);
    }

    #[test]
    fn load_after_init_is_safe_to_repeat() {
        init();
        assert!(is_initialized());
        // Host builds replace `lidt` with a no-op; the call must still be safe
        // to repeat for every AP.
        load();
        load();
        assert!(entry(0).is_some_and(IdtEntry::is_present));
    }
}
