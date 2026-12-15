//! Physically contiguous DMA buffers for device drivers.
//!
//! [`DmaBuffer::alloc`] takes `count` contiguous frames from the boot frame
//! allocator. Frame numbers are contiguous, so the backing physical range is
//! contiguous too and can be described to a device.
//!
//! On bare metal the buffer is accessed through the boot identity map, which
//! covers all Conventional RAM. Host builds have no identity map: `alloc` only
//! accounts frames and the accessors return `None` (slices are empty) without
//! touching memory, which keeps allocator and bounds tests runnable.
//!
//! The buffer is zeroed when allocated on bare metal and never freed: there is
//! no frame release path yet, so dropping a buffer leaks its frames. The device
//! may write to the memory at any time, so callers must quiesce it before
//! taking a shared slice and must not hold one across a device hand-off.
//!
//! `DmaBuffer` is `Copy` on purpose (a device descriptor stores the handle by
//! value). Copies refer to the same physical frames, so only one copy may be
//! used for writes at a time.

#[cfg(all(target_arch = "x86_64", not(test)))]
use core::sync::atomic::{Ordering, fence};

use crate::frame::BitmapFrameAllocator;
use crate::mem::{Frame, PAGE_SIZE, PhysAddr};

/// A physically contiguous buffer owned by a device driver.
#[derive(Clone, Copy, Debug)]
pub struct DmaBuffer {
    frame: Frame,
    len: usize,
}

impl DmaBuffer {
    /// Allocate and zero a buffer of `count` contiguous frames.
    ///
    /// Returns `None` when `count` is zero or the allocator has no contiguous
    /// run. The returned buffer owns the frames; they are never returned to
    /// the allocator automatically.
    pub fn alloc(frames: &mut BitmapFrameAllocator, count: usize) -> Option<Self> {
        let frame = frames.alloc_contiguous(count)?;
        // `alloc_contiguous` never exceeds MAX_FRAMES, so the byte length fits
        // in a 64-bit usize.
        let len = count * PAGE_SIZE;
        zero_identity(frame, len);
        Some(Self { frame, len })
    }

    /// Physical address of the first byte.
    pub const fn phys(&self) -> PhysAddr {
        self.frame.start()
    }

    /// Buffer length in bytes.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// First frame of the run.
    pub const fn frame(&self) -> Frame {
        self.frame
    }

    /// Buffers are never empty; `count == 0` is rejected at allocation.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Zero the buffer through the identity map.
#[cfg(all(target_arch = "x86_64", not(test)))]
fn zero_identity(frame: Frame, len: usize) {
    let base = frame.start().get() as *mut u8;
    for offset in 0..len {
        // SAFETY: the identity map covers all Conventional RAM and the
        // allocator only returns frames above the reserved low 1 MiB, so
        // `[base, base + len)` is valid writable RAM owned by this buffer.
        unsafe {
            core::ptr::write_volatile(base.add(offset), 0);
        }
    }
    fence(Ordering::SeqCst);
}

/// Host builds do not touch physical memory.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
fn zero_identity(_frame: Frame, _len: usize) {}

#[cfg(all(target_arch = "x86_64", not(test)))]
impl DmaBuffer {
    fn base(&self) -> *mut u8 {
        self.frame.start().get() as *mut u8
    }

    /// Immutable view of the whole buffer.
    ///
    /// The caller must ensure the device is not writing to the buffer for the
    /// lifetime of the returned reference. The copy is not volatile.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the identity map covers the contiguous run of Conventional
        // frames owned by this buffer, and `len` was derived from its frame
        // count. The caller upholds the no-concurrent-device-write contract.
        unsafe { core::slice::from_raw_parts(self.base(), self.len) }
    }

