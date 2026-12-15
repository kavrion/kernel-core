//! KMA module loader: validation, mapping, lifecycle, quotas and telemetry.
//!
//! This module is the kernel half of KMA. It consumes the parser and
//! validator from `repos/kernel-libs/kma`, maps module sections into private
//! kernel windows, applies relocations (including imports resolved against
//! [`DEFAULT_EXPORTS`]), enforces W^X, calls the module's `init`/`exit` entry
//! points and tears the image down without leaving stale mappings or frames.
//!
//! Current scope:
//!
//! - Ed25519 signatures, keyring and revocation are checked with
//!   [`KmaKeyring`] before any frame or mapping is reserved;
//! - the kernel publishes [`KmaExport`] entries (`kma_add` and
//!   `kma_kernel_magic`) versioned with FNV-1a over their frozen signatures;
//! - undefined relocations are bound to exports by name, version and kind;
//! - [`KmaRegistry`] validates dependency ranges, cycles and load order and
//!   tracks module refcounts, generations, image pages and unload quiescence;
//! - [`KmaManager`] owns the persistent lifecycle: quotas, per-module window
//!   slots, reference-checked unload, init-failure rollback and telemetry;
//! - the one-shot [`run`] path still rejects dependencies, parameters, SMP
//!   requirements and `KMA_FLAG_NO_UNLOAD`, because it is a boot fixture
//!   smoke; the manager supports `KMA_FLAG_NO_UNLOAD` and dependencies but
//!   still rejects parameters and SMP requirements;
//! - ABI 1.0 and the fixed [`KMA_M0_VERMAGIC`];
//! - the module must export exactly one global `kma_module` object with the
//!   C layout in [`KmaModuleV1`];
//! - `init` receives a pointer to a minimal [`KmaContext`] and must return
//!   [`KMA_M0_MAGIC`]; `exit` is only called during a safe unload.
//!
//! Images are not mapped in place: each module owns a private 1 GiB slot in
//! PML4 slot 288 starting at [`KMA_IMAGE_BASE`] with fresh frames and
//! per-page permissions. This avoids splitting the boot identity-map huge
//! pages and leaves no stale physical alias after unload. The fixed PML4 slot
//! must be free before the first module is loaded.
//!
//! Real SMP quiescence (per-CPU reference epochs and TLB shootdown) is
//! deferred to the SMP scheduler phase. The manager currently relies on the
//! kernel being uniprocessor while module code runs.

use core::mem::{offset_of, size_of};

pub use ::kma::{ExportKind, KmaExport};

mod error;
mod exports;
mod loader;
mod manager;
mod quotas;
mod registry;
mod stats;

pub use error::{KmaLoadError, KmaLoadReport, KmaManagerError, KmaRun, KmaUnloadReport};
pub use exports::{
    DEFAULT_EXPORTS, DEFAULT_KEYRING, DEV_KEY_ID, DEV_PUBLIC_KEY, DefaultExports,
    KMA_ADD_SIGNATURE, KMA_ADD_VERSION, KMA_KERNEL_MAGIC, KMA_KERNEL_MAGIC_SIGNATURE,
    KMA_KERNEL_MAGIC_VALUE, KMA_KERNEL_MAGIC_VERSION, KmaKey, KmaKeyring, KmaRevocation,
    default_exports, kma_add,
};
pub use loader::{run, run_with_keyring, run_with_keyring_and_exports};
pub use manager::KmaManager;
pub use quotas::{
    KMA_MAX_DEPENDENCIES, KMA_MAX_MODULES, KMA_MAX_TOTAL_IMAGE_PAGES, KmaQuotaError, KmaQuotas,
};
pub use registry::{KmaHandle, KmaModuleSpec, KmaModuleState, KmaRegistry, KmaRegistryError};
pub use stats::{KMA_EVENT_LOG_CAPACITY, KmaEvent, KmaEventLog, KmaStats};

/// Base of the private KMA module windows (PML4 slot 288, 2 MiB aligned).
///
/// The direct map uses slot 256 (`0xffff_8000_...`); the higher-half kernel
/// image uses slot 511. Slot 288 is empty in the current memory layout and is
/// reserved for KMA modules. Each additional module uses the next 1 GiB PDPT
/// slot inside the same PML4 entry.
pub const KMA_IMAGE_BASE: u64 = 0xffff_9000_0000_0000;

/// Virtual stride between module window slots (one PDPT entry, 1 GiB).
pub const KMA_SLOT_STRIDE: u64 = 1 << 30;

/// Maximum number of module window slots available in PML4 slot 288.
pub const KMA_MAX_WINDOW_SLOTS: usize = 512;

/// Magic returned by the M0 demo `init` (`0x004b4d41`, "KMA").
pub const KMA_M0_MAGIC: i32 = 0x004b_4d41;

/// Fixed development vermagic carried by `.kma.meta` and checked by the
/// loader. Production tooling computes it from the kernel version, ABI and
/// configuration; the current kernel only needs a stable value.
pub const KMA_M0_VERMAGIC: u32 = 0x4b4d_4130;

/// Global symbol that identifies the module descriptor.
pub const KMA_MODULE_SYMBOL: &str = "kma_module";

/// Maximum number of module image pages accepted per module by default.
pub const KMA_MAX_IMAGE_PAGES: usize = 32;

/// Maximum module name length accepted by the loader (also the `KmaRun`
/// buffer size).
pub const KMA_NAME_MAX: usize = 64;

pub(crate) const PAGE_BYTES: u64 = crate::mem::PAGE_SIZE as u64;
pub(crate) const PML4_SLOT: usize = ((KMA_IMAGE_BASE >> 39) & 0x1ff) as usize;

/// Minimal context passed to `init`.
///
/// The current ABI still exposes a minimal context (no service table); new
/// modules must not dereference fields that are not defined here.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaContext {
    /// Kernel ABI major (1).
    pub abi_major: u16,
    /// Kernel ABI minor (0).
    pub abi_minor: u16,
    /// Reserved, zero.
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
    /// Module flags (must be zero in the descriptor).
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
    assert!(PML4_SLOT == 288);
    assert!(KMA_MAX_WINDOW_SLOTS <= 512);
};

#[cfg(test)]
mod tests;
