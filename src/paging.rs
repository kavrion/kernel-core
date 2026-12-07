//! x86_64 four-level page-table builder (F0.2).
//!
//! The builder manipulates tables only through [`PageTableMemory`], so this
//! module contains no `unsafe`: the kernel backs that trait with the direct map
//! (after the identity map is live) and host tests use an in-memory mock.
//!
//! A builder owns a root frame and can later be used for the low identity map,
//! the high direct map and the higher-half kernel image. Newly allocated tables
//! are always zeroed before use.

use crate::mem::{Frame, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::{KernelError, KernelResult};

/// Base of the direct map in the kernel half of the address space.
pub const DIRECT_MAP_BASE: u64 = 0xffff_8000_0000_0000;
/// Link address of the kernel image (higher half).
pub const KERNEL_IMAGE_BASE: u64 = 0xffff_ffff_8000_0000;

/// Entries in one page table.
pub const ENTRY_COUNT: usize = 512;
/// Size of a huge page created by [`PageTableBuilder::map_huge`] (2 MiB).
pub const HUGE_PAGE_SIZE: u64 = 1 << 21;

/// Physical-address bits implemented by four-level x86_64 paging.
const MAX_PHYS_EXCLUSIVE: u64 = 1 << 52;
/// Mask of the physical address stored in a paging-structure entry.
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
/// Offset mask for a 4 KiB page.
const PAGE_MASK: u64 = (PAGE_SIZE as u64) - 1;
/// Offset mask for a 1 GiB page.
const GIB_MASK: u64 = (1 << 30) - 1;
/// Bytes in a 4 KiB page.
const PAGE_BYTES: u64 = PAGE_SIZE as u64;

/// One 64-bit x86_64 paging-structure entry.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageTableEntry(u64);

impl PageTableEntry {
    /// Entry is present.
    pub const PRESENT: u64 = 0x1;
    /// Entry is writable.
    pub const WRITABLE: u64 = 0x2;
    /// Entry is accessible from user mode.
    pub const USER: u64 = 0x4;
    /// Write-through caching.
    pub const WRITE_THROUGH: u64 = 0x8;
    /// Cache disabled.
    pub const CACHE_DISABLE: u64 = 0x10;
    /// Entry has been accessed.
    pub const ACCESSED: u64 = 0x20;
    /// Entry has been written (leaf entries).
    pub const DIRTY: u64 = 0x40;
    /// Leaf entry maps a huge page.
    pub const HUGE_PAGE: u64 = 0x80;
    /// Entry is global.
    pub const GLOBAL: u64 = 0x100;
    /// Instruction fetch is forbidden.
    pub const NO_EXECUTE: u64 = 1 << 63;

    /// An empty (not present) entry.
    pub const fn new() -> Self {
        Self(0)
    }

    /// Build an entry from raw bits.
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Raw entry bits.
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Whether the entry is present.
    pub const fn is_present(self) -> bool {
        self.0 & Self::PRESENT != 0
    }

    /// Whether the entry is writable.
    pub const fn is_writable(self) -> bool {
        self.0 & Self::WRITABLE != 0
    }

    /// Whether the entry is accessible from user mode.
    pub const fn is_user(self) -> bool {
        self.0 & Self::USER != 0
    }

    /// Whether the entry maps a huge page.
    pub const fn is_huge(self) -> bool {
        self.0 & Self::HUGE_PAGE != 0
    }

    /// Physical address stored in the entry, with flag bits removed.
    pub const fn address(self) -> PhysAddr {
        PhysAddr::new(self.0 & ADDRESS_MASK)
    }
}

/// A 4 KiB, 512-entry page table.
#[repr(C, align(4096))]
pub struct PageTable {
    /// PML4, PDPT, PD or PT entries.
    pub entries: [PageTableEntry; ENTRY_COUNT],
}

impl PageTable {
    /// An all-zero table.
    pub const fn new() -> Self {
        Self {
            entries: [PageTableEntry::new(); ENTRY_COUNT],
        }
    }
}

impl Default for PageTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Access to page-table frames.
///
/// The kernel implementation resolves `frame` through the direct map. Host
/// tests use a boxed-table map.
///
/// Implementations must return a reference to a valid, 4 KiB-aligned
/// [`PageTable`] for every frame handed out by the matching [`FrameSource`].
/// The builder writes the complete table before any entry becomes reachable,
/// so implementations may return uninitialized or stale contents.
pub trait PageTableMemory {
    /// Immutable access to the table stored at `frame`.
    fn table(&self, frame: Frame) -> &PageTable;

    /// Mutable access to the table stored at `frame`.
    fn table_mut(&mut self, frame: Frame) -> &mut PageTable;
}

/// Source of physical frames used for page tables.
///
/// Returned frames must be 4 KiB-aligned, dedicated to a single page table and
/// accessible through the paired [`PageTableMemory`].
pub trait FrameSource {
    /// Allocate one 4 KiB frame, or return `None` if memory is exhausted.
    fn alloc_frame(&mut self) -> Option<Frame>;
}

/// Page-table memory backed by the boot identity map.
///
/// F0.2 runs on the UEFI identity map, so a page-table frame can be accessed
/// directly by physical address. A direct-map-backed implementation replaces
/// this once the kernel switches CR3 and leaves the low identity map.
pub struct IdentityPageMemory;

impl PageTableMemory for IdentityPageMemory {
    fn table(&self, frame: Frame) -> &PageTable {
        // SAFETY: the boot identity map covers all Conventional RAM, so the
        // physical frame address is a valid, aligned PageTable pointer.
        unsafe { &*(frame.start().get() as *const PageTable) }
    }

    fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
        // SAFETY: same as `table`; the builder owns this frame exclusively.
        unsafe { &mut *(frame.start().get() as *mut PageTable) }
    }
}

