//! Per-process user address spaces: the low identity window and the high
//! region.
//!
//! The low window `[USER_BASE, USER_LIMIT)` keeps its identity alias to the
//! reserved 4-8 MiB frames. The high region `[USER_HIGH_BASE,
//! USER_HIGH_LIMIT)` is pure user virtual address space placed in
//! `PML4[0]`/`PDPT[64]`. Both live below [`USER_TOP`]. Kernel mappings in
//! other `PML4[0]` slots (identity map, direct map, MMIO) are shared and this
//! module never frees or marks them as user.
//!
//! Ownership rules:
//! - A cloned or fresh address space owns its root and the tables created for
//!   the two user regions. `PDPT[0]` and `PDPT[64]` are private to the child.
//! - In the low window, supervisor leaves are shared with the parent and are
//!   never copied, cleared or freed; only present leaves with the `USER` bit
//!   are process data.
//! - In the high region, every present leaf is process data, including
//!   `PROT_NONE` leaves that lost `USER`, unless it is marked
//!   [`PageTableEntry::SOFTWARE_SHARED`]. Shared leaves are copied by address
//!   and never freed by this module; the page cache owns the physical page.
//! - The high region contains user leaves only; an absent high region is valid
//!   and clears to success.

use alloc::vec::Vec;

use kernel_abi::Errno;

use crate::arch::x86_64::USER_TOP;
use crate::arch::x86_64::syscall::{USER_BASE, USER_LIMIT};
use crate::error::{KernelError, KernelResult};
use crate::mem::{Frame, PAGE_SIZE, PageFlags};
use crate::paging::{FrameMemory, FrameSource, PageTableEntry, PageTableMemory};

/// Base of the per-process high user region (64 GiB, 1 GiB aligned).
pub const USER_HIGH_BASE: u64 = 0x0000_0010_0000_0000;
/// Size of the high user region (64 GiB, 64 PDPT slots).
///
/// Modern Rust/LLVM fat-LTO jobs (for example swayosd with `lto = true`),
/// Mesa llvmpipe and browsers reserve several GiB of anonymous/protected
/// address space; the old 4 GiB window fragmented below a single large
/// `mmap` request. The region spans PDPT slots 64..=127 of `PML4[0]`, well
/// away from the kernel identity/direct maps; page tables are still allocated
/// on demand, so the larger virtual window costs no memory until touched.
pub const USER_HIGH_SIZE: u64 = 64 * 1024 * 1024 * 1024;
/// End of the high user region (exclusive): 64 GiB + 64 GiB = 128 GiB.
pub const USER_HIGH_LIMIT: u64 = USER_HIGH_BASE + USER_HIGH_SIZE;

const _: () = assert!(USER_HIGH_BASE.is_multiple_of(1 << 30));
const _: () = assert!(USER_HIGH_SIZE <= (1 << 38) && USER_HIGH_SIZE.is_multiple_of(1 << 30));
const _: () = assert!(USER_HIGH_LIMIT - USER_HIGH_BASE == USER_HIGH_SIZE);

/// Kind of access validated against a user range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAccess {
    /// The range may be read (and, on x86, executed).
    Read,
    /// The range may be written.
    Write,
}

/// Bytes in a 4 KiB page.
const PAGE_BYTES: u64 = PAGE_SIZE as u64;
/// Offset mask for a 4 KiB page.
const PAGE_MASK: u64 = PAGE_BYTES - 1;
/// Mask of the physical address stored in a paging-structure entry.
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
/// Physical-address bits implemented by four-level x86_64 paging.
const MAX_PHYS_EXCLUSIVE: u64 = 1 << 52;

const PML4_SLOT: usize = pml4_index(USER_BASE);
const LOW_PDPT_SLOT: usize = pdpt_index(USER_BASE);
#[cfg(test)]
const HIGH_PDPT_SLOT: usize = pdpt_index(USER_HIGH_BASE);
const HIGH_FIRST_PDPT: usize = pdpt_index(USER_HIGH_BASE);
const HIGH_LAST_PDPT: usize = pdpt_index(USER_HIGH_LIMIT - 1);
const LOW_FIRST_PD: usize = pd_index(USER_BASE);
const LOW_LAST_PD: usize = pd_index(USER_LIMIT - 1);
const HIGH_FIRST_PD: usize = pd_index(USER_HIGH_BASE);
const HIGH_LAST_PD: usize = pd_index(USER_HIGH_LIMIT - 1);

