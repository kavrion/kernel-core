//! Minimal KMA-M0 module loader.
//!
//! This module is the kernel half of KMA-M0: it consumes the parser and
//! validator from `repos/kernel-libs/kma`, maps the module sections in a private kernel
//! window, applies the local relocations, enforces W^X and calls the module's
//! `init`/`exit` entry points.
//!
//! M0 scope and deliberate limits:
//!
//! - unsigned modules are accepted (Ed25519 belongs to KMA-M1);
//! - imports are rejected: the demo has no undefined symbols;
//! - no dependencies, parameters, SMP requirements or `KMA_NO_UNLOAD` modules;
//! - ABI 1.0 and the fixed [`KMA_M0_VERMAGIC`];
//! - the module must export exactly one global `kma_module` object with the
//!   C layout in [`KmaModuleV1`];
//! - `init` receives a pointer to a minimal [`KmaContext`] and must return
//!   [`KMA_M0_MAGIC`]; `exit` is then called;
//! - the window and all frames are released after `exit`.
//!
//! The module is not mapped in place: a dedicated window at
//! [`KMA_IMAGE_BASE`] receives fresh frames and per-page permissions. This
//! avoids splitting the boot identity-map huge pages and leaves no stale
//! physical alias after unload. The fixed PML4 slot must be free.

use alloc::vec::Vec;
use core::fmt;
use core::mem::{offset_of, size_of};
use core::ptr;

use ::kma::{KMA_ABI_MAJOR, KMA_ABI_MINOR, KmaError, Module};

use crate::error::{KernelError, KernelResult};
use crate::kma_image::{
    ImagePlan, apply_relocations, check_module, copy_sections, loader_limits, plan_image,
};
use crate::mem::{Frame, PAGE_SIZE, PageFlags, VirtAddr};
use crate::paging::{
    FrameSource, IdentityPageMemory, PageTableBuilder, PageTableEntry, PageTableMemory,
};
use crate::user_space::flush_tlb_range;

/// Base of the private KMA-M0 module window (PML4 slot 288, 2 MiB aligned).
///
/// The direct map uses slot 256 (`0xffff_8000_...`); the higher-half kernel
/// image uses slot 511. Slot 288 is empty in the current memory layout and is
/// reserved for M0 modules. KMA-M1 may replace the fixed address with a
/// dynamic allocator.
pub const KMA_IMAGE_BASE: u64 = 0xffff_9000_0000_0000;

/// Magic returned by the M0 demo `init` (`0x004b4d41`, "KMA").
pub const KMA_M0_MAGIC: i32 = 0x004b_4d41;

/// Fixed development vermagic carried by `.kma.meta` and checked by the
/// loader. Production tooling computes it from the kernel version, ABI and
/// configuration; M0 only needs a stable value.
pub const KMA_M0_VERMAGIC: u32 = 0x4b4d_4130;

/// Global symbol that identifies the module descriptor.
pub const KMA_MODULE_SYMBOL: &str = "kma_module";

/// Maximum number of module image pages accepted by M0.
pub const KMA_MAX_IMAGE_PAGES: usize = 32;

/// Maximum module name length accepted by the loader (also the `KmaRun`
/// buffer size).
pub const KMA_NAME_MAX: usize = 64;

const PAGE_BYTES: u64 = PAGE_SIZE as u64;
const PML4_SLOT: usize = ((KMA_IMAGE_BASE >> 39) & 0x1ff) as usize;

/// Minimal context passed to `init` by KMA-M0.
///
/// M1 replaces this with the versioned service table. The demo ignores the
/// pointer; new modules must not dereference fields that M0 does not define.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaContext {
    /// Kernel ABI major (1).
    pub abi_major: u16,
    /// Kernel ABI minor (0).
    pub abi_minor: u16,
    /// Reserved, zero in M0.
    pub flags: u32,
}

/// C `KmaModule` descriptor from `kernel-meta/docs/24-abi-modulos-kavrion.md`
/// §4.3, represented as raw addresses during validation.
///
/// The fields are `u64` instead of function pointers so a malformed module can
/// be inspected without creating a null function pointer. The loader checks
/// every field before transmuting `init`/`exit` into callable pointers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KmaModuleV1 {
    /// Address of `init`.
    pub init: u64,
    /// Address of `exit`.
    pub exit: u64,
    /// Address of the UTF-8 module name in `.rodata`.
    pub name: u64,
    /// Name length in bytes, without NUL.
    pub name_len: u64,
    /// Module ABI major.
    pub abi_major: u16,
    /// Module ABI minor.
    pub abi_minor: u16,
    /// Module flags (must be zero in M0).
    pub flags: u32,
}

