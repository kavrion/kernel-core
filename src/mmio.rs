//! Validated memory-mapped I/O windows (F4.1).
//!
//! [`MmioRegion`] validates a physical range, claims it exclusively in a
//! bounded global registry and exposes volatile 8/16/32/64-bit and slice
//! access behind safe methods. Claims are byte-exact; the mapper rounds the
//! mapping outwards to whole pages and preserves the offset inside the first
//! page. The only `unsafe` operations are the raw
//! volatile loads and stores, each guarded by a bounds/alignment check and a
//! `// SAFETY:` comment.
//!
//! Kernel mappings are supplied through the [`MmioMapper`] seam: `kernel`
//! implements it with its active page tables and passes it to
//! [`MmioRegion::map`]. Host tests use `MmioRegion::test_buffer` instead,
//! which backs the window with a heap buffer and never touches physical
//! memory.
//!
//! Limits: one claim is released when the region is dropped, but the page
//! tables are not unmapped (the mapper owns the mapping lifetime). There is no
//! IOMMU, no cache-attribute change after mapping and no support for user
//! mappings.

use core::cell::Cell;
use core::marker::PhantomData;
use core::sync::atomic::{Ordering, fence};

use crate::mem::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::sync::SpinLock;
use crate::{KernelError, KernelResult};

/// Maximum number of simultaneously claimed physical MMIO ranges.
pub const MAX_MMIO_CLAIMS: usize = 32;

/// Default page flags for device registers: supervisor read/write, uncached.
pub const DEFAULT_MMIO_FLAGS: PageFlags = PageFlags::READ
    .union(PageFlags::WRITE)
    .union(PageFlags::CACHE_DISABLE);

const PAGE_BYTES: u64 = PAGE_SIZE as u64;
const PAGE_MASK: u64 = PAGE_BYTES - 1;

/// One exclusively claimed physical byte range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClaimRange {
    start: u64,
    end: u64,
}

impl ClaimRange {
    const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Bounded registry of claimed MMIO ranges.
struct ClaimTable {
    entries: [Option<ClaimRange>; MAX_MMIO_CLAIMS],
}

impl ClaimTable {
    const fn new() -> Self {
        Self {
            entries: [None; MAX_MMIO_CLAIMS],
        }
    }

    fn claim(&mut self, range: ClaimRange) -> KernelResult<()> {
        if self
            .entries
            .iter()
            .flatten()
            .any(|existing| existing.overlaps(range))
        {
            return Err(KernelError::Busy);
        }
        for slot in &mut self.entries {
            if slot.is_none() {
                *slot = Some(range);
                return Ok(());
            }
        }
        Err(KernelError::NoMemory)
    }

    fn release(&mut self, range: ClaimRange) {
        for slot in &mut self.entries {
            if *slot == Some(range) {
                *slot = None;
                return;
            }
        }
    }
}

static CLAIMS: SpinLock<ClaimTable> = SpinLock::new(ClaimTable::new());

/// Translation of a page-aligned physical MMIO range into kernel memory.
///
/// # Safety
///
/// Implementations must install a supervisor-only, writable, non-executable
/// mapping for exactly `phys..phys + len` (a whole number of pages) and return
/// its page-aligned virtual base. The returned mapping must stay valid until
/// the caller unmaps it, and no other live [`MmioRegion`] may cover the same
/// physical bytes with incompatible cache attributes.
pub unsafe trait MmioMapper {
    /// Map `len` bytes starting at the page-aligned `phys`.
    fn map_mmio(&mut self, phys: PhysAddr, len: u64, flags: PageFlags) -> KernelResult<VirtAddr>;

