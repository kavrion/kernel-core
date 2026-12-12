//! KMA module loader: exports, imports, registry and the one-shot runner.
//!
//! This module is the kernel half of KMA. It consumes the parser and
//! validator from `repos/kernel-libs/kma`, maps the module sections in a
//! private kernel window, applies relocations (including imports resolved
//! against [`DEFAULT_EXPORTS`]), enforces W^X and calls the module's
//! `init`/`exit` entry points.
//!
//! Current scope:
//!
//! - module signatures and revocation are checked with [`KmaKeyring`];
//! - the kernel publishes [`KmaExport`] entries (`kma_add` and
//!   `kma_kernel_magic`) versioned with FNV-1a over their frozen signatures;
//! - undefined relocations are bound to exports by name, version and kind;
//! - [`KmaRegistry`] validates dependency ranges, cycles and load order and
//!   tracks module refcounts/quiescence for unload;
//! - the one-shot [`run`] path still rejects dependencies, parameters, SMP
//!   requirements and `KMA_FLAG_NO_UNLOAD`, because it cannot honour them;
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

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::mem::{offset_of, size_of};
use core::ptr;

use ::kma::{KMA_ABI_MAJOR, KMA_ABI_MINOR, KMA_FLAG_NO_UNLOAD, KmaError, Module, semver};

pub use ::kma::{ExportKind, KmaExport};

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

/// Development KMA public key (test fixture key; not a production secret).
pub const DEV_PUBLIC_KEY: [u8; 32] = [
    0x7e, 0xa0, 0xe3, 0xbd, 0x52, 0xe2, 0x07, 0xc9, 0xd3, 0xb0, 0xeb, 0xa6, 0x5c, 0x07, 0x04, 0xe6,
    0x6f, 0xca, 0x2d, 0x8e, 0x16, 0x5a, 0x17, 0x52, 0x18, 0xb1, 0x74, 0xfc, 0x41, 0x60, 0xe4, 0x13,
];

/// Development KMA key identifier: SHA-512(public key)[..16].
pub const DEV_KEY_ID: [u8; 16] = [
    0x03, 0x15, 0x20, 0xc1, 0x72, 0x5b, 0xab, 0x18, 0x4d, 0x50, 0xdd, 0x0f, 0x2f, 0x6c, 0x85, 0x17,
];

/// One trusted Ed25519 key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaKey {
    /// Key identifier stored in `.kma.signature`.
    pub key_id: [u8; 16],
    /// Ed25519 public key.
    pub public_key: [u8; 32],
}

/// One `(key_id, build_id)` revocation entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaRevocation {
    /// Key identifier stored in `.kma.signature`.
    pub key_id: [u8; 16],
    /// Module build hash from `.kma.meta`.
    pub build_id: [u8; 32],
}

/// Trusted keys and revocations.
#[derive(Clone, Copy, Debug)]
pub struct KmaKeyring<'a> {
    /// Trusted keys.
    pub keys: &'a [KmaKey],
    /// Revoked `(key_id, build_id)` pairs.
    pub revoked: &'a [KmaRevocation],
}

/// Development keyring compiled into the kernel.
pub const DEFAULT_KEYRING: KmaKeyring<'static> = KmaKeyring {
    keys: &[KmaKey {
        key_id: DEV_KEY_ID,
        public_key: DEV_PUBLIC_KEY,
    }],
    revoked: &[],
};

/// Frozen signature of the exported `kma_add` function.
///
/// [`::kma::symbol_version`] hashes this exact UTF-8 string with FNV-1a
/// 32-bit. Changing the ABI or the parameter/return types must change the
/// string, which changes the version and forces modules to be rebuilt.
pub const KMA_ADD_SIGNATURE: &str = "fn:kma_add(u64,u64)->u64";

/// Version of the `kma_add` export (FNV-1a 32-bit of [`KMA_ADD_SIGNATURE`]).
pub const KMA_ADD_VERSION: u32 = ::kma::symbol_version(KMA_ADD_SIGNATURE);

/// Frozen signature of the exported `kma_kernel_magic` data object.
pub const KMA_KERNEL_MAGIC_SIGNATURE: &str = "data:kma_kernel_magic:u64";

/// Version of the `kma_kernel_magic` export.
pub const KMA_KERNEL_MAGIC_VERSION: u32 = ::kma::symbol_version(KMA_KERNEL_MAGIC_SIGNATURE);