const _: () = {
    assert!(size_of::<KmaModuleV1>() == 40);
    assert!(offset_of!(KmaModuleV1, init) == 0);
    assert!(offset_of!(KmaModuleV1, exit) == 8);
    assert!(offset_of!(KmaModuleV1, name) == 16);
    assert!(offset_of!(KmaModuleV1, name_len) == 24);
    assert!(offset_of!(KmaModuleV1, abi_major) == 32);
    assert!(offset_of!(KmaModuleV1, abi_minor) == 34);
    assert!(offset_of!(KmaModuleV1, flags) == 36);
    assert!(size_of::<KmaContext>() == 8);
    assert!(KMA_IMAGE_BASE > crate::arch::x86_64::KERNEL_BASE);
};

/// Typed loader errors. The kernel logs [`fmt::Display`] and keeps booting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaLoadError {
    /// The ELF/metadata/symbol parser rejected the module.
    Parse(KmaError),
    /// The module ABI is incompatible with the kernel.
    Abi(KmaError),
    /// The module vermagic does not match [`KMA_M0_VERMAGIC`].
    Vermagic(KmaError),
    /// Import validation failed.
    Imports(KmaError),
    /// The module uses an M0-unsupported feature.
    Unsupported(&'static str),
    /// The module descriptor or a section is malformed.
    BadModule(&'static str),
    /// Applying a relocation failed.
    Relocation(KmaError),
    /// No frame for the image or for a page table.
    NoMemory,
    /// Building or protecting the module window failed.
    Paging(KernelError),
    /// `init` returned a value other than [`KMA_M0_MAGIC`].
    InitFailed(i32),
    /// The module window could not be released.
    UnloadFailed,
}

impl fmt::Display for KmaLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(f, "parse: {error}"),
            Self::Abi(error) => write!(f, "abi: {error}"),
            Self::Vermagic(error) => write!(f, "vermagic: {error}"),
            Self::Imports(error) => write!(f, "imports: {error}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::BadModule(what) => write!(f, "invalid module: {what}"),
            Self::Relocation(error) => write!(f, "relocation: {error}"),
            Self::NoMemory => f.write_str("out of memory"),
            Self::Paging(error) => write!(f, "paging: {error:?}"),
            Self::InitFailed(code) => write!(f, "init failed: {code}"),
            Self::UnloadFailed => f.write_str("unload failed"),
        }
    }
}

impl core::error::Error for KmaLoadError {}

/// Result of a successful M0 run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaRun {
    name: [u8; KMA_NAME_MAX],
    name_len: usize,
    /// Value returned by `init` (always [`KMA_M0_MAGIC`] on success).
    pub init_result: i32,
    /// Number of applied relocations.
    pub relocations: usize,
}

impl KmaRun {
    /// Validated module name.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

/// Consumes a module image and runs it in the fixed M0 window.
///
/// `frames` is the physical frame source used for module pages and for the
/// private page tables. `root` is the current kernel PML4; the caller must
/// have activated it and must not release it while `run` executes.
///
/// All errors leave the boot path alive: the caller logs the returned error.
pub fn run<F: FrameSource>(data: &[u8], frames: F, root: Frame) -> Result<KmaRun, KmaLoadError> {
    let module = Module::parse(data, &loader_limits()).map_err(KmaLoadError::Parse)?;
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
    if has_imports(&module) {
        return Err(KmaLoadError::Unsupported("imports"));
    }
    module.check_imports(&[]).map_err(KmaLoadError::Imports)?;

    let plan = plan_image(&module)?;
    let mut image = alloc::vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&module, &plan, &mut image)?;
    let relocations = apply_relocations(&mut image, &module, &plan)?;
    let record = check_module(&module, &plan, &image)?;

    ensure_window_free(root)?;
    let mut builder = PageTableBuilder::with_root(IdentityPageMemory, frames, root)
        .map_err(KmaLoadError::Paging)?;
    let mut data_frames = Vec::with_capacity(plan.pages);
    for page in 0..plan.pages {
        let Some(frame) = builder.frames_mut().alloc_frame() else {
            let _ = release_window(&mut builder, root, &data_frames);
            return Err(KmaLoadError::NoMemory);
        };
        let virt = VirtAddr::new(KMA_IMAGE_BASE + page as u64 * PAGE_BYTES);
        match builder.map(virt, frame.start(), PageFlags::READ.union(PageFlags::WRITE)) {
            Ok(()) => data_frames.push(frame),
            Err(error) => {
                builder.frames_mut().free_frame(frame);
                let _ = release_window(&mut builder, root, &data_frames);
                return Err(KmaLoadError::Paging(error));
            }
        }
    }

    // SAFETY: the loop above mapped the complete window
    // `[KMA_IMAGE_BASE, KMA_IMAGE_BASE + image.len())` read/write to the
    // freshly allocated frames. `image.len()` is exactly `plan.pages * PAGE`
    // and the destination is page-aligned, so the ranges cannot overlap and
    // every byte is writable.
    unsafe {
        ptr::copy_nonoverlapping(image.as_ptr(), KMA_IMAGE_BASE as *mut u8, image.len());
    }

