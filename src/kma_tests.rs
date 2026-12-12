// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for the KMA loader, exports, registry and one-shot runner.

use alloc::vec;
use alloc::vec::Vec;

use ::kma::{
    ExportKind, Import, KMA_DATA_SECTION, KMA_RODATA_SECTION, KMA_TEXT_SECTION, KmaExport,
    RelocKind,
};

use super::*;
use crate::kma_image::*;

const DEMO: &[u8] = include_bytes!("../../kernel-libs/kma/fixtures/demo.kmod");

fn parsed() -> Module<'static> {
    Module::parse(DEMO, &loader_limits()).expect("demo fixture must parse")
}

fn built() -> (Module<'static>, ImagePlan, Vec<u8>) {
    let module = parsed();
    let plan = plan_image(&module).expect("demo plan");
    let mut image = vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&module, &plan, &mut image).expect("demo sections");
    let exports = DEFAULT_EXPORTS.entries();
    apply_relocations(&mut image, &module, &plan, &exports).expect("demo relocations");
    (module, plan, image)
}

#[test]
fn module_abi_layout_is_stable() {
    assert_eq!(size_of::<KmaModuleV1>(), 40);
    assert_eq!(offset_of!(KmaModuleV1, init), 0);
    assert_eq!(offset_of!(KmaModuleV1, exit), 8);
    assert_eq!(offset_of!(KmaModuleV1, name), 16);
    assert_eq!(offset_of!(KmaModuleV1, name_len), 24);
    assert_eq!(offset_of!(KmaModuleV1, abi_major), 32);
    assert_eq!(offset_of!(KmaModuleV1, abi_minor), 34);
    assert_eq!(offset_of!(KmaModuleV1, flags), 36);
    assert_eq!(size_of::<KmaContext>(), 8);
    assert_eq!(KMA_IMAGE_BASE % (1 << 21), 0);
    assert_eq!(PML4_SLOT, 288);
}

#[test]
fn demo_plan_is_one_page_per_mandatory_section() {
    let module = parsed();
    let plan = plan_image(&module).expect("demo plan");
    assert_eq!(plan.pages, 5);
    assert_eq!(plan.sections.len(), 5);
    assert_eq!(plan.sections[0].kind, SectionKind::Text);
    assert_eq!(plan.sections[1].kind, SectionKind::ReadOnly);
    assert_eq!(plan.sections[2].kind, SectionKind::Data);
    assert_eq!(plan.sections[3].kind, SectionKind::Data);
    assert_eq!(plan.sections[4].kind, SectionKind::ReadOnly);
    assert_eq!(plan.sections[0].offset, 0);
    assert_eq!(plan.sections[1].offset, PAGE_SIZE);
    assert_eq!(plan.sections[4].offset, 4 * PAGE_SIZE);
}

#[test]
fn demo_image_relocates_the_module_descriptor() {
    let (module, plan, image) = built();
    let record = check_module(&module, &plan, &image).expect("valid module record");
    assert_eq!(record.name(), "kma-demo");

    let text = module.elf().section(KMA_TEXT_SECTION).expect("text");
    let text_plan = plan.section(text.index).expect("text plan");
    let text_base = KMA_IMAGE_BASE + text_plan.offset as u64;
    let init = module.symbol("demo_init").expect("demo_init");
    let exit = module.symbol("demo_exit").expect("demo_exit");
    assert_eq!(record.info.init, text_base + init.value);
    assert_eq!(record.info.exit, text_base + exit.value);

    let rodata = module.elf().section(KMA_RODATA_SECTION).expect("rodata");
    let rodata_plan = plan.section(rodata.index).expect("rodata plan");
    assert_eq!(record.info.name, KMA_IMAGE_BASE + rodata_plan.offset as u64);
    assert_eq!(record.info.name_len, 8);
    assert_eq!((record.info.abi_major, record.info.abi_minor), (1, 0));
    assert_eq!(record.info.flags, 0);
}

