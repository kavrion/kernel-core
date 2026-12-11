//! Firmware framebuffer window for the F4.0 text console.
//!
//! [`FbMem`] validates the GOP [`FramebufferInfo`] geometry and exposes the
//! firmware window as a mutable byte slice through [`FbMem::with_mut`]. It is
//! the only module allowed to turn the firmware base address into a Rust
//! slice: `kernel`, `kernel-gfx` and the console must not dereference
//! `FramebufferInfo::base` again.
//!
//! On bare metal the kernel identity-maps the firmware framebuffer, so the
//! physical base is also a valid kernel virtual address. This module does not
//! map or reclaim anything; it only validates bounds and hands out the prefix
//! requested by the caller.

use crate::{KernelError, KernelResult};
use kernel_boot::{FramebufferInfo, PixelFormat};

#[cfg(test)]
use alloc::vec::Vec;
#[cfg(not(test))]
use core::sync::atomic::{AtomicBool, Ordering};

/// Bytes per pixel assumed by the firmware hand-off contract (`width * 4`).
pub const BYTES_PER_PIXEL: u32 = 4;

/// Only one live [`FbMem`] may own the firmware window.
///
/// Two descriptors for the same base could hand out aliasing `&mut [u8]`
/// slices, so the claim is enforced in bare-metal builds. Host tests disable
/// the claim and never dereference a firmware address without a test buffer.
#[cfg(not(test))]
static WINDOW_CLAIMED: AtomicBool = AtomicBool::new(false);

/// A validated, exclusively owned firmware framebuffer window.
///
/// The type is deliberately not `Clone`/`Copy`: copying the handle would allow
/// two `&mut [u8]` views over the same firmware bytes.
pub struct FbMem {
    base: u64,
    len: usize,
    width: u32,
    height: u32,
    stride: u32,
    format: PixelFormat,
    owns_window: bool,
    #[cfg(test)]
    buffer: Option<Vec<u8>>,
}

impl FbMem {
    /// Validate a firmware framebuffer and take ownership of the window.
    ///
    /// `stride` is bytes per scanline and `size` is the complete firmware
    /// window, which may be larger than `stride * height`. Returns
    /// [`KernelError::InvalidArgument`] for a null base, empty geometry, a
    /// stride smaller than `width * 4`, a window shorter than
    /// `stride * height`, or arithmetic overflow. A second live firmware
    /// window returns [`KernelError::AlreadyExists`].
    pub fn new(base: u64, size: u64, width: u32, height: u32, stride: u32) -> KernelResult<Self> {
        Self::with_format(base, size, width, height, stride, PixelFormat::Unknown)
    }

    /// Build the window from the boot [`FramebufferInfo`].
    pub fn from_info(info: FramebufferInfo) -> KernelResult<Self> {
        Self::with_format(
            info.base,
            info.size,
            info.width,
            info.height,
            info.stride,
            info.format,
        )
    }

    fn with_format(
        base: u64,
        size: u64,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
    ) -> KernelResult<Self> {
        let len = validate(base, size, width, height, stride)?;
        if !claim_window() {
            return Err(KernelError::AlreadyExists);
        }
        Ok(Self {
            base,
            len,
            width,
            height,
            stride,
            format,
            owns_window: true,
            #[cfg(test)]
            buffer: None,
        })
    }

    /// Test-only constructor backed by an owned byte buffer.
    ///
    /// `size` is derived from `buffer.len()` and the same geometry and
    /// overflow rules as [`FbMem::new`] apply, so host tests exercise the real
    /// validation path without dereferencing firmware addresses.
    #[cfg(test)]
    pub fn from_test_buffer(
        base: u64,
        buffer: Vec<u8>,
        width: u32,
        height: u32,
        stride: u32,
    ) -> KernelResult<Self> {
        let size = u64::try_from(buffer.len()).map_err(|_| KernelError::InvalidArgument)?;
        let len = validate(base, size, width, height, stride)?;
        Ok(Self {
            base,
            len,
            width,
            height,
            stride,
            format: PixelFormat::Unknown,
            owns_window: false,
            buffer: Some(buffer),
        })
    }

    /// Physical (and identity-mapped) base address of the window.
    pub const fn base(&self) -> u64 {
        self.base
    }

    /// Complete validated window size in bytes, including stride padding.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// The window is never empty: constructors reject empty geometry.
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// Visible width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Visible height in scanlines.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Bytes per scanline.
    pub const fn stride(&self) -> u32 {
        self.stride
    }

    /// Bytes per pixel assumed by the geometry check.
    pub const fn bytes_per_pixel(&self) -> u32 {
        BYTES_PER_PIXEL
    }

