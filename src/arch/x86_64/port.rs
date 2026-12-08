//! x86_64 port I/O primitives.
//!
//! Legacy virtio devices expose their configuration through I/O BARs, so the
//! driver needs `in`/`out` access. The instructions are privileged and only
//! compiled for bare-metal x86_64; host tests use no-op stubs that report zero
//! on reads.
//!
//! These wrappers are safe because port I/O cannot violate Rust memory safety,
//! but the caller is still responsible for choosing a port owned by the kernel.
//! Writing an unrelated port can hang or reset the machine.

/// Read one byte from `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: `in` is privileged and only executed by the kernel; `port` is
    // chosen by the kernel and `dx`/`al` hold the operand and result.
    unsafe {
        core::arch::asm!(
            "in al, dx",
            out("al") value,
            in("dx") port,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Read one byte from `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn inb(_port: u16) -> u8 {
    0
}

/// Read one 16-bit word from `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: as in `inb`; the 16-bit variant is used by legacy devices.
    unsafe {
        core::arch::asm!(
            "in ax, dx",
            out("ax") value,
            in("dx") port,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Read one 16-bit word from `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn inw(_port: u16) -> u16 {
    0
}

/// Read one 32-bit word from `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: as in `inb`; the 32-bit variant is used by PCI and virtio.
    unsafe {
        core::arch::asm!(
            "in eax, dx",
            out("eax") value,
            in("dx") port,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Read one 32-bit word from `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn inl(_port: u16) -> u32 {
    0
}

/// Write one byte to `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn outb(port: u16, value: u8) {
    // SAFETY: `out` is privileged and only executed by the kernel; `port` is
    // chosen by the kernel and `dx`/`al` hold the operand and value.
    unsafe {
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Write one byte to `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn outb(_port: u16, _value: u8) {}

/// Write one 16-bit word to `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn outw(port: u16, value: u16) {
    // SAFETY: as in `outb`; the 16-bit variant is used by legacy devices.
    unsafe {
        core::arch::asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Write one 16-bit word to `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn outw(_port: u16, _value: u16) {}

/// Write one 32-bit word to `port`.
#[cfg(all(target_arch = "x86_64", not(test)))]
#[inline]
pub fn outl(port: u16, value: u32) {
    // SAFETY: as in `outb`; the 32-bit variant is used by PCI and virtio.
    unsafe {
        core::arch::asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Write one 32-bit word to `port`.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
#[inline]
pub fn outl(_port: u16, _value: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_reads_return_zero() {
        assert_eq!(inb(0), 0);
        assert_eq!(inw(0x3f8), 0);
        assert_eq!(inl(0xcf8), 0);
    }

    #[test]
    fn host_writes_are_noops() {
        outb(0x3f8, 0xff);
        outw(0x3f8, 0xffff);
        outl(0xcf8, 0xffff_ffff);
    }
}