#[test]
fn check_module_rejects_tampered_descriptors() {
    let (module, plan, image) = built();
    let data = module.elf().section(KMA_DATA_SECTION).expect("data");
    let data_plan = plan.section(data.index).expect("data plan");
    let base = data_plan.offset;

    let mut null_init = image.clone();
    null_init[base..base + 8].fill(0);
    assert!(check_module(&module, &plan, &null_init).is_err());

    let mut bad_name = image.clone();
    bad_name[base + 16..base + 24].fill(0);
    assert!(check_module(&module, &plan, &bad_name).is_err());

    let mut bad_abi = image.clone();
    bad_abi[base + 32..base + 34].copy_from_slice(&2u16.to_le_bytes());
    assert!(check_module(&module, &plan, &bad_abi).is_err());
}

#[test]
fn write_relocation_covers_every_m0_kind() {
    let mut image = [0u8; 32];

    write_relocation(&mut image, 0, RelocKind::Abs64, 0x1122_3344_5566_7788).unwrap();
    assert_eq!(
        u64::from_le_bytes(image[0..8].try_into().unwrap()),
        0x1122_3344_5566_7788
    );

    write_relocation(&mut image, 8, RelocKind::Abs32, 0xdead_beef).unwrap();
    assert_eq!(
        u32::from_le_bytes(image[8..12].try_into().unwrap()),
        0xdead_beef
    );

    write_relocation(&mut image, 12, RelocKind::Abs32S, -2).unwrap();
    assert_eq!(i32::from_le_bytes(image[12..16].try_into().unwrap()), -2);

    let place = 16usize;
    let value = i128::from(KMA_IMAGE_BASE) + 0x20;
    write_relocation(&mut image, place, RelocKind::Pc32, value).unwrap();
    assert_eq!(
        i32::from_le_bytes(image[16..20].try_into().unwrap()),
        0x20 - place as i32
    );

    write_relocation(&mut image, 20, RelocKind::Plt32, value).unwrap();
    assert_eq!(
        i32::from_le_bytes(image[20..24].try_into().unwrap()),
        0x20 - 20
    );
}

#[test]
fn write_relocation_rejects_out_of_range_values() {
    let mut image = [0u8; 8];
    assert_eq!(
        write_relocation(&mut image, 0, RelocKind::Abs32, i128::from(u32::MAX) + 1),
        Err(KmaLoadError::Relocation(KmaError::RelocationRange))
    );
    assert_eq!(
        write_relocation(&mut image, 0, RelocKind::Abs32S, i128::from(i32::MAX) + 1),
        Err(KmaLoadError::Relocation(KmaError::RelocationRange))
    );
    assert_eq!(
        write_relocation(&mut image, 0, RelocKind::Pc32, 0),
        Err(KmaLoadError::Relocation(KmaError::RelocationRange))
    );
}

#[test]
fn undefined_symbols_require_a_kernel_export() {
    let module = parsed();
    let symtab = module.elf().section(".symtab").expect("symtab");
    let symbol = module.symbol("kma_module").expect("kma_module");
    let mut bytes = DEMO.to_vec();
    let entry = symtab.offset as usize + symbol.index * 24;
    // st_shndx, st_value and st_size of a valid undefined symbol are zero.
    bytes[entry + 6..entry + 8].fill(0);
    bytes[entry + 8..entry + 16].fill(0);
    bytes[entry + 16..entry + 24].fill(0);

    // Point the first `.rela.data` entry at the now undefined symbol.
    let rela = module.elf().section(".rela.data").expect("rela.data");
    let info = rela.offset as usize + 8;
    bytes[info..info + 8].copy_from_slice(&((symbol.index as u64) << 32 | 1).to_le_bytes());

    let mutated = Module::parse(&bytes, &loader_limits()).expect("undefined symbol parses");
    assert_eq!(
        mutated.check_imports_against(&default_exports()),
        Err(KmaError::MissingSymbol(symbol.index))
    );

    let plan = plan_image(&mutated).expect("plan");
    let mut image = vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&mutated, &plan, &mut image).expect("sections");
    let exports = default_exports();
    assert_eq!(
        apply_relocations(&mut image, &mutated, &plan, &exports),
        Err(KmaLoadError::Imports(KmaError::MissingSymbol(symbol.index)))
    );
}

