//! Host tests for [`crate::mmio`].

use super::*;
use crate::paging::DIRECT_MAP_BASE;
use core::sync::atomic::{AtomicU64, Ordering};

static NEXT_PHYS: AtomicU64 = AtomicU64::new(0x4000_0000);

fn test_phys() -> PhysAddr {
    PhysAddr::new(NEXT_PHYS.fetch_add(0x10_0000, Ordering::Relaxed))
}

struct FakeMapper {
    calls: usize,
    last_phys: u64,
    last_len: u64,
    last_flags: PageFlags,
    virt: VirtAddr,
    fail: bool,
}

impl FakeMapper {
    fn new(virt: VirtAddr) -> Self {
        Self {
            calls: 0,
            last_phys: 0,
            last_len: 0,
            last_flags: PageFlags::NONE,
            virt,
            fail: false,
        }
    }
}

// SAFETY: the test never dereferences the returned mapping; it either
// inspects the region metadata or drops it immediately.
unsafe impl MmioMapper for FakeMapper {
    fn map_mmio(&mut self, phys: PhysAddr, len: u64, flags: PageFlags) -> KernelResult<VirtAddr> {
        self.calls += 1;
        self.last_phys = phys.get();
        self.last_len = len;
        self.last_flags = flags;
        if self.fail {
            return Err(KernelError::Busy);
        }
        Ok(self.virt)
    }
}

#[test]
fn test_buffer_reads_and_writes_all_widths() {
    let phys = test_phys();
    let mut region = MmioRegion::test_buffer(phys, 0x100).unwrap();
    assert_eq!(region.phys(), phys);
    assert_eq!(region.len(), 0x100);
    assert!(!region.is_empty());

    region.write_u8(0, 0xab).unwrap();
    region.write_u16(2, 0x1234).unwrap();
    region.write_u32(4, 0xdead_beef).unwrap();
    region.write_u64(8, 0x0123_4567_89ab_cdef).unwrap();
    assert_eq!(region.read_u8(0), Ok(0xab));
    assert_eq!(region.read_u16(2), Ok(0x1234));
    assert_eq!(region.read_u32(4), Ok(0xdead_beef));
    assert_eq!(region.read_u64(8), Ok(0x0123_4567_89ab_cdef));

    region.write_slice(0x20, &[1, 2, 3, 4]).unwrap();
    let mut out = [0u8; 4];
    region.read_slice(0x20, &mut out).unwrap();
    assert_eq!(out, [1, 2, 3, 4]);
    assert_eq!(region.test_bytes()[0x20], 1);
}

#[test]
fn test_buffer_can_be_seeded_and_inspected() {
    let mut region = MmioRegion::test_buffer_with(test_phys(), &[0x11, 0x22, 0x33]).unwrap();
    assert_eq!(region.read_u8(1), Ok(0x22));
    region.test_bytes_mut()[1] = 0x44;
    assert_eq!(region.read_u8(1), Ok(0x44));
}

#[test]
fn access_rejects_bounds_and_alignment() {
    let mut region = MmioRegion::test_buffer(test_phys(), 16).unwrap();
    assert_eq!(region.read_u8(16), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u16(15), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u32(13), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u64(9), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u16(1), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u32(2), Err(KernelError::InvalidArgument));
    assert_eq!(region.read_u64(4), Err(KernelError::InvalidArgument));
    assert_eq!(region.write_u32(14, 0), Err(KernelError::InvalidArgument));
    let mut out = [0u8; 4];
    assert_eq!(
        region.read_slice(14, &mut out),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        region.write_slice(14, &[0; 4]),
        Err(KernelError::InvalidArgument)
    );
    assert_eq!(
        region.read_u8(usize::MAX),
        Err(KernelError::InvalidArgument)
    );
}

#[test]
fn overlapping_claims_are_rejected_until_release() {
    let phys = test_phys();
    let first = MmioRegion::test_buffer(phys, 0x100).unwrap();
    assert_eq!(
        MmioRegion::test_buffer(phys, 0x100).err(),
        Some(KernelError::Busy)
    );
    drop(first);
    assert!(MmioRegion::test_buffer(phys, 0x100).is_ok());
}

