//! Global Descriptor Table (GDT) and segment selectors.
//!
//! The table is flat: all segment bases are zero and limits cover 4 GiB. Long
//! mode uses the code/data descriptors only for privilege and selector checks;
//! paging carries the real protection.

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::sync::SpinLock;

/// Number of 8-byte GDT slots: null, kernel code/data, user data/code, and the
/// two halves of the 16-byte TSS descriptor.
pub const GDT_ENTRY_COUNT: usize = 7;

/// Kernel code selector (ring 0).
pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
/// Kernel data selector (ring 0).
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
/// User data selector (ring 3). Index 3, RPL 3.
pub const USER_DATA_SELECTOR: u16 = 0x18 | 0x03;
/// User code selector (ring 3). Index 4, RPL 3.
pub const USER_CODE_SELECTOR: u16 = 0x20 | 0x03;
/// 64-bit TSS selector (ring 0). Occupies slots 5 and 6.
pub const TSS_SELECTOR: u16 = 0x28;

const ACCESS_PRESENT: u8 = 0x80;

const FLAG_GRANULARITY: u8 = 0x08;
const FLAG_LONG: u8 = 0x02;
const FLAG_DB: u8 = 0x04;

const FLAT_LIMIT: u32 = 0x000f_ffff;
const GDT_LIMIT: u16 = (GDT_ENTRY_COUNT * size_of::<GdtEntry>() - 1) as u16;

/// One 8-byte GDT entry.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdtEntry(u64);

impl GdtEntry {
    /// Null descriptor used by slot 0.
    pub const fn null() -> Self {
        Self(0)
    }

    /// 64-bit ring-0 code descriptor.
    pub const fn kernel_code() -> Self {
        Self::segment(0x9a, FLAG_GRANULARITY | FLAG_LONG)
    }

    /// Ring-0 data descriptor.
    pub const fn kernel_data() -> Self {
        Self::segment(0x92, FLAG_GRANULARITY | FLAG_DB)
    }

    /// Ring-3 data descriptor.
    pub const fn user_data() -> Self {
        Self::segment(0xf2, FLAG_GRANULARITY | FLAG_DB)
    }

    /// Ring-3 code descriptor.
    pub const fn user_code() -> Self {
        Self::segment(0xfa, FLAG_GRANULARITY | FLAG_LONG)
    }

    /// Encode a 16-byte 64-bit TSS descriptor as two GDT slots.
    pub const fn tss(base: u64, limit: u32) -> [Self; 2] {
        let limit = limit as u64;
        let low = (limit & 0xffff)
            | ((base & 0x00ff_ffff) << 16)
            | (0x89u64 << 40)
            | (((limit >> 16) & 0x000f) << 48)
            | ((base >> 24) & 0xff) << 56;
        let high = (base >> 32) & 0xffff_ffff;
        [Self(low), Self(high)]
    }

    const fn segment(access: u8, flags: u8) -> Self {
        let limit = FLAT_LIMIT as u64;
        Self(
            (limit & 0xffff)
                | ((access as u64) << 40)
                | (((limit >> 16) & 0x000f) << 48)
                | ((flags as u64) << 52),
        )
    }

    /// Raw encoded bits.
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Access byte (bits 40..48).
    pub const fn access(self) -> u8 {
        (self.0 >> 40) as u8
    }

    /// Granularity/long-mode flags nibble (bits 52..56).
    pub const fn flags(self) -> u8 {
        ((self.0 >> 52) & 0x0f) as u8
    }

    /// Segment limit, with the granularity bit ignored.
    pub const fn limit(self) -> u32 {
        ((self.0 & 0xffff) as u32) | (((self.0 >> 48) & 0x0f) as u32) << 16
    }

    /// Low 32 bits of the segment base (TSS low half only).
    pub const fn base(self) -> u32 {
        (((self.0 >> 16) & 0x00ff_ffff) as u32) | (((self.0 >> 56) as u32) << 24)
    }

    /// Present bit of the access byte.
    pub const fn is_present(self) -> bool {
        self.access() & ACCESS_PRESENT != 0
    }

    /// Descriptor privilege level.
    pub const fn dpl(self) -> u8 {
        (self.access() >> 5) & 0x03
    }
}

/// The complete GDT layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GdtTable {
    entries: [GdtEntry; GDT_ENTRY_COUNT],
}

impl GdtTable {
    /// All entries zeroed; not a usable GDT until [`GdtTable::new`] or a
    /// caller fills it.
    pub const EMPTY: Self = Self {
        entries: [GdtEntry::null(); GDT_ENTRY_COUNT],
    };

    /// Build the kernel table. `tss_base` and `tss_limit` describe the static
    /// TSS installed by [`super::tss`].
    pub const fn new(tss_base: u64, tss_limit: u32) -> Self {
        let [tss_low, tss_high] = GdtEntry::tss(tss_base, tss_limit);
        Self {
            entries: [
                GdtEntry::null(),
                GdtEntry::kernel_code(),
                GdtEntry::kernel_data(),
                GdtEntry::user_data(),
                GdtEntry::user_code(),
                tss_low,
                tss_high,
            ],
        }
    }

    /// Entry at `index`, or `None` when out of range.
    pub fn entry(&self, index: usize) -> Option<GdtEntry> {
        self.entries.get(index).copied()
    }

    /// GDT limit for `lgdt` (size in bytes minus one).
    pub const fn limit(&self) -> u16 {
        GDT_LIMIT
    }

    /// Linear base address of the table.
    pub fn base(&self) -> u64 {
        self.entries.as_ptr() as u64
    }
}

