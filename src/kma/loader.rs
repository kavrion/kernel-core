//! Module window mapping, relocations, execution and teardown.
//!
//! Each module owns a 1 GiB PDPT slot inside PML4 entry 288. The one-shot
//! [`run`] path uses slot 0 at [`KMA_IMAGE_BASE`]; [`super::KmaManager`] can
//! keep several slots live and tears each slot down independently.

use alloc::vec::Vec;
use core::ptr;

use ::kma::{KMA_ABI_MAJOR, KMA_ABI_MINOR, Module};

use crate::error::{KernelError, KernelResult};
use crate::kma_image::{
    ImagePlan, ModuleRecord, apply_relocations, check_module, copy_sections, loader_limits,
    plan_image,
};
use crate::mem::{Frame, PAGE_SIZE, PageFlags, VirtAddr};
use crate::paging::{
    FrameSource, IdentityPageMemory, PageTable, PageTableBuilder, PageTableEntry, PageTableMemory,
};
use crate::user_space::flush_tlb_range;

use super::{
    KMA_IMAGE_BASE, KMA_M0_MAGIC, KMA_M0_VERMAGIC, KMA_MAX_WINDOW_SLOTS, KMA_SLOT_STRIDE,
    KmaContext, KmaLoadError, KmaRun, PAGE_BYTES, PML4_SLOT,
};

/// Borrowed page-table memory adapter used to keep caller ownership during
/// generic loader operations.
pub(crate) struct BorrowedMemory<'a, M>(pub(crate) &'a mut M);

impl<M: PageTableMemory> PageTableMemory for BorrowedMemory<'_, M> {
    fn table(&self, frame: Frame) -> &PageTable {
        self.0.table(frame)
    }

    fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
        self.0.table_mut(frame)
    }
}

/// Borrowed frame source adapter.
pub(crate) struct BorrowedFrames<'a, F>(pub(crate) &'a mut F);

impl<F: FrameSource> FrameSource for BorrowedFrames<'_, F> {
    fn alloc_frame(&mut self) -> Option<Frame> {
        self.0.alloc_frame()
    }

    fn free_frame(&mut self, frame: Frame) {
        self.0.free_frame(frame)
    }
}

/// Prepared detached page tables and data frames ready to be released.
pub(crate) struct SlotTeardown {
    tables: [Option<Frame>; 3],
    count: usize,
}

impl SlotTeardown {
    fn empty() -> Self {
        Self {
            tables: [None; 3],
            count: 0,
        }
    }

    fn push(&mut self, frame: Frame) {
        if self.count < self.tables.len() {
            self.tables[self.count] = Some(frame);
            self.count += 1;
        }
    }
}

pub(crate) fn slot_base(slot: usize) -> Option<u64> {
    if slot >= KMA_MAX_WINDOW_SLOTS {
        return None;
    }
    let offset = (slot as u64).checked_mul(KMA_SLOT_STRIDE)?;
    KMA_IMAGE_BASE.checked_add(offset)
}

fn pml4_index(addr: u64) -> usize {
    ((addr >> 39) & 0x1ff) as usize
}

fn pdpt_index(addr: u64) -> usize {
    ((addr >> 30) & 0x1ff) as usize
}

fn pd_index(addr: u64) -> usize {
    ((addr >> 21) & 0x1ff) as usize
}

fn check_table_frame(frame: Frame) -> KernelResult<()> {
    let address = frame.start().get();
    if address == 0 || !address.is_multiple_of(PAGE_BYTES) {
        return Err(KernelError::Corrupted);
    }
    Ok(())
}

/// Whether the shared KMA PML4 slot is already populated.
pub(crate) fn window_slot_present<M: PageTableMemory>(
    memory: &M,
    root: Frame,
) -> KernelResult<bool> {
    let entry = memory.table(root).entries[PML4_SLOT];
    if entry.is_huge() {
        return Err(KernelError::Corrupted);
    }
    Ok(entry.is_present())
}

/// Whether the PDPT slot for `base` is free.
pub(crate) fn pdpt_slot_free<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    base: u64,
) -> KernelResult<bool> {
    let pml4 = memory.table(root).entries[pml4_index(base)];
    if !pml4.is_present() {
        return Ok(true);
    }
    if pml4.is_huge() {
        return Err(KernelError::Corrupted);
    }
    let pdpt = Frame(pml4.address());
    check_table_frame(pdpt)?;
    let entry = memory.table(pdpt).entries[pdpt_index(base)];
    if entry.is_huge() {
        return Err(KernelError::Corrupted);
    }
    Ok(!entry.is_present())
}

