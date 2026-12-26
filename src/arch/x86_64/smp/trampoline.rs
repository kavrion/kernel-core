//! Low-page trampoline image and executable mapping for AP parking.
//!
//! The code is a fixed byte image built and patched in Rust so host tests can
//! check every operand. See the parent module for the boot sequence.

use core::sync::atomic::Ordering;

use kernel_boot::{MemoryKind, MemoryRegion};

use super::{ApStack, MAX_APS};
use crate::mem::{Frame, PAGE_SIZE};
use crate::paging::{
    ENTRY_COUNT, FrameSource, IdentityPageMemory, PageTable, PageTableEntry, PageTableMemory,
};
use crate::{KernelError, KernelResult};

/// Highest low-memory address used for a trampoline page (below VGA/EBDA).
const LOW_LIMIT: u64 = 0xA0000;
/// Preferred trampoline page, matching the classic SMP trampoline address.
const PREFERRED_LOW_PAGE: u64 = 0x8000;
/// Bytes in a page, as a 64-bit value.
const PAGE_BYTES: u64 = PAGE_SIZE as u64;

/// A validated low trampoline page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LowTrampolinePage {
    base: u64,
}

impl LowTrampolinePage {
    /// Physical (and identity-mapped) page base.
    pub const fn base(self) -> u64 {
        self.base
    }

    /// SIPI vector for this page (`base >> 12`).
    pub const fn vector(self) -> u8 {
        (self.base >> 12) as u8
    }
}

/// Low conventional pages available for trampolines.
#[derive(Clone, Copy, Debug)]
pub struct LowTrampolinePages {
    pages: [u64; MAX_APS],
    count: usize,
}

impl LowTrampolinePages {
    /// Select up to `wanted` conventional pages below 640 KiB.
    ///
    /// Pages at or above 0x8000 are preferred (classic trampoline area); the
    /// 4 KiB page at address zero is never returned. The boot memory map is
    /// the authority: only `Conventional` regions are considered, so EBDA,
    /// VGA and firmware reservations are skipped.
    pub fn from_map(regions: &[MemoryRegion], wanted: usize) -> Self {
        let limit = wanted.min(MAX_APS);
        let mut pages = [0u64; MAX_APS];
        let mut count = 0usize;

        // First pass: classic area [0x8000, 0xA0000). Second pass: the rest of
        // the low 1 MiB (but never page zero).
        for (window_start, window_end) in [
            (PREFERRED_LOW_PAGE, LOW_LIMIT),
            (PAGE_BYTES, PREFERRED_LOW_PAGE),
        ] {
            if count == limit {
                break;
            }
            for region in regions {
                if region.kind != MemoryKind::Conventional {
                    continue;
                }
                let start = align_up(region.start.max(window_start));
                let end = region.start.saturating_add(region.len).min(window_end);
                let mut page = start;
                while page + PAGE_BYTES <= end && count < limit {
                    if !pages[..count].contains(&page) {
                        pages[count] = page;
                        count += 1;
                    }
                    page += PAGE_BYTES;
                }
                if count == limit {
                    break;
                }
            }
        }

        Self { pages, count }
    }

    /// Number of pages selected.
    pub const fn count(&self) -> usize {
        self.count
    }

    /// Page at `index`, or `None` when out of range.
    pub fn page(&self, index: usize) -> Option<LowTrampolinePage> {
        self.pages
            .get(index)
            .filter(|_| index < self.count)
            .map(|&base| LowTrampolinePage { base })
    }
}

