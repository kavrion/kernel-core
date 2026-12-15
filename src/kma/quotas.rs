//! Resource quotas shared by the registry and the lifecycle manager.

use core::fmt;

use crate::kma::{KMA_MAX_IMAGE_PAGES, KMA_NAME_MAX};

/// Default maximum number of loaded modules.
pub const KMA_MAX_MODULES: usize = 16;

/// Default maximum number of image pages across all loaded modules.
pub const KMA_MAX_TOTAL_IMAGE_PAGES: usize = 64;

/// Default maximum number of declared module dependencies.
pub const KMA_MAX_DEPENDENCIES: usize = 16;

/// Loader and registry resource limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KmaQuotas {
    /// Maximum number of simultaneously loaded modules.
    pub max_modules: usize,
    /// Maximum image pages accepted for one module.
    pub max_image_pages_per_module: usize,
    /// Maximum image pages summed across all loaded modules.
    pub max_total_image_pages: usize,
    /// Maximum module name length in bytes.
    pub max_name_len: usize,
    /// Maximum number of declared module dependencies.
    pub max_dependencies: usize,
}

impl KmaQuotas {
    /// Default quotas used by [`crate::kma::KmaManager`] and [`crate::kma::KmaRegistry`].
    pub const DEFAULT: Self = Self {
        max_modules: KMA_MAX_MODULES,
        max_image_pages_per_module: KMA_MAX_IMAGE_PAGES,
        max_total_image_pages: KMA_MAX_TOTAL_IMAGE_PAGES,
        max_name_len: KMA_NAME_MAX,
        max_dependencies: KMA_MAX_DEPENDENCIES,
    };
}

impl Default for KmaQuotas {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Typed quota rejection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KmaQuotaError {
    /// Registering another module would exceed the module count limit.
    TooManyModules {
        /// Configured limit.
        limit: usize,
        /// Module count after the rejected registration.
        actual: usize,
    },
    /// One module image exceeds the per-module page limit.
    ImagePagesPerModule {
        /// Configured limit.
        limit: usize,
        /// Pages requested by the rejected module.
        actual: usize,
    },
    /// The total image page budget would be exceeded.
    TotalImagePages {
        /// Configured limit.
        limit: usize,
        /// Pages already owned by loaded modules.
        used: usize,
        /// Pages requested by the rejected module.
        requested: usize,
    },
    /// The module name exceeds the configured byte limit.
    NameTooLong {
        /// Configured limit.
        limit: usize,
        /// Name length in bytes.
        actual: usize,
    },
    /// The module declares more dependencies than allowed.
    TooManyDependencies {
        /// Configured limit.
        limit: usize,
        /// Declared dependency count.
        actual: usize,
    },
}

impl fmt::Display for KmaQuotaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyModules { limit, actual } => {
                write!(f, "too many modules: {actual} (limit {limit})")
            }
            Self::ImagePagesPerModule { limit, actual } => {
                write!(f, "module image has {actual} pages (limit {limit})")
            }
            Self::TotalImagePages {
                limit,
                used,
                requested,
            } => write!(
                f,
                "total module image pages {used}+{requested} exceed limit {limit}"
            ),
            Self::NameTooLong { limit, actual } => {
                write!(f, "module name is {actual} bytes (limit {limit})")
            }
            Self::TooManyDependencies { limit, actual } => {
                write!(f, "too many dependencies: {actual} (limit {limit})")
            }
        }
    }
}

impl core::error::Error for KmaQuotaError {}