    /// Pixel format reported by the firmware.
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Run `f` on the first `len` bytes of the window.
    ///
    /// The range is validated against [`FbMem::len`] before the slice exists;
    /// zero length and ranges past the window return
    /// [`KernelError::InvalidArgument`] without calling `f`. The closure
    /// cannot keep the slice after it returns.
    ///
    /// In host test builds a descriptor without a test buffer returns
    /// [`KernelError::NotSupported`] instead of touching firmware memory.
    pub fn with_mut<R>(&mut self, len: usize, f: impl FnOnce(&mut [u8]) -> R) -> KernelResult<R> {
        if len == 0 || len > self.len {
            return Err(KernelError::InvalidArgument);
        }

        #[cfg(test)]
        {
            let Some(buffer) = self.buffer.as_mut() else {
                return Err(KernelError::NotSupported);
            };
            // `buffer.len()` is exactly the validated window length.
            Ok(f(&mut buffer[..len]))
        }

        #[cfg(not(test))]
        {
            let base = self.base as *mut u8;
            // SAFETY: `base` is the non-zero firmware framebuffer address and
            // the kernel identity-maps the complete `[base, base + size)`
            // window. `self` owns the only live firmware window (enforced by
            // `WINDOW_CLAIMED`), `&mut self` gives exclusive access, and the
            // bounds check above keeps `len <= self.len`, where `self.len` is
            // the validated firmware size. The slice cannot outlive `self`
            // because the closure only borrows it.
            let bytes = unsafe { core::slice::from_raw_parts_mut(base, len) };
            Ok(f(bytes))
        }
    }
}

impl Drop for FbMem {
    fn drop(&mut self) {
        if self.owns_window {
            release_window();
        }
    }
}

/// Validate the firmware geometry and return the window length.
fn validate(base: u64, size: u64, width: u32, height: u32, stride: u32) -> KernelResult<usize> {
    if base == 0 || width == 0 || height == 0 {
        return Err(KernelError::InvalidArgument);
    }

    let min_stride = (width as u64)
        .checked_mul(BYTES_PER_PIXEL as u64)
        .ok_or(KernelError::InvalidArgument)?;
    if (stride as u64) < min_stride {
        return Err(KernelError::InvalidArgument);
    }

    let required = (stride as u64)
        .checked_mul(height as u64)
        .ok_or(KernelError::InvalidArgument)?;
    if size < required {
        return Err(KernelError::InvalidArgument);
    }

    if base.checked_add(size).is_none() {
        return Err(KernelError::InvalidArgument);
    }

    // `from_raw_parts_mut` requires the total size to fit in `isize`.
    if size > isize::MAX as u64 {
        return Err(KernelError::InvalidArgument);
    }
    usize::try_from(size).map_err(|_| KernelError::InvalidArgument)
}