#[test]
fn demo_has_no_imports_or_dependencies() {
    let module = parsed();
    assert!(module.meta().dependencies.is_empty());
    assert!(module.meta().parameters.is_empty());
    assert!(!module.meta().requires_smp());
    assert!(!module.meta().is_no_unload());
    assert!(
        module
            .symbols()
            .iter()
            .skip(1)
            .all(|symbol| !symbol.is_undefined())
    );
}

#[test]
fn window_base_is_kernel_and_page_aligned() {
    assert_eq!(KMA_IMAGE_BASE % PAGE_BYTES, 0);
    assert!(VirtAddr::new(KMA_IMAGE_BASE).is_kernel());
}

#[test]
fn demo_signature_verifies_with_the_default_keyring() {
    let module = parsed();
    DEFAULT_KEYRING
        .verify(DEMO, &module)
        .expect("committed demo signature must verify");
}

#[test]
fn tampered_demo_is_rejected() {
    let mut bytes = DEMO.to_vec();
    let elf = ::kma::Elf::parse(&bytes, &loader_limits()).expect("demo ELF");
    let (start, _) = elf
        .section(KMA_TEXT_SECTION)
        .and_then(|section| section.file_range())
        .expect("demo text range");
    bytes[start as usize] ^= 0xff;
    let module = Module::parse(&bytes, &loader_limits()).expect("tampered demo parses");
    assert_eq!(
        DEFAULT_KEYRING.verify(&bytes, &module),
        Err(KmaLoadError::BadSignature)
    );
}

#[test]
fn revoked_demo_is_rejected() {
    let module = parsed();
    let revoked = [KmaRevocation {
        key_id: DEV_KEY_ID,
        build_id: module.meta().build_id,
    }];
    let keyring = KmaKeyring {
        keys: DEFAULT_KEYRING.keys,
        revoked: &revoked,
    };
    assert_eq!(keyring.verify(DEMO, &module), Err(KmaLoadError::RevokedKey));
}

#[test]
fn unknown_key_is_rejected() {
    let module = parsed();
    let keyring = KmaKeyring {
        keys: &[],
        revoked: &[],
    };
    assert_eq!(keyring.verify(DEMO, &module), Err(KmaLoadError::UnknownKey));
}

#[test]
fn default_exports_publish_frozen_signatures_and_addresses() {
    let exports = DEFAULT_EXPORTS.entries();
    assert_eq!(exports.len(), 2);
    assert_eq!(DEFAULT_EXPORTS.len(), 2);
    assert!(!DEFAULT_EXPORTS.is_empty());

    let add = exports
        .iter()
        .find(|export| export.name == "kma_add")
        .expect("kma_add export");
    assert_eq!(add.version, KMA_ADD_VERSION);
    assert_eq!(add.version, ::kma::symbol_version(KMA_ADD_SIGNATURE));
    assert_eq!(add.kind, ExportKind::Function);
    assert_eq!(
        add.addr,
        kma_add as extern "C" fn(u64, u64) -> u64 as usize as u64
    );
    assert_eq!(kma_add(20, 22), 42);
    // SAFETY: `add.addr` points at the `kma_add` function in this process.
    let function: extern "C" fn(u64, u64) -> u64 = unsafe { core::mem::transmute(add.addr) };
    assert_eq!(function(2, 3), 5);

    let magic = exports
        .iter()
        .find(|export| export.name == "kma_kernel_magic")
        .expect("kma_kernel_magic export");
    assert_eq!(magic.version, KMA_KERNEL_MAGIC_VERSION);
    assert_eq!(
        magic.version,
        ::kma::symbol_version(KMA_KERNEL_MAGIC_SIGNATURE)
    );
    assert_eq!(magic.kind, ExportKind::Data);
    // SAFETY: the export address points at the `KMA_KERNEL_MAGIC` static.
    let value = unsafe { *(magic.addr as *const u64) };
    assert_eq!(value, KMA_KERNEL_MAGIC_VALUE);
    assert_eq!(KMA_KERNEL_MAGIC, KMA_KERNEL_MAGIC_VALUE);

    assert_eq!(DEFAULT_EXPORTS.get("kma_add"), Some(*add));
    assert_eq!(DEFAULT_EXPORTS.get("missing"), None);
}