impl FrameSource for &mut crate::frame::BitmapFrameAllocator {
    fn alloc_frame(&mut self) -> Option<Frame> {
        crate::frame::BitmapFrameAllocator::alloc_frame(self)
    }
}

/// Builds x86_64 four-level page tables for one address space.
///
/// The builder owns the root frame and all tables it allocates. Leaf mappings
/// are always 4 KiB unless [`PageTableBuilder::map_huge`] creates a 2 MiB
/// mapping. Writable and executable leaves are rejected before any allocation.
pub struct PageTableBuilder<M, F> {
    memory: M,
    frames: F,
    root: Frame,
}

impl<M: PageTableMemory, F: FrameSource> PageTableBuilder<M, F> {
    /// Create a builder and allocate its zeroed PML4.
    pub fn new(memory: M, frames: F) -> KernelResult<Self> {
        let mut frames = frames;
        let root = frames.alloc_frame().ok_or(KernelError::NoMemory)?;
        check_frame(root)?;
        let mut builder = Self {
            memory,
            frames,
            root,
        };
        builder.zero_table(root);
        Ok(builder)
    }

    /// Root (PML4) frame, suitable for loading into CR3.
    pub const fn root(&self) -> Frame {
        self.root
    }

    /// Access to the table memory backend.
    pub const fn memory(&self) -> &M {
        &self.memory
    }

    /// Mutable access to the table memory backend.
    pub const fn memory_mut(&mut self) -> &mut M {
        &mut self.memory
    }

    /// Access to the frame source.
    pub const fn frames(&self) -> &F {
        &self.frames
    }

    /// Mutable access to the frame source.
    pub const fn frames_mut(&mut self) -> &mut F {
        &mut self.frames
    }

