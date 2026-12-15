// SPDX-License-Identifier: GPL-3.0-or-later OR LicenseRef-Kavrion-Commercial
// Copyright (C) 2026 Kavrion - X - Xscriptor

//! Deterministic, dependency-free fuzz-style host tests for the parser,
//! validator and loader metadata/section pipeline.

use alloc::vec;
use alloc::vec::Vec;

use ::kma::{
    Elf, KMA_META_SECTION, KMA_SIGNATURE_SECTION, KMA_TEXT_SECTION, KmaError, Limits, Module,
};

use crate::kma::*;
use crate::kma_image::*;

use super::support::*;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() as usize) % bound
        }
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

fn mutate(base: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut data = base.to_vec();
    let operations = 1 + rng.below(5);
    for _ in 0..operations {
        match rng.below(5) {
            0 => {
                if !data.is_empty() {
                    let index = rng.below(data.len());
                    data[index] ^= 1u8 << rng.below(8);
                }
            }
            1 => {
                if !data.is_empty() {
                    let index = rng.below(data.len());
                    data[index] = rng.byte();
                }
            }
            2 => {
                if data.len() > 1 {
                    let length = rng.below(data.len());
                    data.truncate(length);
                }
            }
            3 => {
                let index = rng.below(data.len().saturating_add(1));
                data.insert(index, rng.byte());
            }
            _ => {
                let extra = 1 + rng.below(16);
                for _ in 0..extra {
                    data.push(rng.byte());
                }
            }
        }
    }
    data
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn deterministic_mutations_never_panic_in_parser_or_loader_pipeline() {
    let mut rng = Rng::new(0x9e37_79b9_7f4a_7c15);
    let limits = loader_limits();
    let manager_limits = manager_limits();
    let exports = base_exports();
    for base in [DEMO, DEMO_IMPORTS, DEMO_DEPS] {
        for _ in 0..256 {
            let data = mutate(base, &mut rng);
            let _ = Elf::parse(&data, &limits);
            let _ = ::kma::canonical_digest(&data);
            if let Ok(module) = Module::parse(&data, &limits) {
                let _ = DEFAULT_KEYRING.verify(&data, &module);
                let _ = module.check_abi(1, 0);
                let _ = module.check_vermagic(KMA_M0_VERMAGIC);
                let _ = module.check_imports_against(&exports);
                if let Ok(plan) = plan_image_with(&module, KMA_IMAGE_BASE, 32) {
                    let mut image = vec![0u8; plan.pages * crate::mem::PAGE_SIZE];
                    let _ = copy_sections(&module, &plan, &mut image);
                    let _ = apply_relocations(&mut image, &module, &plan, &exports);
                    let _ = check_module(&module, &plan, &image);
                }
            }
            if let Ok(module) = Module::parse(&data, &manager_limits) {
                let _ = module.meta().dependencies.len();
                let _ = module.meta().parameters.len();
            }
        }
    }
}

#[test]
fn malformed_elf_headers_and_huge_counts_return_typed_errors() {
    let limits = Limits::default();
    let cases: [(usize, &[u8], &[u8]); 7] = [
        (0, b"\x7fELX", b"magic"),
        (4, &[1], b"class"),
        (5, &[2], b"data"),
        (6, &[2], b"ident"),
        (16, &[2, 0], b"type"),
        (18, &[0, 0], b"machine"),
        (52, &[1, 0], b"ehsize"),
    ];
    for (offset, patch, label) in cases {
        let mut bytes = DEMO.to_vec();
        bytes[offset..offset + patch.len()].copy_from_slice(patch);
        assert!(
            Module::parse(&bytes, &limits).is_err(),
            "malformed {label:?} was accepted"
        );
    }

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, 56, 1);
    assert!(matches!(
        Elf::parse(&bytes, &limits),
        Err(KmaError::ProgramHeadersUnsupported)
    ));

    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, 40, 0);
    assert!(matches!(
        Elf::parse(&bytes, &limits),
        Err(KmaError::BadSectionTable)
    ));

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, 60, u16::MAX);
    assert!(matches!(
        Elf::parse(&bytes, &limits),
        Err(KmaError::TooManySections { .. })
    ));

    let mut bytes = DEMO.to_vec();
    let shoff = u64::from_le_bytes(bytes[40..48].try_into().unwrap()) as usize;
    write_u16(&mut bytes, 60, 0);
    write_u64(&mut bytes, shoff + 32, u64::MAX);
    assert!(matches!(
        Elf::parse(&bytes, &limits),
        Err(KmaError::TooManySections { .. }) | Err(KmaError::ArithmeticOverflow)
    ));

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, 62, 0xffff);
    write_u32(&mut bytes, shoff + 40, 0);
    assert!(matches!(
        Elf::parse(&bytes, &limits),
        Err(KmaError::BadSectionTable) | Err(KmaError::BadSectionHeader)
    ));
}