/// The user region that fully contains `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserRegion {
    Low,
    High,
}

/// Validate that every 4 KiB page in `[ptr, ptr + len)` is readable or
/// writable user memory in the current address space.
///
/// A zero length is always valid and returns `Ok(())` without touching the
/// tables. Every other failure is reported as `EFAULT`: arithmetic overflow,
/// a range outside both user regions or crossing the gap between them, a
/// non-canonical address, a missing table or leaf, a huge page on the path, a
/// non-user (supervisor) leaf, a zero physical address, or a write request
/// against a read-only leaf.
pub fn validate_user_range<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    ptr: u64,
    len: u64,
    access: UserAccess,
) -> KernelResult<()> {
    if len == 0 {
        return Ok(());
    }
    let end = ptr.checked_add(len).ok_or_else(efault)?;
    if ptr > USER_TOP || end > USER_TOP.saturating_add(1) {
        return Err(efault());
    }
    if user_region(ptr, end).is_none() {
        return Err(efault());
    }
    if check_frame(root).is_err() {
        return Err(efault());
    }

    let mut page = ptr & !PAGE_MASK;
    let last = (end - 1) & !PAGE_MASK;
    loop {
        let leaf = walk_leaf(memory, root, page).map_err(|_| efault())?;
        if !leaf.is_user() || leaf.address().get() == 0 {
            return Err(efault());
        }
        if access == UserAccess::Write && !leaf.is_writable() {
            return Err(efault());
        }
        if page == last {
            break;
        }
        page = page.checked_add(PAGE_BYTES).ok_or_else(efault)?;
    }
    Ok(())
}

/// Copy `data` into a validated writable user range of `root`.
///
/// The caller must have `root` installed in CR3 and must not hold a lock that
/// the page walk needs. This is the TCB-side primitive used by completion
/// paths that already own the process lock and cannot call the generic
/// `copy_to_user` helper (which resolves the current root again).
pub fn write_user_bytes<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    ptr: u64,
    data: &[u8],
) -> KernelResult<()> {
    let len = u64::try_from(data.len()).map_err(|_| efault())?;
    validate_user_range(memory, root, ptr, len, UserAccess::Write).map_err(|_| efault())?;
    if data.is_empty() {
        return Ok(());
    }
    // SAFETY: the range was validated as writable user memory mapped in the
    // active address space; the kernel copies exactly `data.len()` bytes and
    // does not retain the pointer.
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
    }
    Ok(())
}

/// Clone both user regions of `parent_root` into a new address space.
///
/// The new root is a copy of the parent root; `PML4[0]` is replaced with a
/// private copy of the parent PDPT and the low and high window PDs/PTs are
/// cloned. Low `USER` leaves and every high leaf not marked
/// [`PageTableEntry::SOFTWARE_SHARED`] are copied to a fresh frame with
/// [`FrameMemory::copy_frame`]. Low supervisor leaves and high shared leaves
/// keep the parent physical address. The parent is never modified. If any
/// allocation fails, every frame allocated by this call is released through
/// [`FrameSource::free_frame`] before returning.
pub fn clone_user_space<M, F>(
    memory: &mut M,
    frames: &mut F,
    parent_root: Frame,
) -> KernelResult<Frame>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    check_frame(parent_root)?;
    let mut owned: Vec<Frame> = Vec::new();
    match clone_space(memory, frames, parent_root, &mut owned) {
        Ok(root) => Ok(root),
        Err(error) => {
            for frame in owned.iter().rev() {
                frames.free_frame(*frame);
            }
            Err(error)
        }
    }
}

