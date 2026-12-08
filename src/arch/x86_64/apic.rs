//! Local APIC MMIO access.
//!
//! Only the registers required for the timer lane are modelled. All accesses
//! are volatile; the base address comes from the ACPI MADT.

/// Local APIC register offsets (bytes).
pub const REG_ID: u32 = 0x20;
pub const REG_EOI: u32 = 0xb0;
pub const REG_SVR: u32 = 0xf0;
pub const REG_TPR: u32 = 0x80;
pub const REG_LVT_TIMER: u32 = 0x320;
pub const REG_TIMER_INITIAL: u32 = 0x380;
pub const REG_TIMER_CURRENT: u32 = 0x390;
pub const REG_TIMER_DIVIDE: u32 = 0x3e0;

/// Spurious vector used when enabling the LAPIC.
pub const SPURIOUS_VECTOR: u32 = 0xff;
/// SVR software-enable bit.
pub const SVR_ENABLE: u32 = 1 << 8;
/// LVT timer periodic bit.
pub const LVT_PERIODIC: u32 = 1 << 17;
/// LVT timer mask bit.
pub const LVT_MASKED: u32 = 1 << 16;

/// A local APIC MMIO window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalApic {
    base: u64,
}

impl LocalApic {
    pub const fn new(base: u64) -> Self {
        Self { base }
    }

    fn read(&self, offset: u32) -> u32 {
        // SAFETY: the MADT-provided LAPIC window is identity-mapped MMIO and
        // the offsets are fixed by the x86_64 architecture.
        unsafe { core::ptr::read_volatile((self.base + offset as u64) as *const u32) }
    }

    fn write(&self, offset: u32, value: u32) {
        // SAFETY: same as `read`.
        unsafe {
            core::ptr::write_volatile((self.base + offset as u64) as *mut u32, value);
        }
    }

    pub fn id(&self) -> u32 {
        self.read(REG_ID) >> 24
    }

    /// Enable the LAPIC and route spurious interrupts to vector 0xFF.
    pub fn enable(&self) {
        self.write(REG_TPR, 0);
        let svr = self.read(REG_SVR);
        self.write(REG_SVR, svr | SVR_ENABLE | SPURIOUS_VECTOR);
    }

    /// Signal end-of-interrupt.
    pub fn eoi(&self) {
        self.write(REG_EOI, 0);
    }

    /// Program a periodic timer.
    pub fn set_timer_periodic(&self, vector: u8, initial_count: u32, divide: u8) {
        self.write(REG_TIMER_DIVIDE, (divide & 0b1011) as u32);
        self.write(REG_LVT_TIMER, vector as u32 | LVT_PERIODIC);
        self.write(REG_TIMER_INITIAL, initial_count);
    }

    pub fn timer_current(&self) -> u32 {
        self.read(REG_TIMER_CURRENT)
    }

    pub fn timer_lvt(&self) -> u32 {
        self.read(REG_LVT_TIMER)
    }

    pub fn svr(&self) -> u32 {
        self.read(REG_SVR)
    }

    pub fn tpr(&self) -> u32 {
        self.read(REG_TPR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_offsets_and_bits() {
        assert_eq!(REG_EOI, 0xb0);
        assert_eq!(REG_SVR, 0xf0);
        assert_eq!(REG_LVT_TIMER, 0x320);
        assert_eq!(REG_TIMER_INITIAL, 0x380);
        assert_eq!(SVR_ENABLE, 0x100);
        assert_eq!(LVT_PERIODIC, 0x20000);
        assert_eq!(SPURIOUS_VECTOR, 0xff);
    }
}
