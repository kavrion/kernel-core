//! Host tests for the per-process user address-space operations.

use crate::arch::x86_64::USER_TOP;
use crate::arch::x86_64::syscall::{USER_BASE, USER_LIMIT};
use crate::error::KernelError;
use crate::mem::{Frame, PageFlags, PhysAddr, VirtAddr};
use crate::paging::{ENTRY_COUNT, PageTableBuilder, PageTableEntry};
use crate::user_space::{
    HIGH_FIRST_PD, HIGH_PDPT_SLOT, LOW_FIRST_PD, LOW_LAST_PD, USER_HIGH_BASE, USER_HIGH_LIMIT,
    UserAccess, flush_tlb_range,
};
use alloc::collections::BTreeSet;

mod support;
use support::*;

#[test]
fn clone_isolates_user_regions_and_shares_kernel() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let (tables_before, data_before) = store.snapshot();
    let parent_low = path(&store, fixture.root, USER_BASE);
    let parent_supervisor = path(&store, fixture.root, USER_BASE + PAGE_BYTES);
    let parent_identity = path(&store, fixture.root, IDENTITY_VA);
    let parent_low_rx = path(&store, fixture.root, USER_BASE + LOW_PT_BYTES);
    let parent_high = path(&store, fixture.root, USER_HIGH_BASE + PAGE_BYTES);
    let parent_high_b = path(
        &store,
        fixture.root,
        USER_HIGH_BASE + LOW_PT_BYTES + 2 * PAGE_BYTES,
    );

    let child = clone_root(&store, fixture.root).unwrap();
    assert_ne!(child, fixture.root);
    for index in 1..ENTRY_COUNT {
        assert_eq!(store.entry(child, index), store.entry(fixture.root, index));
    }

    let child_low = path(&store, child, USER_BASE);
    for index in 0..4 {
        assert_ne!(child_low[index].address(), parent_low[index].address());
    }
    assert_same_flags(child_low[3], parent_low[3]);
    assert_eq!(
        store.read_data(Frame(child_low[3].address())),
        store.read_data(fixture.low_rw)
    );

    let child_supervisor = path(&store, child, USER_BASE + PAGE_BYTES);
    assert_ne!(
        child_supervisor[2].address(),
        parent_supervisor[2].address()
    );
    assert_eq!(child_supervisor[3], parent_supervisor[3]);
    assert_eq!(Frame(child_supervisor[3].address()), fixture.low_supervisor);

    let child_identity = path(&store, child, IDENTITY_VA);
    assert_eq!(child_identity[2], parent_identity[2]);
    assert_eq!(child_identity[3], parent_identity[3]);
    assert_eq!(Frame(child_identity[3].address()), fixture.identity);

    let child_low_rx = path(&store, child, USER_BASE + LOW_PT_BYTES);
    assert_ne!(child_low_rx[2].address(), parent_low_rx[2].address());
    assert_ne!(child_low_rx[3].address(), parent_low_rx[3].address());
    assert_same_flags(child_low_rx[3], parent_low_rx[3]);
    assert_eq!(
        store.read_data(Frame(child_low_rx[3].address())),
        store.read_data(fixture.low_rx)
    );

    let child_high = path(&store, child, USER_HIGH_BASE + PAGE_BYTES);
    for index in 1..4 {
        assert_ne!(child_high[index].address(), parent_high[index].address());
    }
    assert_same_flags(child_high[3], parent_high[3]);
    assert_eq!(
        store.read_data(Frame(child_high[3].address())),
        store.read_data(fixture.high_a)
    );

    let child_high_b = path(
        &store,
        child,
        USER_HIGH_BASE + LOW_PT_BYTES + 2 * PAGE_BYTES,
    );
    assert_ne!(child_high_b[2].address(), parent_high_b[2].address());
    assert_ne!(child_high_b[3].address(), parent_high_b[3].address());
    assert_eq!(
        store.read_data(Frame(child_high_b[3].address())),
        store.read_data(fixture.high_b)
    );

    assert_snapshot_unchanged(&store, &tables_before, &data_before);
}