#[test]
fn default_exports_reject_version_and_kind_mismatches() {
    let exports = default_exports();
    let good = Import {
        name: "kma_add",
        version: KMA_ADD_VERSION,
        kind: ExportKind::Function,
        addr: 0,
    };
    assert!(good.matches_export(&exports[0]));

    let stale = Import {
        version: KMA_ADD_VERSION.wrapping_add(1),
        ..good
    };
    assert!(!stale.matches_export(&exports[0]));

    let wrong_kind = Import {
        name: "kma_kernel_magic",
        version: KMA_KERNEL_MAGIC_VERSION,
        kind: ExportKind::Function,
        addr: 0,
    };
    assert!(!wrong_kind.matches_export(&exports[1]));
}

#[test]
fn registry_validates_versions_and_load_order() {
    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.2.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");
    let app_dependencies = [("kma-base", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-app",
            version: "0.1.0",
            dependencies: &app_dependencies,
            flags: 0,
        })
        .expect("register app");

    assert_eq!(registry.len(), 2);
    assert!(!registry.is_empty());
    assert_eq!(
        registry.version("kma-base"),
        Some(::kma::Version::new(1, 2, 0))
    );
    assert_eq!(
        registry.load_dependency("kma-base", ">=1.0.0"),
        Ok(vec![String::from("kma-base")])
    );
    assert_eq!(
        registry.load_order("kma-app"),
        Ok(vec![String::from("kma-base"), String::from("kma-app")])
    );
    assert_eq!(
        registry.load_dependency("kma-base", "^2.0.0"),
        Err(KmaRegistryError::VersionMismatch {
            module: String::from("kma-base"),
            required: String::from("^2.0.0"),
            actual: String::from("1.2.0"),
        })
    );
    assert_eq!(
        registry.load_dependency("kma-absent", ">=1.0.0"),
        Err(KmaRegistryError::MissingModule(String::from("kma-absent")))
    );
    assert_eq!(
        registry.load_dependency("kma-base", "1.x"),
        Err(KmaRegistryError::BadRequirement(
            ::kma::SemverError::BadVersion
        ))
    );
}

#[test]
fn registry_detects_cycles_and_missing_dependencies() {
    let mut registry = KmaRegistry::new();
    let a_dependencies = [("kma-b", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-a",
            version: "1.0.0",
            dependencies: &a_dependencies,
            flags: 0,
        })
        .expect("register a");
    let b_dependencies = [("kma-a", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-b",
            version: "1.0.0",
            dependencies: &b_dependencies,
            flags: 0,
        })
        .expect("register b");
    assert!(matches!(
        registry.load_order("kma-a"),
        Err(KmaRegistryError::Cycle(_))
    ));

    let mut registry = KmaRegistry::new();
    let missing_dependency = [("kma-missing", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-orphan",
            version: "1.0.0",
            dependencies: &missing_dependency,
            flags: 0,
        })
        .expect("register orphan");
    assert_eq!(
        registry.load_order("kma-orphan"),
        Err(KmaRegistryError::MissingDependency(String::from(
            "kma-missing"
        )))
    );

    let mut registry = KmaRegistry::new();
    let self_dependency = [("kma-self", ">=1.0.0")];
    assert_eq!(
        registry.register(KmaModuleSpec {
            name: "kma-self",
            version: "1.0.0",
            dependencies: &self_dependency,
            flags: 0,
        }),
        Err(KmaRegistryError::Cycle(String::from("kma-self")))
    );
}

