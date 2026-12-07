//! Physical frame allocator built from the UEFI memory map.
//!
//! This is the F0.1 allocator: a bitmap over 4 KiB frames with a rolling
//! next-fit hint. It is deliberately simple and audit-friendly; a buddy
//! allocator can replace it in F1 without changing the boot contract.

use kernel_boot::{MemoryKind, MemoryRegion};

use crate::mem::{Frame, PAGE_SIZE};
use crate::{KernelError, KernelResult};

/// Maximum physical frames tracked (16 GiB at 4 KiB).
pub const MAX_FRAMES: usize = 1 << 22;
const WORDS: usize = MAX_FRAMES / 64;
/// Keep the first 1 MiB reserved (IVT, BIOS, VGA, firmware).
const RESERVED_LOW_PAGES: usize = 256;

/// Bitmap-based physical frame allocator.
pub struct BitmapFrameAllocator {
    used: [u64; WORDS],
    free_frames: usize,
    hint: usize,
    initialized: bool,
}

impl BitmapFrameAllocator {
    pub const fn new() -> Self {
        Self {
            used: [u64::MAX; WORDS],
            free_frames: 0,
            hint: RESERVED_LOW_PAGES,
            initialized: false,
        }
    }

    /// Initialize from the boot memory map. All regions except `Conventional`
    /// stay used; the low 1 MiB is always reserved.
    pub fn init(&mut self, regions: &[MemoryRegion]) -> KernelResult<()> {
        self.used = [u64::MAX; WORDS];
        self.free_frames = 0;
        self.hint = RESERVED_LOW_PAGES;
        self.initialized = true;

        for region in regions {
            if region.kind != MemoryKind::Conventional {
                continue;
            }
            let start = align_up(region.start);
            let end = region.start.saturating_add(region.len) & !(PAGE_SIZE as u64 - 1);
            if end <= start {
                continue;
            }
            let first = (start / PAGE_SIZE as u64) as usize;
            let last = (end / PAGE_SIZE as u64) as usize;
            let first = first.max(RESERVED_LOW_PAGES);
            let last = last.min(MAX_FRAMES);
            for frame in first..last {
                let mask = 1u64 << (frame % 64);
                let word = &mut self.used[frame / 64];
                if *word & mask != 0 {
                    *word &= !mask;
                    self.free_frames += 1;
                }
            }
        }

        if self.free_frames == 0 {
            return Err(KernelError::NoMemory);
        }
        Ok(())
    }

    /// Allocate one zeroed-by-contract physical frame.
    pub fn alloc_frame(&mut self) -> Option<Frame> {
        if !self.initialized || self.free_frames == 0 {
            return None;
        }
        let start = self.hint.min(MAX_FRAMES);
        for index in start..MAX_FRAMES {
            if self.take(index) {
                return Some(Frame::from_number(index as u64));
            }
        }
        for index in RESERVED_LOW_PAGES..start {
            if self.take(index) {
                return Some(Frame::from_number(index as u64));
            }
        }
        None
    }

    /// Free a frame. Releasing a mapped or aliased frame is a caller bug.
    pub fn free_frame(&mut self, frame: Frame) {
        let index = frame.number() as usize;
        if index >= MAX_FRAMES {
            return;
        }
        let mask = 1u64 << (index % 64);
        let word = &mut self.used[index / 64];
        if *word & mask != 0 {
            *word &= !mask;
            self.free_frames += 1;
            if index < self.hint {
                self.hint = index;
            }
        }
    }

    pub const fn free_frames(&self) -> usize {
        self.free_frames
    }

    pub const fn usable_bytes(&self) -> u64 {
        (self.free_frames as u64) * (PAGE_SIZE as u64)
    }

    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    fn take(&mut self, index: usize) -> bool {
        let mask = 1u64 << (index % 64);
        let word = &mut self.used[index / 64];
        if *word & mask == 0 {
            *word |= mask;
            self.free_frames -= 1;
            self.hint = if index + 1 == MAX_FRAMES {
                0
            } else {
                index + 1
            };
            true
        } else {
            false
        }
    }
}

impl Default for BitmapFrameAllocator {
    fn default() -> Self {
        Self::new()
    }
}

fn align_up(value: u64) -> u64 {
    (value + PAGE_SIZE as u64 - 1) & !(PAGE_SIZE as u64 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(start: u64, len: u64, kind: MemoryKind) -> MemoryRegion {
        MemoryRegion { start, len, kind }
    }

    #[test]
    fn frees_only_conventional_memory_above_1mib() {
        let regions = [
            region(0, 0x10_0000, MemoryKind::Conventional),
            region(0x10_0000, 0x40_0000, MemoryKind::Conventional),
            region(0x500_000, 0x10_0000, MemoryKind::Reserved),
            region(0x600_000, 0x20_0000, MemoryKind::LoaderData),
        ];
        let mut allocator = BitmapFrameAllocator::new();
        allocator.init(&regions).unwrap();
        assert_eq!(allocator.free_frames(), 0x400);
        assert_eq!(allocator.usable_bytes(), 0x400 * 4096);
        let frame = allocator.alloc_frame().unwrap();
        assert_eq!(frame.number(), 0x100);
        assert_eq!(allocator.free_frames(), 0x3ff);
    }

    #[test]
    fn reserved_regions_are_never_allocated() {
        let regions = [
            region(0x10_0000, 0x10_0000, MemoryKind::Conventional),
            region(0x20_0000, 0x10_0000, MemoryKind::Reserved),
        ];
        let mut allocator = BitmapFrameAllocator::new();
        allocator.init(&regions).unwrap();
        for _ in 0..0x100 {
            let frame = allocator.alloc_frame().unwrap();
            assert!(frame.number() < 0x200);
        }
        assert!(allocator.alloc_frame().is_none());
    }

    #[test]
    fn free_frame_makes_it_available_again() {
        let regions = [region(0x10_0000, 0x10_0000, MemoryKind::Conventional)];
        let mut allocator = BitmapFrameAllocator::new();
        allocator.init(&regions).unwrap();
        let frame = allocator.alloc_frame().unwrap();
        let free = allocator.free_frames();
        allocator.free_frame(frame);
        assert_eq!(allocator.free_frames(), free + 1);
        assert_eq!(allocator.alloc_frame().unwrap(), frame);
    }

    #[test]
    fn empty_map_is_an_error() {
        let mut allocator = BitmapFrameAllocator::new();
        assert_eq!(allocator.init(&[]), Err(KernelError::NoMemory));
    }

    #[test]
    fn unaligned_regions_are_aligned_up() {
        let regions = [region(0x10_0001, 0x2000, MemoryKind::Conventional)];
        let mut allocator = BitmapFrameAllocator::new();
        allocator.init(&regions).unwrap();
        let frame = allocator.alloc_frame().unwrap();
        assert_eq!(frame.number(), 0x101);
    }
}