    /// Remove a mapping previously returned by [`MmioMapper::map_mmio`].
    ///
    /// The default reports `NotSupported`; transports do not require unmapping
    /// to be implemented.
    fn unmap_mmio(&mut self, virt: VirtAddr, len: u64) -> KernelResult<()> {
        let _ = (virt, len);
        Err(KernelError::NotSupported)
    }
}

/// Safe MMIO access contract shared by real windows and host mocks.
pub trait MmioAccess {
    /// Window length in bytes.
    fn len(&self) -> u64;

    /// Whether the window has no accessible bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn read_u8(&self, offset: usize) -> KernelResult<u8>;
    fn read_u16(&self, offset: usize) -> KernelResult<u16>;
    fn read_u32(&self, offset: usize) -> KernelResult<u32>;
    fn read_u64(&self, offset: usize) -> KernelResult<u64>;
    fn read_slice(&self, offset: usize, out: &mut [u8]) -> KernelResult<()>;

    fn write_u8(&mut self, offset: usize, value: u8) -> KernelResult<()>;
    fn write_u16(&mut self, offset: usize, value: u16) -> KernelResult<()>;
    fn write_u32(&mut self, offset: usize, value: u32) -> KernelResult<()>;
    fn write_u64(&mut self, offset: usize, value: u64) -> KernelResult<()>;
    fn write_slice(&mut self, offset: usize, data: &[u8]) -> KernelResult<()>;
}

#[derive(Debug)]
enum Backing {
    Mapped,
    #[cfg(any(test, feature = "host-test"))]
    TestBuffer {
        /// `u64` words keep the test window at least 8-byte aligned.
        words: alloc::boxed::Box<[u64]>,
    },
}

/// A claimed, validated, volatile-accessible MMIO window.
///
/// The region is `Send` but deliberately not `Sync`: concurrent register
/// reads through `&self` are a driver policy decision, so sharing across
/// threads requires an external lock (`SpinLock<MmioRegion>`).
#[derive(Debug)]
pub struct MmioRegion {
    phys: PhysAddr,
    len: u64,
    base: u64,
    claim: ClaimRange,
    /// Owns the host-test buffer; only inspected by the test accessors.
    #[allow(dead_code)]
    backing: Backing,
    not_sync: PhantomData<Cell<()>>,
}

impl MmioRegion {
    /// Map and claim `phys..phys + len` with [`DEFAULT_MMIO_FLAGS`].
    pub fn map<M: MmioMapper>(mapper: &mut M, phys: PhysAddr, len: u64) -> KernelResult<Self> {
        Self::map_with_flags(mapper, phys, len, DEFAULT_MMIO_FLAGS)
    }

