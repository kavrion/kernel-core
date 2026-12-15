//! Typed errors and reports for the KMA loader and lifecycle manager.

use core::fmt;

use alloc::string::String;

use ::kma::KmaError;

use crate::error::KernelError;

use super::KMA_NAME_MAX;
use super::quotas::KmaQuotaError;
use super::registry::KmaRegistryError;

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
    /// The module vermagic does not match [`super::KMA_M0_VERMAGIC`].
    Vermagic(KmaError),
    /// Import validation failed.
    Imports(KmaError),
    /// The module uses a feature that is not supported yet.
    Unsupported(&'static str),
    /// The module descriptor or a section is malformed.
    BadModule(&'static str),
    /// Applying a relocation failed.
    Relocation(KmaError),
    /// A configured quota or limit rejected the module.
    Quota(KmaQuotaError),
    /// No frame for the image or for a page table.
    NoMemory,
    /// Building or protecting the module window failed.
    Paging(KernelError),
    /// `init` returned a value other than [`super::KMA_M0_MAGIC`].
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
            Self::Quota(error) => write!(f, "quota: {error}"),
            Self::NoMemory => f.write_str("out of memory"),
            Self::Paging(error) => write!(f, "paging: {error:?}"),
            Self::InitFailed(code) => write!(f, "init failed: {code}"),
            Self::UnloadFailed => f.write_str("unload failed"),
        }
    }
}

impl core::error::Error for KmaLoadError {}

/// Errors produced by [`super::KmaManager`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaManagerError {
    /// Loading a module failed before it became active.
    Load(KmaLoadError),
    /// Registry validation, quota or lifecycle state rejected the operation.
    Registry(KmaRegistryError),
    /// Unloading an active module failed.
    Unload(KmaLoadError),
    /// The caller passed a different kernel root than the one that owns the
    /// module windows.
    InvalidRoot,
}

impl fmt::Display for KmaManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => write!(f, "load: {error}"),
            Self::Registry(error) => write!(f, "registry: {error}"),
            Self::Unload(error) => write!(f, "unload: {error}"),
            Self::InvalidRoot => f.write_str("root address space mismatch"),
        }
    }
}

impl core::error::Error for KmaManagerError {}

impl From<KmaLoadError> for KmaManagerError {
    fn from(error: KmaLoadError) -> Self {
        Self::Load(error)
    }
}

impl From<KmaRegistryError> for KmaManagerError {
    fn from(error: KmaRegistryError) -> Self {
        Self::Registry(error)
    }
}

/// Successful lifecycle load report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmaLoadReport {
    /// Registered module name.
    pub name: String,
    /// Registered module version.
    pub version: String,
    /// Mapped image pages.
    pub pages: usize,
    /// Applied relocations.
    pub relocations: usize,
    /// Value returned by `init` (always [`KMA_M0_MAGIC`]).
    pub init_result: i32,
    /// Window base address assigned to the module.
    pub base: u64,
}

/// Successful lifecycle unload report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KmaUnloadReport {
    /// Unloaded module name.
    pub name: String,
    /// Released image pages.
    pub pages: usize,
    /// Window base address released.
    pub base: u64,
}

/// Result of a successful one-shot run or a manager load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaRun {
    name: [u8; KMA_NAME_MAX],
    name_len: usize,
    /// Value returned by `init` (always [`super::KMA_M0_MAGIC`] on success).
    pub init_result: i32,
    /// Number of applied relocations.
    pub relocations: usize,
}

impl KmaRun {
    /// Builds a run report from validated name bytes.
    pub(crate) fn new(
        name: &[u8],
        init_result: i32,
        relocations: usize,
    ) -> Result<Self, KmaLoadError> {
        if name.is_empty() || name.len() > KMA_NAME_MAX {
            return Err(KmaLoadError::BadModule("invalid module name"));
        }
        let mut buffer = [0u8; KMA_NAME_MAX];
        buffer[..name.len()].copy_from_slice(name);
        Ok(Self {
            name: buffer,
            name_len: name.len(),
            init_result,
            relocations,
        })
    }

    /// Validated module name.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}
