//! Persistent KMA lifecycle manager: mapping slots, unload, quotas and stats.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use ::kma::{KMA_ABI_MAJOR, KMA_ABI_MINOR, Module};

use crate::error::KernelError;
use crate::kma_image::{
    apply_relocations, check_module, copy_sections, manager_limits, plan_image_with,
};
use crate::mem::{Frame, PAGE_SIZE};
use crate::paging::{FrameSource, IdentityPageMemory, PageTableBuilder, PageTableMemory};
use crate::user_space::flush_tlb_range;

use super::loader::{
    BorrowedFrames, BorrowedMemory, call_module_exit, call_module_init, copy_image_to_window,
    instruction_sync, map_slot, pdpt_slot_free, protect_slot, release_slot, slot_base,
    teardown_builder, window_slot_present,
};
use super::{
    KMA_M0_MAGIC, KMA_M0_VERMAGIC, KMA_MAX_WINDOW_SLOTS, KmaContext, KmaEvent, KmaEventLog,
    KmaHandle, KmaKeyring, KmaLoadError, KmaLoadReport, KmaManagerError, KmaModuleSpec,
    KmaModuleState, KmaQuotaError, KmaQuotas, KmaRegistry, KmaRegistryError, KmaStats,
    KmaUnloadReport, PAGE_BYTES,
};

struct KmaSlotRecord {
    base: u64,
    pages: usize,
    frames: Vec<Frame>,
    name: String,
    generation: u64,
    exit: u64,
}

/// Lifecycle manager for mapped KMA modules.
///
/// The manager owns the metadata registry, quotas, instrumentation and the
/// per-module window slots. Each module gets an independent 1 GiB PDPT slot
/// inside PML4 entry 288. Unload refuses modules marked `NO_UNLOAD`, modules
/// with dependents and modules with outstanding references; `exit` runs only
/// after quiescence, then mappings are removed, TLB ranges flushed and all
/// page-table/data frames returned to the caller's frame source.
///
/// The manager does not own the kernel PML4 or the frame allocator: callers
/// pass the active `root` and the same memory/frame backend to load and
/// unload. Real SMP quiescence (per-CPU epochs) is deferred to the SMP
/// scheduler phase; the current contract is uniprocessor execution.
pub struct KmaManager {
    registry: KmaRegistry,
    quotas: KmaQuotas,
    stats: KmaStats,
    events: KmaEventLog,
    slots: Vec<Option<KmaSlotRecord>>,
    root: Option<Frame>,
}

impl Default for KmaManager {
    fn default() -> Self {
        Self::new()
    }
}

impl KmaManager {
    /// Creates an empty manager with default quotas.
    pub fn new() -> Self {
        Self::with_quotas(KmaQuotas::DEFAULT)
    }

    /// Creates an empty manager with explicit quotas.
    pub fn with_quotas(quotas: KmaQuotas) -> Self {
        Self {
            registry: KmaRegistry::with_quotas(quotas),
            quotas,
            stats: KmaStats::default(),
            events: KmaEventLog::new(),
            slots: Vec::new(),
            root: None,
        }
    }

    /// Quotas enforced by this manager.
    pub const fn quotas(&self) -> KmaQuotas {
        self.quotas
    }

    /// Metadata registry view.
    pub fn registry(&self) -> &KmaRegistry {
        &self.registry
    }

    /// Telemetry counters.
    pub const fn stats(&self) -> KmaStats {
        self.stats
    }

    /// Bounded event log.
    pub fn events(&self) -> &KmaEventLog {
        &self.events
    }