    /// Mutable view of the whole buffer.
    ///
    /// The caller must ensure the device is not reading or writing the buffer
    /// for the lifetime of the returned reference. Copies of a `DmaBuffer`
    /// alias the same frames.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_slice`; `&mut self` gives exclusive access and the
        // caller upholds the no-concurrent-device-access contract.
        unsafe { core::slice::from_raw_parts_mut(self.base(), self.len) }
    }

    /// Read one byte at `offset`, or `None` when out of bounds.
    pub fn read_u8(&self, offset: usize) -> Option<u8> {
        if offset >= self.len {
            return None;
        }
        fence(Ordering::SeqCst);
        // SAFETY: the bounds check above keeps the pointer inside the buffer,
        // which the identity map backs with valid RAM.
        let value = unsafe { core::ptr::read_volatile(self.base().add(offset)) };
        fence(Ordering::SeqCst);
        Some(value)
    }

    /// Read a little-endian 16-bit word at `offset`.
    ///
    /// An aligned word is fetched with one volatile 16-bit load so a device
    /// writing it cannot tear the read into a mix of the old and new values.
    /// The virtio used-ring index is polled this way: two byte loads could
    /// observe the old low byte with the new high byte and desynchronize the
    /// driver from the device. The hot aligned path deliberately issues no
    /// fence per poll: callers must order the observation with an
    /// acquire/SeqCst fence only after they see the index change (or after the
    /// polling loop), keeping millions of idle iterations free of `mfence`.
    /// Unaligned offsets fall back to two volatile byte loads with fences.
    pub fn read_u16(&self, offset: usize) -> Option<u16> {
        let end = offset.checked_add(2)?;
        if end > self.len {
            return None;
        }
        if (self.base() as usize + offset).is_multiple_of(core::mem::align_of::<u16>()) {
            // SAFETY: the bounds check above keeps the two-byte range inside
            // the buffer, the address is aligned for `u16`, and the identity
            // map backs the buffer with valid RAM. The volatile load is not
            // split by the compiler and cannot tear an aligned 16-bit store.
            let value = unsafe { core::ptr::read_volatile(self.base().add(offset).cast::<u16>()) };
            return Some(u16::from_le(value));
        }
        let mut bytes = [0u8; 2];
        self.read_bytes(offset, &mut bytes)?;
        Some(u16::from_le_bytes(bytes))
    }

    /// Read a little-endian 32-bit word at `offset`.
    pub fn read_u32(&self, offset: usize) -> Option<u32> {
        let mut bytes = [0u8; 4];
        self.read_bytes(offset, &mut bytes)?;
        Some(u32::from_le_bytes(bytes))
    }

    /// Write one byte at `offset`, or `None` when out of bounds.
    pub fn write_u8(&mut self, offset: usize, value: u8) -> Option<()> {
        self.write_bytes(offset, &[value])
    }

    /// Write a little-endian 16-bit word at `offset`.
    pub fn write_u16(&mut self, offset: usize, value: u16) -> Option<()> {
        self.write_bytes(offset, &value.to_le_bytes())
    }

    /// Write a little-endian 32-bit word at `offset`.
    pub fn write_u32(&mut self, offset: usize, value: u32) -> Option<()> {
        self.write_bytes(offset, &value.to_le_bytes())
    }

    /// Copy `data` into the buffer at `offset`.
    pub fn copy_in(&mut self, offset: usize, data: &[u8]) -> Option<()> {
        self.write_bytes(offset, data)
    }

    /// Copy the buffer range at `offset` into `data`.
    pub fn copy_out(&self, offset: usize, data: &mut [u8]) -> Option<()> {
        self.read_bytes(offset, data)
    }

    /// Volatile read of `data.len()` bytes at `offset`.
    pub fn read_bytes(&self, offset: usize, data: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(data.len())?;
        if end > self.len {
            return None;
        }
        fence(Ordering::SeqCst);
        for (index, byte) in data.iter_mut().enumerate() {
            // SAFETY: `offset + index` is inside the buffer for every element,
            // and the identity map backs the buffer with valid RAM.
            *byte = unsafe { core::ptr::read_volatile(self.base().add(offset + index)) };
        }
        fence(Ordering::SeqCst);
        Some(())
    }

    /// Volatile write of `data` at `offset`.
    pub fn write_bytes(&mut self, offset: usize, data: &[u8]) -> Option<()> {
        let end = offset.checked_add(data.len())?;
        if end > self.len {
            return None;
        }
        fence(Ordering::SeqCst);
        for (index, byte) in data.iter().copied().enumerate() {
            // SAFETY: `offset + index` is inside the buffer for every element,
            // and the identity map backs the buffer with valid writable RAM.
            unsafe {
                core::ptr::write_volatile(self.base().add(offset + index), byte);
            }
        }
        fence(Ordering::SeqCst);
        Some(())
    }
}

#[cfg(not(all(target_arch = "x86_64", not(test))))]
impl DmaBuffer {
    /// Host builds cannot access physical memory; the view is empty.
    pub fn as_slice(&self) -> &[u8] {
        &[]
    }