#[test]
fn registry_reference_counts_block_unload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.0.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");

    let first = registry.acquire("kma-base").expect("first acquire");
    let second = registry.acquire("kma-base").expect("second acquire");
    assert_eq!(registry.refcount("kma-base"), Some(2));
    assert_eq!(registry.unload("kma-base"), Err(KmaRegistryError::Busy(2)));
    assert_eq!(registry.state("kma-base"), Some(KmaModuleState::Quiescing));
    assert_eq!(
        registry.acquire("kma-base"),
        Err(KmaRegistryError::Quiescing)
    );

    registry.release(first.clone()).expect("release first");
    assert_eq!(registry.refcount("kma-base"), Some(1));
    registry.release(second).expect("release second");
    assert_eq!(registry.refcount("kma-base"), Some(0));
    assert_eq!(registry.release(first), Err(KmaRegistryError::StaleHandle));

    registry.complete_unload("kma-base").expect("unload base");
    assert_eq!(registry.state("kma-base"), None);
    assert_eq!(registry.refcount("kma-base"), None);
}

#[test]
fn registry_quiescence_rejects_new_references() {
    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.0.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");

    let handle = registry.acquire("kma-base").expect("acquire");
    registry.request_unload("kma-base").expect("request unload");
    assert_eq!(registry.state("kma-base"), Some(KmaModuleState::Quiescing));
    assert_eq!(
        registry.acquire("kma-base"),
        Err(KmaRegistryError::Quiescing)
    );
    assert_eq!(
        registry.complete_unload("kma-base"),
        Err(KmaRegistryError::Busy(1))
    );
    registry.release(handle).expect("release");
    registry
        .complete_unload("kma-base")
        .expect("complete unload");
    assert!(registry.is_empty());
}

#[test]
fn registry_rejects_unload_with_dependents_or_no_unload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.0.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");
    let app_dependencies = [("kma-base", ">=1.0.0")];
    registry
        .register(KmaModuleSpec {
            name: "kma-app",
            version: "1.0.0",
            dependencies: &app_dependencies,
            flags: 0,
        })
        .expect("register app");

    assert_eq!(
        registry.request_unload("kma-base"),
        Err(KmaRegistryError::HasDependents)
    );
    assert_eq!(
        registry.dependents("kma-base").collect::<Vec<_>>(),
        vec!["kma-app"]
    );
    registry.unload("kma-app").expect("unload app");
    registry.unload("kma-base").expect("unload base");

    registry
        .register(KmaModuleSpec {
            name: "kma-pinned",
            version: "1.0.0",
            dependencies: &[],
            flags: KMA_FLAG_NO_UNLOAD,
        })
        .expect("register pinned");
    assert_eq!(
        registry.unload("kma-pinned"),
        Err(KmaRegistryError::NoUnload)
    );
    assert_eq!(registry.state("kma-pinned"), Some(KmaModuleState::Loaded));
}

#[test]
fn registry_rejects_stale_handles_after_reload() {
    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.0.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");
    let handle = registry.acquire("kma-base").expect("acquire");
    registry.release(handle.clone()).expect("release");
    registry.unload("kma-base").expect("unload");

    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "2.0.0",
            dependencies: &[],
            flags: 0,
        })
        .expect("re-register base");
    assert_eq!(registry.release(handle), Err(KmaRegistryError::StaleHandle));
    assert_eq!(
        registry.version("kma-base"),
        Some(::kma::Version::new(2, 0, 0))
    );
}

const DEMO_IMPORTS: &[u8] = include_bytes!("../../kernel-libs/kma/fixtures/demo-imports.kmod");

fn parsed_imports() -> Module<'static> {
    Module::parse(DEMO_IMPORTS, &loader_limits()).expect("imports fixture must parse")
}