/// Build and install the trampoline for one AP at `page`.
///
/// `cr3` must be a 4 KiB-aligned PML4 physical address below 4 GiB (the
/// trampoline loads it in 32-bit mode), and `entry` must be the identity-mapped
/// address of the 64-bit AP entry. `stack` comes from [`ap_stack`], so its top
/// is a writable kernel address.
pub fn install(page: LowTrampolinePage, cr3: u64, stack: ApStack, entry: u64) -> KernelResult<()> {
    let image = build_image(page, cr3, stack.top(), entry)?;

    // The 64-bit entry expects the SysV state observed after a `call`: RSP is
    // 8 modulo 16 and the slot at [rsp] is a return address. The AP never
    // returns, but a zero slot keeps unwinding and ABI checks predictable.
    let return_slot = (stack.top() - 8) as *mut u64;
    // SAFETY: `stack` is a dedicated static allocation of AP_STACK_SIZE bytes
    // from `ap_stack`, and `top - 8` is its last eight bytes. No other CPU
    // reads or writes this slot.
    unsafe {
        return_slot.write_unaligned(0);
    }

    // SAFETY: `page` comes from `LowTrampolinePages`, which only returns
    // 4 KiB-aligned Conventional pages below 640 KiB. The kernel identity map
    // covers that range with writable mappings, the page is not owned by the
    // frame allocator, and the source image is a distinct stack array, so the
    // ranges cannot overlap.
    unsafe {
        core::ptr::copy_nonoverlapping(image.as_ptr(), page.base as *mut u8, PAGE_SIZE);
    }
    // Publish the trampoline before the first SIPI reaches the AP.
    core::sync::atomic::fence(Ordering::SeqCst);
    Ok(())
}

/// Make `page` executable (and read-only) in the low identity map of `root`.
///
/// The boot identity map covers the first 2 MiB with a writable, non-executable
/// huge page: the AP can read the trampoline but would fault on the first
/// instruction fetched after paging is enabled. This splits that huge page in
/// `root` into 4 KiB entries (the rest stays writable and NX) and maps only the
/// trampoline page as RX. If the window is already backed by a page table, the
/// single leaf is updated instead.
///
/// Call it after writing every trampoline page: the page becomes read-only and
/// the AP trampoline sets `CR0.WP`.
pub fn make_low_page_executable<F: FrameSource>(
    frames: F,
    root: Frame,
    page: LowTrampolinePage,
) -> KernelResult<()> {
    let mut frames = frames;
    let mut memory = IdentityPageMemory;

    let pml4 = memory.table(root).entries[0];
    if !pml4.is_present() || pml4.is_huge() {
        return Err(KernelError::NotFound);
    }
    let pdpt = memory.table(Frame(pml4.address())).entries[0];
    if !pdpt.is_present() || pdpt.is_huge() {
        return Err(KernelError::NotFound);
    }
    let pd = Frame(pdpt.address());
    let pd_index = ((page.base >> 21) & 0x1ff) as usize;
    let pd_entry = memory.table(pd).entries[pd_index];
    if !pd_entry.is_present() {
        return Err(KernelError::NotFound);
    }

    if pd_entry.is_huge() {
        let pt_frame = frames.alloc_frame().ok_or(KernelError::NoMemory)?;
        let table = memory.table_mut(pt_frame);
        *table = PageTable::new();
        let phys_base = pd_entry.address().get();
        // Preserve the huge entry flags (present, writable, global, NX...) and
        // replace only the address and the huge-page bit for each 4 KiB leaf.
        let flags = pd_entry.bits() & !0x000f_ffff_ffff_f000 & !PageTableEntry::HUGE_PAGE;
        for (index, slot) in table.entries.iter_mut().enumerate().take(ENTRY_COUNT) {
            let phys = phys_base + (index as u64) * PAGE_BYTES;
            let mut bits = flags | phys;
            if phys == page.base {
                bits &= !PageTableEntry::WRITABLE;
                bits &= !PageTableEntry::NO_EXECUTE;
            }
            *slot = PageTableEntry::from_bits(bits);
        }
        memory.table_mut(pd).entries[pd_index] = PageTableEntry::from_bits(
            pt_frame.start().get() | PageTableEntry::PRESENT | PageTableEntry::WRITABLE,
        );
        return Ok(());
    }

    let pt = Frame(pd_entry.address());
    let index = ((page.base >> 12) & 0x1ff) as usize;
    let leaf = memory.table(pt).entries[index];
    if !leaf.is_present() || leaf.is_huge() {
        return Err(KernelError::NotFound);
    }
    let bits = leaf.bits() & !PageTableEntry::WRITABLE & !PageTableEntry::NO_EXECUTE;
    memory.table_mut(pt).entries[index] = PageTableEntry::from_bits(bits);
    Ok(())
}

