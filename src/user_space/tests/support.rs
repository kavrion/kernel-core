//! Shared host-test support for the user address-space tests.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use kernel_abi::Errno;

use crate::mem::VirtAddr;
use crate::paging::{ENTRY_COUNT, PageTable, PageTableBuilder};
use crate::user_space::*;

pub(super) const PAGE_BYTES: u64 = PAGE_SIZE as u64;
pub(super) const LOW_PT_BYTES: u64 = 0x20_0000;
pub(super) const IDENTITY_VA: u64 = 0x0010_0000;
pub(super) const USER_READ: PageFlags = PageFlags::READ.union(PageFlags::USER);
pub(super) const USER_WRITE: PageFlags = PageFlags::READ
    .union(PageFlags::WRITE)
    .union(PageFlags::USER);
pub(super) const USER_EXEC: PageFlags = PageFlags::READ
    .union(PageFlags::EXEC)
    .union(PageFlags::USER);
pub(super) const USER_NONE: PageFlags = PageFlags::USER;
const SUPERVISOR_RW: PageFlags = PageFlags::READ.union(PageFlags::WRITE);

struct State {
    tables: BTreeMap<u64, Box<PageTable>>,
    data: BTreeMap<u64, Box<[u8; PAGE_SIZE]>>,
    next: u64,
    allocated: BTreeSet<u64>,
    freed: Vec<Frame>,
    fail_after: Option<usize>,
}

pub(super) type TableMap = BTreeMap<u64, [PageTableEntry; ENTRY_COUNT]>;
pub(super) type DataMap = BTreeMap<u64, [u8; PAGE_SIZE]>;

/// Shared mock for [`PageTableMemory`], [`FrameMemory`] and [`FrameSource`].
#[derive(Clone)]
pub(super) struct Mock {
    state: Rc<RefCell<State>>,
}

impl Mock {
    pub(super) fn new(first: u64) -> Self {
        Self {
            state: Rc::new(RefCell::new(State {
                tables: BTreeMap::new(),
                data: BTreeMap::new(),
                next: first,
                allocated: BTreeSet::new(),
                freed: Vec::new(),
                fail_after: None,
            })),
        }
    }

    pub(super) fn alloc_data(&self, seed: u8) -> Frame {
        let mut frames = self.clone();
        let frame = FrameSource::alloc_frame(&mut frames).expect("data frame");
        self.write_data(frame, seed);
        frame
    }

    fn write_data(&self, frame: Frame, seed: u8) {
        let mut state = self.state.borrow_mut();
        let bytes = state
            .data
            .entry(frame.number())
            .or_insert_with(|| Box::new([0u8; PAGE_SIZE]));
        for (offset, byte) in bytes.iter_mut().enumerate() {
            *byte = seed.wrapping_add(offset as u8);
        }
    }

    pub(super) fn read_data(&self, frame: Frame) -> [u8; PAGE_SIZE] {
        let state = self.state.borrow();
        let bytes = state
            .data
            .get(&frame.number())
            .expect("data frame was not written");
        let mut copy = [0u8; PAGE_SIZE];
        copy.copy_from_slice(&**bytes);
        copy
    }

    pub(super) fn entry(&self, frame: Frame, index: usize) -> PageTableEntry {
        let state = self.state.borrow();
        state
            .tables
            .get(&frame.number())
            .expect("table frame was not allocated")
            .entries[index]
    }

    pub(super) fn snapshot(&self) -> (TableMap, DataMap) {
        let state = self.state.borrow();
        let tables = state
            .tables
            .iter()
            .map(|(number, table)| (*number, table.entries))
            .collect();
        let data = state
            .data
            .iter()
            .map(|(number, bytes)| (*number, **bytes))
            .collect();
        (tables, data)
    }

    pub(super) fn allocated_set(&self) -> BTreeSet<u64> {
        self.state.borrow().allocated.clone()
    }