/// Value of the `kma_kernel_magic` export.
///
/// Modules can read this `u64` through the exported address to confirm that
/// they are running against a KMA-M2 kernel.
pub const KMA_KERNEL_MAGIC_VALUE: u64 = 0x4b4d_4132_0001_0000;

/// Backing object of the `kma_kernel_magic` export.
pub static KMA_KERNEL_MAGIC: u64 = KMA_KERNEL_MAGIC_VALUE;

/// Adds two `u64` values with wrapping semantics.
///
/// Exported to modules with the C ABI under the `kma_add` name.
pub extern "C" fn kma_add(left: u64, right: u64) -> u64 {
    left.wrapping_add(right)
}

/// Builds the default kernel export table at runtime.
///
/// Rust cannot materialise pointer addresses in a `const` initializer, so the
/// table is built on demand. [`DEFAULT_EXPORTS`] exposes it through
/// [`DefaultExports::entries`].
pub fn default_exports() -> [KmaExport; 2] {
    [
        KmaExport {
            name: "kma_add",
            version: KMA_ADD_VERSION,
            kind: ::kma::ExportKind::Function,
            addr: kma_add as extern "C" fn(u64, u64) -> u64 as usize as u64,
        },
        KmaExport {
            name: "kma_kernel_magic",
            version: KMA_KERNEL_MAGIC_VERSION,
            kind: ::kma::ExportKind::Data,
            addr: &KMA_KERNEL_MAGIC as *const u64 as u64,
        },
    ]
}

/// Static marker for the default kernel export table.
///
/// [`DefaultExports::entries`] returns the two [`KmaExport`] entries with
/// their runtime addresses. Callers that need a `&[KmaExport]` keep the
/// returned array alive, for example:
///
/// ```ignore
/// let exports = DEFAULT_EXPORTS.entries();
/// run_with_keyring_and_exports(data, frames, root, keyring, &exports)?;
/// ```
pub static DEFAULT_EXPORTS: DefaultExports = DefaultExports;

/// Marker type for [`DEFAULT_EXPORTS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultExports;

impl DefaultExports {
    /// Returns the default exports with their runtime addresses.
    pub fn entries(self) -> [KmaExport; 2] {
        default_exports()
    }

    /// Iterates over the default exports.
    pub fn iter(self) -> core::array::IntoIter<KmaExport, 2> {
        self.entries().into_iter()
    }

    /// Number of default exports.
    pub const fn len(self) -> usize {
        2
    }

    /// The default table is never empty.
    pub const fn is_empty(self) -> bool {
        false
    }

    /// Looks up one default export by name.
    pub fn get(self, name: &str) -> Option<KmaExport> {
        self.entries()
            .into_iter()
            .find(|export| export.name == name)
    }
}

impl IntoIterator for DefaultExports {
    type Item = KmaExport;
    type IntoIter = core::array::IntoIter<KmaExport, 2>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl KmaKeyring<'_> {
    /// Verify the module signature and revocation policy before any mapping.
    pub fn verify(&self, data: &[u8], module: &Module<'_>) -> Result<(), KmaLoadError> {
        let signature = module.signature().ok_or(KmaLoadError::SignatureMissing)?;
        let key = self
            .keys
            .iter()
            .find(|key| key.key_id == signature.key_id)
            .ok_or(KmaLoadError::UnknownKey)?;
        let build_id = module.meta().build_id;
        if self
            .revoked
            .iter()
            .any(|entry| entry.key_id == signature.key_id && entry.build_id == build_id)
        {
            return Err(KmaLoadError::RevokedKey);
        }
        let digest = ::kma::canonical_digest(data).map_err(KmaLoadError::Signature)?;
        if ::kma::crypto::ed25519::verify(&key.public_key, &digest, signature.signature) {
            Ok(())
        } else {
            Err(KmaLoadError::BadSignature)
        }
    }
}