/// Detaches one module's mappings without freeing frames yet.
///
/// Clears the PDPT slot and, when no other slot remains, the shared PML4
/// entry. The caller must flush the TLB before passing the result to
/// [`free_teardown`].
pub(crate) fn detach_slot<M: PageTableMemory>(
    memory: &mut M,
    root: Frame,
    base: u64,
) -> KernelResult<SlotTeardown> {
    let mut teardown = SlotTeardown::empty();
    let pml4_idx = pml4_index(base);
    let entry = memory.table(root).entries[pml4_idx];
    if !entry.is_present() {
        return Ok(teardown);
    }
    if entry.is_huge() {
        return Err(KernelError::Corrupted);
    }
    let pdpt = Frame(entry.address());
    check_table_frame(pdpt)?;
    let pdpt_idx = pdpt_index(base);
    let pdpt_entry = memory.table(pdpt).entries[pdpt_idx];
    if pdpt_entry.is_present() {
        if pdpt_entry.is_huge() {
            return Err(KernelError::Corrupted);
        }
        let pd = Frame(pdpt_entry.address());
        check_table_frame(pd)?;
        let pd_entry = memory.table(pd).entries[pd_index(base)];
        if pd_entry.is_huge() {
            return Err(KernelError::Corrupted);
        }
        if pd_entry.is_present() {
            let pt = Frame(pd_entry.address());
            check_table_frame(pt)?;
            teardown.push(pt);
        }
        teardown.push(pd);
        memory.table_mut(pdpt).entries[pdpt_idx] = PageTableEntry::new();
    }

    let remaining = memory
        .table(pdpt)
        .entries
        .iter()
        .any(|slot| slot.is_present());
    if !remaining {
        memory.table_mut(root).entries[pml4_idx] = PageTableEntry::new();
        teardown.push(pdpt);
    }
    Ok(teardown)
}

/// Releases all frames recorded by [`detach_slot`] plus module data frames.
pub(crate) fn free_teardown<F: FrameSource>(
    frames: &mut F,
    teardown: &SlotTeardown,
    data_frames: &mut Vec<Frame>,
) {
    for frame in teardown.tables.iter().flatten() {
        frames.free_frame(*frame);
    }
    for frame in data_frames.iter() {
        frames.free_frame(*frame);
    }
    data_frames.clear();
}

/// Detaches, flushes and frees one mapped slot.
pub(crate) fn release_slot<M: PageTableMemory, F: FrameSource>(
    memory: &mut M,
    frames: &mut F,
    root: Frame,
    base: u64,
    pages: usize,
    data_frames: &mut Vec<Frame>,
) -> KernelResult<()> {
    let teardown = detach_slot(memory, root, base)?;
    let bytes = (pages.max(1) as u64).saturating_mul(PAGE_BYTES);
    flush_tlb_range(base, base.saturating_add(bytes));
    free_teardown(frames, &teardown, data_frames);
    Ok(())
}

pub(crate) fn teardown_builder<M: PageTableMemory, F: FrameSource>(
    builder: &mut PageTableBuilder<M, F>,
    root: Frame,
    base: u64,
    pages: usize,
    data_frames: &mut Vec<Frame>,
) -> KernelResult<()> {
    let teardown = detach_slot(builder.memory_mut(), root, base)?;
    let bytes = (pages.max(1) as u64).saturating_mul(PAGE_BYTES);
    flush_tlb_range(base, base.saturating_add(bytes));
    free_teardown(builder.frames_mut(), &teardown, data_frames);
    Ok(())
}

/// Maps `pages` fresh data frames read/write at `base`.
///
/// On failure every table and data frame allocated by this call is released
/// before returning.
pub(crate) fn map_slot<M: PageTableMemory, F: FrameSource>(
    builder: &mut PageTableBuilder<M, F>,
    root: Frame,
    base: u64,
    pages: usize,
    data_frames: &mut Vec<Frame>,
) -> Result<(), KmaLoadError> {
    let rw = PageFlags::READ.union(PageFlags::WRITE);
    for page in 0..pages {
        let virt = match base.checked_add((page as u64).saturating_mul(PAGE_BYTES)) {
            Some(virt) => virt,
            None => {
                let _ = teardown_builder(builder, root, base, pages, data_frames);
                return Err(KmaLoadError::BadModule("window address overflow"));
            }
        };
        let Some(frame) = builder.frames_mut().alloc_frame() else {
            let _ = teardown_builder(builder, root, base, pages, data_frames);
            return Err(KmaLoadError::NoMemory);
        };
        if let Err(error) = builder.map(VirtAddr::new(virt), frame.start(), rw) {
            builder.frames_mut().free_frame(frame);
            let _ = teardown_builder(builder, root, base, pages, data_frames);
            return Err(KmaLoadError::Paging(error));
        }
        data_frames.push(frame);
    }
    Ok(())
}