    pub(super) fn freed_frames(&self) -> Vec<Frame> {
        self.state.borrow().freed.clone()
    }

    pub(super) fn set_fail_after(&self, remaining: Option<usize>) {
        self.state.borrow_mut().fail_after = remaining;
    }
}

impl PageTableMemory for Mock {
    fn table(&self, frame: Frame) -> &PageTable {
        let state = self.state.borrow();
        let table = state
            .tables
            .get(&frame.number())
            .expect("table frame was not allocated");
        let pointer: *const PageTable = &**table;
        drop(state);
        // SAFETY: the mock is used from one test thread and its boxes are
        // never removed, so the pointee outlives the returned borrow.
        unsafe { &*pointer }
    }

    fn table_mut(&mut self, frame: Frame) -> &mut PageTable {
        let mut state = self.state.borrow_mut();
        let table = state.tables.entry(frame.number()).or_insert_with(|| {
            // Poison new tables so a caller that forgets to copy or clear a
            // table is caught by the tests.
            let mut table = Box::new(PageTable::new());
            table.entries.fill(PageTableEntry::from_bits(0xdead_beef));
            table
        });
        let pointer: *mut PageTable = &mut **table;
        drop(state);
        // SAFETY: as in `table`; the caller owns this frame exclusively.
        unsafe { &mut *pointer }
    }
}

impl FrameMemory for Mock {
    fn copy_frame(&mut self, src: Frame, dst: Frame) {
        let mut state = self.state.borrow_mut();
        let mut bytes = [0u8; PAGE_SIZE];
        {
            let source = state
                .data
                .get(&src.number())
                .expect("source frame was not written");
            bytes.copy_from_slice(&**source);
        }
        state
            .data
            .entry(dst.number())
            .or_insert_with(|| Box::new([0u8; PAGE_SIZE]))
            .copy_from_slice(&bytes);
    }
}

impl FrameSource for Mock {
    fn alloc_frame(&mut self) -> Option<Frame> {
        let mut state = self.state.borrow_mut();
        if let Some(remaining) = state.fail_after {
            if remaining == 0 {
                return None;
            }
            state.fail_after = Some(remaining - 1);
        }
        let frame = Frame::from_number(state.next);
        state.next += 1;
        state.allocated.insert(frame.number());
        Some(frame)
    }

    fn free_frame(&mut self, frame: Frame) {
        let mut state = self.state.borrow_mut();
        assert!(
            state.allocated.remove(&frame.number()),
            "free of an unallocated frame"
        );
        state.freed.push(frame);
    }
}

pub(super) struct Fixture {
    pub(super) root: Frame,
    pub(super) low_rw: Frame,
    pub(super) low_rx: Frame,
    pub(super) low_supervisor: Frame,
    pub(super) identity: Frame,
    pub(super) high_a: Frame,
    pub(super) high_b: Frame,
}

pub(super) fn build_parent(store: &Mock) -> Fixture {
    store.set_fail_after(None);
    let low_rw = store.alloc_data(0x10);
    let low_rx = store.alloc_data(0x20);
    let low_supervisor = store.alloc_data(0x30);
    let identity = store.alloc_data(0x40);
    let high_a = store.alloc_data(0x50);
    let high_b = store.alloc_data(0x60);

    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).expect("builder");
    builder
        .map(VirtAddr::new(IDENTITY_VA), identity.start(), SUPERVISOR_RW)
        .unwrap();
    builder
        .map(VirtAddr::new(USER_BASE), low_rw.start(), USER_WRITE)
        .unwrap();
    builder
        .map(
            VirtAddr::new(USER_BASE + PAGE_BYTES),
            low_supervisor.start(),
            SUPERVISOR_RW,
        )
        .unwrap();
    builder
        .map(
            VirtAddr::new(USER_BASE + LOW_PT_BYTES),
            low_rx.start(),
            USER_EXEC,
        )
        .unwrap();
    builder
        .map(
            VirtAddr::new(USER_HIGH_BASE + PAGE_BYTES),
            high_a.start(),
            USER_WRITE,
        )
        .unwrap();
    builder
        .map(
            VirtAddr::new(USER_HIGH_BASE + LOW_PT_BYTES + 2 * PAGE_BYTES),
            high_b.start(),
            USER_EXEC,
        )
        .unwrap();
    Fixture {
        root: builder.root(),
        low_rw,
        low_rx,
        low_supervisor,
        identity,
        high_a,
        high_b,
    }
}