/// Typed loader errors. The kernel logs [`fmt::Display`] and keeps booting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaLoadError {
    /// The ELF/metadata/symbol parser rejected the module.
    Parse(KmaError),
    /// The canonical digest could not be computed.
    Signature(KmaError),
    /// The module has no `.kma.signature` section.
    SignatureMissing,
    /// `key_id` is not in the trusted keyring.
    UnknownKey,
    /// `(key_id, build_id)` is in the revocation list.
    RevokedKey,
    /// The Ed25519 signature does not match the canonical digest.
    BadSignature,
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
            Self::Signature(error) => write!(f, "signature: {error}"),
            Self::SignatureMissing => f.write_str("signature missing"),
            Self::UnknownKey => f.write_str("unknown key"),
            Self::RevokedKey => f.write_str("revoked key"),
            Self::BadSignature => f.write_str("bad signature"),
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
/// The module is resolved against [`DEFAULT_EXPORTS`].
///
/// All errors leave the boot path alive: the caller logs the returned error.
pub fn run<F: FrameSource>(data: &[u8], frames: F, root: Frame) -> Result<KmaRun, KmaLoadError> {
    run_with_keyring(data, frames, root, &DEFAULT_KEYRING)
}

/// Consumes a module image after verifying it against `keyring`.
///
/// The module is resolved against [`DEFAULT_EXPORTS`].
pub fn run_with_keyring<F: FrameSource>(
    data: &[u8],
    frames: F,
    root: Frame,
    keyring: &KmaKeyring<'_>,
) -> Result<KmaRun, KmaLoadError> {
    let exports = DEFAULT_EXPORTS.entries();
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
    keyring: &KmaKeyring<'_>,
    exports: &[KmaExport],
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

/// Runtime state of a module tracked by [`KmaRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KmaModuleState {
    /// The module is loaded and may be acquired.
    Loaded,
    /// Unload was requested; new acquisitions are rejected until the last
    /// reference is released and the module can be removed.
    Quiescing,
}

/// Metadata registered for one module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaModuleSpec<'a> {
    /// Unique module name.
    pub name: &'a str,
    /// Module semver (`major[.minor[.patch]]`).
    pub version: &'a str,
    /// Declared `(dependency name, version requirement)` pairs.
    pub dependencies: &'a [(&'a str, &'a str)],
    /// Module flags (`KMA_FLAG_*`).
    pub flags: u32,
}

/// Opaque reference-count token issued by [`KmaRegistry::acquire`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmaHandle {
    name: String,
    generation: u32,
}

/// Errors produced by [`KmaRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaRegistryError {
    /// The module name is empty.
    BadName,
    /// A module with the same name is already registered.
    DuplicateModule,
    /// Two dependencies of one module share a name.
    DuplicateDependency,
    /// The requested module is not registered.
    MissingModule(String),
    /// A dependency is missing from the registry.
    MissingDependency(String),
    /// The module version is not valid semver.
    BadVersion(semver::SemverError),
    /// A dependency requirement is not valid semver.
    BadRequirement(semver::SemverError),
    /// The registered version does not satisfy the requirement.
    VersionMismatch {
        /// Module name.
        module: String,
        /// Requirement as written in the metadata.
        required: String,
        /// Version registered for the module.
        actual: String,
    },
    /// The dependency graph contains a cycle.
    Cycle(String),
    /// The module is marked `KMA_FLAG_NO_UNLOAD`.
    NoUnload,
    /// The module still has outstanding references.
    Busy(u32),
    /// Another registered module depends on this one.
    HasDependents,
    /// The module is already quiescing.
    Quiescing,
    /// Unload completion was requested before a successful unload request.
    NotQuiescing,
    /// The handle belongs to an unloaded or re-registered module.
    StaleHandle,
    /// The reference counter would overflow.
    TooManyRefs,
}

impl fmt::Display for KmaRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName => f.write_str("invalid module name"),
            Self::DuplicateModule => f.write_str("module already registered"),
            Self::DuplicateDependency => f.write_str("duplicate dependency name"),
            Self::MissingModule(name) => write!(f, "module {name} is not registered"),
            Self::MissingDependency(name) => write!(f, "dependency {name} is not registered"),
            Self::BadVersion(error) => write!(f, "invalid module version: {error}"),
            Self::BadRequirement(error) => write!(f, "invalid requirement: {error}"),
            Self::VersionMismatch {
                module,
                required,
                actual,
            } => write!(
                f,
                "module {module} version {actual} does not satisfy {required}"
            ),
            Self::Cycle(name) => write!(f, "dependency cycle through {name}"),
            Self::NoUnload => f.write_str("module is marked no-unload"),
            Self::Busy(references) => write!(f, "module has {references} references"),
            Self::HasDependents => f.write_str("module still has dependents"),
            Self::Quiescing => f.write_str("module is quiescing"),
            Self::NotQuiescing => f.write_str("module is not quiescing"),
            Self::StaleHandle => f.write_str("stale module handle"),
            Self::TooManyRefs => f.write_str("module reference counter overflow"),
        }
    }
}