#[test]
fn demo_imports_fixture_matches_default_exports() {
    let module = parsed_imports();
    DEFAULT_KEYRING
        .verify(DEMO_IMPORTS, &module)
        .expect("committed imports signature must verify");
    assert_eq!(module.meta().name, "kma-demo-imports");

    let exports: [KmaExport; 2] = DEFAULT_EXPORTS.entries();
    let imports = module.bind_imports(&exports).expect("default exports bind");
    assert_eq!(imports.len(), 2);
    module
        .check_imports_versioned(&imports, &exports)
        .expect("versions match");

    let plan = plan_image(&module).expect("imports plan");
    let mut image = vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&module, &plan, &mut image).expect("import sections");
    let relocations =
        apply_relocations(&mut image, &module, &plan, &exports).expect("import relocations");
    assert_eq!(relocations, module.relocations().len());

    let data = module.elf().section(KMA_DATA_SECTION).expect("data");
    let data_plan = plan.section(data.index).expect("data plan");
    let mut patched = 0usize;
    for relocation in module.relocations() {
        let symbol = module
            .symbols()
            .get(relocation.symbol)
            .expect("relocation symbol");
        if !symbol.is_undefined() {
            continue;
        }
        let export = exports
            .iter()
            .find(|export| export.name == symbol.name)
            .expect("export for import");
        let place = data_plan.offset + relocation.offset as usize;
        let value = u64::from_le_bytes(image[place..place + 8].try_into().unwrap());
        assert_eq!(value, export.addr);
        patched += 1;
    }
    assert_eq!(patched, 2);
    assert_eq!(
        module
            .resolve_against(&exports, &plan.placements())
            .ok()
            .map(|(report, _)| report),
        Some(::kma::ResolveReport {
            relocations: module.relocations().len(),
            imports_used: 2,
        })
    );
}

#[test]
fn demo_imports_reject_missing_and_stale_exports() {
    let module = parsed_imports();
    let exports: [KmaExport; 2] = DEFAULT_EXPORTS.entries();

    let magic_only = [exports[1]];
    assert!(matches!(
        module.check_imports_against(&magic_only),
        Err(KmaError::MissingSymbol(_))
    ));

    let imports = module.bind_imports(&exports).expect("default exports bind");
    let mut stale = imports.clone();
    for import in &mut stale {
        if import.name == "kma_add" {
            import.version = import.version.wrapping_add(1);
        }
    }
    let add_index = imports
        .iter()
        .position(|import| import.name == "kma_add")
        .expect("kma_add bound");
    assert_eq!(
        module.check_imports_versioned(&stale, &exports),
        Err(KmaError::ImportVersionMismatch(add_index))
    );
}

const DEMO_DEPS: &[u8] = include_bytes!("../../kernel-libs/kma/fixtures/demo-deps.kmod");

#[test]
fn demo_deps_metadata_drives_the_registry() {
    let module = Module::parse(DEMO_DEPS, &::kma::Limits::default()).expect("deps fixture parses");
    DEFAULT_KEYRING
        .verify(DEMO_DEPS, &module)
        .expect("committed deps signature must verify");
    assert_eq!(module.meta().name, "kma-demo-deps");

    let dependencies: Vec<(&str, &str)> = module
        .meta()
        .dependencies
        .iter()
        .map(|dependency| (dependency.name, dependency.version_requirement))
        .collect();
    assert_eq!(dependencies, vec![("kma-base", ">=1.0.0")]);

    let mut registry = KmaRegistry::new();
    registry
        .register(KmaModuleSpec {
            name: "kma-base",
            version: "1.4.2",
            dependencies: &[],
            flags: 0,
        })
        .expect("register base");
    registry
        .register(KmaModuleSpec {
            name: module.meta().name,
            version: module.meta().version,
            dependencies: &dependencies,
            flags: module.meta().flags,
        })
        .expect("register deps fixture");
    assert_eq!(
        registry.load_dependency("kma-base", dependencies[0].1),
        Ok(vec![String::from("kma-base")])
    );
    assert_eq!(
        registry.load_order(module.meta().name),
        Ok(vec![
            String::from("kma-base"),
            String::from("kma-demo-deps")
        ])
    );

    assert!(matches!(
        Module::parse(DEMO_DEPS, &loader_limits()),
        Err(KmaError::TooManyDependencies { .. })
    ));
}