    /// Map and claim `phys..phys + len` with explicit page flags.
    ///
    /// `flags` must be supervisor read/write, must not be executable and must
    /// not request user access. The claim covers the exact byte range; the
    /// mapper receives the page-rounded mapping range and the offset inside
    /// the first page is preserved in [`MmioRegion::base`].
    pub fn map_with_flags<M: MmioMapper>(
        mapper: &mut M,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> KernelResult<Self> {
        validate_flags(flags)?;
        let claim = exact_claim(phys, len)?;
        let page_offset = phys.get() & PAGE_MASK;
        let map_start = phys.get() - page_offset;
        let map_end = claim
            .end
            .checked_add(PAGE_MASK)
            .ok_or(KernelError::InvalidArgument)?
            & !PAGE_MASK;
        let map_len = map_end - map_start;
        CLAIMS.lock().claim(claim)?;

        let mapped = match mapper.map_mmio(PhysAddr::new(map_start), map_len, flags) {
            Ok(mapped) => mapped,
            Err(error) => {
                CLAIMS.lock().release(claim);
                return Err(error);
            }
        };
        let base = match checked_virtual(mapped, page_offset, len) {
            Ok(base) => base,
            Err(error) => {
                CLAIMS.lock().release(claim);
                return Err(error);
            }
        };

        Ok(Self {
            phys,
            len,
            base,
            claim,
            backing: Backing::Mapped,
            not_sync: PhantomData,
        })
    }

    /// Build a host-test window backed by a zeroed heap buffer.
    ///
    /// The physical range is claimed exactly like a real region so uniqueness
    /// logic can be tested, but no physical memory is touched. The buffer is
    /// only available in `cfg(test)` builds or with the `host-test` feature
    /// (enabled by `kernel-drivers` dev-dependencies).
    #[cfg(any(test, feature = "host-test"))]
    pub fn test_buffer(phys: PhysAddr, len: usize) -> KernelResult<Self> {
        if len == 0 {
            return Err(KernelError::InvalidArgument);
        }
        let buffer = alloc::vec![0u8; len];
        Self::with_test_buffer(phys, buffer)
    }

    /// Build a host-test window with `data` copied into its backing buffer.
    #[cfg(any(test, feature = "host-test"))]
    pub fn test_buffer_with(phys: PhysAddr, data: &[u8]) -> KernelResult<Self> {
        if data.is_empty() {
            return Err(KernelError::InvalidArgument);
        }
        let buffer = alloc::vec::Vec::from(data);
        Self::with_test_buffer(phys, buffer)
    }

    #[cfg(any(test, feature = "host-test"))]
    fn with_test_buffer(phys: PhysAddr, buffer: alloc::vec::Vec<u8>) -> KernelResult<Self> {
        let len = buffer.len() as u64;
        let claim = exact_claim(phys, len)?;
        CLAIMS.lock().claim(claim)?;
        let mut storage = alloc::vec![0u64; buffer.len().div_ceil(8)];
        for (index, chunk) in buffer.chunks(8).enumerate() {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            storage[index] = u64::from_ne_bytes(word);
        }
        let words = storage.into_boxed_slice();
        let base = words.as_ptr() as u64;
        Ok(Self {
            phys,
            len,
            base,
            claim,
            backing: Backing::TestBuffer { words },
            not_sync: PhantomData,
        })
    }

    /// Physical base passed to the constructor.
    pub const fn phys(&self) -> PhysAddr {
        self.phys
    }

    /// Accessible length in bytes.
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Regions are never empty; `len == 0` is rejected at construction.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Virtual base of byte zero (not necessarily page-aligned).
    pub const fn base(&self) -> VirtAddr {
        VirtAddr::new(self.base)
    }

    /// Exclusive physical end address.
    pub const fn end_phys(&self) -> u64 {
        self.phys.get().saturating_add(self.len)
    }

    /// Host-test backing bytes; empty for real mappings.
    #[cfg(any(test, feature = "host-test"))]
    pub fn test_bytes(&self) -> &[u8] {
        match &self.backing {
            Backing::TestBuffer { words } => {
                let len = self.len as usize;
                // SAFETY: `words` owns at least `len` bytes, `u64` has no
                // padding and every bit pattern is a valid `u8`; alignment 1
                // is weaker than the 8-byte alignment of the allocation.
                unsafe { core::slice::from_raw_parts(words.as_ptr().cast::<u8>(), len) }
            }
            Backing::Mapped => &[],
        }
    }

    /// Mutable host-test backing bytes; empty for real mappings.
    #[cfg(any(test, feature = "host-test"))]
    pub fn test_bytes_mut(&mut self) -> &mut [u8] {
        match &mut self.backing {
            Backing::TestBuffer { words } => {
                let len = self.len as usize;
                // SAFETY: `&mut self` gives exclusive access to `words`, which
                // owns at least `len` bytes; as in `test_bytes`.
                unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), len) }
            }
            Backing::Mapped => &mut [],
        }
    }

    /// Bounds and absolute-alignment check, returning the absolute address.
    fn address(&self, offset: usize, width: usize, alignment: usize) -> KernelResult<u64> {
        let offset = u64::try_from(offset).map_err(|_| KernelError::InvalidArgument)?;
        let end = offset
            .checked_add(u64::try_from(width).map_err(|_| KernelError::InvalidArgument)?)
            .ok_or(KernelError::InvalidArgument)?;
        if end > self.len {
            return Err(KernelError::InvalidArgument);
        }
        let address = self
            .base
            .checked_add(offset)
            .ok_or(KernelError::InvalidArgument)?;
        let alignment = alignment as u64;
        if alignment > 1 && !address.is_multiple_of(alignment) {
            return Err(KernelError::InvalidArgument);
        }
        Ok(address)
    }

    fn pointer(address: u64) -> *mut u8 {
        address as *mut u8
    }

    pub fn read_u8(&self, offset: usize) -> KernelResult<u8> {
        let address = self.address(offset, 1, 1)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` passed the bounds check, so it lies inside the
        // mapping or test buffer owned by this region for at least one byte.
        let value = unsafe { core::ptr::read_volatile(Self::pointer(address)) };
        fence(Ordering::SeqCst);
        Ok(value)
    }

    pub fn read_u16(&self, offset: usize) -> KernelResult<u16> {
        let address = self.address(offset, 2, 2)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is two-byte aligned and inside the region; the
        // mapping contract guarantees device memory is valid for `len` bytes.
        let value = unsafe { core::ptr::read_volatile(Self::pointer(address).cast::<u16>()) };
        fence(Ordering::SeqCst);
        Ok(u16::from_le(value))
    }

    pub fn read_u32(&self, offset: usize) -> KernelResult<u32> {
        let address = self.address(offset, 4, 4)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is four-byte aligned and inside the region; the
        // mapping contract guarantees device memory is valid for `len` bytes.
        let value = unsafe { core::ptr::read_volatile(Self::pointer(address).cast::<u32>()) };
        fence(Ordering::SeqCst);
        Ok(u32::from_le(value))
    }

    pub fn read_u64(&self, offset: usize) -> KernelResult<u64> {
        let address = self.address(offset, 8, 8)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is eight-byte aligned and inside the region; the
        // mapping contract guarantees device memory is valid for `len` bytes.
        let value = unsafe { core::ptr::read_volatile(Self::pointer(address).cast::<u64>()) };
        fence(Ordering::SeqCst);
        Ok(u64::from_le(value))
    }

    pub fn write_u8(&mut self, offset: usize, value: u8) -> KernelResult<()> {
        let address = self.address(offset, 1, 1)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` passed the bounds check and lies inside the
        // writable mapping/test buffer owned by this region.
        unsafe { core::ptr::write_volatile(Self::pointer(address), value) };
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn write_u16(&mut self, offset: usize, value: u16) -> KernelResult<()> {
        let address = self.address(offset, 2, 2)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is two-byte aligned and inside the region; the
        // mapping contract guarantees writable device memory for `len` bytes.
        unsafe {
            core::ptr::write_volatile(Self::pointer(address).cast::<u16>(), value.to_le());
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn write_u32(&mut self, offset: usize, value: u32) -> KernelResult<()> {
        let address = self.address(offset, 4, 4)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is four-byte aligned and inside the region; the
        // mapping contract guarantees writable device memory for `len` bytes.
        unsafe {
            core::ptr::write_volatile(Self::pointer(address).cast::<u32>(), value.to_le());
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn write_u64(&mut self, offset: usize, value: u64) -> KernelResult<()> {
        let address = self.address(offset, 8, 8)?;
        fence(Ordering::SeqCst);
        // SAFETY: `address` is eight-byte aligned and inside the region; the
        // mapping contract guarantees writable device memory for `len` bytes.
        unsafe {
            core::ptr::write_volatile(Self::pointer(address).cast::<u64>(), value.to_le());
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Volatile byte copy out of the region.
    pub fn read_slice(&self, offset: usize, out: &mut [u8]) -> KernelResult<()> {
        let address = self.address(offset, out.len(), 1)?;
        fence(Ordering::SeqCst);
        for (index, byte) in out.iter_mut().enumerate() {
            // SAFETY: the range check above proves `address + index` is inside
            // the region for every byte of `out`.
            *byte = unsafe { core::ptr::read_volatile(Self::pointer(address).add(index)) };
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Volatile byte copy into the region.
    pub fn write_slice(&mut self, offset: usize, data: &[u8]) -> KernelResult<()> {
        let address = self.address(offset, data.len(), 1)?;
        fence(Ordering::SeqCst);
        for (index, byte) in data.iter().copied().enumerate() {
            // SAFETY: the range check above proves `address + index` is inside
            // the writable region for every byte of `data`.
            unsafe {
                core::ptr::write_volatile(Self::pointer(address).add(index), byte);
            }
        }
        fence(Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for MmioRegion {
    fn drop(&mut self) {
        CLAIMS.lock().release(self.claim);
    }
}

impl MmioAccess for MmioRegion {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_u8(&self, offset: usize) -> KernelResult<u8> {
        MmioRegion::read_u8(self, offset)
    }

    fn read_u16(&self, offset: usize) -> KernelResult<u16> {
        MmioRegion::read_u16(self, offset)
    }

    fn read_u32(&self, offset: usize) -> KernelResult<u32> {
        MmioRegion::read_u32(self, offset)
    }

    fn read_u64(&self, offset: usize) -> KernelResult<u64> {
        MmioRegion::read_u64(self, offset)
    }

    fn read_slice(&self, offset: usize, out: &mut [u8]) -> KernelResult<()> {
        MmioRegion::read_slice(self, offset, out)
    }

    fn write_u8(&mut self, offset: usize, value: u8) -> KernelResult<()> {
        MmioRegion::write_u8(self, offset, value)
    }

    fn write_u16(&mut self, offset: usize, value: u16) -> KernelResult<()> {
        MmioRegion::write_u16(self, offset, value)
    }

    fn write_u32(&mut self, offset: usize, value: u32) -> KernelResult<()> {
        MmioRegion::write_u32(self, offset, value)
    }

    fn write_u64(&mut self, offset: usize, value: u64) -> KernelResult<()> {
        MmioRegion::write_u64(self, offset, value)
    }

    fn write_slice(&mut self, offset: usize, data: &[u8]) -> KernelResult<()> {
        MmioRegion::write_slice(self, offset, data)
    }
}

fn validate_flags(flags: PageFlags) -> KernelResult<()> {
    if !flags.contains(PageFlags::READ)
        || !flags.contains(PageFlags::WRITE)
        || flags.contains(PageFlags::EXEC)
        || flags.contains(PageFlags::USER)
        || flags.is_wx()
    {
        return Err(KernelError::InvalidArgument);
    }
    Ok(())
}

fn exact_claim(phys: PhysAddr, len: u64) -> KernelResult<ClaimRange> {
    if len == 0 || phys.get() == 0 {
        return Err(KernelError::InvalidArgument);
    }
    let end = phys
        .get()
        .checked_add(len)
        .ok_or(KernelError::InvalidArgument)?;
    Ok(ClaimRange {
        start: phys.get(),
        end,
    })
}

fn checked_virtual(mapped: VirtAddr, page_offset: u64, len: u64) -> KernelResult<u64> {
    if !mapped.get().is_multiple_of(PAGE_BYTES) {
        return Err(KernelError::InvalidArgument);
    }
    let base = mapped
        .get()
        .checked_add(page_offset)
        .ok_or(KernelError::InvalidArgument)?;
    let last = base
        .checked_add(len)
        .and_then(|end| end.checked_sub(1))
        .ok_or(KernelError::InvalidArgument)?;
    if !VirtAddr::new(base).is_kernel() || !VirtAddr::new(last).is_kernel() {
        return Err(KernelError::InvalidArgument);
    }
    Ok(base)
}

#[cfg(test)]
#[path = "mmio_tests.rs"]
mod tests;