impl core::error::Error for KmaRegistryError {}

struct KmaModuleRecord {
    name: String,
    version: semver::Version,
    dependencies: Vec<KmaDependency>,
    flags: u32,
    refcount: u32,
    generation: u32,
    state: KmaModuleState,
}

struct KmaDependency {
    name: String,
    requirement: String,
}

/// Metadata-only registry for loaded modules.
///
/// The registry validates dependency ranges and cycles, computes a
/// dependency-first load order and tracks references for safe unload. It does
/// not map or execute modules; the one-shot [`run`] path stays independent.
pub struct KmaRegistry {
    modules: Vec<KmaModuleRecord>,
    next_generation: u32,
}

impl Default for KmaRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl KmaRegistry {
    /// Creates an empty registry.
    pub const fn new() -> Self {
        Self {
            modules: Vec::new(),
            next_generation: 1,
        }
    }

    /// Number of registered modules.
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// Returns whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Registers a module after validating its version and requirements.
    pub fn register(&mut self, spec: KmaModuleSpec<'_>) -> Result<(), KmaRegistryError> {
        if spec.name.is_empty() {
            return Err(KmaRegistryError::BadName);
        }
        let version = semver::Version::parse(spec.version).map_err(KmaRegistryError::BadVersion)?;
        if self.index_of(spec.name).is_some() {
            return Err(KmaRegistryError::DuplicateModule);
        }

        let mut dependencies = Vec::with_capacity(spec.dependencies.len());
        for (name, requirement) in spec.dependencies {
            if name.is_empty() {
                return Err(KmaRegistryError::BadName);
            }
            if *name == spec.name {
                return Err(KmaRegistryError::Cycle(spec.name.to_string()));
            }
            if dependencies
                .iter()
                .any(|dependency: &KmaDependency| dependency.name == *name)
            {
                return Err(KmaRegistryError::DuplicateDependency);
            }
            semver::VersionReq::parse(requirement).map_err(KmaRegistryError::BadRequirement)?;
            dependencies.push(KmaDependency {
                name: (*name).to_string(),
                requirement: (*requirement).to_string(),
            });
        }

        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.modules.push(KmaModuleRecord {
            name: spec.name.to_string(),
            version,
            dependencies,
            flags: spec.flags,
            refcount: 0,
            generation,
            state: KmaModuleState::Loaded,
        });
        Ok(())
    }

    /// Returns the registered version of `name`.
    pub fn version(&self, name: &str) -> Option<semver::Version> {
        self.find(name).map(|module| module.version)
    }

    /// Returns the runtime state of `name`.
    pub fn state(&self, name: &str) -> Option<KmaModuleState> {
        self.find(name).map(|module| module.state)
    }

    /// Returns the outstanding reference count of `name`.
    pub fn refcount(&self, name: &str) -> Option<u32> {
        self.find(name).map(|module| module.refcount)
    }

