//! Physical and virtual memory primitives.
//!
//! Allocation policy and page-table details live in arch/ and in the MM
//! service; this module defines the vocabulary used across the kernel.

pub use kernel_boot::PhysRange;

/// Page size assumed by kernel on x86_64.
pub const PAGE_SIZE: usize = 4096;
pub const PAGE_SHIFT: u32 = 12;

/// Physical address.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PhysAddr(pub u64);

impl PhysAddr {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn page_number(self) -> u64 {
        self.0 >> PAGE_SHIFT
    }
}

/// Virtual address.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct VirtAddr(pub u64);

impl VirtAddr {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn is_kernel(self) -> bool {
        self.0 >= arch::x86_64::KERNEL_BASE
    }

    pub const fn is_user(self) -> bool {
        self.0 <= arch::x86_64::USER_TOP
    }
}

/// A 4 KiB physical frame.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Frame(pub PhysAddr);

impl Frame {
    pub const fn from_number(number: u64) -> Self {
        Self(PhysAddr(number << PAGE_SHIFT))
    }

    pub const fn number(self) -> u64 {
        self.0.page_number()
    }

    pub const fn start(self) -> PhysAddr {
        self.0
    }
}

/// A 4 KiB virtual page.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Page(pub VirtAddr);

impl Page {
    pub const fn containing(addr: VirtAddr) -> Self {
        Self(VirtAddr(addr.0 & !(PAGE_SIZE as u64 - 1)))
    }
}

/// Permissions for a mapping.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PageFlags(pub u64);

impl PageFlags {
    pub const NONE: Self = Self(0);
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXEC: Self = Self(1 << 2);
    pub const USER: Self = Self(1 << 3);
    pub const GLOBAL: Self = Self(1 << 4);
    pub const CACHE_DISABLE: Self = Self(1 << 5);
    pub const WRITE_COMBINE: Self = Self(1 << 6);
    /// The leaf maps a page owned by the global page cache.
    ///
    /// User removals clear the PTE but must not release the physical page;
    /// the page cache releases it when its pin count drops to zero.
    pub const SHARED: Self = Self(1 << 7);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// True if the mapping is writeable and executable at the same time.
    pub const fn is_wx(self) -> bool {
        self.contains(Self::WRITE) && self.contains(Self::EXEC)
    }
}

/// Physical frame allocator.
pub trait FrameAllocator {
    /// Allocate one zeroed frame, or return `None`.
    fn alloc_frame(&self) -> Option<Frame>;

    /// Return a frame previously allocated.
    ///
    /// # Safety
    /// The frame must not be mapped or referenced anywhere.
    unsafe fn free_frame(&self, frame: Frame);
}

/// Per-process address space.
pub trait AddressSpace {
    fn map(&mut self, page: Page, frame: Frame, flags: PageFlags) -> KernelResult<()>;
    fn unmap(&mut self, page: Page) -> KernelResult<Frame>;
    fn protect(&mut self, page: Page, flags: PageFlags) -> KernelResult<()>;
}

use crate::{KernelResult, arch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_roundtrip() {
        let p = PhysAddr::new(0x1234_5000);
        assert_eq!(p.page_number(), 0x12345);
        assert_eq!(Frame::from_number(0x12345).start(), p);
        assert!(VirtAddr::new(arch::x86_64::KERNEL_BASE).is_kernel());
        assert!(VirtAddr::new(0x1000).is_user());
    }

    #[test]
    fn wx_detection() {
        let wx = PageFlags::READ
            .union(PageFlags::WRITE)
            .union(PageFlags::EXEC);
        assert!(wx.is_wx());
        let rx = PageFlags::READ.union(PageFlags::EXEC);
        assert!(!rx.is_wx());
    }
}
