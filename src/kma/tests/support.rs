//! Shared fixtures and in-memory page-table mocks for KMA host tests.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use ::kma::{
    Elf, KMA_KEY_ID_LEN, KMA_META_SECTION, KMA_SIGNATURE_BYTES, KMA_SIGNATURE_SECTION, KmaExport,
    KmaMetaHeader, Module,
};

use crate::kma::*;
use crate::kma_image::*;
use crate::mem::{Frame, PAGE_SIZE};
use crate::paging::{FrameSource, PageTable, PageTableEntry, PageTableMemory};

pub(crate) const DEMO: &[u8] = include_bytes!("../../../../kernel-libs/kma/fixtures/demo.kmod");
pub(crate) const DEMO_IMPORTS: &[u8] =
    include_bytes!("../../../../kernel-libs/kma/fixtures/demo-imports.kmod");
pub(crate) const DEMO_DEPS: &[u8] =
    include_bytes!("../../../../kernel-libs/kma/fixtures/demo-deps.kmod");
pub(crate) const DEMO_BAD: &[u8] =
    include_bytes!("../../../../kernel-libs/kma/fixtures/demo-bad.kmod");

const DEV_SEED: [u8; 32] = [0x4b; 32];
const POISON: u64 = 0xdead_beef_dead_beef;

pub(crate) fn parsed() -> Module<'static> {
    Module::parse(DEMO, &loader_limits()).expect("demo fixture must parse")
}

pub(crate) fn parsed_imports() -> Module<'static> {
    Module::parse(DEMO_IMPORTS, &loader_limits()).expect("imports fixture must parse")
}

pub(crate) fn built() -> (Module<'static>, ImagePlan, Vec<u8>) {
    let module = parsed();
    let plan = plan_image(&module).expect("demo plan");
    let mut image = vec![0u8; plan.pages * PAGE_SIZE];
    copy_sections(&module, &plan, &mut image).expect("demo sections");
    let exports = DEFAULT_EXPORTS.entries();
    apply_relocations(&mut image, &module, &plan, &exports).expect("demo relocations");
    (module, plan, image)
}

pub(crate) fn base_exports() -> [KmaExport; 2] {
    DEFAULT_EXPORTS.entries()
}

fn pml4_index(addr: u64) -> usize {
    ((addr >> 39) & 0x1ff) as usize
}

fn pdpt_index(addr: u64) -> usize {
    ((addr >> 30) & 0x1ff) as usize
}

fn pd_index(addr: u64) -> usize {
    ((addr >> 21) & 0x1ff) as usize
}

fn pt_index(addr: u64) -> usize {
    ((addr >> 12) & 0x1ff) as usize
}

/// In-memory page tables with poison detection for new tables.
pub(crate) struct MockPages {
    tables: BTreeMap<u64, Box<PageTable>>,
}

impl MockPages {
    pub(crate) fn new() -> Self {
        Self {
            tables: BTreeMap::new(),
        }
    }

    pub(crate) fn root(&mut self, frames: &mut MockFrames) -> Frame {
        let frame = frames.allocate().expect("root frame");
        self.tables
            .insert(frame.number(), Box::new(PageTable::new()));
        frame
    }

    pub(crate) fn table_count(&self) -> usize {
        self.tables.len()
    }

    pub(crate) fn entry(&self, frame: Frame, index: usize) -> PageTableEntry {
        self.tables
            .get(&frame.number())
            .expect("table frame was not allocated")
            .entries[index]
    }

    pub(crate) fn entry_opt(&self, frame: Frame, index: usize) -> Option<PageTableEntry> {
        self.tables
            .get(&frame.number())
            .map(|table| table.entries[index])
    }

    pub(crate) fn fill_table(&mut self, frame: Frame, entry: PageTableEntry) {
        if let Some(table) = self.tables.get_mut(&frame.number()) {
            table.entries.fill(entry);
        }
    }