/// Remaps every image page with the final section permissions (W^X).
pub(crate) fn protect_slot<M: PageTableMemory, F: FrameSource>(
    builder: &mut PageTableBuilder<M, F>,
    plan: &ImagePlan,
    data_frames: &[Frame],
    base: u64,
) -> KernelResult<()> {
    if plan.base != base {
        return Err(KernelError::InvalidArgument);
    }
    for section in &plan.sections {
        let flags = section.kind.flags();
        for page in section.first_page..section.first_page + section.pages {
            let frame = data_frames
                .get(page)
                .copied()
                .ok_or(KernelError::Corrupted)?;
            let virt = base
                .checked_add((page as u64).saturating_mul(PAGE_BYTES))
                .ok_or(KernelError::InvalidArgument)?;
            builder.map(VirtAddr::new(virt), frame.start(), flags)?;
        }
    }
    Ok(())
}

/// Copies the relocated image into the mapped window.
///
/// # Safety
/// The caller must have mapped `[base, base + image.len())` writable in the
/// active kernel address space and must serialize other CPUs.
pub(crate) unsafe fn copy_image_to_window(base: u64, image: &[u8]) {
    // SAFETY: the caller guarantees the full mapped/writable range and the
    // source/destination cannot overlap (source is a heap buffer).
    unsafe {
        ptr::copy_nonoverlapping(image.as_ptr(), base as *mut u8, image.len());
    }
}

/// Calls the module's `init` entry point.
///
/// # Safety
/// `addr` must be the validated `init` address inside an RX module image
/// mapped for the ABI described by `context`.
pub(crate) unsafe fn call_module_init(addr: u64, context: &KmaContext) -> i32 {
    // SAFETY: the loader validated `addr` is inside `.text` and the text pages
    // are RX; the context is a live stack value with the frozen C layout.
    //
    // KMA modules use the x86-64 SysV ABI even when the kernel targets UEFI
    // (where `extern "C"` is Win64). Calling with the wrong ABI passes the
    // context in the wrong register and lets the module clobber Win64
    // callee-saved RDI/RSI, which corrupts the caller's live values.
    let init: unsafe extern "sysv64" fn(*const KmaContext) -> i32 =
        unsafe { core::mem::transmute(addr as usize) };
    // SAFETY: the function pointer contract is documented above.
    unsafe { init(context) }
}

/// Calls a module's `exit` entry point.
///
/// # Safety
/// `addr` must be the validated `exit` address inside an RX module image
/// that is still mapped and quiescent.
pub(crate) unsafe fn call_module_exit(addr: u64) {
    // SAFETY: the loader validated `addr` is inside `.text` and the module is
    // mapped and quiescent. Modules use the x86-64 SysV ABI on every target.
    let exit: unsafe extern "sysv64" fn() = unsafe { core::mem::transmute(addr as usize) };
    // SAFETY: the function pointer contract is documented above.
    unsafe { exit() };
}

pub(crate) fn instruction_sync() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // CPUID is available on every x86_64 CPU, has no memory side effects
        // and serializes the instruction stream before the first module fetch.
        core::arch::x86_64::__cpuid(0);
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}

/// Consumes a module image and runs it in the fixed slot-0 window.
///
/// `frames` is the physical frame source used for module pages and for the
/// private page tables. `root` is the current kernel PML4; the caller must
/// have activated it and must not release it while `run` executes.
///
/// The module is resolved against [`super::DEFAULT_EXPORTS`].
///
/// All errors leave the boot path alive: the caller logs the returned error.
pub fn run<F: FrameSource>(data: &[u8], frames: F, root: Frame) -> Result<KmaRun, KmaLoadError> {
    run_with_keyring(data, frames, root, &super::DEFAULT_KEYRING)
}