/// Release the user leaves and private window PTs of `root`.
///
/// The low window and the private window of `PDPT[64]` are walked. Low `USER`
/// leaves and every high leaf not marked [`PageTableEntry::SOFTWARE_SHARED`]
/// are freed and cleared; low supervisor leaves and shared leaves are never
/// freed. Then each present private PT is freed and its PD entry cleared. The
/// low PD, the high PD, the PDPT and the root stay allocated for
/// [`destroy_user_space`]. Clearing is idempotent and an absent high region is
/// success. Returns [`KernelError::NotFound`] only when the root, `PML4[0]` or
/// the low `PDPT[0]` entry is invalid.
pub fn clear_user_space<M, F>(memory: &mut M, frames: &mut F, root: Frame) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource,
{
    check_frame(root)?;
    let pml4 = memory.table(root).entries[PML4_SLOT];
    if !pml4.is_present() {
        return Err(KernelError::NotFound);
    }
    if pml4.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let pdpt_frame = Frame(pml4.address());
    check_frame(pdpt_frame)?;

    let low = memory.table(pdpt_frame).entries[LOW_PDPT_SLOT];
    if !low.is_present() {
        return Err(KernelError::NotFound);
    }
    if low.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let low_pd = Frame(low.address());
    check_frame(low_pd)?;
    clear_pd_window(memory, frames, low_pd, LOW_FIRST_PD, LOW_LAST_PD, false)?;

    for slot in HIGH_FIRST_PDPT..=HIGH_LAST_PDPT {
        let high = memory.table(pdpt_frame).entries[slot];
        if high.is_present() {
            if high.is_huge() {
                return Err(KernelError::NotSupported);
            }
            let high_pd = Frame(high.address());
            check_frame(high_pd)?;
            clear_pd_window(memory, frames, high_pd, HIGH_FIRST_PD, HIGH_LAST_PD, true)?;
        }
    }
    Ok(())
}

/// Destroy an address space created by [`clone_user_space`].
///
/// The caller guarantees `root` is not installed in CR3. After clearing both
/// user regions, the high PD (when present), the low PD, the `PML4[0]` PDPT
/// and finally the root are freed. `PML4[1..=511]` and any table referenced
/// only by supervisor PD entries outside the low window are shared with the
/// kernel and are not touched.
pub fn destroy_user_space<M, F>(memory: &mut M, frames: &mut F, root: Frame) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource,
{
    clear_user_space(memory, frames, root)?;

    let pml4 = memory.table(root).entries[PML4_SLOT];
    let pdpt_frame = Frame(pml4.address());
    check_frame(pdpt_frame)?;
    let low = memory.table(pdpt_frame).entries[LOW_PDPT_SLOT];
    if !low.is_present() {
        return Err(KernelError::NotFound);
    }
    let low_pd = Frame(low.address());
    check_frame(low_pd)?;

    for slot in HIGH_FIRST_PDPT..=HIGH_LAST_PDPT {
        let high = memory.table(pdpt_frame).entries[slot];
        if high.is_present() {
            if high.is_huge() {
                return Err(KernelError::NotSupported);
            }
            let high_pd = Frame(high.address());
            check_frame(high_pd)?;
            memory.table_mut(pdpt_frame).entries[slot] = PageTableEntry::new();
            frames.free_frame(high_pd);
        }
    }

    memory.table_mut(pdpt_frame).entries[LOW_PDPT_SLOT] = PageTableEntry::new();
    frames.free_frame(low_pd);
    memory.table_mut(root).entries[PML4_SLOT] = PageTableEntry::new();
    frames.free_frame(pdpt_frame);
    frames.free_frame(root);
    Ok(())
}

/// Change the permissions of a mapped user range.
///
/// `start` and `end` must be 4 KiB aligned, non-empty and fully inside one
/// user region. `flags` must include [`PageFlags::USER`]. User mappings may
/// be writable and executable at the same time to match the Linux ABI
/// (libffi/ctypes/JITs); the `kernel` crate's VMA policy restricts W+X to
/// anonymous private mappings and rejects kernel W^X in the page builder.
/// Every page must already have a present `USER` leaf; holes, supervisor
/// leaves and huge pages are rejected. The physical address is preserved.
/// `PageFlags::USER` alone is `PROT_NONE`: the leaf stays present (so its
/// frame remains owned) but loses `USER`, `WRITABLE` and gains `NO_EXECUTE`.
/// No frames are allocated or freed.
pub fn protect_user_range<M: PageTableMemory>(
    memory: &mut M,
    root: Frame,
    start: u64,
    end: u64,
    flags: PageFlags,
) -> KernelResult<()> {
    check_frame(root)?;
    check_aligned_range(start, end)?;
    if !flags.contains(PageFlags::USER) {
        return Err(KernelError::InvalidArgument);
    }

    // The high region only ever contains user mappings, so a present
    // supervisor leaf there is a PROT_NONE page that must be restorable. The
    // low window also contains supervisor identity holes, which must never be
    // turned into user pages here.
    let high_region = start >= USER_HIGH_BASE;
    let mut page = start;
    while page < end {
        match walk_leaf(memory, root, page) {
            Ok(leaf) if leaf.is_user() || high_region => {}
            Ok(_) => return Err(KernelError::NotFound),
            Err(WalkError::Huge) => return Err(KernelError::NotSupported),
            // High mappings are demand-paged for anonymous and private file
            // VMAs; a missing leaf is not an error, the fault handler uses the
            // VMA protection when it materializes the page.
            Err(WalkError::Missing) if high_region => {}
            Err(WalkError::Missing) => return Err(KernelError::NotFound),
        }
        page += PAGE_BYTES;
    }

    page = start;
    while page < end {
        match leaf_slot(memory, root, page) {
            Ok((pt, index, _)) => {
                let entry = memory.table(pt).entries[index];
                memory.table_mut(pt).entries[index] =
                    PageTableEntry::from_bits(protected_bits(entry, flags));
            }
            Err(WalkError::Missing) if high_region => {}
            Err(error) => return Err(KernelError::from(error)),
        }
        page += PAGE_BYTES;
    }
    Ok(())
}

