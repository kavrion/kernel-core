// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Host tests for the KMA-M0 loader.

use alloc::vec;

use ::kma::{KMA_DATA_SECTION, KMA_RODATA_SECTION, KMA_TEXT_SECTION, RelocKind};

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
    apply_relocations(&mut image, &module, &plan).expect("demo relocations");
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
fn undefined_symbols_are_rejected_as_imports() {
    let module = parsed();
    let symtab = module.elf().section(".symtab").expect("symtab");
    let symbol = module.symbol("demo_exit").expect("demo_exit");
    let mut bytes = DEMO.to_vec();
    let entry = symtab.offset as usize + symbol.index * 24;
    // st_shndx, st_value and st_size of a valid undefined symbol are zero.
    bytes[entry + 6..entry + 8].fill(0);
    bytes[entry + 8..entry + 16].fill(0);
    bytes[entry + 16..entry + 24].fill(0);

    let mutated = Module::parse(&bytes, &loader_limits()).expect("undefined symbol parses");
    assert!(has_imports(&mutated));
    assert!(!has_imports(&module));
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