/// The 10-byte pseudo-descriptor consumed by `lgdt` and `lidt`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
#[cfg_attr(not(all(target_arch = "x86_64", not(test))), allow(dead_code))]
pub(crate) struct DescriptorTablePointer {
    pub(crate) limit: u16,
    pub(crate) base: u64,
}

#[repr(C, align(16))]
struct GdtStorage(UnsafeCell<GdtTable>);

// SAFETY: every access is serialized by `GDT_LOCK`. The CPU only observes the
// table after `lgdt` installs its address, and the storage has static lifetime.
unsafe impl Sync for GdtStorage {}

static GDT: GdtStorage = GdtStorage(UnsafeCell::new(GdtTable::EMPTY));
static GDT_LOCK: SpinLock<()> = SpinLock::new(());
static GDT_READY: AtomicBool = AtomicBool::new(false);

/// Build and install the GDT, including the TSS descriptor.
pub fn init(tss_base: u64, tss_limit: u32) {
    let _guard = GDT_LOCK.lock();
    let table = GdtTable::new(tss_base, tss_limit);
    // SAFETY: the lock is held, the destination is a static with the correct
    // size and alignment, and the table outlives every `lgdt` that refers to it.
    unsafe {
        GDT.0.get().write(table);
        load_table(&*GDT.0.get());
    }
    GDT_READY.store(true, Ordering::Release);
}

/// Reload the installed GDT. Does nothing before [`init`].
pub fn load() {
    if !GDT_READY.load(Ordering::Acquire) {
        return;
    }
    let _guard = GDT_LOCK.lock();
    // SAFETY: initialization completed and the table has static lifetime.
    unsafe {
        load_table(&*GDT.0.get());
    }
}

/// Whether [`init`] has installed the table.
pub fn is_initialized() -> bool {
    GDT_READY.load(Ordering::Acquire)
}

/// Load `GDTR`, reload CS with a far return, and reset the data segments.
fn load_table(table: &GdtTable) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let pointer = DescriptorTablePointer {
            limit: table.limit(),
            base: table.base(),
        };
        // SAFETY: `pointer` is a valid 10-byte GDTR image, the code selector is
        // the ring-0 long-mode code descriptor in this table, and the data
        // selector is the matching ring-0 data descriptor. The far return
        // reloads CS atomically after `lgdt`.
        unsafe {
            core::arch::asm!(
                "lgdt [{ptr}]",
                "push {cs}",
                "lea rdx, [rip + 2f]",
                "push rdx",
                "retfq",
                "2:",
                "mov ds, ax",
                "mov es, ax",
                "mov ss, ax",
                "xor eax, eax",
                "mov fs, ax",
                "mov gs, ax",
                ptr = in(reg) &pointer,
                cs = in(reg) KERNEL_CODE_SELECTOR as u64,
                inout("ax") KERNEL_DATA_SELECTOR => _,
                out("rdx") _,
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

    #[test]
    fn entry_encoding() {
        assert_eq!(size_of::<GdtEntry>(), 8);
        assert_eq!(GdtEntry::kernel_code().bits(), 0x00af_9a00_0000_ffff);
        assert_eq!(GdtEntry::kernel_data().bits(), 0x00cf_9200_0000_ffff);
        assert_eq!(GdtEntry::user_data().bits(), 0x00cf_f200_0000_ffff);
        assert_eq!(GdtEntry::user_code().bits(), 0x00af_fa00_0000_ffff);
        assert_eq!(GdtEntry::kernel_code().dpl(), 0);
        assert_eq!(GdtEntry::user_code().dpl(), 3);
        assert!(GdtEntry::kernel_data().is_present());
        assert!(!GdtEntry::null().is_present());
    }

    #[test]
    fn table_layout() {
        assert_eq!(size_of::<GdtTable>(), 7 * 8);
        let table = GdtTable::new(0x0000_0001_2345_6780, 103);
        assert_eq!(table.limit(), 55);
        assert_eq!(table.entry(0), Some(GdtEntry::null()));
        assert_eq!(table.entry(1), Some(GdtEntry::kernel_code()));
        assert_eq!(table.entry(2), Some(GdtEntry::kernel_data()));
        assert_eq!(table.entry(3), Some(GdtEntry::user_data()));
        assert_eq!(table.entry(4), Some(GdtEntry::user_code()));
        assert!(table.entry(7).is_none());
    }

    #[test]
    fn tss_descriptor_encodes_full_base() {
        let base = 0x0000_0001_2345_6780u64;
        let [low, high] = GdtEntry::tss(base, 103);
        assert_eq!(low.access(), 0x89);
        assert_eq!(low.limit(), 103);
        assert!(low.is_present());
        assert_eq!(low.dpl(), 0);
        assert_eq!(high.bits(), base >> 32);
        let decoded = low.base() as u64 | ((high.bits() & 0xffff_ffff) << 32);
        assert_eq!(decoded, base);
    }

    #[test]
    fn selectors() {
        assert_eq!(KERNEL_CODE_SELECTOR, 0x08);
        assert_eq!(KERNEL_DATA_SELECTOR, 0x10);
        assert_eq!(USER_DATA_SELECTOR, 0x1b);
        assert_eq!(USER_CODE_SELECTOR, 0x23);
        assert_eq!(TSS_SELECTOR, 0x28);
        assert_eq!(KERNEL_CODE_SELECTOR & 0x03, 0);
        assert_eq!(KERNEL_DATA_SELECTOR & 0x03, 0);
        assert_eq!(USER_DATA_SELECTOR & 0x03, 3);
        assert_eq!(USER_CODE_SELECTOR & 0x03, 3);
    }

    #[test]
    fn table_pointer_layout() {
        assert_eq!(size_of::<DescriptorTablePointer>(), 10);
    }
}