/// Consumes a module image after verifying it against `keyring`.
///
/// The module is resolved against [`super::DEFAULT_EXPORTS`].
pub fn run_with_keyring<F: FrameSource>(
    data: &[u8],
    frames: F,
    root: Frame,
    keyring: &super::KmaKeyring<'_>,
) -> Result<KmaRun, KmaLoadError> {
    let exports = super::DEFAULT_EXPORTS.entries();
    run_with_keyring_and_exports(data, frames, root, keyring, &exports)
}

/// Consumes a module image after verifying it against `keyring` and resolving
/// its imports against `exports`.
///
/// Missing exports and version or kind mismatches are rejected before the
/// module window is mapped. A module without imports keeps working unchanged.
pub fn run_with_keyring_and_exports<F: FrameSource>(
    data: &[u8],
    frames: F,
    root: Frame,
    keyring: &super::KmaKeyring<'_>,
    exports: &[::kma::KmaExport],
) -> Result<KmaRun, KmaLoadError> {
    let module = Module::parse(data, &loader_limits()).map_err(KmaLoadError::Parse)?;
    keyring.verify(data, &module)?;
    module
        .check_abi(KMA_ABI_MAJOR, KMA_ABI_MINOR)
        .map_err(KmaLoadError::Abi)?;
    module
        .check_vermagic(KMA_M0_VERMAGIC)
        .map_err(KmaLoadError::Vermagic)?;

    let meta = module.meta();
    if !meta.dependencies.is_empty() {
        return Err(KmaLoadError::Unsupported("dependencies"));
    }
    if !meta.parameters.is_empty() {
        return Err(KmaLoadError::Unsupported("parameters"));
    }
    if meta.requires_smp() {
        return Err(KmaLoadError::Unsupported("smp"));
    }
    if meta.is_no_unload() {
        return Err(KmaLoadError::Unsupported("no_unload"));
    }
    module
        .check_imports_against(exports)
        .map_err(KmaLoadError::Imports)?;

    let plan = plan_image(&module)?;
    let mut image = alloc::vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&module, &plan, &mut image)?;
    let relocations = apply_relocations(&mut image, &module, &plan, exports)?;
    let record: ModuleRecord = check_module(&module, &plan, &image)?;

    if window_slot_present(&IdentityPageMemory, root).map_err(KmaLoadError::Paging)? {
        return Err(KmaLoadError::Unsupported("KMA window already mapped"));
    }
    let mut builder = PageTableBuilder::with_root(IdentityPageMemory, frames, root)
        .map_err(KmaLoadError::Paging)?;
    let mut data_frames = Vec::with_capacity(plan.pages);
    map_slot(&mut builder, root, plan.base, plan.pages, &mut data_frames)?;

    // SAFETY: `map_slot` just mapped the complete window range read/write in
    // the active kernel address space and `image.len()` is exactly
    // `plan.pages * PAGE_SIZE`. No other CPU executes module code.
    unsafe {
        copy_image_to_window(plan.base, &image);
    }

    if let Err(error) = protect_slot(&mut builder, &plan, &data_frames, plan.base) {
        let _ = teardown_builder(&mut builder, root, plan.base, plan.pages, &mut data_frames);
        return Err(KmaLoadError::Paging(error));
    }
    flush_tlb_range(
        plan.base,
        plan.base + (plan.pages as u64).saturating_mul(PAGE_BYTES),
    );
    instruction_sync();

    let context = KmaContext {
        abi_major: KMA_ABI_MAJOR,
        abi_minor: KMA_ABI_MINOR,
        flags: 0,
    };
    // SAFETY: `record.info.init` was checked inside `.text` and the text pages
    // are RX. The module is ring-0 code trusted by the signed policy.
    let result = unsafe { call_module_init(record.info.init, &context) };
    if result != KMA_M0_MAGIC {
        let _ = teardown_builder(&mut builder, root, plan.base, plan.pages, &mut data_frames);
        return Err(KmaLoadError::InitFailed(result));
    }

    // SAFETY: `record.info.exit` was checked inside `.text`, the module is
    // still mapped and quiescent.
    unsafe { call_module_exit(record.info.exit) };

    teardown_builder(&mut builder, root, plan.base, plan.pages, &mut data_frames)
        .map_err(|_| KmaLoadError::UnloadFailed)?;
    KmaRun::new(&record.name[..record.name_len], result, relocations)
}
