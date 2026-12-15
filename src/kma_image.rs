//! KMA image planning, relocation and descriptor validation.
//!
//! This module is the pure, host-testable half of the loader: it plans page
//! placement, copies sections, applies local relocations and binds undefined
//! symbols to kernel exports. `crate::kma` owns the page tables, W^X and the
//! actual call.

use alloc::vec::Vec;
use core::mem::{offset_of, size_of};

use ::kma::{
    KMA_ABI_MAJOR, KMA_ABI_MINOR, KMA_BSS_SECTION, KMA_DATA_SECTION, KMA_META_SECTION,
    KMA_RODATA_SECTION, KMA_TEXT_SECTION, KmaError, KmaExport, Limits, Module, RelocKind,
    SectionPlacement, SymbolBinding, SymbolKind, SymbolSection, SymbolVisibility,
};

use crate::kma::{
    KMA_IMAGE_BASE, KMA_MAX_IMAGE_PAGES, KMA_MODULE_SYMBOL, KMA_NAME_MAX, KmaLoadError,
    KmaModuleV1, KmaQuotaError,
};
use crate::mem::{PAGE_SIZE, PageFlags};

/// Mandatory sections in load order and their final permissions.
const SECTIONS: [(&str, SectionKind); 5] = [
    (KMA_TEXT_SECTION, SectionKind::Text),
    (KMA_RODATA_SECTION, SectionKind::ReadOnly),
    (KMA_DATA_SECTION, SectionKind::Data),
    (KMA_BSS_SECTION, SectionKind::Data),
    (KMA_META_SECTION, SectionKind::ReadOnly),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SectionKind {
    Text,
    ReadOnly,
    Data,
}

impl SectionKind {
    pub(crate) const fn flags(self) -> PageFlags {
        match self {
            Self::Text => PageFlags::READ.union(PageFlags::EXEC),
            Self::ReadOnly => PageFlags::READ,
            Self::Data => PageFlags::READ.union(PageFlags::WRITE),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImageSection {
    pub(crate) index: usize,
    pub(crate) offset: usize,
    pub(crate) size: usize,
    pub(crate) pages: usize,
    pub(crate) first_page: usize,
    pub(crate) kind: SectionKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImagePlan {
    pub(crate) base: u64,
    pub(crate) sections: Vec<ImageSection>,
    pub(crate) pages: usize,
}

impl ImagePlan {
    pub(crate) fn section(&self, index: usize) -> Option<&ImageSection> {
        self.sections.iter().find(|section| section.index == index)
    }

    pub(crate) fn placement(&self, index: usize) -> Option<u64> {
        self.section(index)
            .map(|section| self.base + section.offset as u64)
    }

    pub(crate) fn placements(&self) -> Vec<SectionPlacement> {
        self.sections
            .iter()
            .map(|section| SectionPlacement {
                index: section.index,
                addr: self.base + section.offset as u64,
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModuleRecord {
    pub(crate) info: KmaModuleV1,
    pub(crate) name: [u8; KMA_NAME_MAX],
    pub(crate) name_len: usize,
}

impl ModuleRecord {
    #[cfg(test)]
    pub(crate) fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

pub(crate) fn loader_limits() -> Limits {
    Limits {
        max_file_size: 1 << 20,
        max_sections: 64,
        max_symbols: 1024,
        max_section_size: 1 << 20,
        max_relocations: 4096,
        max_meta_len: 8192,
        max_string_len: 512,
        max_dependencies: 0,
        max_params: 0,
        max_section_align: 4096,
    }
}

/// Parser limits for the lifecycle manager.
///
/// Dependencies and parameters are parsed so the manager can report typed
/// registry/quota errors and reject unsupported parameters explicitly.
pub(crate) fn manager_limits() -> Limits {
    Limits {
        max_dependencies: 64,
        max_params: 64,
        ..loader_limits()
    }
}

pub(crate) fn plan_image(module: &Module<'_>) -> Result<ImagePlan, KmaLoadError> {
    plan_image_with(module, KMA_IMAGE_BASE, KMA_MAX_IMAGE_PAGES)
}

pub(crate) fn plan_image_with(
    module: &Module<'_>,
    base: u64,
    max_pages: usize,
) -> Result<ImagePlan, KmaLoadError> {
    let mut sections = Vec::with_capacity(SECTIONS.len());
    let mut offset = 0usize;
    let mut first_page = 0usize;

    for (name, kind) in SECTIONS {
        let section = module
            .elf()
            .section(name)
            .ok_or(KmaLoadError::BadModule("missing mandatory section"))?;
        let size = usize::try_from(section.size)
            .map_err(|_| KmaLoadError::BadModule("section too large"))?;
        let pages = size.max(1).div_ceil(PAGE_SIZE);
        let bytes = pages
            .checked_mul(PAGE_SIZE)
            .ok_or(KmaLoadError::BadModule("image too large"))?;
        let end = offset
            .checked_add(bytes)
            .ok_or(KmaLoadError::BadModule("image too large"))?;
        sections.push(ImageSection {
            index: section.index,
            offset,
            size,
            pages,
            first_page,
            kind,
        });
        offset = end;
        first_page = first_page
            .checked_add(pages)
            .ok_or(KmaLoadError::BadModule("image too large"))?;
    }

    let pages = offset / PAGE_SIZE;
    if pages == 0 {
        return Err(KmaLoadError::BadModule("empty image"));
    }
    if pages > max_pages {
        return Err(KmaLoadError::Quota(KmaQuotaError::ImagePagesPerModule {
            limit: max_pages,
            actual: pages,
        }));
    }
    Ok(ImagePlan {
        base,
        sections,
        pages,
    })
}

pub(crate) fn copy_sections(
    module: &Module<'_>,
    plan: &ImagePlan,
    image: &mut [u8],
) -> Result<(), KmaLoadError> {
    for placed in &plan.sections {
        let section = module
            .elf()
            .section_by_index(placed.index)
            .ok_or(KmaLoadError::BadModule("missing section"))?;
        let source = section.data();
        if source.len() > placed.size {
            return Err(KmaLoadError::BadModule("section data too large"));
        }
        if source.is_empty() {
            continue;
        }
        let end = placed
            .offset
            .checked_add(source.len())
            .ok_or(KmaLoadError::BadModule("section offset overflow"))?;
        let destination = image
            .get_mut(placed.offset..end)
            .ok_or(KmaLoadError::BadModule("section outside image"))?;
        destination.copy_from_slice(source);
    }
    Ok(())
}

pub(crate) fn apply_relocations(
    image: &mut [u8],
    module: &Module<'_>,
    plan: &ImagePlan,
    exports: &[KmaExport],
) -> Result<usize, KmaLoadError> {
    let imports = module
        .bind_imports(exports)
        .map_err(KmaLoadError::Imports)?;
    module
        .check_imports_versioned(&imports, exports)
        .map_err(KmaLoadError::Imports)?;
    let placements = plan.placements();
    module
        .resolve(&imports, &placements)
        .map_err(KmaLoadError::Relocation)?;

    for relocation in module.relocations() {
        let target = plan
            .section(relocation.target_section)
            .ok_or(KmaLoadError::BadModule("relocation target not placed"))?;
        let place = target
            .offset
            .checked_add(
                usize::try_from(relocation.offset)
                    .map_err(|_| KmaLoadError::BadModule("relocation offset"))?,
            )
            .ok_or(KmaLoadError::BadModule("relocation offset overflow"))?;
        let symbol = module
            .symbols()
            .get(relocation.symbol)
            .ok_or(KmaLoadError::BadModule("relocation symbol"))?;
        let symbol_address = match symbol.section {
            SymbolSection::Undefined => imports
                .iter()
                .find(|import| import.name == symbol.name)
                .map(|import| import.addr)
                .ok_or(KmaLoadError::Imports(KmaError::MissingSymbol(
                    relocation.symbol,
                )))?,
            SymbolSection::Absolute => symbol.value,
            SymbolSection::Section(index) => plan
                .placement(index)
                .ok_or(KmaLoadError::BadModule("symbol section not placed"))?
                .checked_add(symbol.value)
                .ok_or(KmaLoadError::BadModule("symbol address overflow"))?,
        };
        let value = i128::from(symbol_address)
            .checked_add(i128::from(relocation.addend))
            .ok_or(KmaLoadError::Relocation(KmaError::RelocationRange))?;
        write_relocation_at(image, place, relocation.kind, value, plan.base)?;
    }
    Ok(module.relocations().len())
}

#[allow(dead_code)]
pub(crate) fn write_relocation(
    image: &mut [u8],
    place: usize,
    kind: RelocKind,
    value: i128,
) -> Result<(), KmaLoadError> {
    write_relocation_at(image, place, kind, value, KMA_IMAGE_BASE)
}

pub(crate) fn write_relocation_at(
    image: &mut [u8],
    place: usize,
    kind: RelocKind,
    value: i128,
    base: u64,
) -> Result<(), KmaLoadError> {
    match kind {
        RelocKind::Abs64 => {
            let value = u64::try_from(value)
                .map_err(|_| KmaLoadError::Relocation(KmaError::RelocationRange))?;
            write_bytes(image, place, &value.to_le_bytes())
        }
        RelocKind::Abs32 => {
            let value = u32::try_from(value)
                .map_err(|_| KmaLoadError::Relocation(KmaError::RelocationRange))?;
            write_bytes(image, place, &value.to_le_bytes())
        }
        RelocKind::Abs32S => {
            let value = i32::try_from(value)
                .map_err(|_| KmaLoadError::Relocation(KmaError::RelocationRange))?;
            write_bytes(image, place, &value.to_le_bytes())
        }
        RelocKind::Pc32 | RelocKind::Plt32 => {
            let pc = i128::from(base)
                .checked_add(i128::from(place as u64))
                .ok_or(KmaLoadError::Relocation(KmaError::RelocationRange))?;
            let delta = value
                .checked_sub(pc)
                .ok_or(KmaLoadError::Relocation(KmaError::RelocationRange))?;
            let delta = i32::try_from(delta)
                .map_err(|_| KmaLoadError::Relocation(KmaError::RelocationRange))?;
            write_bytes(image, place, &delta.to_le_bytes())
        }
        _ => Err(KmaLoadError::Unsupported("relocation kind")),
    }
}

fn write_bytes(image: &mut [u8], offset: usize, bytes: &[u8]) -> Result<(), KmaLoadError> {
    let end = offset
        .checked_add(bytes.len())
        .ok_or(KmaLoadError::BadModule("relocation offset overflow"))?;
    let destination = image
        .get_mut(offset..end)
        .ok_or(KmaLoadError::BadModule("relocation outside image"))?;
    destination.copy_from_slice(bytes);
    Ok(())
}

pub(crate) fn check_module(
    module: &Module<'_>,
    plan: &ImagePlan,
    image: &[u8],
) -> Result<ModuleRecord, KmaLoadError> {
    let matches = module
        .symbols()
        .iter()
        .filter(|symbol| symbol.name == KMA_MODULE_SYMBOL)
        .count();
    if matches != 1 {
        return Err(KmaLoadError::BadModule("expected one kma_module symbol"));
    }
    let symbol = module
        .symbol(KMA_MODULE_SYMBOL)
        .ok_or(KmaLoadError::BadModule("missing kma_module symbol"))?;
    if symbol.binding != SymbolBinding::Global
        || symbol.visibility != SymbolVisibility::Default
        || symbol.kind != SymbolKind::Object
    {
        return Err(KmaLoadError::BadModule(
            "kma_module must be a global object",
        ));
    }
    let SymbolSection::Section(section_index) = symbol.section else {
        return Err(KmaLoadError::BadModule("kma_module must be defined"));
    };
    let placed = plan
        .section(section_index)
        .ok_or(KmaLoadError::BadModule("kma_module section not placed"))?;
    if placed.kind != SectionKind::Data {
        return Err(KmaLoadError::BadModule(
            "kma_module must live in .data/.bss",
        ));
    }
    if symbol.size < size_of::<KmaModuleV1>() as u64 {
        return Err(KmaLoadError::BadModule("kma_module is too small"));
    }
    let record_offset = placed
        .offset
        .checked_add(
            usize::try_from(symbol.value)
                .map_err(|_| KmaLoadError::BadModule("kma_module offset"))?,
        )
        .ok_or(KmaLoadError::BadModule("kma_module offset overflow"))?;
    let record_end = record_offset
        .checked_add(size_of::<KmaModuleV1>())
        .ok_or(KmaLoadError::BadModule("kma_module offset overflow"))?;
    let bytes = image
        .get(record_offset..record_end)
        .ok_or(KmaLoadError::BadModule("kma_module outside image"))?;
    let info = KmaModuleV1 {
        init: read_u64(bytes, offset_of!(KmaModuleV1, init))?,
        exit: read_u64(bytes, offset_of!(KmaModuleV1, exit))?,
        name: read_u64(bytes, offset_of!(KmaModuleV1, name))?,
        name_len: read_u64(bytes, offset_of!(KmaModuleV1, name_len))?,
        abi_major: read_u16(bytes, offset_of!(KmaModuleV1, abi_major))?,
        abi_minor: read_u16(bytes, offset_of!(KmaModuleV1, abi_minor))?,
        flags: read_u32(bytes, offset_of!(KmaModuleV1, flags))?,
    };
    if info.init == 0 || info.exit == 0 {
        return Err(KmaLoadError::BadModule("null init/exit"));
    }
    if info.abi_major != KMA_ABI_MAJOR || info.abi_minor != KMA_ABI_MINOR {
        return Err(KmaLoadError::BadModule("kma_module ABI mismatch"));
    }
    if info.flags != 0 {
        return Err(KmaLoadError::BadModule("kma_module flags"));
    }

    let text = module
        .elf()
        .section(KMA_TEXT_SECTION)
        .ok_or(KmaLoadError::BadModule("missing .text"))?;
    let text_plan = plan
        .section(text.index)
        .ok_or(KmaLoadError::BadModule(".text not placed"))?;
    let text_base = plan.base + text_plan.offset as u64;
    let text_end = text_base
        .checked_add(text_plan.size as u64)
        .ok_or(KmaLoadError::BadModule(".text range"))?;
    if !(text_base..text_end).contains(&info.init) || !(text_base..text_end).contains(&info.exit) {
        return Err(KmaLoadError::BadModule("init/exit outside .text"));
    }

    let rodata = module
        .elf()
        .section(KMA_RODATA_SECTION)
        .ok_or(KmaLoadError::BadModule("missing .rodata"))?;
    let rodata_plan = plan
        .section(rodata.index)
        .ok_or(KmaLoadError::BadModule(".rodata not placed"))?;
    let rodata_base = plan.base + rodata_plan.offset as u64;
    let rodata_end = rodata_base
        .checked_add(rodata_plan.size as u64)
        .ok_or(KmaLoadError::BadModule(".rodata range"))?;
    let name_len =
        usize::try_from(info.name_len).map_err(|_| KmaLoadError::BadModule("name length"))?;
    if name_len == 0 || name_len > KMA_NAME_MAX {
        return Err(KmaLoadError::BadModule("name length"));
    }
    let name_end = info
        .name
        .checked_add(info.name_len)
        .ok_or(KmaLoadError::BadModule("name range"))?;
    if info.name < rodata_base || name_end > rodata_end {
        return Err(KmaLoadError::BadModule("name outside .rodata"));
    }
    let name_offset = info
        .name
        .checked_sub(plan.base)
        .ok_or(KmaLoadError::BadModule("name address"))?;
    let name_offset =
        usize::try_from(name_offset).map_err(|_| KmaLoadError::BadModule("name address"))?;
    let name_end = name_offset
        .checked_add(name_len)
        .ok_or(KmaLoadError::BadModule("name range"))?;
    let name_bytes = image
        .get(name_offset..name_end)
        .ok_or(KmaLoadError::BadModule("name outside image"))?;
    if name_bytes.contains(&0) {
        return Err(KmaLoadError::BadModule("name contains NUL"));
    }
    core::str::from_utf8(name_bytes).map_err(|_| KmaLoadError::BadModule("name is not UTF-8"))?;

    let mut name = [0u8; KMA_NAME_MAX];
    name[..name_len].copy_from_slice(name_bytes);
    Ok(ModuleRecord {
        info,
        name,
        name_len,
    })
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, KmaLoadError> {
    let end = offset
        .checked_add(8)
        .ok_or(KmaLoadError::BadModule("record offset"))?;
    let value = bytes
        .get(offset..end)
        .ok_or(KmaLoadError::BadModule("record truncated"))?;
    let mut array = [0u8; 8];
    array.copy_from_slice(value);
    Ok(u64::from_le_bytes(array))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, KmaLoadError> {
    let end = offset
        .checked_add(4)
        .ok_or(KmaLoadError::BadModule("record offset"))?;
    let value = bytes
        .get(offset..end)
        .ok_or(KmaLoadError::BadModule("record truncated"))?;
    let mut array = [0u8; 4];
    array.copy_from_slice(value);
    Ok(u32::from_le_bytes(array))
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, KmaLoadError> {
    let end = offset
        .checked_add(2)
        .ok_or(KmaLoadError::BadModule("record offset"))?;
    let value = bytes
        .get(offset..end)
        .ok_or(KmaLoadError::BadModule("record truncated"))?;
    let mut array = [0u8; 2];
    array.copy_from_slice(value);
    Ok(u16::from_le_bytes(array))
}