#[cfg(not(test))]
fn claim_window() -> bool {
    WINDOW_CLAIMED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

#[cfg(not(test))]
fn release_window() {
    WINDOW_CLAIMED.store(false, Ordering::Release);
}

#[cfg(test)]
fn claim_window() -> bool {
    // Host tests construct and drop descriptors in parallel. They cannot touch
    // firmware memory without a test buffer, so the claim is not needed.
    true
}

#[cfg(test)]
fn release_window() {}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::Cell;

    const BASE: u64 = 0x0000_0000_8000_0000;
    const WIDTH: u32 = 8;
    const HEIGHT: u32 = 4;
    const STRIDE: u32 = WIDTH * BYTES_PER_PIXEL;
    const SIZE: u64 = STRIDE as u64 * HEIGHT as u64;

    fn firmware() -> FbMem {
        FbMem::new(BASE, SIZE, WIDTH, HEIGHT, STRIDE).unwrap()
    }

    fn buffered() -> FbMem {
        FbMem::from_test_buffer(BASE, vec![0u8; SIZE as usize], WIDTH, HEIGHT, STRIDE).unwrap()
    }

    #[test]
    fn rejects_zero_base() {
        assert_eq!(
            FbMem::new(0, SIZE, WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(0, vec![0u8; SIZE as usize], WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn rejects_empty_geometry() {
        for (width, height) in [(0, HEIGHT), (WIDTH, 0)] {
            assert_eq!(
                FbMem::new(BASE, SIZE, width, height, STRIDE).err(),
                Some(KernelError::InvalidArgument)
            );
        }
    }

    #[test]
    fn rejects_short_stride() {
        assert_eq!(
            FbMem::new(BASE, SIZE, WIDTH, HEIGHT, STRIDE - 1).err(),
            Some(KernelError::InvalidArgument)
        );
        // `width * 4` exceeds `u32::MAX`, so no `u32` stride can be valid.
        assert_eq!(
            FbMem::new(BASE, SIZE, u32::MAX, HEIGHT, u32::MAX).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn rejects_short_window() {
        assert_eq!(
            FbMem::new(BASE, SIZE - 1, WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::new(BASE, 0, WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn rejects_overflowing_windows() {
        assert_eq!(
            FbMem::new(u64::MAX, SIZE, WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::new(BASE, u64::MAX, WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(u64::MAX, vec![0u8; SIZE as usize], WIDTH, HEIGHT, STRIDE)
                .err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn test_buffer_construction_validates_the_same_invariants() {
        let base = BASE;
        let size = SIZE as usize;
        assert_eq!(
            FbMem::from_test_buffer(0, vec![0u8; size], WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(base, vec![0u8; size], 0, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(base, vec![0u8; size], WIDTH, 0, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(base, vec![0u8; size], WIDTH, HEIGHT, STRIDE - 1).err(),
            Some(KernelError::InvalidArgument)
        );
        assert_eq!(
            FbMem::from_test_buffer(base, vec![0u8; size - 1], WIDTH, HEIGHT, STRIDE).err(),
            Some(KernelError::InvalidArgument)
        );
    }

    #[test]
    fn with_mut_rejects_empty_and_oversized_ranges() {
        let mut fb = buffered();
        let len = fb.len();
        let called = Cell::new(false);

        for requested in [0, len + 1, usize::MAX] {
            assert_eq!(
                fb.with_mut(requested, |_| called.set(true)).err(),
                Some(KernelError::InvalidArgument)
            );
        }
        assert!(!called.get());
    }

    #[test]
    fn with_mut_exposes_exact_window_and_writes_are_visible() {
        let mut fb = buffered();
        let len = fb.len();

        let returned = fb
            .with_mut(len, |bytes| {
                assert_eq!(bytes.len(), len);
                for (index, byte) in bytes.iter_mut().enumerate() {
                    *byte = (index as u8).wrapping_add(1);
                }
                "closure-result"
            })
            .unwrap();
        assert_eq!(returned, "closure-result");

        let observed = fb
            .with_mut(len, |bytes| {
                assert_eq!(bytes.len(), len);
                bytes.to_vec()
            })
            .unwrap();
        let expected: Vec<u8> = (0..len)
            .map(|index| (index as u8).wrapping_add(1))
            .collect();
        assert_eq!(observed, expected);
    }

    #[test]
    fn with_mut_accepts_aligned_and_unaligned_prefixes() {
        let total = SIZE as usize;
        for len in [1usize, 2, 3, 4, 5, 15, 16, 17, total - 1, total] {
            let mut fb = buffered();
            let returned = fb
                .with_mut(len, |bytes| {
                    assert_eq!(bytes.len(), len);
                    bytes.fill(0xa5);
                    len
                })
                .unwrap();
            assert_eq!(returned, len);

            let observed = fb
                .with_mut(total, |bytes| {
                    assert!(bytes[..len].iter().all(|byte| *byte == 0xa5));
                    assert!(bytes[len..].iter().all(|byte| *byte == 0));
                    bytes.len()
                })
                .unwrap();
            assert_eq!(observed, total);
        }
    }

    #[test]
    fn padded_window_is_accepted_and_fully_addressable() {
        let stride = STRIDE + 8;
        let size = stride as u64 * HEIGHT as u64;
        let mut fb =
            FbMem::from_test_buffer(BASE, vec![0u8; size as usize], WIDTH, HEIGHT, stride).unwrap();

        assert_eq!(fb.len(), size as usize);
        assert!(fb.len() > (WIDTH * BYTES_PER_PIXEL * HEIGHT) as usize);
        let len = fb.len();
        fb.with_mut(len, |bytes| bytes.fill(0x5a)).unwrap();
        let observed = fb
            .with_mut(len, |bytes| bytes.iter().all(|byte| *byte == 0x5a))
            .unwrap();
        assert!(observed);
    }

    #[test]
    fn from_info_preserves_geometry_and_format() {
        let info = FramebufferInfo {
            base: BASE,
            size: SIZE + 64,
            width: WIDTH,
            height: HEIGHT,
            stride: STRIDE + 8,
            format: PixelFormat::Bgr,
        };
        let fb = FbMem::from_info(info).unwrap();

        assert_eq!(fb.base(), BASE);
        assert_eq!(fb.len(), (SIZE + 64) as usize);
        assert_eq!(fb.width(), WIDTH);
        assert_eq!(fb.height(), HEIGHT);
        assert_eq!(fb.stride(), STRIDE + 8);
        assert_eq!(fb.bytes_per_pixel(), BYTES_PER_PIXEL);
        assert_eq!(fb.format(), PixelFormat::Bgr);
        assert!(!fb.is_empty());
    }

    #[test]
    fn host_firmware_descriptor_without_buffer_is_not_dereferenced() {
        let mut fb = firmware();
        assert_eq!(
            fb.with_mut(4, |_| ()).err(),
            Some(KernelError::NotSupported)
        );
    }
}