    /// Returns whether `name` currently has a mapped window.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.slot_index(name).is_some()
    }

    /// Runtime registry state of `name`.
    pub fn state(&self, name: &str) -> Option<KmaModuleState> {
        self.registry.state(name)
    }

    /// Outstanding reference count of `name`.
    pub fn refcount(&self, name: &str) -> Option<u32> {
        self.registry.refcount(name)
    }

    /// Acquires one reference to a loaded module.
    pub fn acquire(&mut self, name: &str) -> Result<KmaHandle, KmaRegistryError> {
        self.registry.acquire(name)
    }

    /// Releases a reference previously returned by [`Self::acquire`].
    pub fn release(&mut self, handle: KmaHandle) -> Result<(), KmaRegistryError> {
        self.registry.release(handle)
    }

    /// Dependency-first load order for `name`.
    pub fn load_order(&self, name: &str) -> Result<Vec<String>, KmaRegistryError> {
        self.registry.load_order(name)
    }

    /// Writes a stats line followed by retained event lines.
    pub fn write_log(&self, writer: &mut impl fmt::Write) -> fmt::Result {
        writeln!(writer, "kma: stats {}", self.stats)?;
        self.events.write_log(writer)
    }

    /// Loads a module through the real kernel window and executes its code.
    ///
    /// The caller must have `root` active, must not load on another CPU
    /// concurrently and accepts that the module is trusted ring-0 code.
    pub fn load<F: FrameSource>(
        &mut self,
        data: &[u8],
        frames: &mut F,
        root: Frame,
        keyring: &KmaKeyring<'_>,
        exports: &[::kma::KmaExport],
    ) -> Result<KmaLoadReport, KmaManagerError> {
        let mut memory = IdentityPageMemory;
        self.load_with(
            data,
            &mut memory,
            frames,
            root,
            keyring,
            exports,
            |base, image| {
                // SAFETY: `load_with` mapped the complete window read/write in
                // the active root before invoking this closure.
                unsafe { copy_image_to_window(base, image) };
            },
            |addr, context| {
                // SAFETY: the descriptor was validated inside RX `.text` and
                // the module has passed signature and ABI checks.
                unsafe { call_module_init(addr, context) }
            },
        )
    }

    /// Loads a module with caller-provided copy/init hooks.
    ///
    /// The hooks allow host tests and future non-standard backends to drive
    /// the same mapping, permission, quota and rollback paths without
    /// executing module code. `copy_image` runs after temporary RW mapping;
    /// `init` runs after final W^X permissions are installed.
    #[allow(clippy::too_many_arguments)]
    pub fn load_with<M, F, CopyImage, Init>(
        &mut self,
        data: &[u8],
        memory: &mut M,
        frames: &mut F,
        root: Frame,
        keyring: &KmaKeyring<'_>,
        exports: &[::kma::KmaExport],
        copy_image: CopyImage,
        init: Init,
    ) -> Result<KmaLoadReport, KmaManagerError>
    where
        M: PageTableMemory,
        F: FrameSource,
        CopyImage: FnOnce(u64, &[u8]),
        Init: FnOnce(u64, &KmaContext) -> i32,
    {
        if let Some(expected) = self.root
            && expected != root
        {
            return Err(KmaManagerError::InvalidRoot);
        }

        let module = match Module::parse(data, &manager_limits()) {
            Ok(module) => module,
            Err(error) => return Err(self.fail_load(KmaLoadError::Parse(error))),
        };
        if let Err(error) = keyring.verify(data, &module) {
            self.stats.rejected_signatures = self.stats.rejected_signatures.saturating_add(1);
            self.stats.failed_loads = self.stats.failed_loads.saturating_add(1);
            self.events.push(KmaEvent::SignatureRejected);
            return Err(KmaManagerError::Load(error));
        }
        if let Err(error) = module.check_abi(KMA_ABI_MAJOR, KMA_ABI_MINOR) {
            return Err(self.fail_load(KmaLoadError::Abi(error)));
        }
        if let Err(error) = module.check_vermagic(KMA_M0_VERMAGIC) {
            return Err(self.fail_load(KmaLoadError::Vermagic(error)));
        }

        let meta = module.meta();
        if !meta.parameters.is_empty() {
            return Err(self.fail_load(KmaLoadError::Unsupported("parameters")));
        }
        if meta.requires_smp() {
            return Err(self.fail_load(KmaLoadError::Unsupported("smp")));
        }
        if meta.dependencies.len() > self.quotas.max_dependencies {
            return Err(self.reject_quota(KmaQuotaError::TooManyDependencies {
                limit: self.quotas.max_dependencies,
                actual: meta.dependencies.len(),
            }));
        }
        for dependency in &meta.dependencies {
            if let Err(error) = self
                .registry
                .load_dependency(dependency.name, dependency.version_requirement)
            {
                return Err(self.reject_registry_load(error));
            }
        }
        if let Err(error) = module.check_imports_against(exports) {
            return Err(self.fail_load(KmaLoadError::Imports(error)));
        }

        let Some(slot_index) = self.find_free_slot() else {
            return Err(self.reject_quota(KmaQuotaError::TooManyModules {
                limit: KMA_MAX_WINDOW_SLOTS,
                actual: KMA_MAX_WINDOW_SLOTS.saturating_add(1),
            }));
        };
        let Some(base) = slot_base(slot_index) else {
            return Err(self.reject_quota(KmaQuotaError::TooManyModules {
                limit: KMA_MAX_WINDOW_SLOTS,
                actual: KMA_MAX_WINDOW_SLOTS.saturating_add(1),
            }));
        };
        let plan = match plan_image_with(&module, base, self.quotas.max_image_pages_per_module) {
            Ok(plan) => plan,
            Err(KmaLoadError::Quota(error)) => return Err(self.reject_quota(error)),
            Err(error) => return Err(self.fail_load(error)),
        };
        let mut image = alloc::vec![0u8; plan.pages * PAGE_SIZE];
        if let Err(error) = copy_sections(&module, &plan, &mut image) {
            return Err(self.fail_load(error));
        }
        let relocations = match apply_relocations(&mut image, &module, &plan, exports) {
            Ok(count) => count,
            Err(KmaLoadError::Quota(error)) => return Err(self.reject_quota(error)),
            Err(error) => return Err(self.fail_load(error)),
        };
        let record = match check_module(&module, &plan, &image) {
            Ok(record) => record,
            Err(KmaLoadError::Quota(error)) => return Err(self.reject_quota(error)),
            Err(error) => return Err(self.fail_load(error)),
        };
        if meta.name.len() > self.quotas.max_name_len {
            return Err(self.reject_quota(KmaQuotaError::NameTooLong {
                limit: self.quotas.max_name_len,
                actual: meta.name.len(),
            }));
        }
        let name = meta.name.to_string();
        let dependencies: Vec<(&str, &str)> = meta
            .dependencies
            .iter()
            .map(|dependency| (dependency.name, dependency.version_requirement))
            .collect();
        let spec = KmaModuleSpec {
            name: name.as_str(),
            version: meta.version,
            dependencies: &dependencies,
            flags: meta.flags,
        };
        if let Err(error) = self.registry.register_with_pages(spec, plan.pages) {
            return Err(self.reject_registry_load(error));
        }
        if let Err(error) = self.registry.load_order(name.as_str()) {
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.reject_registry_load(error));
        }
        let Some(generation) = self.registry.generation(name.as_str()) else {
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.fail_load(KmaLoadError::BadModule("missing module registration")));
        };

        let root_check = if self.slots.iter().all(Option::is_none) {
            match window_slot_present(memory, root) {
                Ok(false) => Ok(()),
                Ok(true) => Err(KmaLoadError::Unsupported("KMA window already mapped")),
                Err(error) => Err(KmaLoadError::Paging(error)),
            }
        } else {
            match window_slot_present(memory, root) {
                Ok(true) => match pdpt_slot_free(memory, root, base) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(KmaLoadError::Unsupported("KMA window slot busy")),
                    Err(error) => Err(KmaLoadError::Paging(error)),
                },
                Ok(false) => Err(KmaLoadError::Paging(KernelError::Corrupted)),
                Err(error) => Err(KmaLoadError::Paging(error)),
            }
        };
        if let Err(error) = root_check {
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.fail_load(error));
        }

        let mut builder =
            match PageTableBuilder::with_root(BorrowedMemory(memory), BorrowedFrames(frames), root)
            {
                Ok(builder) => builder,
                Err(error) => {
                    let _ = self.registry.rollback_load(name.as_str());
                    return Err(self.fail_load(KmaLoadError::Paging(error)));
                }
            };
        let mut data_frames = Vec::with_capacity(plan.pages);
        if let Err(error) = map_slot(&mut builder, root, base, plan.pages, &mut data_frames) {
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.fail_load(error));
        }
        copy_image(base, &image);
        if let Err(error) = protect_slot(&mut builder, &plan, &data_frames, base) {
            let _ = teardown_builder(&mut builder, root, base, plan.pages, &mut data_frames);
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.fail_load(KmaLoadError::Paging(error)));
        }
        flush_tlb_range(base, base + (plan.pages as u64).saturating_mul(PAGE_BYTES));
        instruction_sync();

        let context = KmaContext {
            abi_major: KMA_ABI_MAJOR,
            abi_minor: KMA_ABI_MINOR,
            flags: 0,
        };
        let result = init(record.info.init, &context);
        if result != KMA_M0_MAGIC {
            let _ = teardown_builder(&mut builder, root, base, plan.pages, &mut data_frames);
            let _ = self.registry.rollback_load(name.as_str());
            return Err(self.fail_load(KmaLoadError::InitFailed(result)));
        }

        let slot_record = KmaSlotRecord {
            base,
            pages: plan.pages,
            frames: data_frames,
            name: name.clone(),
            generation,
            exit: record.info.exit,
        };
        if slot_index == self.slots.len() {
            self.slots.push(Some(slot_record));
        } else {
            self.slots[slot_index] = Some(slot_record);
        }
        self.root = Some(root);
        self.stats.loads = self.stats.loads.saturating_add(1);
        let active_modules = self.slots.iter().filter(|slot| slot.is_some()).count();
        let active_pages = self
            .slots
            .iter()
            .filter_map(|slot| slot.as_ref())
            .map(|slot| slot.pages)
            .fold(0usize, |total, pages| total.saturating_add(pages));
        self.stats.note_active(active_modules, active_pages);
        self.events.push(KmaEvent::Loaded {
            name: name.clone(),
            pages: plan.pages,
        });
        Ok(KmaLoadReport {
            name,
            version: meta.version.to_string(),
            pages: plan.pages,
            relocations,
            init_result: result,
            base,
        })
    }

    /// Unloads a module through the real kernel window and executes `exit`.
    ///
    /// The caller must have `root` active and be uniprocessor with respect to
    /// module code, like [`Self::load`].
    pub fn unload<F: FrameSource>(
        &mut self,
        name: &str,
        frames: &mut F,
        root: Frame,
    ) -> Result<KmaUnloadReport, KmaManagerError> {
        let mut memory = IdentityPageMemory;
        self.unload_with(name, &mut memory, frames, root, |exit| {
            // SAFETY: unload_with checked quiescence and root identity before
            // invoking this closure while the image is still mapped and RX.
            unsafe { call_module_exit(exit) };
        })
    }

    /// Unloads a module with a caller-provided `exit` hook.
    pub fn unload_with<M, F, Exit>(
        &mut self,
        name: &str,
        memory: &mut M,
        frames: &mut F,
        root: Frame,
        exit: Exit,
    ) -> Result<KmaUnloadReport, KmaManagerError>
    where
        M: PageTableMemory,
        F: FrameSource,
        Exit: FnOnce(u64),
    {
        let Some(slot_index) = self.slot_index(name) else {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Registry(KmaRegistryError::MissingModule(
                name.to_string(),
            )));
        };
        if self.root != Some(root) {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::InvalidRoot);
        }
        let slot_generation = self
            .slots
            .get(slot_index)
            .and_then(|slot| slot.as_ref())
            .map(|slot| slot.generation);
        if self.registry.generation(name) != slot_generation || slot_generation.is_none() {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Registry(KmaRegistryError::StaleHandle));
        }

        if let Err(error) = self.registry.request_unload(name) {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Registry(error));
        }
        let references = self.registry.refcount(name).unwrap_or(0);
        if references != 0 {
            self.stats.busy_unloads = self.stats.busy_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadBusy {
                name: name.to_string(),
                references,
            });
            return Err(KmaManagerError::Registry(KmaRegistryError::Busy(
                references,
            )));
        }

        let slot_record = self.slots.get_mut(slot_index).and_then(Option::take);
        let Some(record) = slot_record else {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Registry(KmaRegistryError::StaleHandle));
        };
        let KmaSlotRecord {
            base,
            pages,
            frames: mut data_frames,
            exit: exit_address,
            ..
        } = record;

        // The module is quiescent and still mapped: run `exit`, then remove
        // the page tables, flush the TLB and release every frame.
        exit(exit_address);
        let teardown_result = release_slot(memory, frames, root, base, pages, &mut data_frames);
        let registry_result = self.registry.complete_unload(name);
        if self.slots.iter().all(Option::is_none) {
            self.root = None;
        }
        let active_modules = self.slots.iter().filter(|slot| slot.is_some()).count();
        let active_pages = self
            .slots
            .iter()
            .filter_map(|slot| slot.as_ref())
            .map(|slot| slot.pages)
            .fold(0usize, |total, pages| total.saturating_add(pages));
        self.stats.note_active(active_modules, active_pages);

        if let Err(error) = registry_result {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Registry(error));
        }
        if let Err(error) = teardown_result {
            self.stats.failed_unloads = self.stats.failed_unloads.saturating_add(1);
            self.events.push(KmaEvent::UnloadFailed {
                name: name.to_string(),
            });
            return Err(KmaManagerError::Unload(KmaLoadError::Paging(error)));
        }

        self.stats.unloads = self.stats.unloads.saturating_add(1);
        self.events.push(KmaEvent::Unloaded {
            name: name.to_string(),
            pages,
        });
        Ok(KmaUnloadReport {
            name: name.to_string(),
            pages,
            base,
        })
    }

    fn slot_index(&self, name: &str) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|slot| slot.name == name))
    }

    fn find_free_slot(&self) -> Option<usize> {
        if let Some(index) = self.slots.iter().position(Option::is_none) {
            return Some(index);
        }
        if self.slots.len() < KMA_MAX_WINDOW_SLOTS {
            return Some(self.slots.len());
        }
        None
    }

    fn fail_load(&mut self, error: KmaLoadError) -> KmaManagerError {
        self.stats.failed_loads = self.stats.failed_loads.saturating_add(1);
        self.events.push(KmaEvent::LoadFailed);
        KmaManagerError::Load(error)
    }

    fn reject_quota(&mut self, error: KmaQuotaError) -> KmaManagerError {
        self.stats.quota_rejections = self.stats.quota_rejections.saturating_add(1);
        self.stats.failed_loads = self.stats.failed_loads.saturating_add(1);
        self.events.push(KmaEvent::QuotaRejected { error });
        KmaManagerError::Load(KmaLoadError::Quota(error))
    }

    fn reject_registry_load(&mut self, error: KmaRegistryError) -> KmaManagerError {
        if let KmaRegistryError::Quota(quota) = error {
            return self.reject_quota(quota);
        }
        self.stats.failed_loads = self.stats.failed_loads.saturating_add(1);
        self.events.push(KmaEvent::LoadFailed);
        KmaManagerError::Registry(error)
    }
}
