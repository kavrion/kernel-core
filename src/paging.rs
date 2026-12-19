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
    /// Software bit: the leaf maps a page owned by the global page cache.
    pub const SOFTWARE_SHARED: u64 = 1 << 9;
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

    /// Whether the leaf maps a page-cache page shared with other processes.
    pub const fn is_shared(self) -> bool {
        self.0 & Self::SOFTWARE_SHARED != 0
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

    /// Release a frame previously returned by [`FrameSource::alloc_frame`].
    ///
    /// The caller must have removed every mapping that referenced the frame.
    fn free_frame(&mut self, frame: Frame);
}

/// Copy access to physical frames.
///
/// Address-space cloning uses this to duplicate present user leaves without
/// sharing their backing frames. Implementations must copy exactly
/// [`PAGE_SIZE`] bytes from `src` to `dst`; both frames must be distinct and
/// mapped through the same backend.
pub trait FrameMemory {
    /// Copy the complete contents of `src` into `dst`.
    fn copy_frame(&mut self, src: Frame, dst: Frame);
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

impl FrameMemory for IdentityPageMemory {
    fn copy_frame(&mut self, src: Frame, dst: Frame) {
        // SAFETY: the boot identity map covers all Conventional RAM, so both
        // physical frame addresses are valid pointers to PAGE_SIZE bytes. The
        // caller guarantees that `src` and `dst` are distinct, dedicated
        // frames, so the ranges do not overlap.
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.start().get() as *const u8,
                dst.start().get() as *mut u8,
                PAGE_SIZE,
            );
        }
    }
}

impl FrameSource for &mut crate::frame::BitmapFrameAllocator {
    fn alloc_frame(&mut self) -> Option<Frame> {
        crate::frame::BitmapFrameAllocator::alloc_frame(self)
    }