#[test]
fn clear_frees_user_frames_and_keeps_shared_tables() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let parent_set = store.allocated_set();
    let child = clone_root(&store, fixture.root).unwrap();
    let child_set: BTreeSet<u64> = store
        .allocated_set()
        .difference(&parent_set)
        .copied()
        .collect();
    assert_eq!(child_set.len(), 12);

    let child_low = path(&store, child, USER_BASE);
    let child_low_rx = path(&store, child, USER_BASE + LOW_PT_BYTES);
    let child_high_a = path(&store, child, USER_HIGH_BASE + PAGE_BYTES);
    let child_high_b = path(
        &store,
        child,
        USER_HIGH_BASE + LOW_PT_BYTES + 2 * PAGE_BYTES,
    );
    let child_pdpt = Frame(child_low[0].address());
    let child_low_pd = Frame(child_low[1].address());
    let child_high_pd = Frame(child_high_a[1].address());
    let freed_tables = [
        Frame(child_low[2].address()),
        Frame(child_low_rx[2].address()),
        Frame(child_high_a[2].address()),
        Frame(child_high_b[2].address()),
    ];
    let freed_data = [
        Frame(child_low[3].address()),
        Frame(child_low_rx[3].address()),
        Frame(child_high_a[3].address()),
        Frame(child_high_b[3].address()),
    ];

    let freed_before = store.freed_frames().len();
    clear_root(&store, child).unwrap();
    let freed = store.freed_frames();
    let new_frees = &freed[freed_before..];
    assert_eq!(new_frees.len(), 8);
    for frame in freed_tables.iter().chain(freed_data.iter()) {
        assert!(new_frees.contains(frame));
    }
    assert!(!new_frees.contains(&Frame(path(&store, fixture.root, IDENTITY_VA)[2].address())));
    assert!(!new_frees.contains(&fixture.low_supervisor));

    assert_eq!(store.entry(child_low_pd, LOW_FIRST_PD).bits(), 0);
    assert_eq!(store.entry(child_low_pd, LOW_LAST_PD).bits(), 0);
    assert_eq!(store.entry(child_high_pd, HIGH_FIRST_PD).bits(), 0);
    assert!(
        store
            .allocated_set()
            .contains(&fixture.low_supervisor.number())
    );
    assert!(store.entry(child_pdpt, HIGH_PDPT_SLOT).is_present());

    let mut expected = parent_set.clone();
    expected.insert(child.number());
    expected.insert(child_pdpt.number());
    expected.insert(child_low_pd.number());
    expected.insert(child_high_pd.number());
    assert_eq!(store.allocated_set(), expected);

    // Idempotent: no new frees and still success.
    clear_root(&store, child).unwrap();
    assert_eq!(store.freed_frames().len(), freed.len());
}

#[test]
fn clear_accepts_absent_high_region() {
    let store = Mock::new(0x100);
    let data = store.alloc_data(0x10);
    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map(VirtAddr::new(USER_BASE), data.start(), USER_WRITE)
        .unwrap();
    let root = builder.root();
    let low_pd = Frame(path(&store, root, USER_BASE)[1].address());
    let freed_before = store.freed_frames().len();

    clear_root(&store, root).unwrap();
    assert_eq!(store.freed_frames().len() - freed_before, 2);
    assert_eq!(store.entry(low_pd, LOW_FIRST_PD).bits(), 0);
    destroy_root(&store, root).unwrap();
    assert!(store.allocated_set().is_empty());
}