/// Unmap a 4 KiB-aligned range inside one user region.
///
/// Private leaves are cleared and their frames are released through
/// [`FrameSource::free_frame`]: in the low window only `USER` leaves, in the
/// high region every present leaf (including `PROT_NONE`). Leaves marked
/// [`PageTableEntry::SOFTWARE_SHARED`] are cleared without freeing their page
/// because the page cache owns it; low supervisor leaves are skipped so the
/// identity map is never touched. Missing leaves are ignored, so the operation
/// is idempotent; page tables are not freed here. Huge pages on the path are
/// rejected before anything is modified.
pub fn unmap_user_range<M, F>(
    memory: &mut M,
    frames: &mut F,
    root: Frame,
    start: u64,
    end: u64,
) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource,
{
    check_frame(root)?;
    check_aligned_range(start, end)?;
    let high = start >= USER_HIGH_BASE;

    // Reject huge paths before clearing anything so the range is not left
    // half unmapped.
    let mut page = start;
    while page < end {
        match leaf_slot(memory, root, page) {
            Ok(_) | Err(WalkError::Missing) => {}
            Err(WalkError::Huge) => return Err(KernelError::NotSupported),
        }
        page += PAGE_BYTES;
    }

    page = start;
    while page < end {
        match leaf_slot(memory, root, page) {
            Ok((pt, index, entry)) => {
                let owned = !entry.is_shared() && (high || entry.is_user());
                if owned || entry.is_shared() {
                    memory.table_mut(pt).entries[index] = PageTableEntry::new();
                }
                if owned {
                    frames.free_frame(Frame(entry.address()));
                }
            }
            Err(WalkError::Missing) => {}
            Err(WalkError::Huge) => return Err(KernelError::NotSupported),
        }
        page += PAGE_BYTES;
    }
    Ok(())
}

/// Whether `page` has a present leaf in `root`.
///
/// Used by `mprotect` to distinguish a `PROT_NONE` VMA that was never
/// materialized from one whose page tables are still present from an earlier
/// protection.
pub fn user_page_present<M: PageTableMemory>(memory: &M, root: Frame, page: u64) -> bool {
    matches!(leaf_slot(memory, root, page), Ok((_, _, entry)) if entry.is_present())
}

/// Invalidate the TLB entries of every page in `[start, end)`.
///
/// On bare metal this executes `invlpg` per page; on host/test builds it is a
/// no-op. The range need not be page aligned.
pub fn flush_tlb_range(start: u64, end: u64) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        crate::arch::x86_64::ipi::shootdown_range(start, end);
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = (start, end);
    }
}