pub(super) fn path(store: &Mock, root: Frame, addr: u64) -> [PageTableEntry; 4] {
    let pml4 = store.entry(root, pml4_index(addr));
    let pdpt = store.entry(Frame(pml4.address()), pdpt_index(addr));
    let pd = store.entry(Frame(pdpt.address()), pd_index(addr));
    let leaf = store.entry(Frame(pd.address()), pt_index(addr));
    [pml4, pdpt, pd, leaf]
}

pub(super) fn leaf(store: &Mock, root: Frame, addr: u64) -> PageTableEntry {
    path(store, root, addr)[3]
}

pub(super) fn clone_root(store: &Mock, root: Frame) -> KernelResult<Frame> {
    let mut memory = store.clone();
    let mut frames = store.clone();
    clone_user_space(&mut memory, &mut frames, root)
}

pub(super) fn clear_root(store: &Mock, root: Frame) -> KernelResult<()> {
    destroy_or_clear(store, root, false)
}

pub(super) fn destroy_root(store: &Mock, root: Frame) -> KernelResult<()> {
    destroy_or_clear(store, root, true)
}

fn destroy_or_clear(store: &Mock, root: Frame, destroy: bool) -> KernelResult<()> {
    let mut memory = store.clone();
    let mut frames = store.clone();
    if destroy {
        destroy_user_space(&mut memory, &mut frames, root)
    } else {
        clear_user_space(&mut memory, &mut frames, root)
    }
}

pub(super) fn protect(
    store: &Mock,
    root: Frame,
    start: u64,
    end: u64,
    flags: PageFlags,
) -> KernelResult<()> {
    protect_user_range(&mut store.clone(), root, start, end, flags)
}

pub(super) fn unmap(store: &Mock, root: Frame, start: u64, end: u64) -> KernelResult<()> {
    let mut memory = store.clone();
    let mut frames = store.clone();
    unmap_user_range(&mut memory, &mut frames, root, start, end)
}

pub(super) fn efast() -> KernelError {
    KernelError::Abi(Errno::EFAULT)
}

pub(super) fn assert_valid(store: &Mock, root: Frame, ptr: u64, len: u64, access: UserAccess) {
    assert_eq!(validate_user_range(store, root, ptr, len, access), Ok(()));
}

pub(super) fn assert_fault(store: &Mock, root: Frame, ptr: u64, len: u64, access: UserAccess) {
    assert_eq!(
        validate_user_range(store, root, ptr, len, access),
        Err(efast())
    );
}

pub(super) fn assert_same_flags(left: PageTableEntry, right: PageTableEntry) {
    assert_eq!(left.bits() & !ADDRESS_MASK, right.bits() & !ADDRESS_MASK);
}

pub(super) fn assert_snapshot_unchanged(store: &Mock, tables: &TableMap, data: &DataMap) {
    let (after_tables, after_data) = store.snapshot();
    let mutated_tables: Vec<u64> = tables
        .iter()
        .filter(|(number, entries)| after_tables.get(number) != Some(entries))
        .map(|(number, _)| *number)
        .collect();
    let mutated_data: Vec<u64> = data
        .iter()
        .filter(|(number, bytes)| after_data.get(number) != Some(bytes))
        .map(|(number, _)| *number)
        .collect();
    assert!(
        mutated_tables.is_empty() && mutated_data.is_empty(),
        "clone mutated parent frames: tables={mutated_tables:?} data={mutated_data:?}"
    );
}
