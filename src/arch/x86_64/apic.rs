//! Local APIC MMIO access.
//!
//! Only the registers required for the timer lane are modelled. All accesses
//! are volatile; the base address comes from the ACPI MADT.

/// Local APIC register offsets (bytes).
pub const REG_ID: u32 = 0x20;
pub const REG_EOI: u32 = 0xb0;
pub const REG_SVR: u32 = 0xf0;
pub const REG_TPR: u32 = 0x80;
pub const REG_ESR: u32 = 0x280;
const REG_ISR_BASE: u32 = 0x100;
pub const REG_ICR_LOW: u32 = 0x300;
pub const REG_ICR_HIGH: u32 = 0x310;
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

/// ICR delivery mode: INIT.
pub const ICR_DELIVERY_INIT: u32 = 0b101 << 8;
/// ICR delivery mode: start-up (SIPI).
pub const ICR_DELIVERY_STARTUP: u32 = 0b110 << 8;
/// ICR level assertion bit (used by INIT).
pub const ICR_LEVEL_ASSERT: u32 = 1 << 14;
/// ICR level-triggered bit (used by INIT).
pub const ICR_LEVEL_TRIGGER: u32 = 1 << 15;
/// ICR delivery-status bit: set while the previous IPI is in flight.
pub const ICR_DELIVERY_STATUS: u32 = 1 << 12;
/// Physical destination field shift in the high ICR word.
pub const ICR_DESTINATION_SHIFT: u32 = 24;
const ICR_SHORTHAND_SHIFT: u32 = 18;
const ICR_SHORTHAND_ALL_EXCLUDING_SELF: u32 = 0b11 << ICR_SHORTHAND_SHIFT;

/// Largest destination accepted by the xAPIC ICR (8-bit APIC ID).
pub const MAX_XAPIC_ID: u32 = u8::MAX as u32;

/// Encode an INIT IPI in the low ICR word.
pub const fn init_ipi_low() -> u32 {
    ICR_DELIVERY_INIT | ICR_LEVEL_ASSERT | ICR_LEVEL_TRIGGER
}

/// Encode a start-up IPI for `vector` in the low ICR word.
pub const fn startup_ipi_low(vector: u8) -> u32 {
    ICR_DELIVERY_STARTUP | (vector as u32)
}

/// Encode a physical destination APIC ID in the high ICR word.
pub const fn icr_destination(apic_id: u32) -> u32 {
    apic_id << ICR_DESTINATION_SHIFT
}

/// Error returned when an inter-processor interrupt cannot be delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpiError {
    /// The destination APIC ID does not fit in the xAPIC ICR.
    InvalidDestination,
    /// The ICR delivery-status bit did not clear before the spin budget.
    DeliveryTimeout,
    /// The caller passed a zero or unaligned LAPIC MMIO base.
    InvalidApicBase,
    /// A start-up IPI used vector zero.
    InvalidVector,
}

/// Number of `pause` iterations spent waiting for the ICR delivery bit.
///
/// MMIO reads are slow (and much slower under TCG); the bit clears after a few
/// accesses in practice. The budget only bounds a wedged LAPIC.
const ICR_IDLE_SPINS: u32 = 100_000;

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

    /// Last error status recorded by the LAPIC.
    pub fn esr(&self) -> u32 {
        self.read(REG_ESR)
    }

    /// Highest vector currently in service, if any.
    pub fn in_service_vector(&self) -> Option<u8> {
        for index in (0..8u32).rev() {
            let value = self.read(REG_ISR_BASE + index * 0x10);
            if value != 0 {
                let bit = 31 - value.leading_zeros();
                return Some((index * 32 + bit) as u8);
            }
        }
        None
    }

    /// Read the low ICR word.
    pub fn icr_low(&self) -> u32 {
        self.read(REG_ICR_LOW)
    }

    /// Read the high ICR word.
    pub fn icr_high(&self) -> u32 {
        self.read(REG_ICR_HIGH)
    }

    /// True when no IPI is currently in flight.
    pub fn icr_idle(&self) -> bool {
        self.icr_low() & ICR_DELIVERY_STATUS == 0
    }

    /// Poll the ICR delivery-status bit for at most `spins` iterations.
    ///
    /// Returns `true` as soon as the LAPIC is idle again.
    pub fn wait_icr_idle(&self, spins: u32) -> bool {
        for _ in 0..spins {
            if self.icr_idle() {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    /// Send one IPI encoded in `low` to the physical APIC ID `destination`.
    pub fn send_ipi(&self, destination: u32, low: u32) -> Result<(), IpiError> {
        if destination > MAX_XAPIC_ID {
            return Err(IpiError::InvalidDestination);
        }
        if !self.wait_icr_idle(ICR_IDLE_SPINS) {
            return Err(IpiError::DeliveryTimeout);
        }
        self.write(REG_ICR_HIGH, icr_destination(destination));
        self.write(REG_ICR_LOW, low);
        if !self.wait_icr_idle(ICR_IDLE_SPINS) {
            return Err(IpiError::DeliveryTimeout);
        }
        Ok(())
    }

    /// Send an INIT IPI to `destination` (physical destination mode).
    pub fn send_init(&self, destination: u32) -> Result<(), IpiError> {
        self.send_ipi(destination, init_ipi_low())
    }

    /// Send a start-up IPI (SIPI) to `destination`, entering at `vector << 12`.
    pub fn send_startup(&self, destination: u32, vector: u8) -> Result<(), IpiError> {
        self.send_ipi(destination, startup_ipi_low(vector))
    }

    /// Send a fixed-delivery IPI to one destination.
    pub fn send_fixed(&self, destination: u32, vector: u8) -> Result<(), IpiError> {
        self.send_ipi(destination, u32::from(vector))
    }

    /// Send a fixed-delivery IPI to every CPU except the sender.
    pub fn send_fixed_all_excluding_self(&self, vector: u8) -> Result<(), IpiError> {
        if vector < 32 {
            return Err(IpiError::InvalidVector);
        }
        if !self.wait_icr_idle(ICR_IDLE_SPINS) {
            return Err(IpiError::DeliveryTimeout);
        }
        self.write(REG_ICR_HIGH, 0);
        self.write(
            REG_ICR_LOW,
            ICR_SHORTHAND_ALL_EXCLUDING_SELF | u32::from(vector),
        );
        if !self.wait_icr_idle(ICR_IDLE_SPINS) {
            return Err(IpiError::DeliveryTimeout);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_offsets_and_bits() {
        assert_eq!(REG_EOI, 0xb0);
        assert_eq!(REG_SVR, 0xf0);
        assert_eq!(REG_ICR_LOW, 0x300);
        assert_eq!(REG_ICR_HIGH, 0x310);
        assert_eq!(REG_LVT_TIMER, 0x320);
        assert_eq!(REG_TIMER_INITIAL, 0x380);
        assert_eq!(SVR_ENABLE, 0x100);
        assert_eq!(LVT_PERIODIC, 0x20000);
        assert_eq!(SPURIOUS_VECTOR, 0xff);
        assert_eq!(ICR_DELIVERY_STATUS, 0x1000);
    }

    #[test]
    fn ipi_encoding() {
        assert_eq!(init_ipi_low(), 0xc500);
        assert_eq!(startup_ipi_low(0x08), 0x0608);
        assert_eq!(startup_ipi_low(0xff), 0x06ff);
        assert_eq!(icr_destination(0x03), 0x0300_0000);
        assert_eq!(icr_destination(0xff), 0xff00_0000);
        assert_eq!(MAX_XAPIC_ID, 255);
    }
}