fn clone_space<M, F>(
    memory: &mut M,
    frames: &mut F,
    parent_root: Frame,
    owned: &mut Vec<Frame>,
) -> KernelResult<Frame>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    let parent_pml4 = memory.table(parent_root).entries[PML4_SLOT];
    if !parent_pml4.is_present() {
        return Err(KernelError::NotFound);
    }
    if parent_pml4.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let parent_pdpt = Frame(parent_pml4.address());
    check_frame(parent_pdpt)?;

    let new_root = alloc_tracked(frames, owned)?;
    copy_table(memory, parent_root, new_root);
    let new_pdpt = alloc_tracked(frames, owned)?;
    copy_table(memory, parent_pdpt, new_pdpt);

    let parent_low = memory.table(parent_pdpt).entries[LOW_PDPT_SLOT];
    if !parent_low.is_present() {
        return Err(KernelError::NotFound);
    }
    if parent_low.is_huge() {
        return Err(KernelError::NotSupported);
    }
    let parent_low_pd = Frame(parent_low.address());
    check_frame(parent_low_pd)?;
    let new_low_pd = alloc_tracked(frames, owned)?;
    copy_table(memory, parent_low_pd, new_low_pd);
    clone_pd_window(
        memory,
        frames,
        owned,
        parent_low_pd,
        new_low_pd,
        LOW_FIRST_PD,
        LOW_LAST_PD,
        false,
    )?;
    memory.table_mut(new_pdpt).entries[LOW_PDPT_SLOT] = repoint(parent_low, new_low_pd);

    for slot in HIGH_FIRST_PDPT..=HIGH_LAST_PDPT {
        let parent_high = memory.table(parent_pdpt).entries[slot];
        if parent_high.is_present() {
            if parent_high.is_huge() {
                return Err(KernelError::NotSupported);
            }
            let parent_high_pd = Frame(parent_high.address());
            check_frame(parent_high_pd)?;
            let new_high_pd = alloc_tracked(frames, owned)?;
            copy_table(memory, parent_high_pd, new_high_pd);
            clone_pd_window(
                memory,
                frames,
                owned,
                parent_high_pd,
                new_high_pd,
                HIGH_FIRST_PD,
                HIGH_LAST_PD,
                true,
            )?;
            memory.table_mut(new_pdpt).entries[slot] = repoint(parent_high, new_high_pd);
        }
    }

    memory.table_mut(new_root).entries[PML4_SLOT] = repoint(parent_pml4, new_pdpt);
    Ok(new_root)
}

#[allow(clippy::too_many_arguments)]
fn clone_pd_window<M, F>(
    memory: &mut M,
    frames: &mut F,
    owned: &mut Vec<Frame>,
    parent_pd: Frame,
    new_pd: Frame,
    first: usize,
    last: usize,
    high: bool,
) -> KernelResult<()>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    for index in first..=last {
        let entry = memory.table(parent_pd).entries[index];
        if !entry.is_present() {
            continue;
        }
        if entry.is_huge() {
            return Err(KernelError::NotSupported);
        }
        let parent_pt = Frame(entry.address());
        check_frame(parent_pt)?;
        let new_pt = alloc_tracked(frames, owned)?;
        copy_table(memory, parent_pt, new_pt);
        clone_user_leaves(memory, frames, owned, new_pt, high)?;
        memory.table_mut(new_pd).entries[index] = repoint(entry, new_pt);
    }
    Ok(())
}

fn clone_user_leaves<M, F>(
    memory: &mut M,
    frames: &mut F,
    owned: &mut Vec<Frame>,
    new_pt: Frame,
    high: bool,
) -> KernelResult<()>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource,
{
    let entries = memory.table(new_pt).entries;
    for (index, entry) in entries.iter().copied().enumerate() {
        if !entry.is_present() || entry.is_shared() {
            // Shared cache pages keep the parent physical address; the caller
            // owns the matching page-cache pin and duplicates it for the
            // child after the address space has been cloned.
            continue;
        }
        if !high && !entry.is_user() {
            // Low supervisor identity leaves stay shared with the kernel.
            continue;
        }
        let source = Frame(entry.address());
        check_frame(source)?;
        let copy = alloc_tracked(frames, owned)?;
        memory.copy_frame(source, copy);
        memory.table_mut(new_pt).entries[index] = repoint(entry, copy);
    }
    Ok(())
}