    /// Returns the leaf entry for `virt` if the full path is present.
    pub(crate) fn leaf(&self, root: Frame, virt: u64) -> Option<PageTableEntry> {
        let pml4 = self.entry_opt(root, pml4_index(virt))?;
        if !pml4.is_present() || pml4.is_huge() {
            return None;
        }
        let pdpt = self.entry_opt(Frame(pml4.address()), pdpt_index(virt))?;
        if !pdpt.is_present() || pdpt.is_huge() {
            return None;
        }
        let pd = self.entry_opt(Frame(pdpt.address()), pd_index(virt))?;
        if !pd.is_present() || pd.is_huge() {
            return None;
        }
        let leaf = self.entry_opt(Frame(pd.address()), pt_index(virt))?;
        leaf.is_present().then_some(leaf)
    }
}

impl PageTableMemory for MockPages {
    fn table(&self, frame: Frame) -> &PageTable {
        self.tables
            .get(&frame.number())
            .map(|table| &**table)
            .expect("table frame was not allocated")
    }

    fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
        self.tables.entry(frame.number()).or_insert_with(|| {
            let mut table = Box::new(PageTable::new());
            table.entries.fill(PageTableEntry::from_bits(POISON));
            table
        })
    }
}

/// In-memory frame source with allocation/free accounting.
pub(crate) struct MockFrames {
    next: u64,
    limit: u64,
    allocated: BTreeSet<u64>,
    freed: Vec<u64>,
    double_frees: usize,
    fail_after: Option<usize>,
}

impl MockFrames {
    pub(crate) fn new(first: u64, count: usize) -> Self {
        Self {
            next: first,
            limit: first.saturating_add(count as u64),
            allocated: BTreeSet::new(),
            freed: Vec::new(),
            double_frees: 0,
            fail_after: None,
        }
    }

    fn allocate(&mut self) -> Option<Frame> {
        if let Some(remaining) = self.fail_after {
            if remaining == 0 {
                return None;
            }
            self.fail_after = Some(remaining - 1);
        }
        if self.next >= self.limit {
            return None;
        }
        let frame = Frame::from_number(self.next);
        self.next += 1;
        self.allocated.insert(frame.number());
        Some(frame)
    }

    pub(crate) fn allocated_count(&self) -> usize {
        self.allocated.len()
    }

    pub(crate) fn allocated_set(&self) -> BTreeSet<u64> {
        self.allocated.clone()
    }

    pub(crate) fn freed(&self) -> &[u64] {
        &self.freed
    }

    pub(crate) fn double_frees(&self) -> usize {
        self.double_frees
    }

    pub(crate) fn set_fail_after(&mut self, remaining: Option<usize>) {
        self.fail_after = remaining;
    }
}

impl FrameSource for MockFrames {
    fn alloc_frame(&mut self) -> Option<Frame> {
        self.allocate()
    }

    fn free_frame(&mut self, frame: Frame) {
        if self.allocated.remove(&frame.number()) {
            self.freed.push(frame.number());
        } else {
            self.double_frees += 1;
        }
    }
}

/// Creates a mock root and frame source sized for a few KMA modules.
pub(crate) fn environment() -> (MockPages, MockFrames, Frame) {
    let mut frames = MockFrames::new(0x100, 512);
    let mut pages = MockPages::new();
    let root = pages.root(&mut frames);
    (pages, frames, root)
}

fn resign_module(data: &mut [u8]) {
    let limits = loader_limits();
    let elf = Elf::parse(data, &limits).expect("fixture ELF");
    let (start, end) = elf
        .section(KMA_SIGNATURE_SECTION)
        .and_then(|section| section.file_range())
        .expect("signature range");
    let start = start as usize;
    let end = end as usize;
    assert_eq!(end - start, 80);
    let digest = ::kma::canonical_digest(data).expect("canonical digest");
    let signature = ::kma::crypto::ed25519::sign(&DEV_SEED, &digest);
    let public = ::kma::crypto::ed25519::public_key_from_seed(&DEV_SEED);
    let hash = ::kma::crypto::sha512::sha512(&public);
    data[start..start + KMA_SIGNATURE_BYTES].copy_from_slice(&signature);
    data[start + KMA_SIGNATURE_BYTES..end].copy_from_slice(&hash[..KMA_KEY_ID_LEN]);
}