    /// Names of registered modules that depend on `name`.
    pub fn dependents<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.modules
            .iter()
            .filter(move |module| {
                module.name != name
                    && module
                        .dependencies
                        .iter()
                        .any(|dependency| dependency.name == name)
            })
            .map(|module| module.name.as_str())
    }

    /// Computes the dependency-first load order for `name`.
    ///
    /// Every reachable dependency must be registered, satisfy its recorded
    /// requirement and form an acyclic graph.
    pub fn load_order(&self, name: &str) -> Result<Vec<String>, KmaRegistryError> {
        let index = self
            .index_of(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        let mut marks = alloc::vec![0u8; self.modules.len()];
        let mut order = Vec::new();
        self.visit(index, &mut marks, &mut order)?;
        Ok(order)
    }

    /// Resolves a dependency requirement and returns its load order.
    ///
    /// `name` must be registered with a version that satisfies
    /// `version_requirement`; the returned order contains its dependencies
    /// first and `name` last.
    pub fn load_dependency(
        &self,
        name: &str,
        version_requirement: &str,
    ) -> Result<Vec<String>, KmaRegistryError> {
        let requirement = semver::VersionReq::parse(version_requirement)
            .map_err(KmaRegistryError::BadRequirement)?;
        let module = self
            .find(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        if !requirement.matches(&module.version) {
            return Err(KmaRegistryError::VersionMismatch {
                module: name.to_string(),
                required: version_requirement.to_string(),
                actual: module.version.to_string(),
            });
        }
        self.load_order(name)
    }

    /// Acquires one reference to `name`.
    pub fn acquire(&mut self, name: &str) -> Result<KmaHandle, KmaRegistryError> {
        let index = self
            .index_of(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        let module = &mut self.modules[index];
        if module.state != KmaModuleState::Loaded {
            return Err(KmaRegistryError::Quiescing);
        }
        module.refcount = module
            .refcount
            .checked_add(1)
            .ok_or(KmaRegistryError::TooManyRefs)?;
        Ok(KmaHandle {
            name: module.name.clone(),
            generation: module.generation,
        })
    }

    /// Releases one reference previously acquired with [`Self::acquire`].
    pub fn release(&mut self, handle: KmaHandle) -> Result<(), KmaRegistryError> {
        let index = self
            .index_of(&handle.name)
            .ok_or(KmaRegistryError::StaleHandle)?;
        let module = &mut self.modules[index];
        if module.generation != handle.generation || module.refcount == 0 {
            return Err(KmaRegistryError::StaleHandle);
        }
        module.refcount -= 1;
        Ok(())
    }

    /// Starts quiescence so the module can be unloaded later.
    ///
    /// Rejects `KMA_FLAG_NO_UNLOAD` modules and modules with dependents.
    /// New acquisitions are rejected from this point; outstanding references
    /// may still be released and [`Self::complete_unload`] reports
    /// [`KmaRegistryError::Busy`] until they reach zero.
    pub fn request_unload(&mut self, name: &str) -> Result<(), KmaRegistryError> {
        let index = self
            .index_of(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        let module = &self.modules[index];
        if module.flags & KMA_FLAG_NO_UNLOAD != 0 {
            return Err(KmaRegistryError::NoUnload);
        }
        if self.dependents(name).next().is_some() {
            return Err(KmaRegistryError::HasDependents);
        }
        self.modules[index].state = KmaModuleState::Quiescing;
        Ok(())
    }

    /// Removes a quiescing module after its last reference is gone.
    pub fn complete_unload(&mut self, name: &str) -> Result<(), KmaRegistryError> {
        let index = self
            .index_of(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        let module = &self.modules[index];
        if module.state != KmaModuleState::Quiescing {
            return Err(KmaRegistryError::NotQuiescing);
        }
        if self.dependents(name).next().is_some() {
            return Err(KmaRegistryError::HasDependents);
        }
        if module.refcount != 0 {
            return Err(KmaRegistryError::Busy(module.refcount));
        }
        self.modules.remove(index);
        Ok(())
    }

    /// Requests and completes unload in one step.
    pub fn unload(&mut self, name: &str) -> Result<(), KmaRegistryError> {
        self.request_unload(name)?;
        self.complete_unload(name)
    }

    fn visit(
        &self,
        index: usize,
        marks: &mut [u8],
        order: &mut Vec<String>,
    ) -> Result<(), KmaRegistryError> {
        match marks.get(index) {
            Some(0) => {}
            Some(1) => return Err(KmaRegistryError::Cycle(self.modules[index].name.clone())),
            Some(_) => return Ok(()),
            None => return Err(KmaRegistryError::MissingModule(index.to_string())),
        }
        marks[index] = 1;
        for dependency in &self.modules[index].dependencies {
            let dependency_index = self
                .index_of(&dependency.name)
                .ok_or_else(|| KmaRegistryError::MissingDependency(dependency.name.clone()))?;
            let requirement = semver::VersionReq::parse(&dependency.requirement)
                .map_err(KmaRegistryError::BadRequirement)?;
            let version = self.modules[dependency_index].version;
            if !requirement.matches(&version) {
                return Err(KmaRegistryError::VersionMismatch {
                    module: dependency.name.clone(),
                    required: dependency.requirement.clone(),
                    actual: version.to_string(),
                });
            }
            self.visit(dependency_index, marks, order)?;
        }
        marks[index] = 2;
        order.push(self.modules[index].name.clone());
        Ok(())
    }

    fn find(&self, name: &str) -> Option<&KmaModuleRecord> {
        self.modules.iter().find(|module| module.name == name)
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.modules.iter().position(|module| module.name == name)
    }
}

#[cfg(test)]
#[path = "kma_tests.rs"]
mod tests;