    fn free_frame(&mut self, frame: Frame) {
        crate::frame::BitmapFrameAllocator::free_frame(self, frame);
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

    /// Create a builder around an existing root (PML4) frame.
    ///
    /// Unlike [`PageTableBuilder::new`], this neither allocates, zeroes nor
    /// reinitializes the root table. Only the frame alignment and physical
    /// range are validated. The caller guarantees that `root` is a valid PML4
    /// whose kernel mappings are already shared, and hands ownership of the
    /// frame to the builder. This is the entry point used by `execve` to keep
    /// the process root instead of building a new address space.
    pub fn with_root(memory: M, frames: F, root: Frame) -> KernelResult<Self> {
        check_frame(root)?;
        Ok(Self {
            memory,
            frames,
            root,
        })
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
    /// `virt` and `phys` must be 4 KiB-aligned. Kernel (non-`USER`) mappings
    /// reject writable plus executable flags; user mappings may use W+X for
    /// the Linux ABI. An existing 4 KiB leaf at the same address is replaced;
    /// a huge mapping anywhere on the path is an error.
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
    /// `virt` and `phys` must be 2 MiB-aligned. Kernel (non-`USER`) mappings
    /// reject writable plus executable flags. The PD entry must not already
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

/// Clone the user-visible part of an address space.
///
/// The clone starts as a copy of the parent root, gets fresh PDPT/PD/PT tables
/// for the window `[user_start, user_end)`, and shares everything outside it
/// (kernel mappings, direct map, other PML4 entries). Inside the window, every
/// present user leaf is moved to a fresh frame copied through
/// [`FrameMemory::copy_frame`]; supervisor leaves stay shared with the parent.
///
/// `user_start` and `user_end` must be non-empty, 4 KiB- and 2 MiB-aligned (the
/// window must cover whole PD entries) and lie within the first 1 GiB. Huge
/// pages inside the window return [`KernelError::NotSupported`]. The function
/// never loads CR3; the caller activates the returned root.
pub fn clone_user_window<M, F>(
    memory: &mut M,
    frames: &mut F,
    parent_root: Frame,
    user_start: u64,
    user_end: u64,
) -> KernelResult<Frame>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    check_frame(parent_root)?;
    check_user_window_range(user_start, user_end)?;

    let pml4 = pml4_index(user_start);
    let pdpt_entry_index = pdpt_index(user_start);
    let first_pd = pd_index(user_start);
    let last_pd = pd_index(user_end - 1);

    let parent_pml4_entry = memory.table(parent_root).entries[pml4];
    if !parent_pml4_entry.is_present() {
        return Err(KernelError::NotFound);
    }
    if parent_pml4_entry.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let parent_pdpt = Frame(parent_pml4_entry.address());
    check_frame(parent_pdpt)?;

    let parent_pd_entry = memory.table(parent_pdpt).entries[pdpt_entry_index];
    if !parent_pd_entry.is_present() {
        return Err(KernelError::NotFound);
    }
    if parent_pd_entry.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let parent_pd = Frame(parent_pd_entry.address());
    check_frame(parent_pd)?;

    let new_root = alloc_clone_table(frames)?;
    copy_table(memory, parent_root, new_root);

    let new_pdpt = alloc_clone_table(frames)?;
    copy_table(memory, parent_pdpt, new_pdpt);

    // The window lives inside one PD table. Clone the whole table so kernel
    // entries such as the low identity map stay shared, then replace only the
    // window PD entries with cloned PTs.
    let new_pd = alloc_clone_table(frames)?;
    copy_table(memory, parent_pd, new_pd);
    clone_window_pd(memory, frames, new_pd, first_pd, last_pd)?;

    memory.table_mut(new_pdpt).entries[pdpt_entry_index] = repoint(parent_pd_entry, new_pd);
    memory.table_mut(new_root).entries[pml4] = repoint(parent_pml4_entry, new_pdpt);
    Ok(new_root)
}

/// Clear the user-visible window of an existing address space.
///
/// The range is validated exactly like [`clone_user_window`]: non-empty,
/// 4 KiB- and 2 MiB-aligned, inside the first 1 GiB, and the PML4 and PDPT
/// entries must be present. Every PD entry that covers the window is set to
/// [`PageTableEntry::new`], including supervisor leaves inside it. Mappings
/// outside the window (low identity map, direct map, kernel image) are left
/// untouched.
///
/// The old PTs and the frames they mapped are not freed: there is no frame
/// release path yet, so they leak until the address space is destroyed or a
/// free/VM API exists. Callers must not reuse those frames after clearing.
pub fn clear_user_window<M: PageTableMemory>(
    memory: &mut M,
    root: Frame,
    user_start: u64,
    user_end: u64,
) -> KernelResult<()> {
    check_frame(root)?;
    check_user_window_range(user_start, user_end)?;

    let pml4 = pml4_index(user_start);
    let pdpt_entry_index = pdpt_index(user_start);
    let first_pd = pd_index(user_start);
    let last_pd = pd_index(user_end - 1);

    let pml4_entry = memory.table(root).entries[pml4];
    if !pml4_entry.is_present() {
        return Err(KernelError::NotFound);
    }
    if pml4_entry.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let pdpt = Frame(pml4_entry.address());
    check_frame(pdpt)?;

    let pdpt_entry = memory.table(pdpt).entries[pdpt_entry_index];
    if !pdpt_entry.is_present() {
        return Err(KernelError::NotFound);
    }
    if pdpt_entry.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let pd = Frame(pdpt_entry.address());
    check_frame(pd)?;

    // Validate the whole window before clearing so a huge page leaves the
    // address space unchanged instead of partially unmapped.
    for entry in &memory.table(pd).entries[first_pd..=last_pd] {
        if entry.is_present() && entry.is_huge() {
            return Err(KernelError::NotSupported);
        }
    }
    memory.table_mut(pd).entries[first_pd..=last_pd].fill(PageTableEntry::new());
    Ok(())
}

/// Replace the window PTs of one cloned PD table with private copies.
fn clone_window_pd<M, F>(
    memory: &mut M,
    frames: &mut F,
    new_pd: Frame,
    first_pd: usize,
    last_pd: usize,
) -> KernelResult<()>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    let entries = memory.table(new_pd).entries;
    for (index, entry) in entries.iter().copied().enumerate() {
        if index < first_pd || index > last_pd {
            continue;
        }
        if !entry.is_present() {
            continue;
        }
        if entry.is_huge() {
            return Err(KernelError::NotSupported);
        }
        let parent_pt = Frame(entry.address());
        check_frame(parent_pt)?;

        let new_pt = alloc_clone_table(frames)?;
        copy_table(memory, parent_pt, new_pt);
        clone_window_pt(memory, frames, new_pt)?;
        memory.table_mut(new_pd).entries[index] = repoint(entry, new_pt);
    }
    Ok(())
}

/// Copy user leaves of one PT table to fresh frames, keeping supervisor ones.
fn clone_window_pt<M, F>(memory: &mut M, frames: &mut F, new_pt: Frame) -> KernelResult<()>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    let entries = memory.table(new_pt).entries;
    for (index, entry) in entries.iter().copied().enumerate() {
        if !entry.is_present() || !entry.is_user() {
            continue;
        }
        if entry.is_huge() {
            return Err(KernelError::NotSupported);
        }
        let source = Frame(entry.address());
        check_frame(source)?;

        let copy = frames.alloc_frame().ok_or(KernelError::NoMemory)?;
        check_frame(copy)?;
        memory.copy_frame(source, copy);
        memory.table_mut(new_pt).entries[index] = repoint(entry, copy);
    }
    Ok(())
}