fn clear_pd_window<M, F>(
    memory: &mut M,
    frames: &mut F,
    pd: Frame,
    first: usize,
    last: usize,
    high: bool,
) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource,
{
    // Reject huge pages and corrupt PT addresses before modifying the window.
    for index in first..=last {
        let entry = memory.table(pd).entries[index];
        if !entry.is_present() {
            continue;
        }
        if entry.is_huge() {
            return Err(KernelError::NotSupported);
        }
        check_frame(Frame(entry.address()))?;
    }

    for index in first..=last {
        let entry = memory.table(pd).entries[index];
        if !entry.is_present() {
            continue;
        }
        let pt = Frame(entry.address());
        let entries = memory.table(pt).entries;
        for (slot, leaf) in entries.iter().copied().enumerate() {
            if !leaf.is_present() {
                continue;
            }
            if leaf.is_shared() || (!high && !leaf.is_user()) {
                if leaf.is_shared() {
                    memory.table_mut(pt).entries[slot] = PageTableEntry::new();
                }
                continue;
            }
            memory.table_mut(pt).entries[slot] = PageTableEntry::new();
            frames.free_frame(Frame(leaf.address()));
        }
        memory.table_mut(pd).entries[index] = PageTableEntry::new();
        frames.free_frame(pt);
    }
    Ok(())
}

fn alloc_tracked<F: FrameSource>(frames: &mut F, owned: &mut Vec<Frame>) -> KernelResult<Frame> {
    let frame = frames.alloc_frame().ok_or(KernelError::NoMemory)?;
    owned.push(frame);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkError {
    Missing,
    Huge,
}

fn walk_leaf<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    addr: u64,
) -> Result<PageTableEntry, WalkError> {
    leaf_slot(memory, root, addr).map(|(_, _, entry)| entry)
}

fn leaf_slot<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    addr: u64,
) -> Result<(Frame, usize, PageTableEntry), WalkError> {
    let pml4 = memory.table(root).entries[pml4_index(addr)];
    if !pml4.is_present() {
        return Err(WalkError::Missing);
    }
    if pml4.is_huge() {
        return Err(WalkError::Huge);
    }
    let pdpt = memory.table(Frame(pml4.address())).entries[pdpt_index(addr)];
    if !pdpt.is_present() {
        return Err(WalkError::Missing);
    }
    if pdpt.is_huge() {
        return Err(WalkError::Huge);
    }
    let pd = memory.table(Frame(pdpt.address())).entries[pd_index(addr)];
    if !pd.is_present() {
        return Err(WalkError::Missing);
    }
    if pd.is_huge() {
        return Err(WalkError::Huge);
    }
    let pt = Frame(pd.address());
    let index = pt_index(addr);
    let leaf = memory.table(pt).entries[index];
    if !leaf.is_present() {
        return Err(WalkError::Missing);
    }
    Ok((pt, index, leaf))
}

impl From<WalkError> for KernelError {
    fn from(error: WalkError) -> Self {
        match error {
            WalkError::Missing => KernelError::NotFound,
            WalkError::Huge => KernelError::NotSupported,
        }
    }
}

fn protected_bits(entry: PageTableEntry, flags: PageFlags) -> u64 {
    let protect_none = !flags.contains(PageFlags::READ)
        && !flags.contains(PageFlags::WRITE)
        && !flags.contains(PageFlags::EXEC);
    let mut bits = entry.bits()
        & !(PageTableEntry::WRITABLE | PageTableEntry::USER | PageTableEntry::NO_EXECUTE);
    bits |= PageTableEntry::PRESENT | PageTableEntry::NO_EXECUTE;
    if !protect_none {
        bits |= PageTableEntry::USER;
        if flags.contains(PageFlags::WRITE) {
            bits |= PageTableEntry::WRITABLE;
        }
        if flags.contains(PageFlags::EXEC) {
            bits &= !PageTableEntry::NO_EXECUTE;
        }
    }
    bits
}

fn user_region(start: u64, end: u64) -> Option<UserRegion> {
    if start >= USER_BASE && end <= USER_LIMIT {
        Some(UserRegion::Low)
    } else if start >= USER_HIGH_BASE && end <= USER_HIGH_LIMIT {
        Some(UserRegion::High)
    } else {
        None
    }
}

fn check_aligned_range(start: u64, end: u64) -> KernelResult<()> {
    if start >= end || end > USER_TOP.saturating_add(1) {
        return Err(KernelError::InvalidArgument);
    }
    if !start.is_multiple_of(PAGE_BYTES) || !end.is_multiple_of(PAGE_BYTES) {
        return Err(KernelError::InvalidArgument);
    }
    if user_region(start, end).is_none() {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn check_frame(frame: Frame) -> KernelResult<()> {
    let address = frame.start().get();
    if !address.is_multiple_of(PAGE_BYTES) || address >= MAX_PHYS_EXCLUSIVE {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn efault() -> KernelError {
    KernelError::Abi(Errno::EFAULT)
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
mod tests;