#[test]
fn malformed_sections_relocations_and_meta_return_typed_errors() {
    let limits = Limits::default();
    let module = Module::parse(DEMO, &limits).expect("demo parses");
    let elf = module.elf();
    let shoff = elf.header().shoff as usize;
    let section_header = |index: usize| shoff + index * 64;

    // Overlapping sections.
    let text = elf.section(KMA_TEXT_SECTION).expect("text");
    let mut bytes = DEMO.to_vec();
    let text_header = section_header(text.index);
    write_u64(&mut bytes, text_header + 32, 0x1000);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::SectionOverlap)
            | Err(KmaError::SectionOutOfBounds)
            | Err(KmaError::SectionTooLarge { .. })
    ));

    // W+X flags.
    let mut bytes = DEMO.to_vec();
    let flags = u64::from_le_bytes(bytes[text_header + 8..text_header + 16].try_into().unwrap());
    write_u64(&mut bytes, text_header + 8, flags | 0x1);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::UnsafeSectionFlags) | Err(KmaError::BadSectionFlags(_))
    ));

    // Huge section size.
    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, text_header + 32, u64::MAX);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::SectionTooLarge { .. })
            | Err(KmaError::SectionOutOfBounds)
            | Err(KmaError::ArithmeticOverflow)
    ));

    // Bad relocation kind, symbol and offset.
    let rela = elf.section(".rela.data").expect("rela.data");
    let rela_header = section_header(rela.index);
    let rela_offset = rela.offset as usize;
    let mut bytes = DEMO.to_vec();
    let info = u64::from_le_bytes(bytes[rela_offset + 8..rela_offset + 16].try_into().unwrap());
    write_u64(
        &mut bytes,
        rela_offset + 8,
        (info & !0xffff_ffff) | u64::from(8u32),
    );
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadRelocationType(8))
    ));

    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, rela_offset + 8, u64::from(1u32));
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadRelocationSymbol(0))
    ));

    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, rela_offset, u64::MAX);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::RelocationOutOfBounds) | Err(KmaError::ArithmeticOverflow)
    ));

    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, rela_header + 56, 0);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadSectionHeader) | Err(KmaError::BadRelocationTable)
    ));

    // Signature size and truncations.
    let signature = elf.section(KMA_SIGNATURE_SECTION).expect("signature");
    let mut bytes = DEMO.to_vec();
    write_u64(&mut bytes, section_header(signature.index) + 32, 79);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadSignatureSize { actual: 79 })
    ));

    for length in [
        0usize,
        1,
        4,
        15,
        63,
        64,
        100,
        DEMO.len() / 2,
        DEMO.len() - 1,
    ] {
        assert!(Module::parse(&DEMO[..length], &limits).is_err());
    }

    // Metadata magic, version, header_len and dependency count.
    let meta = elf.section(KMA_META_SECTION).expect("meta");
    let meta_offset = meta.offset as usize;
    let mut bytes = DEMO.to_vec();
    bytes[meta_offset] = b'X';
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadMetaMagic)
    ));

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, meta_offset + 8, 2);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::UnsupportedMetaVersion(2))
    ));

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, meta_offset + 10, 99);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::BadMetaHeader)
    ));

    let mut bytes = DEMO.to_vec();
    write_u16(&mut bytes, meta_offset + 58, u16::MAX);
    assert!(matches!(
        Module::parse(&bytes, &limits),
        Err(KmaError::TooManyDependencies { .. }) | Err(KmaError::BadMetaHeader)
    ));
}

#[test]
fn malformed_images_and_relocations_never_panic() {
    let module = parsed();
    let plan = plan_image(&module).expect("demo plan");
    let mut rng = Rng::new(0x1234_5678_9abc_def0);
    for _ in 0..128 {
        let length = rng.below(plan.pages * crate::mem::PAGE_SIZE + 1);
        let mut image = vec![0u8; length];
        for byte in &mut image {
            *byte = rng.byte();
        }
        let _ = check_module(&module, &plan, &image);
    }

    let mut image = vec![0u8; plan.pages * crate::mem::PAGE_SIZE];
    copy_sections(&module, &plan, &mut image).expect("sections");
    for _ in 0..256 {
        let place = rng.below(image.len() + 16);
        let kind = match rng.below(6) {
            0 => ::kma::RelocKind::Abs64,
            1 => ::kma::RelocKind::Pc32,
            2 => ::kma::RelocKind::Plt32,
            3 => ::kma::RelocKind::Abs32,
            4 => ::kma::RelocKind::Abs32S,
            _ => ::kma::RelocKind::Abs64,
        };
        let value = i128::from(rng.next()) * if rng.below(2) == 0 { 1 } else { -1 };
        let base = if rng.below(2) == 0 {
            KMA_IMAGE_BASE
        } else {
            KMA_IMAGE_BASE + KMA_SLOT_STRIDE
        };
        let _ = write_relocation_at(&mut image, place, kind, value, base);
    }
    let mut tiny = [0u8; 4];
    assert!(write_relocation_at(&mut tiny, 2, ::kma::RelocKind::Abs64, 0, KMA_IMAGE_BASE).is_err());
}
