//! Metadata registry: versions, dependency graph, refcounts and generations.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use ::kma::{KMA_FLAG_NO_UNLOAD, semver};

use super::quotas::{KmaQuotaError, KmaQuotas};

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
    generation: u64,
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
    /// A configured quota rejected the registration.
    Quota(KmaQuotaError),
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
            Self::Quota(error) => write!(f, "quota: {error}"),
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
    image_pages: usize,
    generation: u64,
    state: KmaModuleState,
}

struct KmaDependency {
    name: String,
    requirement: String,
}

/// Metadata registry for loaded modules.
///
/// The registry validates dependency ranges and cycles, computes a
/// dependency-first load order, enforces module/page/name quotas and tracks
/// references, generations and quiescence for safe unload. The lifecycle
/// manager pairs this metadata with mapped module windows.
pub struct KmaRegistry {
    modules: Vec<KmaModuleRecord>,
    next_generation: u64,
    quotas: KmaQuotas,
}

impl Default for KmaRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl KmaRegistry {
    /// Creates an empty registry with default quotas.
    pub const fn new() -> Self {
        Self {
            modules: Vec::new(),
            next_generation: 1,
            quotas: KmaQuotas::DEFAULT,
        }
    }

    /// Creates an empty registry with explicit quotas.
    pub const fn with_quotas(quotas: KmaQuotas) -> Self {
        Self {
            modules: Vec::new(),
            next_generation: 1,
            quotas,
        }
    }

    /// Quotas enforced by this registry.
    pub const fn quotas(&self) -> KmaQuotas {
        self.quotas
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
    ///
    /// This metadata-only entry uses zero image pages; loaders should call
    /// [`Self::register_with_pages`] so page quotas are enforced.
    pub fn register(&mut self, spec: KmaModuleSpec<'_>) -> Result<(), KmaRegistryError> {
        self.register_with_pages(spec, 0)
    }

    /// Registers a module with its planned image page count.
    pub fn register_with_pages(
        &mut self,
        spec: KmaModuleSpec<'_>,
        image_pages: usize,
    ) -> Result<(), KmaRegistryError> {
        if spec.name.is_empty() {
            return Err(KmaRegistryError::BadName);
        }
        if spec.name.len() > self.quotas.max_name_len {
            return Err(KmaRegistryError::Quota(KmaQuotaError::NameTooLong {
                limit: self.quotas.max_name_len,
                actual: spec.name.len(),
            }));
        }
        let version = semver::Version::parse(spec.version).map_err(KmaRegistryError::BadVersion)?;
        if self.index_of(spec.name).is_some() {
            return Err(KmaRegistryError::DuplicateModule);
        }
        if self.modules.len() >= self.quotas.max_modules {
            return Err(KmaRegistryError::Quota(KmaQuotaError::TooManyModules {
                limit: self.quotas.max_modules,
                actual: self.modules.len().saturating_add(1),
            }));
        }
        if image_pages > self.quotas.max_image_pages_per_module {
            return Err(KmaRegistryError::Quota(
                KmaQuotaError::ImagePagesPerModule {
                    limit: self.quotas.max_image_pages_per_module,
                    actual: image_pages,
                },
            ));
        }
        if spec.dependencies.len() > self.quotas.max_dependencies {
            return Err(KmaRegistryError::Quota(
                KmaQuotaError::TooManyDependencies {
                    limit: self.quotas.max_dependencies,
                    actual: spec.dependencies.len(),
                },
            ));
        }
        let used_pages = self.total_image_pages();
        let requested_pages = image_pages;
        let total_pages =
            used_pages
                .checked_add(requested_pages)
                .ok_or(KmaRegistryError::Quota(KmaQuotaError::TotalImagePages {
                    limit: self.quotas.max_total_image_pages,
                    used: used_pages,
                    requested: requested_pages,
                }))?;
        if total_pages > self.quotas.max_total_image_pages {
            return Err(KmaRegistryError::Quota(KmaQuotaError::TotalImagePages {
                limit: self.quotas.max_total_image_pages,
                used: used_pages,
                requested: requested_pages,
            }));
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
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        self.modules.push(KmaModuleRecord {
            name: spec.name.to_string(),
            version,
            dependencies,
            flags: spec.flags,
            refcount: 0,
            image_pages,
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

    /// Returns the registered image page count of `name`.
    pub fn image_pages(&self, name: &str) -> Option<usize> {
        self.find(name).map(|module| module.image_pages)
    }

    /// Sum of image pages across all registered modules.
    pub fn total_image_pages(&self) -> usize {
        self.modules.iter().fold(0usize, |total, module| {
            total.saturating_add(module.image_pages)
        })
    }

    /// Returns the current generation of `name`, used to reject stale handles.
    pub fn generation(&self, name: &str) -> Option<u64> {
        self.find(name).map(|module| module.generation)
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
    /// [`KmaRegistryError::Busy`] until they reach zero. Calling this again
    /// while already quiescing is idempotent.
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

    /// Removes a registration whose `init` failed before the module became
    /// active. No `exit` callback is implied and the generation is not reused.
    pub fn rollback_load(&mut self, name: &str) -> Result<(), KmaRegistryError> {
        let index = self
            .index_of(name)
            .ok_or_else(|| KmaRegistryError::MissingModule(name.to_string()))?;
        let module = &self.modules[index];
        if module.refcount != 0 {
            return Err(KmaRegistryError::Busy(module.refcount));
        }
        if self.dependents(name).next().is_some() {
            return Err(KmaRegistryError::HasDependents);
        }
        self.modules.remove(index);
        Ok(())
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