const fn align_up(value: u64) -> u64 {
    (value + PAGE_BYTES - 1) & !(PAGE_BYTES - 1)
}

// Trampoline layout. The code uses EBP/RBP as the page base; every absolute
// displacement below is relative to it. Slots hold mutable data patched by
// `build_image`.
const PROT32_OFFSET: usize = 0x40;
const PROT64_OFFSET: usize = 0x90;
const GDT_OFFSET: usize = 0x100;
const GDT_PTR_OFFSET: usize = 0x120;
const LJMP32_OFFSET: usize = 0x128;
const LJMP64_OFFSET: usize = 0x130;
const CR3_OFFSET: usize = 0x140;
const STACK_OFFSET: usize = 0x148;
const ENTRY_OFFSET: usize = 0x150;
const GDT_LIMIT: u16 = 4 * 8 - 1;

/// 16-bit stage: point DS/ES/SS at the trampoline segment, compute the linear
/// page base in EBP, load the private GDT and enter 32-bit protected mode
/// through a far pointer slot.
///
/// Real-mode data accesses use 16-bit offsets inside the CS segment; using a
/// linear base as a flat address does not work above 64 KiB because real-mode
/// segment limits are 64 KiB.
const CODE16: [u8; 46] = [
    0xfa, 0xfc, 0x8c, 0xc8, 0x8e, 0xd8, 0x8e, 0xc0, 0x8e, 0xd0, 0xbc, 0x00, 0x0f, 0x66, 0x31, 0xc0,
    0x8c, 0xc8, 0x66, 0xc1, 0xe0, 0x04, 0x66, 0x89, 0xc5, 0x66, 0x0f, 0x01, 0x16, 0x20, 0x01, 0x0f,
    0x20, 0xc0, 0x66, 0x83, 0xc8, 0x01, 0x0f, 0x22, 0xc0, 0x66, 0xff, 0x2e, 0x28, 0x01,
];

/// 32-bit stage: flat data segments, PAE, LME+NXE, shared CR3, paging on and
/// a far jump into the 64-bit code segment.
const CODE32: [u8; 65] = [
    0x66, 0xb8, 0x10, 0x00, 0x8e, 0xd8, 0x8e, 0xc0, 0x8e, 0xd0, 0x8e, 0xe0, 0x8e, 0xe8, 0x0f, 0x20,
    0xe0, 0x0d, 0x20, 0x06, 0x00, 0x00, 0x0f, 0x22, 0xe0, 0xb9, 0x80, 0x00, 0x00, 0xc0, 0x0f, 0x32,
    0x0d, 0x00, 0x09, 0x00, 0x00, 0x0f, 0x30, 0x8b, 0x85, 0x40, 0x01, 0x00, 0x00, 0x0f, 0x22, 0xd8,
    0x0f, 0x20, 0xc0, 0x0d, 0x01, 0x00, 0x01, 0x80, 0x0f, 0x22, 0xc0, 0xff, 0xad, 0x30, 0x01, 0x00,
    0x00,
];

/// 64-bit stage: own stack and jump to the Rust entry.
const CODE64: [u8; 16] = [
    0x48, 0x8b, 0xa5, 0x48, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x85, 0x50, 0x01, 0x00, 0x00, 0xff, 0xe0,
];