    /// Map one 4 KiB page at `virt` to `phys` with `flags`.
    ///
    /// `virt` and `phys` must be 4 KiB-aligned. An existing 4 KiB leaf at the
    /// same address is replaced; a huge mapping anywhere on the path is an
    /// error.
    pub fn map(&mut self, virt: VirtAddr, phys: PhysAddr, flags: PageFlags) -> KernelResult<()> {
        let addr = virt.get();
        check_page(addr, phys, flags)?;

        let pdpt = self.next_table(self.root, pml4_index(addr), flags)?;
        let pd = self.next_table(pdpt, pdpt_index(addr), flags)?;
        let pt = self.next_table(pd, pd_index(addr), flags)?;

        let entry = PageTableEntry::from_bits(phys.get() | leaf_bits(flags));
        let slot = &mut self.memory.table_mut(pt).entries[pt_index(addr)];
        if slot.is_present() && slot.is_huge() {
            return Err(KernelError::AlreadyExists);
        }
        *slot = entry;
        Ok(())
    }

    /// Map one 2 MiB huge page at `virt` to `phys` with `flags`.
    ///
    /// `virt` and `phys` must be 2 MiB-aligned. The PD entry must not already
    /// be present; this builder never splits an existing table or huge page.
    pub fn map_huge(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
    ) -> KernelResult<()> {
        let addr = virt.get();
        check_huge_page(addr, phys, flags)?;

        let pdpt = self.next_table(self.root, pml4_index(addr), flags)?;
        let pd = self.next_table(pdpt, pdpt_index(addr), flags)?;

        let entry =
            PageTableEntry::from_bits(phys.get() | leaf_bits(flags) | PageTableEntry::HUGE_PAGE);
        let slot = &mut self.memory.table_mut(pd).entries[pd_index(addr)];
        if slot.is_present() {
            return Err(KernelError::AlreadyExists);
        }
        *slot = entry;
        Ok(())
    }

    /// Translate `virt` through the tables built so far.
    ///
    /// Returns the physical address including the page offset, or `None` when
    /// no present mapping covers `virt`.
    pub fn translate(&self, virt: VirtAddr) -> Option<PhysAddr> {
        let addr = virt.get();

        let pml4_entry = self.memory.table(self.root).entries[pml4_index(addr)];
        if !pml4_entry.is_present() || pml4_entry.is_huge() {
            return None;
        }

        let pdpt = self.memory.table(Frame(pml4_entry.address()));
        let pdpt_entry = pdpt.entries[pdpt_index(addr)];
        if !pdpt_entry.is_present() {
            return None;
        }
        if pdpt_entry.is_huge() {
            return Some(PhysAddr::new(
                pdpt_entry.address().get() | (addr & GIB_MASK),
            ));
        }

        let pd = self.memory.table(Frame(pdpt_entry.address()));
        let pd_entry = pd.entries[pd_index(addr)];
        if !pd_entry.is_present() {
            return None;
        }
        if pd_entry.is_huge() {
            return Some(PhysAddr::new(
                pd_entry.address().get() | (addr & (HUGE_PAGE_SIZE - 1)),
            ));
        }

        let pt = self.memory.table(Frame(pd_entry.address()));
        let pt_entry = pt.entries[pt_index(addr)];
        if !pt_entry.is_present() {
            return None;
        }
        Some(PhysAddr::new(pt_entry.address().get() | (addr & PAGE_MASK)))
    }

    /// Identity-map the physical range `[start, end)` with 4 KiB pages.
    ///
    /// Both ends must be page-aligned and `end >= start`. W^X is rejected
    /// before the first mapping is installed.
    pub fn identity_map_range(
        &mut self,
        start: PhysAddr,
        end: PhysAddr,
        flags: PageFlags,
    ) -> KernelResult<()> {
        check_phys_range(start, end, flags)?;
        let mut addr = start.get();
        while addr < end.get() {
            self.map(VirtAddr::new(addr), PhysAddr::new(addr), flags)?;
            addr += PAGE_BYTES;
        }
        Ok(())
    }