    if let Err(error) = protect_window(&mut builder, &plan, &data_frames) {
        let _ = release_window(&mut builder, root, &data_frames);
        return Err(KmaLoadError::Paging(error));
    }
    flush_tlb_range(
        KMA_IMAGE_BASE,
        KMA_IMAGE_BASE + plan.pages as u64 * PAGE_BYTES,
    );
    instruction_sync();

    let context = KmaContext {
        abi_major: KMA_ABI_MAJOR,
        abi_minor: KMA_ABI_MINOR,
        flags: 0,
    };
    // SAFETY: `info.init` was checked to be non-zero and inside `.text`, and
    // the text pages are now RX. The module is ring-0 code trusted by the M0
    // development policy (no signature verification yet).
    let init: unsafe extern "C" fn(*const KmaContext) -> i32 =
        unsafe { core::mem::transmute(record.info.init) };
    // SAFETY: same contract as `init`; the context is a live stack value.
    let result = unsafe { init(&context) };
    if result != KMA_M0_MAGIC {
        let _ = release_window(&mut builder, root, &data_frames);
        return Err(KmaLoadError::InitFailed(result));
    }

    // SAFETY: `info.exit` was checked to be non-zero and inside `.text`; the
    // module is still mapped and no other thread/CPU executes it.
    let exit: unsafe extern "C" fn() = unsafe { core::mem::transmute(record.info.exit) };
    // SAFETY: the function pointer and mapping contract are the same as above.
    unsafe { exit() };

    release_window(&mut builder, root, &data_frames).map_err(|_| KmaLoadError::UnloadFailed)?;
    let mut name = [0u8; KMA_NAME_MAX];
    name.copy_from_slice(&record.name);
    Ok(KmaRun {
        name,
        name_len: record.name_len,
        init_result: result,
        relocations,
    })
}

/// M0 accepts no imports: the null symbol is the only undefined entry.
fn has_imports(module: &Module<'_>) -> bool {
    module
        .symbols()
        .iter()
        .skip(1)
        .any(|symbol| symbol.is_undefined())
}

fn ensure_window_free(root: Frame) -> Result<(), KmaLoadError> {
    let memory = IdentityPageMemory;
    let entry = memory.table(root).entries[PML4_SLOT];
    if entry.is_present() {
        return Err(KmaLoadError::Unsupported("KMA window already mapped"));
    }
    Ok(())
}

fn protect_window<F: FrameSource>(
    builder: &mut PageTableBuilder<IdentityPageMemory, F>,
    plan: &ImagePlan,
    frames: &[Frame],
) -> KernelResult<()> {
    for section in &plan.sections {
        let flags = section.kind.flags();
        for page in section.first_page..section.first_page + section.pages {
            let frame = frames.get(page).copied().ok_or(KernelError::Corrupted)?;
            builder.map(
                VirtAddr::new(KMA_IMAGE_BASE + page as u64 * PAGE_BYTES),
                frame.start(),
                flags,
            )?;
        }
    }
    Ok(())
}

fn release_window<F: FrameSource>(
    builder: &mut PageTableBuilder<IdentityPageMemory, F>,
    root: Frame,
    data_frames: &[Frame],
) -> KernelResult<()> {
    let mut memory = IdentityPageMemory;
    let mut tables: [Option<Frame>; 3] = [None; 3];
    let entry = memory.table(root).entries[PML4_SLOT];
    if entry.is_huge() {
        memory.table_mut(root).entries[PML4_SLOT] = PageTableEntry::new();
        flush_tlb_range(
            KMA_IMAGE_BASE,
            KMA_IMAGE_BASE + data_frames.len() as u64 * PAGE_BYTES,
        );
        for frame in data_frames {
            builder.frames_mut().free_frame(*frame);
        }
        return Err(KernelError::Corrupted);
    }
    if entry.is_present() {
        let pdpt = Frame(entry.address());
        tables[0] = Some(pdpt);
        // The window base is 2 MiB aligned and the image is smaller than one
        // PT, so the only relevant path is entry 0 at every level.
        let pdpt_entry = memory.table(pdpt).entries[0];
        if pdpt_entry.is_present() && !pdpt_entry.is_huge() {
            let pd = Frame(pdpt_entry.address());
            tables[1] = Some(pd);
            let pd_entry = memory.table(pd).entries[0];
            if pd_entry.is_present() && !pd_entry.is_huge() {
                tables[2] = Some(Frame(pd_entry.address()));
            }
        }
    }

    memory.table_mut(root).entries[PML4_SLOT] = PageTableEntry::new();
    flush_tlb_range(
        KMA_IMAGE_BASE,
        KMA_IMAGE_BASE + data_frames.len() as u64 * PAGE_BYTES,
    );

    for table in tables.into_iter().flatten() {
        builder.frames_mut().free_frame(table);
    }
    for frame in data_frames {
        builder.frames_mut().free_frame(*frame);
    }
    Ok(())
}

fn instruction_sync() {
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

#[cfg(test)]
#[path = "kma_tests.rs"]
mod tests;