fn build_image(
    page: LowTrampolinePage,
    cr3: u64,
    stack_top: u64,
    entry: u64,
) -> KernelResult<[u8; PAGE_SIZE]> {
    let base = page.base;
    if base < PAGE_BYTES || !base.is_multiple_of(PAGE_BYTES) || base + PAGE_BYTES > LOW_LIMIT {
        return Err(KernelError::InvalidArgument);
    }
    let vector = base >> 12;
    if vector == 0 || vector > u8::MAX as u64 {
        return Err(KernelError::InvalidArgument);
    }
    let cr3 = u32::try_from(cr3).map_err(|_| KernelError::InvalidArgument)?;
    if cr3 == 0 || cr3 % PAGE_BYTES as u32 != 0 {
        return Err(KernelError::InvalidArgument);
    }
    if stack_top == 0 || !stack_top.is_multiple_of(16) {
        return Err(KernelError::InvalidArgument);
    }
    if entry == 0 {
        return Err(KernelError::InvalidArgument);
    }

    let mut image = [0u8; PAGE_SIZE];
    image[..CODE16.len()].copy_from_slice(&CODE16);
    image[PROT32_OFFSET..PROT32_OFFSET + CODE32.len()].copy_from_slice(&CODE32);
    image[PROT64_OFFSET..PROT64_OFFSET + CODE64.len()].copy_from_slice(&CODE64);

    // GDT: null, 64-bit code (0x08), data (0x10), 32-bit code (0x18).
    // The accessed bit is pre-set: the AP loads these descriptors with
    // CR0.WP=1 from an RX page, and the CPU writes A back into the GDT unless
    // it is already set.
    let gdt = [
        0u64,
        0x00af_9b00_0000_ffff,
        0x00cf_9300_0000_ffff,
        0x00cf_9b00_0000_ffff,
    ];
    for (index, descriptor) in gdt.iter().enumerate() {
        let offset = GDT_OFFSET + index * 8;
        image[offset..offset + 8].copy_from_slice(&descriptor.to_le_bytes());
    }
    image[GDT_PTR_OFFSET..GDT_PTR_OFFSET + 2].copy_from_slice(&GDT_LIMIT.to_le_bytes());
    let gdt_base =
        u32::try_from(base + GDT_OFFSET as u64).map_err(|_| KernelError::InvalidArgument)?;
    image[GDT_PTR_OFFSET + 2..GDT_PTR_OFFSET + 6].copy_from_slice(&gdt_base.to_le_bytes());

    let prot32 =
        u32::try_from(base + PROT32_OFFSET as u64).map_err(|_| KernelError::InvalidArgument)?;
    let prot64 =
        u32::try_from(base + PROT64_OFFSET as u64).map_err(|_| KernelError::InvalidArgument)?;
    image[LJMP32_OFFSET..LJMP32_OFFSET + 4].copy_from_slice(&prot32.to_le_bytes());
    image[LJMP32_OFFSET + 4..LJMP32_OFFSET + 6].copy_from_slice(&0x18u16.to_le_bytes());
    image[LJMP64_OFFSET..LJMP64_OFFSET + 4].copy_from_slice(&prot64.to_le_bytes());
    image[LJMP64_OFFSET + 4..LJMP64_OFFSET + 6].copy_from_slice(&0x08u16.to_le_bytes());

    image[CR3_OFFSET..CR3_OFFSET + 4].copy_from_slice(&cr3.to_le_bytes());
    image[STACK_OFFSET..STACK_OFFSET + 8].copy_from_slice(&stack_top.to_le_bytes());
    image[ENTRY_OFFSET..ENTRY_OFFSET + 8].copy_from_slice(&entry.to_le_bytes());
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::super::ap_stack;
    use super::*;
    use kernel_boot::{MemoryKind, MemoryRegion};

    fn region(start: u64, len: u64, kind: MemoryKind) -> MemoryRegion {
        MemoryRegion { start, len, kind }
    }

    fn low_page(base: u64) -> LowTrampolinePage {
        LowTrampolinePage { base }
    }

    #[test]
    fn low_pages_prefer_the_classic_area() {
        let regions = [region(0, 0xa0000, MemoryKind::Conventional)];
        let pages = LowTrampolinePages::from_map(&regions, 3);
        assert_eq!(pages.count(), 3);
        assert_eq!(pages.page(0).map(LowTrampolinePage::base), Some(0x8000));
        assert_eq!(pages.page(1).map(LowTrampolinePage::base), Some(0x9000));
        assert_eq!(pages.page(2).map(LowTrampolinePage::base), Some(0xa000));
        assert_eq!(pages.page(3), None);
    }

    #[test]
    fn low_pages_skip_reserved_regions_and_page_zero() {
        let regions = [
            region(0, 0x1000, MemoryKind::Conventional),
            region(0x1000, 0x7000, MemoryKind::Reserved),
            region(0x8000, 0x1000, MemoryKind::LoaderData),
            region(0x9000, 0x1000, MemoryKind::Conventional),
        ];
        let pages = LowTrampolinePages::from_map(&regions, 4);
        assert_eq!(pages.count(), 1);
        assert_eq!(pages.page(0).map(LowTrampolinePage::base), Some(0x9000));
    }

    #[test]
    fn low_pages_fall_back_below_the_classic_area() {
        let regions = [region(0x1000, 0x7000, MemoryKind::Conventional)];
        let pages = LowTrampolinePages::from_map(&regions, 2);
        assert_eq!(pages.count(), 2);
        assert_eq!(pages.page(0).map(LowTrampolinePage::base), Some(0x1000));
        assert_eq!(pages.page(1).map(LowTrampolinePage::base), Some(0x2000));
    }

    #[test]
    fn low_pages_align_unaligned_regions_and_cap_below_vga() {
        let regions = [region(0x8001, 0x1ffff, MemoryKind::Conventional)];
        let pages = LowTrampolinePages::from_map(&regions, MAX_APS);
        let first = pages.page(0).map(LowTrampolinePage::base);
        assert_eq!(first, Some(0x9000));
        for index in 0..pages.count() {
            let base = pages.page(index).map(LowTrampolinePage::base).unwrap();
            assert!(base >= 0x1000);
            assert!(base + PAGE_BYTES <= LOW_LIMIT);
        }
    }

    #[test]
    fn low_pages_reject_a_map_without_conventional_memory() {
        let regions = [
            region(0, 0xa0000, MemoryKind::Reserved),
            region(0x1000, 0x1000, MemoryKind::LoaderData),
            region(0x2000, 0x1000, MemoryKind::AcpiReclaim),
        ];
        let pages = LowTrampolinePages::from_map(&regions, 4);
        assert_eq!(pages.count(), 0);
        assert_eq!(pages.page(0), None);
    }

    #[test]
    fn low_pages_respect_the_requested_count() {
        let regions = [region(0, 0xa0000, MemoryKind::Conventional)];
        let pages = LowTrampolinePages::from_map(&regions, 1);
        assert_eq!(pages.count(), 1);
        assert_eq!(pages.page(0).map(LowTrampolinePage::base), Some(0x8000));
        assert_eq!(LowTrampolinePages::from_map(&regions, 0).count(), 0);
    }

    #[test]
    fn trampoline_vector_is_the_page_number() {
        assert_eq!(low_page(0x8000).vector(), 0x08);
        assert_eq!(low_page(0x9000).vector(), 0x09);
        assert_eq!(low_page(0x9f000).vector(), 0x9f);
    }

    #[test]
    fn image_patches_the_gdt_far_jumps_and_parameters() {
        let page = low_page(0x8000);
        let stack = ap_stack(0).unwrap();
        let image =
            build_image(page, 0x0123_4000, stack.top(), 0x0000_0001_2345_6780).expect("image");

        assert_eq!(&image[..2], &[0xfa, 0xfc][..], "cli/cld");
        assert_eq!(
            &image[0x19..0x1f],
            &[0x66, 0x0f, 0x01, 0x16, 0x20, 0x01][..]
        );
        assert_eq!(&image[0x29..0x2e], &[0x66, 0xff, 0x2e, 0x28, 0x01][..]);
        assert_eq!(&image[0x40..0x42], &[0x66, 0xb8][..], "mov ax,0x18");
        assert_eq!(
            &image[0x7b..0x81],
            &[0xff, 0xad, 0x30, 0x01, 0x00, 0x00][..]
        );
        assert_eq!(&image[0x90..0x92], &[0x48, 0x8b][..], "mov rsp,[rbp]");

        let gdt = [
            0u64,
            0x00af_9b00_0000_ffff,
            0x00cf_9300_0000_ffff,
            0x00cf_9b00_0000_ffff,
        ];
        for (index, descriptor) in gdt.iter().enumerate() {
            let offset = GDT_OFFSET + index * 8;
            assert_eq!(
                u64::from_le_bytes(image[offset..offset + 8].try_into().unwrap()),
                *descriptor
            );
        }
        assert_eq!(
            u16::from_le_bytes(
                image[GDT_PTR_OFFSET..GDT_PTR_OFFSET + 2]
                    .try_into()
                    .unwrap()
            ),
            GDT_LIMIT
        );
        assert_eq!(
            u32::from_le_bytes(
                image[GDT_PTR_OFFSET + 2..GDT_PTR_OFFSET + 6]
                    .try_into()
                    .unwrap()
            ),
            0x8100
        );
        assert_eq!(
            u32::from_le_bytes(image[LJMP32_OFFSET..LJMP32_OFFSET + 4].try_into().unwrap()),
            0x8040
        );
        assert_eq!(
            u16::from_le_bytes(
                image[LJMP32_OFFSET + 4..LJMP32_OFFSET + 6]
                    .try_into()
                    .unwrap()
            ),
            0x18
        );
        assert_eq!(
            u32::from_le_bytes(image[LJMP64_OFFSET..LJMP64_OFFSET + 4].try_into().unwrap()),
            0x8090
        );
        assert_eq!(
            u16::from_le_bytes(
                image[LJMP64_OFFSET + 4..LJMP64_OFFSET + 6]
                    .try_into()
                    .unwrap()
            ),
            0x08
        );
        assert_eq!(
            u32::from_le_bytes(image[CR3_OFFSET..CR3_OFFSET + 4].try_into().unwrap()),
            0x0123_4000
        );
        assert_eq!(
            u64::from_le_bytes(image[STACK_OFFSET..STACK_OFFSET + 8].try_into().unwrap()),
            stack.top()
        );
        assert_eq!(
            u64::from_le_bytes(image[ENTRY_OFFSET..ENTRY_OFFSET + 8].try_into().unwrap()),
            0x0000_0001_2345_6780
        );
    }

    #[test]
    fn image_rejects_invalid_inputs() {
        let page = low_page(0x8000);
        let stack = ap_stack(0).unwrap();
        assert!(build_image(low_page(0), 0x1000, stack.top(), 0x1000).is_err());
        assert!(build_image(low_page(0x8001), 0x1000, stack.top(), 0x1000).is_err());
        assert!(build_image(low_page(0xa0000), 0x1000, stack.top(), 0x1000).is_err());
        assert!(build_image(page, 0, stack.top(), 0x1000).is_err());
        assert!(build_image(page, 0x1001, stack.top(), 0x1000).is_err());
        assert!(build_image(page, 0x1_0000_0000, stack.top(), 0x1000).is_err());
        assert!(build_image(page, 0x1000, 0, 0x1000).is_err());
        assert!(build_image(page, 0x1000, stack.top() - 8, 0x1000).is_err());
        assert!(build_image(page, 0x1000, stack.top(), 0).is_err());
    }
}