fn alloc_clone_table<F: FrameSource>(frames: &mut F) -> KernelResult<Frame> {
    let frame = frames.alloc_frame().ok_or(KernelError::NoMemory)?;
    check_frame(frame)?;
    Ok(frame)
}

fn copy_table<M: PageTableMemory>(memory: &mut M, src: Frame, dst: Frame) {
    let entries = memory.table(src).entries;
    memory.table_mut(dst).entries = entries;
}

fn repoint(entry: PageTableEntry, frame: Frame) -> PageTableEntry {
    PageTableEntry::from_bits((entry.bits() & !ADDRESS_MASK) | frame.start().get())
}

fn check_user_window_range(user_start: u64, user_end: u64) -> KernelResult<()> {
    if user_start >= user_end || user_end > (1 << 30) {
        return Err(KernelError::InvalidArgument);
    }
    if !user_start.is_multiple_of(PAGE_BYTES) || !user_end.is_multiple_of(PAGE_BYTES) {
        return Err(KernelError::InvalidArgument);
    }
    // Requiring whole PD entries keeps the operation limited to the window and
    // avoids splitting a partially covered PD.
    if !user_start.is_multiple_of(HUGE_PAGE_SIZE) || !user_end.is_multiple_of(HUGE_PAGE_SIZE) {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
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
    if flags.contains(PageFlags::SHARED) {
        bits |= PageTableEntry::SOFTWARE_SHARED;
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
    // Kernel mappings stay W^X. User mappings may be W+X for the Linux ABI;
    // the VMA layer restricts that to anonymous private ranges.
    if flags.is_wx() && !flags.contains(PageFlags::USER) {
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
    if flags.is_wx() && !flags.contains(PageFlags::USER) {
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
    use alloc::rc::Rc;
    use core::cell::RefCell;

    const POISON: u64 = 0xdead_beef_dead_beef;
    const WINDOW_START: u64 = 0x0040_0000;
    const WINDOW_END: u64 = 0x0080_0000;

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

        fn free_frame(&mut self, _frame: Frame) {
            // The window clone/clear helpers tested here do not release frames.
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
    fn with_root_preserves_the_existing_root() {
        let store = CloneMock::new(0x100, 0x200);
        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        let virt = VirtAddr::new(0x0000_0000_1000_0000);
        let phys = PhysAddr::new(0x0000_0000_2000_0000);
        builder.map(virt, phys, read_write()).unwrap();
        let root = builder.root();
        let tables_before = store.table_count();

        let reopened = PageTableBuilder::with_root(store.clone(), store.clone(), root).unwrap();

        assert_eq!(reopened.root(), root);
        assert_eq!(reopened.translate(virt), Some(phys));
        assert_eq!(store.table_count(), tables_before);
    }

    #[test]
    fn with_root_rejects_invalid_frames() {
        assert_eq!(
            PageTableBuilder::with_root(
                MockMemory::empty(),
                MockFrames::new(0x100, 0x200),
                Frame(PhysAddr::new(0x1234))
            )
            .err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            PageTableBuilder::with_root(
                MockMemory::empty(),
                MockFrames::new(0x100, 0x200),
                Frame(PhysAddr::new(MAX_PHYS_EXCLUSIVE))
            )
            .err(),
            Some(KernelError::InvalidArgument)
        );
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

        // User mappings may carry W+X for the Linux ABI (libffi/ctypes/JITs);
        // the kernel VMA policy restricts that to anonymous private ranges.
        assert_eq!(
            builder.map(virt, phys, flags.union(PageFlags::USER)),
            Ok(())
        );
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

    struct CloneState {
        tables: BTreeMap<u64, Box<PageTable>>,
        data: BTreeMap<u64, Box<[u8; PAGE_SIZE]>>,
        next: u64,
        limit: u64,
    }

    /// Shared mock for the three traits used by address-space cloning.
    #[derive(Clone)]
    struct CloneMock {
        state: Rc<RefCell<CloneState>>,
    }

    impl CloneMock {
        fn new(first: u64, limit: u64) -> Self {
            Self {
                state: Rc::new(RefCell::new(CloneState {
                    tables: BTreeMap::new(),
                    data: BTreeMap::new(),
                    next: first,
                    limit,
                })),
            }
        }

        fn table_entries(&self, frame: Frame) -> [PageTableEntry; ENTRY_COUNT] {
            self.state
                .borrow()
                .tables
                .get(&frame.number())
                .expect("table frame was not allocated")
                .entries
        }

        fn entry(&self, frame: Frame, index: usize) -> PageTableEntry {
            self.table_entries(frame)[index]
        }

        fn write_pattern(&self, frame: Frame, seed: u8) {
            let mut state = self.state.borrow_mut();
            let bytes = state
                .data
                .entry(frame.number())
                .or_insert_with(|| Box::new([0u8; PAGE_SIZE]));
            for (offset, byte) in bytes.iter_mut().enumerate() {
                *byte = seed.wrapping_add(offset as u8);
            }
        }

        fn frame_bytes(&self, frame: Frame) -> [u8; PAGE_SIZE] {
            let state = self.state.borrow();
            let bytes = state
                .data
                .get(&frame.number())
                .expect("data frame was not written");
            let mut copy = [0u8; PAGE_SIZE];
            copy.copy_from_slice(&**bytes);
            copy
        }

        fn table_count(&self) -> usize {
            self.state.borrow().tables.len()
        }

        fn data_count(&self) -> usize {
            self.state.borrow().data.len()
        }

        fn next_frame(&self) -> u64 {
            self.state.borrow().next
        }

        fn stop_allocating(&self) {
            let next = self.next_frame();
            self.state.borrow_mut().limit = next;
        }
    }

    impl PageTableMemory for CloneMock {
        fn table(&self, frame: Frame) -> &PageTable {
            let state = self.state.borrow();
            let table = state
                .tables
                .get(&frame.number())
                .expect("table frame was not allocated");
            let pointer: *const PageTable = &**table;
            drop(state);
            // SAFETY: the mock is used from one test thread and its table boxes
            // are never removed, so the pointee outlives the returned borrow.
            unsafe { &*pointer }
        }

        fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
            let mut state = self.state.borrow_mut();
            let table = state.tables.entry(frame.number()).or_insert_with(|| {
                // Poison new tables so tests catch a clone that forgets to copy
                // or clear a table before using it.
                let mut table = Box::new(PageTable::new());
                table.entries.fill(PageTableEntry::from_bits(POISON));
                table
            });
            let pointer: *mut PageTable = &mut **table;
            drop(state);
            // SAFETY: as in `table`; the caller owns this frame exclusively.
            unsafe { &mut *pointer }
        }
    }

    impl FrameMemory for CloneMock {
        fn copy_frame(&mut self, src: Frame, dst: Frame) {
            let mut state = self.state.borrow_mut();
            let mut bytes = [0u8; PAGE_SIZE];
            {
                let source = state
                    .data
                    .get(&src.number())
                    .expect("source frame was not written");
                bytes.copy_from_slice(&**source);
            }
            state
                .data
                .entry(dst.number())
                .or_insert_with(|| Box::new([0u8; PAGE_SIZE]))
                .copy_from_slice(&bytes);
        }
    }

    impl FrameSource for CloneMock {
        fn alloc_frame(&mut self) -> Option<Frame> {
            let mut state = self.state.borrow_mut();
            if state.next >= state.limit {
                return None;
            }
            let frame = Frame::from_number(state.next);
            state.next += 1;
            Some(frame)
        }

        fn free_frame(&mut self, _frame: Frame) {
            // The window clone/clear helpers tested here do not release frames.
        }
    }

    const USER_A_PHYS: Frame = Frame::from_number(0x1000);
    const USER_B_PHYS: Frame = Frame::from_number(0x1001);
    const USER_C_PHYS: Frame = Frame::from_number(0x1002);
    const SUPERVISOR_PHYS: Frame = Frame::from_number(0x1003);
    const KERNEL_LOW_PHYS: Frame = Frame::from_number(0x1004);

    fn build_clone_parent(store: &CloneMock) -> Frame {
        store.write_pattern(USER_A_PHYS, 0x11);
        store.write_pattern(USER_B_PHYS, 0x22);
        store.write_pattern(USER_C_PHYS, 0x33);
        store.write_pattern(SUPERVISOR_PHYS, 0x44);
        store.write_pattern(KERNEL_LOW_PHYS, 0x55);

        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        let user_rw = PageFlags::READ
            .union(PageFlags::WRITE)
            .union(PageFlags::USER);
        builder
            .map(VirtAddr::new(WINDOW_START), USER_A_PHYS.start(), user_rw)
            .unwrap();
        builder
            .map(
                VirtAddr::new(WINDOW_START + PAGE_BYTES),
                USER_B_PHYS.start(),
                PageFlags::READ
                    .union(PageFlags::EXEC)
                    .union(PageFlags::USER),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(WINDOW_START + 2 * PAGE_BYTES),
                SUPERVISOR_PHYS.start(),
                read_write(),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(0x0060_0000),
                USER_C_PHYS.start(),
                PageFlags::READ.union(PageFlags::USER),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(0x0010_0000),
                KERNEL_LOW_PHYS.start(),
                read_write(),
            )
            .unwrap();
        builder
            .map_huge(
                VirtAddr::new(DIRECT_MAP_BASE),
                PhysAddr::new(0x4000_0000),
                PageFlags::READ
                    .union(PageFlags::WRITE)
                    .union(PageFlags::GLOBAL),
            )
            .unwrap();
        builder.root()
    }

    #[test]
    fn clone_user_window_isolates_user_leaves_and_shares_kernel() {
        let store = CloneMock::new(0x100, 0x200);
        let parent_root = build_clone_parent(&store);

        let parent_pml4 = store.entry(parent_root, 0);
        let parent_pdpt = Frame(parent_pml4.address());
        let parent_pd_entry = store.entry(parent_pdpt, 0);
        let parent_pd = Frame(parent_pd_entry.address());
        let parent_pt_kernel_entry = store.entry(parent_pd, 0);
        let parent_pt_a_entry = store.entry(parent_pd, 2);
        let parent_pt_a = Frame(parent_pt_a_entry.address());
        let parent_pt_c_entry = store.entry(parent_pd, 3);
        let parent_pt_c = Frame(parent_pt_c_entry.address());
        let parent_leaf_a = store.entry(parent_pt_a, 0);
        let parent_leaf_b = store.entry(parent_pt_a, 1);
        let parent_leaf_supervisor = store.entry(parent_pt_a, 2);
        let parent_leaf_c = store.entry(parent_pt_c, 0);
        let parent_high = store.entry(parent_root, pml4_index(DIRECT_MAP_BASE));

        let original_a = store.frame_bytes(USER_A_PHYS);
        let original_b = store.frame_bytes(USER_B_PHYS);
        let original_c = store.frame_bytes(USER_C_PHYS);
        let original_supervisor = store.frame_bytes(SUPERVISOR_PHYS);
        let tables_before = store.table_count();
        let data_before = store.data_count();

        let mut memory = store.clone();
        let mut frames = store.clone();
        let new_root = clone_user_window(
            &mut memory,
            &mut frames,
            parent_root,
            WINDOW_START,
            WINDOW_END,
        )
        .unwrap();

        assert_ne!(new_root, parent_root);
        assert_eq!(store.table_count(), tables_before + 5);
        assert_eq!(store.data_count(), data_before + 3);

        // Root: only the low PML4 entry changes; the direct map stays shared.
        let new_pml4 = store.entry(new_root, 0);
        assert_ne!(new_pml4.address(), parent_pml4.address());
        assert_eq!(
            new_pml4.bits() & !ADDRESS_MASK,
            parent_pml4.bits() & !ADDRESS_MASK
        );
        for index in 1..ENTRY_COUNT {
            assert_eq!(
                store.entry(new_root, index),
                store.entry(parent_root, index)
            );
        }
        assert_eq!(
            store.entry(new_root, pml4_index(DIRECT_MAP_BASE)),
            parent_high
        );

        // PDPT: entry 0 points at the new PD; every other entry is shared.
        let new_pdpt = Frame(new_pml4.address());
        let new_pd_entry = store.entry(new_pdpt, 0);
        assert_ne!(new_pd_entry.address(), parent_pd_entry.address());
        assert_eq!(
            new_pd_entry.bits() & !ADDRESS_MASK,
            parent_pd_entry.bits() & !ADDRESS_MASK
        );
        for index in 1..ENTRY_COUNT {
            assert_eq!(
                store.entry(new_pdpt, index),
                store.entry(parent_pdpt, index)
            );
        }

        // PD: the low kernel entry is shared, window entries get new PTs.
        let new_pd = Frame(new_pd_entry.address());
        assert_eq!(store.entry(new_pd, 0), parent_pt_kernel_entry);
        assert_eq!(store.entry(new_pd, 1), store.entry(parent_pd, 1));
        let new_pt_a_entry = store.entry(new_pd, 2);
        assert_ne!(new_pt_a_entry.address(), parent_pt_a_entry.address());
        assert_eq!(
            new_pt_a_entry.bits() & !ADDRESS_MASK,
            parent_pt_a_entry.bits() & !ADDRESS_MASK
        );
        let new_pt_c_entry = store.entry(new_pd, 3);
        assert_ne!(new_pt_c_entry.address(), parent_pt_c_entry.address());
        assert_eq!(
            new_pt_c_entry.bits() & !ADDRESS_MASK,
            parent_pt_c_entry.bits() & !ADDRESS_MASK
        );

        // User leaves are copied to fresh frames with the same flags.
        let new_pt_a = Frame(new_pt_a_entry.address());
        let leaf_a = store.entry(new_pt_a, 0);
        assert_ne!(leaf_a.address(), parent_leaf_a.address());
        assert_eq!(
            leaf_a.bits() & !ADDRESS_MASK,
            parent_leaf_a.bits() & !ADDRESS_MASK
        );
        assert!(leaf_a.is_user());
        assert_eq!(store.frame_bytes(Frame(leaf_a.address())), original_a);

        let leaf_b = store.entry(new_pt_a, 1);
        assert_ne!(leaf_b.address(), parent_leaf_b.address());
        assert_eq!(
            leaf_b.bits() & !ADDRESS_MASK,
            parent_leaf_b.bits() & !ADDRESS_MASK
        );
        assert!(leaf_b.is_user());
        assert_eq!(store.frame_bytes(Frame(leaf_b.address())), original_b);

        // Supervisor leaves inside the window remain shared.
        let leaf_supervisor = store.entry(new_pt_a, 2);
        assert_eq!(leaf_supervisor, parent_leaf_supervisor);
        assert_eq!(
            store.frame_bytes(Frame(leaf_supervisor.address())),
            original_supervisor
        );
        assert_eq!(store.entry(new_pt_a, 3).bits(), 0);

        let new_pt_c = Frame(new_pt_c_entry.address());
        let leaf_c = store.entry(new_pt_c, 0);
        assert_ne!(leaf_c.address(), parent_leaf_c.address());
        assert_eq!(
            leaf_c.bits() & !ADDRESS_MASK,
            parent_leaf_c.bits() & !ADDRESS_MASK
        );
        assert_eq!(store.frame_bytes(Frame(leaf_c.address())), original_c);

        // The parent and its backing frames are untouched.
        assert_eq!(store.entry(parent_root, 0), parent_pml4);
        assert_eq!(store.entry(parent_pdpt, 0), parent_pd_entry);
        assert_eq!(store.entry(parent_pd, 2), parent_pt_a_entry);
        assert_eq!(store.entry(parent_pd, 3), parent_pt_c_entry);
        assert_eq!(store.entry(parent_pt_a, 0), parent_leaf_a);
        assert_eq!(store.entry(parent_pt_a, 1), parent_leaf_b);
        assert_eq!(store.entry(parent_pt_a, 2), parent_leaf_supervisor);
        assert_eq!(store.frame_bytes(USER_A_PHYS), original_a);
        assert_eq!(store.frame_bytes(USER_B_PHYS), original_b);
        assert_eq!(store.frame_bytes(USER_C_PHYS), original_c);
    }

    #[test]
    fn clone_rejects_invalid_windows_before_touching_memory() {
        let store = CloneMock::new(0x100, 0x200);
        let parent_root = Frame::from_number(0x100);
        let invalid = [
            (WINDOW_START + 1, WINDOW_END),
            (WINDOW_START, WINDOW_START),
            (WINDOW_START, (1u64 << 30) + 0x20_0000),
            (WINDOW_START + PAGE_BYTES, WINDOW_END),
            (WINDOW_START, WINDOW_END - PAGE_BYTES),
            (WINDOW_END, WINDOW_START),
        ];
        for (start, end) in invalid {
            let mut memory = store.clone();
            let mut frames = store.clone();
            assert_eq!(
                clone_user_window(&mut memory, &mut frames, parent_root, start, end),
                Err(KernelError::InvalidArgument)
            );
        }
        assert_eq!(store.table_count(), 0);
        assert_eq!(store.next_frame(), 0x100);
    }

    #[test]
    fn clone_rejects_huge_pages_in_the_window() {
        let store = CloneMock::new(0x100, 0x200);
        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        builder
            .map_huge(
                VirtAddr::new(WINDOW_START),
                PhysAddr::new(0x20_0000),
                read_write(),
            )
            .unwrap();
        let parent_root = builder.root();

        let mut memory = store.clone();
        let mut frames = store.clone();
        assert_eq!(
            clone_user_window(
                &mut memory,
                &mut frames,
                parent_root,
                WINDOW_START,
                WINDOW_END
            ),
            Err(KernelError::NotSupported)
        );
    }

    #[test]
    fn clone_reports_exhausted_memory() {
        let store = CloneMock::new(0x100, 0x200);
        let parent_root = build_clone_parent(&store);
        store.stop_allocating();

        let mut memory = store.clone();
        let mut frames = store.clone();
        assert_eq!(
            clone_user_window(
                &mut memory,
                &mut frames,
                parent_root,
                WINDOW_START,
                WINDOW_END
            ),
            Err(KernelError::NoMemory)
        );
    }

    const KERNEL_LOW: u64 = 0x0010_0000;
    const PD_BEFORE_WINDOW: u64 = 0x0020_0000;
    const PD_AFTER_WINDOW: u64 = 0x0080_0000;

    /// Build a root with leaves inside and outside the clear window.
    fn build_clear_parent(store: &CloneMock) -> Frame {
        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        let user_rw = PageFlags::READ
            .union(PageFlags::WRITE)
            .union(PageFlags::USER);

        builder
            .map(
                VirtAddr::new(WINDOW_START),
                PhysAddr::new(0x2000_0000),
                user_rw,
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(WINDOW_START + PAGE_BYTES),
                PhysAddr::new(0x2000_1000),
                PageFlags::READ
                    .union(PageFlags::EXEC)
                    .union(PageFlags::USER),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(WINDOW_START + 2 * PAGE_BYTES),
                PhysAddr::new(0x2000_2000),
                read_write(),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(0x0060_0000),
                PhysAddr::new(0x2000_3000),
                PageFlags::READ.union(PageFlags::USER),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(KERNEL_LOW),
                PhysAddr::new(0x2000_4000),
                read_write(),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(PD_BEFORE_WINDOW),
                PhysAddr::new(0x2000_5000),
                read_write(),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(PD_AFTER_WINDOW),
                PhysAddr::new(0x2000_6000),
                read_write(),
            )
            .unwrap();
        builder
            .map_huge(
                VirtAddr::new(DIRECT_MAP_BASE),
                PhysAddr::new(0x4000_0000),
                PageFlags::READ
                    .union(PageFlags::WRITE)
                    .union(PageFlags::GLOBAL),
            )
            .unwrap();
        builder.root()
    }

    #[test]
    fn clear_user_window_only_clears_whole_pd_entries_inside_the_window() {
        let store = CloneMock::new(0x100, 0x200);
        let root = build_clear_parent(&store);

        let pml4_entry = store.entry(root, 0);
        let pdpt = Frame(pml4_entry.address());
        let pdpt_entry = store.entry(pdpt, 0);
        let pd = Frame(pdpt_entry.address());
        let before_pd0 = store.entry(pd, 0);
        let before_pd1 = store.entry(pd, 1);
        let before_pd4 = store.entry(pd, 4);
        let before_direct = store.entry(root, pml4_index(DIRECT_MAP_BASE));
        let old_pt = Frame(store.entry(pd, 2).address());
        let old_leaf = store.entry(old_pt, 0);
        let tables_before = store.table_count();
        let next_frame_before = store.next_frame();

        assert_eq!(
            clear_user_window(&mut store.clone(), root, WINDOW_START, WINDOW_END),
            Ok(())
        );

        // The walk itself and everything outside the window is untouched.
        assert_eq!(store.entry(root, 0), pml4_entry);
        assert_eq!(store.entry(pdpt, 0), pdpt_entry);
        assert_eq!(store.entry(pd, 0), before_pd0);
        assert_eq!(store.entry(pd, 1), before_pd1);
        assert_eq!(store.entry(pd, 4), before_pd4);
        assert_eq!(
            store.entry(root, pml4_index(DIRECT_MAP_BASE)),
            before_direct
        );

        // Both PD entries covering the window are empty.
        assert_eq!(store.entry(pd, 2).bits(), 0);
        assert_eq!(store.entry(pd, 3).bits(), 0);

        // No frame is freed or reused: the old PT and its leaf stay allocated.
        assert_eq!(store.entry(old_pt, 0), old_leaf);
        assert_eq!(store.table_count(), tables_before);
        assert_eq!(store.next_frame(), next_frame_before);

        // Clearing an already empty window is a no-op.
        assert_eq!(
            clear_user_window(&mut store.clone(), root, WINDOW_START, WINDOW_END),
            Ok(())
        );
    }

    #[test]
    fn clear_rejects_invalid_windows_before_touching_memory() {
        let store = CloneMock::new(0x100, 0x200);
        let root = build_clear_parent(&store);
        let tables_before = store.table_count();
        let invalid = [
            (WINDOW_START + 1, WINDOW_END),
            (WINDOW_START, WINDOW_START),
            (WINDOW_START, (1u64 << 30) + 0x20_0000),
            (WINDOW_START + PAGE_BYTES, WINDOW_END),
            (WINDOW_START, WINDOW_END - PAGE_BYTES),
            (WINDOW_END, WINDOW_START),
        ];
        for (start, end) in invalid {
            assert_eq!(
                clear_user_window(&mut store.clone(), root, start, end),
                Err(KernelError::InvalidArgument)
            );
        }
        assert_eq!(store.table_count(), tables_before);
        assert!(store.entry(root, 0).is_present());
    }

    #[test]
    fn clear_reports_a_missing_root_or_misaligned_frame() {
        let store = CloneMock::new(0x100, 0x200);
        let root = PageTableBuilder::new(store.clone(), store.clone())
            .unwrap()
            .root();

        // The PML4 entry for the window is not present.
        assert_eq!(
            clear_user_window(&mut store.clone(), root, WINDOW_START, WINDOW_END),
            Err(KernelError::NotFound)
        );
        assert_eq!(
            clear_user_window(
                &mut store.clone(),
                Frame(PhysAddr::new(0x1234)),
                WINDOW_START,
                WINDOW_END
            ),
            Err(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn clear_reports_a_missing_pdpt_entry() {
        let store = CloneMock::new(0x100, 0x200);
        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        // Mapping in the second 1 GiB keeps PML4 entry 0 present while the
        // PDPT entry used by the window (index 0) stays absent.
        builder
            .map(
                VirtAddr::new(0x4000_0000),
                PhysAddr::new(0x2000_0000),
                read_write(),
            )
            .unwrap();
        let root = builder.root();

        assert_eq!(
            clear_user_window(&mut store.clone(), root, WINDOW_START, WINDOW_END),
            Err(KernelError::NotFound)
        );
    }

    #[test]
    fn clear_rejects_huge_pages_without_partial_clearing() {
        let store = CloneMock::new(0x100, 0x200);
        let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
        builder
            .map_huge(
                VirtAddr::new(WINDOW_START),
                PhysAddr::new(0x20_0000),
                read_write(),
            )
            .unwrap();
        builder
            .map(
                VirtAddr::new(WINDOW_START + HUGE_PAGE_SIZE),
                PhysAddr::new(0x2000_0000),
                read_write(),
            )
            .unwrap();
        let root = builder.root();

        let pml4_entry = store.entry(root, 0);
        let pdpt = Frame(pml4_entry.address());
        let pd = Frame(store.entry(pdpt, 0).address());
        let huge = store.entry(pd, 2);
        let other = store.entry(pd, 3);
        assert!(huge.is_huge());

        assert_eq!(
            clear_user_window(&mut store.clone(), root, WINDOW_START, WINDOW_END),
            Err(KernelError::NotSupported)
        );
        assert_eq!(store.entry(pd, 2), huge);
        assert_eq!(store.entry(pd, 3), other);
    }
}
