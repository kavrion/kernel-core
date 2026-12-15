//! Kernel exports, Ed25519 keyring and revocation policy for KMA modules.

use ::kma::{KmaExport, Module};

use super::KmaLoadError;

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
/// they are running against a KMA-M2/M3 kernel.
pub const KMA_KERNEL_MAGIC_VALUE: u64 = 0x4b4d_4132_0001_0000;

/// Backing object of the `kma_kernel_magic` export.
pub static KMA_KERNEL_MAGIC: u64 = KMA_KERNEL_MAGIC_VALUE;

/// Adds two `u64` values with wrapping semantics.
///
/// Exported to modules with the x86-64 SysV ABI under the `kma_add` name.
/// KMA modules are built for the SysV ABI even when the kernel itself is
/// compiled for `x86_64-unknown-uefi`, where `extern "C"` is Win64.
pub extern "C" fn kma_add(left: u64, right: u64) -> u64 {
    left.wrapping_add(right)
}

/// SysV-ABI entry used by KMA modules on UEFI targets.
///
/// On `x86_64-unknown-uefi` `extern "C"` means Win64, so modules compiled
/// with the SysV ABI would pass arguments in the wrong registers and the
/// callee would not preserve the Win64 register set. This thin wrapper keeps
/// the host-visible [`kma_add`] entry intact while exposing the module ABI.
#[cfg(target_os = "uefi")]
pub extern "sysv64" fn kma_add_sysv(left: u64, right: u64) -> u64 {
    kma_add(left, right)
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
            #[cfg(target_os = "uefi")]
            addr: kma_add_sysv as extern "sysv64" fn(u64, u64) -> u64 as usize as u64,
            #[cfg(not(target_os = "uefi"))]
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