/// Builds a signed fixture variant with same-length name and version.
pub(crate) fn signed_named_module(
    base: &[u8],
    old_name: &str,
    new_name: &str,
    old_version: &str,
    new_version: &str,
) -> Vec<u8> {
    assert_eq!(old_name.len(), new_name.len());
    assert_eq!(old_version.len(), new_version.len());
    let mut bytes = base.to_vec();
    let limits = loader_limits();
    let (meta_start, name_off, version_off, name_len, version_len, rodata_start, rodata_end) = {
        let elf = Elf::parse(&bytes, &limits).expect("fixture ELF");
        let meta_range = elf
            .section(KMA_META_SECTION)
            .and_then(|section| section.file_range())
            .expect("meta range");
        let meta_start = meta_range.0 as usize;
        let meta_bytes = &bytes[meta_start..meta_start + meta_range.1 as usize];
        let name_off = read_u32(meta_bytes, offset_of!(KmaMetaHeader, name_off)) as usize;
        let version_off = read_u32(meta_bytes, offset_of!(KmaMetaHeader, version_off)) as usize;
        let name_len = read_u16(meta_bytes, offset_of!(KmaMetaHeader, name_len)) as usize;
        let version_len = read_u16(meta_bytes, offset_of!(KmaMetaHeader, version_len)) as usize;
        let rodata_range = elf
            .section(::kma::KMA_RODATA_SECTION)
            .and_then(|section| section.file_range())
            .expect("rodata range");
        let rodata_start = rodata_range.0 as usize;
        let rodata_end = rodata_start + rodata_range.1 as usize;
        (
            meta_start,
            name_off,
            version_off,
            name_len,
            version_len,
            rodata_start,
            rodata_end,
        )
    };
    assert_eq!(name_len, old_name.len());
    assert_eq!(version_len, old_version.len());
    bytes[meta_start + name_off..meta_start + name_off + name_len]
        .copy_from_slice(new_name.as_bytes());
    bytes[meta_start + version_off..meta_start + version_off + version_len]
        .copy_from_slice(new_version.as_bytes());
    let needle = old_name.as_bytes();
    let position = bytes[rodata_start..rodata_end]
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("descriptor name in rodata");
    bytes[rodata_start + position..rodata_start + position + needle.len()]
        .copy_from_slice(new_name.as_bytes());

    resign_module(&mut bytes);
    bytes
}

pub(crate) fn base_fixture() -> Vec<u8> {
    signed_named_module(DEMO, "kma-demo", "kma-base", "0.1.0", "1.0.0")
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

pub(crate) fn load_with_mock(
    manager: &mut KmaManager,
    data: &[u8],
    pages: &mut MockPages,
    frames: &mut MockFrames,
    root: Frame,
) -> Result<KmaLoadReport, KmaManagerError> {
    let exports = base_exports();
    manager.load_with(
        data,
        pages,
        frames,
        root,
        &DEFAULT_KEYRING,
        &exports,
        |_, _| {},
        |_, _| KMA_M0_MAGIC,
    )
}

pub(crate) fn unload_with_mock(
    manager: &mut KmaManager,
    name: &str,
    pages: &mut MockPages,
    frames: &mut MockFrames,
    root: Frame,
    exited: &mut Option<u64>,
) -> Result<KmaUnloadReport, KmaManagerError> {
    manager.unload_with(name, pages, frames, root, |address| {
        *exited = Some(address);
    })
}
