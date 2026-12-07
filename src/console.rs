//! Kernel console contract.
//!
//! The serial driver and the framebuffer console implement this trait. The
//! kernel never assumes a particular device.

/// A byte sink for kernel logs.
pub trait Console {
    fn write(&self, bytes: &[u8]);

    fn write_str(&self, s: &str) {
        self.write(s.as_bytes());
    }
}

/// Discards output.
pub struct NullConsole;

impl Console for NullConsole {
    fn write(&self, _bytes: &[u8]) {}
}

/// Global fallback console.
pub static NULL_CONSOLE: NullConsole = NullConsole;

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    struct VecConsole(RefCell<alloc::vec::Vec<u8>>);

    impl Console for VecConsole {
        fn write(&self, bytes: &[u8]) {
            self.0.borrow_mut().extend_from_slice(bytes);
        }
    }

    #[test]
    fn console_collects_bytes() {
        let c = VecConsole(RefCell::new(alloc::vec::Vec::new()));
        c.write_str("kernel");
        assert_eq!(&*c.0.borrow(), b"kernel");
    }
}