#[test]
fn destroy_frees_the_owned_hierarchy() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let parent_set = store.allocated_set();
    let freed_before = store.freed_frames().len();
    let child = clone_root(&store, fixture.root).unwrap();
    let child_low = path(&store, child, USER_BASE);
    let child_high = path(&store, child, USER_HIGH_BASE + PAGE_BYTES);
    let owned = [
        child,
        Frame(child_low[0].address()),
        Frame(child_low[1].address()),
        Frame(child_high[1].address()),
    ];

    destroy_root(&store, child).unwrap();

    assert_eq!(store.allocated_set(), parent_set);
    assert_eq!(store.freed_frames().len() - freed_before, 12);
    for frame in owned {
        assert!(store.freed_frames().contains(&frame));
    }
    assert_eq!(destroy_root(&store, child), Err(KernelError::NotFound));
}

#[test]
fn clone_rolls_back_every_allocation_on_failure() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let parent_set = store.allocated_set();

    for allowed in 0..12 {
        let before = store.freed_frames().len();
        store.set_fail_after(Some(allowed));
        assert_eq!(clone_root(&store, fixture.root), Err(KernelError::NoMemory));
        assert_eq!(store.allocated_set(), parent_set);
        assert_eq!(store.freed_frames().len() - before, allowed);
        store.set_fail_after(None);
    }

    store.set_fail_after(Some(12));
    let child = clone_root(&store, fixture.root).unwrap();
    store.set_fail_after(None);
    assert_eq!(store.allocated_set().len(), parent_set.len() + 12);
    destroy_root(&store, child).unwrap();
    assert_eq!(store.allocated_set(), parent_set);
}

#[test]
fn clone_rejects_invalid_roots_and_huge_pages() {
    let store = Mock::new(0x100);
    let empty = PageTableBuilder::new(store.clone(), store.clone())
        .unwrap()
        .root();
    assert_eq!(clone_root(&store, empty), Err(KernelError::NotFound));
    assert_eq!(
        clone_root(&store, Frame(PhysAddr::new(0x1234))),
        Err(KernelError::InvalidArgument)
    );

    let data = store.alloc_data(0x10);
    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map(VirtAddr::new(USER_BASE), data.start(), USER_READ)
        .unwrap();
    builder
        .map_huge(
            VirtAddr::new(USER_HIGH_BASE),
            PhysAddr::new(0x20_0000),
            USER_READ,
        )
        .unwrap();
    let root = builder.root();
    let allocated = store.allocated_set();
    let freed_before = store.freed_frames().len();

    assert_eq!(clone_root(&store, root), Err(KernelError::NotSupported));
    assert_eq!(store.allocated_set(), allocated);
    // Root, PDPT, low PD, low PT, copied leaf and the private high PD.
    assert_eq!(store.freed_frames().len() - freed_before, 6);
}

#[test]
fn validate_detects_holes_overflow_and_permissions() {
    let store = Mock::new(0x100);
    let root = build_parent(&store).root;

    assert_valid(&store, root, USER_BASE, PAGE_BYTES, UserAccess::Read);
    assert_valid(&store, root, USER_BASE, PAGE_BYTES, UserAccess::Write);
    assert_valid(
        &store,
        root,
        USER_BASE + 1,
        PAGE_BYTES - 1,
        UserAccess::Read,
    );
    assert_valid(
        &store,
        root,
        USER_BASE + LOW_PT_BYTES,
        PAGE_BYTES,
        UserAccess::Read,
    );
    assert_fault(
        &store,
        root,
        USER_BASE + LOW_PT_BYTES,
        PAGE_BYTES,
        UserAccess::Write,
    );
    assert_valid(
        &store,
        root,
        USER_HIGH_BASE + PAGE_BYTES,
        PAGE_BYTES,
        UserAccess::Write,
    );

    for (ptr, len) in [
        (0, 1),
        (0x1000, 1),
        (USER_TOP + 1, 1),
        (USER_BASE + PAGE_BYTES, PAGE_BYTES),
        (USER_BASE + 7 * PAGE_BYTES, PAGE_BYTES),
        (USER_HIGH_BASE + 3 * PAGE_BYTES, PAGE_BYTES),
        (USER_LIMIT - 8, 16),
        (USER_BASE, USER_HIGH_LIMIT - USER_BASE),
        (USER_BASE, PAGE_BYTES + 1),
        (u64::MAX - 3, 16),
    ] {
        assert_fault(&store, root, ptr, len, UserAccess::Read);
    }
    assert_valid(&store, root, 0, 0, UserAccess::Write);
}