    /// Host builds cannot access physical memory; the view is empty.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut []
    }

    /// Host builds cannot access physical memory.
    pub fn read_u8(&self, _offset: usize) -> Option<u8> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn read_u16(&self, _offset: usize) -> Option<u16> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn read_u32(&self, _offset: usize) -> Option<u32> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn write_u8(&mut self, _offset: usize, _value: u8) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn write_u16(&mut self, _offset: usize, _value: u16) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn write_u32(&mut self, _offset: usize, _value: u32) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn copy_in(&mut self, _offset: usize, _data: &[u8]) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn copy_out(&self, _offset: usize, _data: &mut [u8]) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn read_bytes(&self, _offset: usize, _data: &mut [u8]) -> Option<()> {
        None
    }

    /// Host builds cannot access physical memory.
    pub fn write_bytes(&mut self, _offset: usize, _data: &[u8]) -> Option<()> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel_boot::{MemoryKind, MemoryRegion};

    fn allocator(frames: u64) -> BitmapFrameAllocator {
        let regions = [MemoryRegion {
            start: 0x10_0000,
            len: frames * PAGE_SIZE as u64,
            kind: MemoryKind::Conventional,
        }];
        let mut allocator = BitmapFrameAllocator::new();
        allocator.init(&regions).unwrap();
        allocator
    }

    #[test]
    fn alloc_returns_contiguous_metadata() {
        let mut frames = allocator(8);
        let free = frames.free_frames();

        let buffer = DmaBuffer::alloc(&mut frames, 3).unwrap();

        assert_eq!(buffer.frame().number(), 0x100);
        assert_eq!(buffer.phys(), PhysAddr::new(0x10_0000));
        assert_eq!(buffer.len(), 3 * PAGE_SIZE);
        assert!(!buffer.is_empty());
        assert_eq!(frames.free_frames(), free - 3);
    }

    #[test]
    fn alloc_rejects_zero_and_exhaustion() {
        let mut frames = allocator(2);

        assert!(DmaBuffer::alloc(&mut frames, 0).is_none());
        assert!(DmaBuffer::alloc(&mut frames, 3).is_none());
        assert_eq!(frames.free_frames(), 2);

        let buffer = DmaBuffer::alloc(&mut frames, 2).unwrap();
        assert_eq!(buffer.len(), 2 * PAGE_SIZE);
        assert_eq!(frames.free_frames(), 0);
        assert!(DmaBuffer::alloc(&mut frames, 1).is_none());
    }

    #[test]
    fn host_slices_are_empty_and_do_not_touch_memory() {
        let mut frames = allocator(2);
        let mut buffer = DmaBuffer::alloc(&mut frames, 1).unwrap();

        assert!(buffer.as_slice().is_empty());
        assert!(buffer.as_mut_slice().is_empty());
    }

    #[test]
    fn host_access_reports_unavailable() {
        let mut frames = allocator(2);
        let mut buffer = DmaBuffer::alloc(&mut frames, 1).unwrap();
        let len = buffer.len();
        let data = [1u8, 2, 3, 4];
        let mut out = [0u8; 4];

        assert_eq!(buffer.read_u8(0), None);
        assert_eq!(buffer.read_u16(0), None);
        assert_eq!(buffer.read_u32(0), None);
        assert_eq!(buffer.write_u8(0, 0xaa), None);
        assert_eq!(buffer.write_u16(0, 0xbbbb), None);
        assert_eq!(buffer.write_u32(0, 0xcccc_cccc), None);
        assert_eq!(buffer.copy_in(0, &data), None);
        assert_eq!(buffer.copy_out(0, &mut out), None);
        assert_eq!(buffer.read_bytes(0, &mut out), None);
        assert_eq!(buffer.write_bytes(0, &data), None);
        assert_eq!(out, [0u8; 4]);

        // Out-of-bounds offsets are also rejected, including overflow.
        assert_eq!(buffer.read_u8(len), None);
        assert_eq!(buffer.read_u16(len - 1), None);
        assert_eq!(buffer.read_u32(len - 3), None);
        assert_eq!(buffer.write_u8(len, 1), None);
        assert_eq!(buffer.write_u16(len - 1, 1), None);
        assert_eq!(buffer.write_u32(len - 3, 1), None);
        assert_eq!(buffer.copy_in(len - 3, &data), None);
        assert_eq!(buffer.copy_out(len - 3, &mut out), None);
        assert_eq!(buffer.copy_in(usize::MAX, &data), None);
        assert_eq!(buffer.copy_out(usize::MAX, &mut out), None);
    }
}