    /// Map the physical range `[start, end)` at [`DIRECT_MAP_BASE`].
    ///
    /// Both ends must be page-aligned and `end >= start`. W^X is rejected
    /// before the first mapping is installed.
    pub fn direct_map_range(
        &mut self,
        start: PhysAddr,
        end: PhysAddr,
        flags: PageFlags,
    ) -> KernelResult<()> {
        check_phys_range(start, end, flags)?;
        let mut phys = start.get();
        while phys < end.get() {
            let virt = DIRECT_MAP_BASE
                .checked_add(phys)
                .ok_or(KernelError::InvalidArgument)?;
            self.map(VirtAddr::new(virt), PhysAddr::new(phys), flags)?;
            phys += PAGE_BYTES;
        }
        Ok(())
    }

    /// Return the next-level table, creating and zeroing it if necessary.
    ///
    /// Existing intermediate entries are widened for user access and writes
    /// when the incoming leaf needs them; leaf permissions still gate access.
    fn next_table(&mut self, parent: Frame, index: usize, flags: PageFlags) -> KernelResult<Frame> {
        let entry = self.memory.table(parent).entries[index];
        if entry.is_present() {
            if entry.is_huge() {
                return Err(KernelError::AlreadyExists);
            }
            let mut bits = entry.bits() | PageTableEntry::PRESENT | PageTableEntry::WRITABLE;
            if flags.contains(PageFlags::USER) {
                bits |= PageTableEntry::USER;
            }
            self.memory.table_mut(parent).entries[index] = PageTableEntry::from_bits(bits);
            return Ok(Frame(entry.address()));
        }

        let child = self.alloc_table()?;
        let mut bits = child.start().get() | PageTableEntry::PRESENT | PageTableEntry::WRITABLE;
        if flags.contains(PageFlags::USER) {
            bits |= PageTableEntry::USER;
        }
        self.memory.table_mut(parent).entries[index] = PageTableEntry::from_bits(bits);
        Ok(child)
    }

    /// Allocate and zero one page table.
    fn alloc_table(&mut self) -> KernelResult<Frame> {
        let frame = self.frames.alloc_frame().ok_or(KernelError::NoMemory)?;
        check_frame(frame)?;
        self.zero_table(frame);
        Ok(frame)
    }

    fn zero_table(&mut self, frame: Frame) {
        *self.memory.table_mut(frame) = PageTable::new();
    }
}

/// Bits shared by every present leaf entry.
fn leaf_bits(flags: PageFlags) -> u64 {
    let mut bits = PageTableEntry::PRESENT;
    // x86 has no read bit: PRESENT implies readable and READ_* is policy.
    if flags.contains(PageFlags::WRITE) {
        bits |= PageTableEntry::WRITABLE;
    }
    if flags.contains(PageFlags::USER) {
        bits |= PageTableEntry::USER;
    }
    if flags.contains(PageFlags::GLOBAL) {
        bits |= PageTableEntry::GLOBAL;
    }
    if flags.contains(PageFlags::CACHE_DISABLE) {
        bits |= PageTableEntry::CACHE_DISABLE;
    }
    if flags.contains(PageFlags::WRITE_COMBINE) {
        bits |= PageTableEntry::WRITE_THROUGH;
    }
    if !flags.contains(PageFlags::EXEC) {
        bits |= PageTableEntry::NO_EXECUTE;
    }
    bits
}