#[test]
fn validate_rejects_zero_physical_and_huge_pages() {
    let store = Mock::new(0x100);
    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map(VirtAddr::new(USER_BASE), PhysAddr::new(0), USER_READ)
        .unwrap();
    let root = builder.root();
    assert_fault(&store, root, USER_BASE, PAGE_BYTES, UserAccess::Read);

    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map_huge(
            VirtAddr::new(USER_HIGH_BASE),
            PhysAddr::new(0x20_0000),
            USER_READ,
        )
        .unwrap();
    let root = builder.root();
    assert_fault(&store, root, USER_HIGH_BASE, PAGE_BYTES, UserAccess::Read);
}

#[test]
fn protect_updates_permissions_and_rejects_invalid_ranges() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let root = fixture.root;
    let allocated = store.allocated_set();
    let start = USER_BASE;
    let end = USER_BASE + PAGE_BYTES;

    // Linux user mappings may be W+X; the VMA layer restricts it to
    // anonymous private ranges.
    let wx = PageFlags::WRITE
        .union(PageFlags::EXEC)
        .union(PageFlags::USER);
    protect(&store, root, start, end, wx).unwrap();
    let page = leaf(&store, root, start);
    assert!(page.is_present() && page.is_user() && page.is_writable());
    assert_eq!(page.bits() & PageTableEntry::NO_EXECUTE, 0);
    assert_eq!(
        protect(&store, root, start, end, PageFlags::READ),
        Err(KernelError::InvalidArgument)
    );

    protect(&store, root, start, end, USER_READ).unwrap();
    let page = leaf(&store, root, start);
    assert!(page.is_present() && page.is_user() && !page.is_writable());
    assert!(page.bits() & PageTableEntry::NO_EXECUTE != 0);
    assert_fault(&store, root, start, 1, UserAccess::Write);

    protect(&store, root, start, end, USER_WRITE).unwrap();
    assert!(leaf(&store, root, start).is_writable());
    assert_valid(&store, root, start, 1, UserAccess::Write);

    protect(&store, root, start, end, USER_EXEC).unwrap();
    let page = leaf(&store, root, start);
    assert!(!page.is_writable());
    assert_eq!(page.bits() & PageTableEntry::NO_EXECUTE, 0);

    protect(&store, root, start, end, USER_NONE).unwrap();
    let page = leaf(&store, root, start);
    assert!(page.is_present() && !page.is_user() && !page.is_writable());
    assert!(page.bits() & PageTableEntry::NO_EXECUTE != 0);
    assert_eq!(page.address(), fixture.low_rw.start());
    assert_fault(&store, root, start, 1, UserAccess::Read);

    assert_eq!(
        protect(&store, root, start + 1, end, USER_READ),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        protect(&store, root, start, start, USER_READ),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        protect(
            &store,
            root,
            USER_LIMIT - PAGE_BYTES,
            USER_HIGH_BASE + PAGE_BYTES,
            USER_READ
        ),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        protect(
            &store,
            root,
            USER_BASE + 7 * PAGE_BYTES,
            USER_BASE + 8 * PAGE_BYTES,
            USER_READ
        ),
        Err(KernelError::NotFound)
    );
    assert_eq!(
        protect(
            &store,
            root,
            USER_BASE + PAGE_BYTES,
            USER_BASE + 2 * PAGE_BYTES,
            USER_READ
        ),
        Err(KernelError::NotFound)
    );
    assert_eq!(store.allocated_set(), allocated);
}