#[test]
fn map_rounds_pages_and_preserves_the_offset() {
    let phys = PhysAddr::new(0x1234_5004);
    let virt = VirtAddr::new(DIRECT_MAP_BASE + 0x1234_5000);
    let mut mapper = FakeMapper::new(virt);
    let region = MmioRegion::map(&mut mapper, phys, 0x20).unwrap();

    assert_eq!(mapper.calls, 1);
    assert_eq!(mapper.last_phys, 0x1234_5000);
    assert_eq!(mapper.last_len, 0x1000);
    assert_eq!(mapper.last_flags, DEFAULT_MMIO_FLAGS);
    assert_eq!(region.phys(), phys);
    assert_eq!(region.base().get(), DIRECT_MAP_BASE + 0x1234_5004);
    assert_eq!(region.end_phys(), 0x1234_5024);
}

#[test]
fn map_rejects_invalid_arguments_before_calling_the_mapper() {
    let mut mapper = FakeMapper::new(VirtAddr::new(DIRECT_MAP_BASE));
    assert_eq!(
        MmioRegion::map(&mut mapper, PhysAddr::new(0x1000), 0).err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        MmioRegion::map(&mut mapper, PhysAddr::new(0), 0x1000).err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(
        MmioRegion::map(&mut mapper, PhysAddr::new(u64::MAX), 2).err(),
        Some(KernelError::InvalidArgument)
    );
    let exec = DEFAULT_MMIO_FLAGS.union(PageFlags::EXEC);
    assert_eq!(
        MmioRegion::map_with_flags(&mut mapper, PhysAddr::new(0x1000), 0x1000, exec).err(),
        Some(KernelError::InvalidArgument)
    );
    let user = DEFAULT_MMIO_FLAGS.union(PageFlags::USER);
    assert_eq!(
        MmioRegion::map_with_flags(&mut mapper, PhysAddr::new(0x1000), 0x1000, user).err(),
        Some(KernelError::InvalidArgument)
    );
    let read_only = PageFlags::READ;
    assert_eq!(
        MmioRegion::map_with_flags(&mut mapper, PhysAddr::new(0x1000), 0x1000, read_only).err(),
        Some(KernelError::InvalidArgument)
    );
    assert_eq!(mapper.calls, 0);
}

#[test]
fn failed_or_non_kernel_mapping_releases_the_claim() {
    let phys = test_phys();
    let mut failing = FakeMapper::new(VirtAddr::new(DIRECT_MAP_BASE));
    failing.fail = true;
    assert_eq!(
        MmioRegion::map(&mut failing, phys, 0x1000).err(),
        Some(KernelError::Busy)
    );
    assert!(MmioRegion::test_buffer(phys, 0x1000).is_ok());

    let phys = test_phys();
    let mut misaligned = FakeMapper::new(VirtAddr::new(DIRECT_MAP_BASE + 1));
    assert_eq!(
        MmioRegion::map(&mut misaligned, phys, 0x1000).err(),
        Some(KernelError::InvalidArgument)
    );
    assert!(MmioRegion::test_buffer(phys, 0x1000).is_ok());

    let phys = test_phys();
    let mut user = FakeMapper::new(VirtAddr::new(0x1000));
    assert_eq!(
        MmioRegion::map(&mut user, phys, 0x1000).err(),
        Some(KernelError::InvalidArgument)
    );
    assert!(MmioRegion::test_buffer(phys, 0x1000).is_ok());
}

#[test]
fn trait_access_matches_the_inherent_methods() {
    let mut region = MmioRegion::test_buffer(test_phys(), 8).unwrap();
    MmioAccess::write_u32(&mut region, 0, 0x1122_3344).unwrap();
    assert_eq!(MmioAccess::read_u32(&region, 0), Ok(0x1122_3344));
    assert_eq!(MmioAccess::len(&region), 8);
    assert!(!MmioAccess::is_empty(&region));
}