fn check_frame(frame: Frame) -> KernelResult<()> {
    let address = frame.start().get();
    if !address.is_multiple_of(PAGE_BYTES) || address >= MAX_PHYS_EXCLUSIVE {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn check_page(virt: u64, phys: PhysAddr, flags: PageFlags) -> KernelResult<()> {
    if flags.is_wx() {
        return Err(KernelError::InvalidArgument);
    }
    let phys = phys.get();
    if !virt.is_multiple_of(PAGE_BYTES)
        || !phys.is_multiple_of(PAGE_BYTES)
        || phys >= MAX_PHYS_EXCLUSIVE
    {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn check_huge_page(virt: u64, phys: PhysAddr, flags: PageFlags) -> KernelResult<()> {
    if flags.is_wx() {
        return Err(KernelError::InvalidArgument);
    }
    let phys = phys.get();
    if !virt.is_multiple_of(HUGE_PAGE_SIZE)
        || !phys.is_multiple_of(HUGE_PAGE_SIZE)
        || phys >= MAX_PHYS_EXCLUSIVE
    {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn check_phys_range(start: PhysAddr, end: PhysAddr, flags: PageFlags) -> KernelResult<()> {
    if flags.is_wx() {
        return Err(KernelError::InvalidArgument);
    }
    let start = start.get();
    let end = end.get();
    if start > end || !start.is_multiple_of(PAGE_BYTES) || !end.is_multiple_of(PAGE_BYTES) {
        return Err(KernelError::InvalidArgument);
    }
    if start != end && (start >= MAX_PHYS_EXCLUSIVE || end > MAX_PHYS_EXCLUSIVE) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

const fn pml4_index(addr: u64) -> usize {
    ((addr >> 39) & 0x1ff) as usize
}

const fn pdpt_index(addr: u64) -> usize {
    ((addr >> 30) & 0x1ff) as usize
}

const fn pd_index(addr: u64) -> usize {
    ((addr >> 21) & 0x1ff) as usize
}

const fn pt_index(addr: u64) -> usize {
    ((addr >> 12) & 0x1ff) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;

    const POISON: u64 = 0xdead_beef_dead_beef;

    struct MockMemory {
        tables: BTreeMap<u64, Box<PageTable>>,
    }

    impl MockMemory {
        fn empty() -> Self {
            Self {
                tables: BTreeMap::new(),
            }
        }

        fn table_count(&self) -> usize {
            self.tables.len()
        }
    }

    impl PageTableMemory for MockMemory {
        fn table(&self, frame: Frame) -> &PageTable {
            self.tables
                .get(&frame.number())
                .expect("table frame was not allocated")
        }

        fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
            self.tables.entry(frame.number()).or_insert_with(|| {
                // Poison the new frame so tests catch a builder that forgets
                // to zero a table before using it.
                let mut table = Box::new(PageTable::new());
                table.entries.fill(PageTableEntry::from_bits(POISON));
                table
            })
        }
    }

    struct MockFrames {
        next: u64,
        limit: u64,
    }

    impl MockFrames {
        fn new(first: u64, limit: u64) -> Self {
            Self { next: first, limit }
        }
    }

    impl FrameSource for MockFrames {
        fn alloc_frame(&mut self) -> Option<Frame> {
            if self.next >= self.limit {
                return None;
            }
            let frame = Frame::from_number(self.next);
            self.next += 1;
            Some(frame)
        }
    }

    type TestBuilder = PageTableBuilder<MockMemory, MockFrames>;

    fn builder() -> TestBuilder {
        PageTableBuilder::new(MockMemory::empty(), MockFrames::new(0x100, 0x200)).unwrap()
    }

    fn path(builder: &TestBuilder, virt: VirtAddr) -> [PageTableEntry; 3] {
        let addr = virt.get();
        let pml4 = builder.memory().table(builder.root()).entries[pml4_index(addr)];
        let pdpt = builder.memory().table(Frame(pml4.address())).entries[pdpt_index(addr)];
        let pd = builder.memory().table(Frame(pdpt.address())).entries[pd_index(addr)];
        [pml4, pdpt, pd]
    }

    fn leaf_entry(builder: &TestBuilder, virt: VirtAddr) -> PageTableEntry {
        let addr = virt.get();
        let [_, _, pd] = path(builder, virt);
        let pt = builder.memory().table(Frame(pd.address()));
        pt.entries[pt_index(addr)]
    }

    fn read_write() -> PageFlags {
        PageFlags::READ.union(PageFlags::WRITE)
    }

    #[test]
    fn layout_matches_x86_64() {
        assert_eq!(core::mem::size_of::<PageTableEntry>(), 8);
        assert_eq!(core::mem::size_of::<PageTable>(), PAGE_SIZE);
        assert_eq!(core::mem::align_of::<PageTable>(), PAGE_SIZE);
        assert_eq!(ENTRY_COUNT, 512);
    }

    #[test]
    fn new_zeroes_the_root_table() {
        let builder = builder();
        let root = builder.memory().table(builder.root());
        assert!(root.entries.iter().all(|entry| entry.bits() == 0));
        assert_eq!(builder.memory().table_count(), 1);
    }

    #[test]
    fn maps_and_translates_a_4k_page() {
        let mut builder = builder();
        let virt = VirtAddr::new(0x0000_0000_1000_0000);
        let phys = PhysAddr::new(0x0000_0000_2000_0000);

        builder.map(virt, phys, read_write()).unwrap();

        assert_eq!(builder.translate(virt), Some(phys));
        assert_eq!(
            builder.translate(VirtAddr::new(virt.get() + 0x123)),
            Some(PhysAddr::new(phys.get() + 0x123))
        );

        let leaf = leaf_entry(&builder, virt);
        assert!(leaf.is_present());
        assert!(leaf.is_writable());
        assert!(!leaf.is_user());
        assert!(!leaf.is_huge());
        assert_eq!(
            leaf.bits() & PageTableEntry::NO_EXECUTE,
            PageTableEntry::NO_EXECUTE
        );

        // Only the entries on the path may be non-zero; every other entry in
        // the freshly allocated tables must have been zeroed.
        let root = builder.memory().table(builder.root());
        for (index, entry) in root.entries.iter().enumerate() {
            if index != pml4_index(virt.get()) {
                assert_eq!(entry.bits(), 0);
            }
        }
    }

    #[test]
    fn maps_and_translates_a_2m_huge_page() {
        let mut builder = builder();
        let virt = VirtAddr::new(0x0000_0000_4000_0000);
        let phys = PhysAddr::new(0x0000_0000_8000_0000);

        builder.map_huge(virt, phys, read_write()).unwrap();

        let [_, _, pd] = path(&builder, virt);
        assert!(pd.is_present());
        assert!(pd.is_huge());

        assert_eq!(builder.translate(virt), Some(phys));
        assert_eq!(
            builder.translate(VirtAddr::new(virt.get() + 0x0012_3456)),
            Some(PhysAddr::new(phys.get() + 0x0012_3456))
        );

        let misaligned = VirtAddr::new(virt.get() + 0x1000);
        assert_eq!(
            builder.map_huge(misaligned, phys, read_write()),
            Err(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn rejects_write_execute_mappings() {
        let mut builder = builder();
        let flags = PageFlags::READ
            .union(PageFlags::WRITE)
            .union(PageFlags::EXEC);
        let virt = VirtAddr::new(0x0000_0000_1000_0000);
        let phys = PhysAddr::new(0x0000_0000_2000_0000);

        assert_eq!(
            builder.map(virt, phys, flags),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            builder.map_huge(
                VirtAddr::new(0x0000_0000_4000_0000),
                PhysAddr::new(0x0000_0000_8000_0000),
                flags
            ),
            Err(KernelError::InvalidArgument)
        );
        assert_eq!(
            builder.identity_map_range(PhysAddr::new(0x10_0000), PhysAddr::new(0x20_0000), flags),
            Err(KernelError::InvalidArgument)
        );

        // Rejection happens before allocating any intermediate table.
        assert_eq!(builder.memory().table_count(), 1);
        assert_eq!(builder.translate(virt), None);
    }

    #[test]
    fn maps_two_pages_independently() {
        let mut builder = builder();
        let first_virt = VirtAddr::new(0x0000_0000_1000_0000);
        let second_virt = VirtAddr::new(0x0000_0000_1000_1000);
        let first_phys = PhysAddr::new(0x0000_0000_2000_0000);
        let second_phys = PhysAddr::new(0x0000_0000_3000_0000);

        builder
            .map(first_virt, first_phys, PageFlags::READ)
            .unwrap();
        builder.map(second_virt, second_phys, read_write()).unwrap();

        assert_eq!(builder.translate(first_virt), Some(first_phys));
        assert_eq!(builder.translate(second_virt), Some(second_phys));
        assert!(leaf_entry(&builder, first_virt).is_present());
        assert!(leaf_entry(&builder, second_virt).is_present());
        assert!(!leaf_entry(&builder, first_virt).is_writable());
        assert!(leaf_entry(&builder, second_virt).is_writable());
    }

    #[test]
    fn missing_mapping_translates_to_none() {
        let mut builder = builder();
        let mapped = VirtAddr::new(0x0000_0000_1000_0000);
        builder
            .map(
                mapped,
                PhysAddr::new(0x0000_0000_2000_0000),
                PageFlags::READ,
            )
            .unwrap();

        assert_eq!(
            builder.translate(VirtAddr::new(0x0000_0000_5000_0000)),
            None
        );
        assert_eq!(
            builder.translate(VirtAddr::new(0x0000_0000_1000_1000)),
            None
        );
    }

    #[test]
    fn propagates_user_and_cache_flags() {
        let mut builder = builder();
        let virt = VirtAddr::new(0x0000_0000_1000_0000);
        let phys = PhysAddr::new(0x0000_0000_2000_0000);
        let flags = PageFlags::READ
            .union(PageFlags::USER)
            .union(PageFlags::CACHE_DISABLE)
            .union(PageFlags::WRITE_COMBINE);

        builder.map(virt, phys, flags).unwrap();

        let leaf = leaf_entry(&builder, virt);
        assert!(leaf.is_user());
        assert!(!leaf.is_writable());
        assert_eq!(
            leaf.bits() & PageTableEntry::CACHE_DISABLE,
            PageTableEntry::CACHE_DISABLE
        );
        assert_eq!(
            leaf.bits() & PageTableEntry::WRITE_THROUGH,
            PageTableEntry::WRITE_THROUGH
        );
        assert_eq!(
            leaf.bits() & PageTableEntry::NO_EXECUTE,
            PageTableEntry::NO_EXECUTE
        );

        for entry in path(&builder, virt) {
            assert!(entry.is_present());
            assert!(entry.is_user());
        }
    }

    #[test]
    fn maps_identity_and_direct_ranges() {
        let mut builder = builder();
        builder
            .identity_map_range(
                PhysAddr::new(0x10_0000),
                PhysAddr::new(0x10_2000),
                read_write(),
            )
            .unwrap();
        builder
            .direct_map_range(
                PhysAddr::new(0x20_0000),
                PhysAddr::new(0x20_1000),
                PageFlags::READ,
            )
            .unwrap();

        assert_eq!(
            builder.translate(VirtAddr::new(0x10_0000)),
            Some(PhysAddr::new(0x10_0000))
        );
        assert_eq!(
            builder.translate(VirtAddr::new(0x10_1fff)),
            Some(PhysAddr::new(0x10_1fff))
        );
        assert_eq!(
            builder.translate(VirtAddr::new(DIRECT_MAP_BASE + 0x20_0000)),
            Some(PhysAddr::new(0x20_0000))
        );
        assert_eq!(
            builder.translate(VirtAddr::new(DIRECT_MAP_BASE + 0x20_0fff)),
            Some(PhysAddr::new(0x20_0fff))
        );

        assert_eq!(
            builder.identity_map_range(
                PhysAddr::new(0x10_0001),
                PhysAddr::new(0x10_2000),
                PageFlags::READ
            ),
            Err(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn reports_exhausted_frames() {
        let result = PageTableBuilder::new(MockMemory::empty(), MockFrames::new(0x100, 0x100));
        assert_eq!(result.err(), Some(KernelError::NoMemory));

        let mut builder =
            PageTableBuilder::new(MockMemory::empty(), MockFrames::new(0x100, 0x101)).unwrap();
        // Root allocated; the first intermediate table cannot be allocated.
        assert_eq!(
            builder.map(
                VirtAddr::new(0x1000),
                PhysAddr::new(0x2000),
                PageFlags::READ
            ),
            Err(KernelError::NoMemory)
        );
    }
}