#[test]
fn unmap_clears_user_leaves_and_skips_supervisor() {
    let store = Mock::new(0x100);
    let fixture = build_parent(&store);
    let root = fixture.root;
    let freed_before = store.freed_frames().len();

    unmap(&store, root, USER_BASE, USER_BASE + PAGE_BYTES).unwrap();
    assert_eq!(
        store
            .entry(Frame(path(&store, root, USER_BASE)[2].address()), 0)
            .bits(),
        0
    );
    let freed = store.freed_frames();
    assert_eq!(freed.len() - freed_before, 1);
    assert_eq!(*freed.last().unwrap(), fixture.low_rw);
    assert_fault(&store, root, USER_BASE, 1, UserAccess::Read);

    assert!(
        store
            .entry(
                Frame(path(&store, root, USER_BASE + LOW_PT_BYTES)[2].address()),
                0
            )
            .is_present()
    );
    assert_eq!(
        Frame(leaf(&store, root, USER_BASE + PAGE_BYTES).address()),
        fixture.low_supervisor
    );

    unmap(&store, root, USER_BASE, USER_BASE + PAGE_BYTES).unwrap();
    assert_eq!(store.freed_frames().len() - freed_before, 1);
    unmap(
        &store,
        root,
        USER_BASE + PAGE_BYTES,
        USER_BASE + 2 * PAGE_BYTES,
    )
    .unwrap();
    assert_eq!(store.freed_frames().len() - freed_before, 1);
    assert_eq!(
        Frame(leaf(&store, root, USER_BASE + PAGE_BYTES).address()),
        fixture.low_supervisor
    );

    unmap(
        &store,
        root,
        USER_HIGH_BASE + PAGE_BYTES,
        USER_HIGH_BASE + 2 * PAGE_BYTES,
    )
    .unwrap();
    assert_eq!(store.freed_frames().len() - freed_before, 2);
    unmap(
        &store,
        root,
        USER_HIGH_BASE + 9 * PAGE_BYTES,
        USER_HIGH_BASE + 10 * PAGE_BYTES,
    )
    .unwrap();
    assert_eq!(store.freed_frames().len() - freed_before, 2);

    assert_eq!(
        unmap(&store, root, USER_BASE + 1, USER_BASE + PAGE_BYTES),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        unmap(&store, root, USER_BASE, USER_BASE),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        unmap(
            &store,
            root,
            USER_LIMIT - PAGE_BYTES,
            USER_HIGH_BASE + PAGE_BYTES
        ),
        Err(KernelError::InvalidArgument)
    );
}

#[test]
fn unmap_rejects_huge_pages() {
    let store = Mock::new(0x100);
    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map_huge(
            VirtAddr::new(USER_HIGH_BASE),
            PhysAddr::new(0x20_0000),
            USER_READ,
        )
        .unwrap();
    let root = builder.root();
    assert_eq!(
        unmap(&store, root, USER_HIGH_BASE, USER_HIGH_BASE + PAGE_BYTES),
        Err(KernelError::NotSupported)
    );
    assert!(store.freed_frames().is_empty());
}

#[test]
fn clear_reports_missing_hierarchy() {
    let store = Mock::new(0x100);
    let empty = PageTableBuilder::new(store.clone(), store.clone())
        .unwrap()
        .root();
    assert_eq!(clear_root(&store, empty), Err(KernelError::NotFound));

    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map(
            VirtAddr::new(0x4000_0000),
            PhysAddr::new(0x20_0000),
            PageFlags::READ,
        )
        .unwrap();
    let root = builder.root();
    assert_eq!(clear_root(&store, root), Err(KernelError::NotFound));
}

#[test]
fn flush_tlb_range_is_a_noop_on_host() {
    flush_tlb_range(USER_BASE, USER_LIMIT);
    flush_tlb_range(USER_HIGH_BASE, USER_HIGH_LIMIT);
    flush_tlb_range(USER_BASE + 1, USER_BASE);
}

fn root_with_high(flags: PageFlags, seed: u8) -> (Mock, Frame, Frame) {
    let store = Mock::new(0x400);
    let low = store.alloc_data(seed.wrapping_add(1));
    let high = store.alloc_data(seed);
    let mut builder = PageTableBuilder::new(store.clone(), store.clone()).unwrap();
    builder
        .map(VirtAddr::new(USER_BASE), low.start(), USER_WRITE)
        .unwrap();
    builder
        .map(
            VirtAddr::new(USER_HIGH_BASE + PAGE_BYTES),
            high.start(),
            flags,
        )
        .unwrap();
    (store, builder.root(), high)
}

#[test]
fn clone_shares_software_shared_high_leaves() {
    let shared = USER_READ.union(PageFlags::SHARED);
    let (store, root, data) = root_with_high(shared, 0x50);
    let address = USER_HIGH_BASE + PAGE_BYTES;
    let parent_leaf = leaf(&store, root, address);

    let child = clone_root(&store, root).unwrap();
    let child_leaf = leaf(&store, child, address);

    assert_eq!(child_leaf.address(), parent_leaf.address());
    assert!(child_leaf.is_shared());
    assert_eq!(Frame(child_leaf.address()), data);
    assert!(!store.freed_frames().contains(&data));
}

#[test]
fn clone_copies_high_prot_none_leaves() {
    let (store, root, data) = root_with_high(PageFlags::NONE, 0x60);
    let address = USER_HIGH_BASE + PAGE_BYTES;
    let parent_leaf = leaf(&store, root, address);
    assert!(!parent_leaf.is_user());

    let child = clone_root(&store, root).unwrap();
    let child_leaf = leaf(&store, child, address);

    assert!(child_leaf.is_present());
    assert!(!child_leaf.is_user());
    assert_ne!(child_leaf.address(), parent_leaf.address());
    assert_eq!(
        store.read_data(Frame(child_leaf.address())),
        store.read_data(data)
    );
}

#[test]
fn clear_skips_shared_cache_pages() {
    let shared = USER_READ.union(PageFlags::SHARED);
    let (store, root, data) = root_with_high(shared, 0x70);

    clear_root(&store, root).unwrap();

    assert!(!store.freed_frames().contains(&data));
}

#[test]
fn clear_frees_high_prot_none_private_pages() {
    let (store, root, data) = root_with_high(PageFlags::NONE, 0x80);

    clear_root(&store, root).unwrap();

    assert!(store.freed_frames().contains(&data));
}

#[test]
fn unmap_clears_shared_without_freeing_and_frees_private() {
    let shared = USER_READ.union(PageFlags::SHARED);
    let (store, root, data) = root_with_high(shared, 0x90);
    let address = USER_HIGH_BASE + PAGE_BYTES;

    unmap(&store, root, address, address + PAGE_BYTES).unwrap();
    assert!(!leaf(&store, root, address).is_present());
    assert!(!store.freed_frames().contains(&data));

    let (private_store, private_root, private_data) = root_with_high(USER_READ, 0x91);
    unmap(&private_store, private_root, address, address + PAGE_BYTES).unwrap();
    assert!(private_store.freed_frames().contains(&private_data));
}

#[test]
fn protect_preserves_the_shared_marker() {
    let shared = USER_READ.union(PageFlags::SHARED);
    let (store, root, data) = root_with_high(shared, 0xA0);
    let address = USER_HIGH_BASE + PAGE_BYTES;
    let before = leaf(&store, root, address);

    protect(&store, root, address, address + PAGE_BYTES, USER_EXEC).unwrap();
    let executable = leaf(&store, root, address);
    assert!(executable.is_shared());
    assert_eq!(executable.address(), before.address());
    assert_eq!(executable.bits() & PageTableEntry::NO_EXECUTE, 0);

    protect(&store, root, address, address + PAGE_BYTES, USER_NONE).unwrap();
    let none = leaf(&store, root, address);
    assert!(none.is_shared());
    assert!(!none.is_user());
    assert_eq!(none.address(), data.start());
}
