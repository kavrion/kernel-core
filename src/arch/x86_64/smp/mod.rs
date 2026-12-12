//! Application-processor parking after `ExitBootServices`.
//!
//! The kernel is still uniprocessor for scheduling, but firmware starts every
//! CPU in the machine. Those APs keep the firmware page tables and can corrupt
//! kernel memory as soon as they run. This module builds a position-dependent
//! real-mode trampoline in a low conventional page, sends `INIT`-`SIPI`-`SIPI`
//! to each AP listed by the MADT, and parks it in a `cli; hlt` loop with its
//! own stack and the kernel GDT/IDT loaded.
//!
//! The trampoline is a fixed byte image rather than assembly so it can be
//! built, patched and checked by host tests. It runs in three stages:
//!
//! 1. real mode at `vector << 12` (the SIPI entry) computes the page base,
//!    loads a private GDT and enables protected mode;
//! 2. 32-bit flat mode enables PAE, `EFER.LME`/`EFER.NXE`, loads the shared
//!    kernel CR3 and enables paging;
//! 3. 64-bit mode loads the per-AP stack and jumps to [`ap_entry`], which loads
//!    the kernel GDT/IDT, increments the parked counter and halts.
//!
//! No heap is used by an AP after it parks. The AP low page must be
//! conventional memory below 640 KiB and is never handed to the frame
//! allocator (the allocator already reserves the first MiB).

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::apic::{IpiError, LocalApic};
use super::{gdt, idt, percpu, timer};

mod trampoline;

pub use trampoline::{LowTrampolinePage, LowTrampolinePages, install, make_low_page_executable};

/// Maximum number of APs this module can park.
pub const MAX_APS: usize = 16;
/// Stack reserved for one parked AP (the AP only loads GDT/IDT and halts).
const AP_STACK_SIZE: usize = 16 * 1024;

/// Number of APs that reached [`ap_entry`].
static PARKED_APS: AtomicUsize = AtomicUsize::new(0);
/// Local APIC base used to bring APs online.
static AP_APIC_BASE: AtomicU64 = AtomicU64::new(0);

/// Per-AP stacks, indexed by the filtered MADT order.
#[repr(C, align(16))]
struct ApStackStorage(UnsafeCell<[[u8; AP_STACK_SIZE]; MAX_APS]>);

// SAFETY: every stack is handed to exactly one AP. The boot processor only
// writes the eight-byte return slot at the top before that AP starts and never
// reads the stack afterwards; the AP owns the rest of the allocation.
unsafe impl Sync for ApStackStorage {}

static AP_STACKS: ApStackStorage = ApStackStorage(UnsafeCell::new([[0; AP_STACK_SIZE]; MAX_APS]));

/// A validated per-AP stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApStack {
    top: u64,
}

impl ApStack {
    /// Stack top, aligned to 16 bytes.
    pub const fn top(self) -> u64 {
        self.top
    }
}

/// Return the stack reserved for AP `index`, or `None` when out of range.
pub fn ap_stack(index: usize) -> Option<ApStack> {
    if index >= MAX_APS {
        return None;
    }
    let base = AP_STACKS.0.get() as u64;
    Some(ApStack {
        top: base + ((index + 1) * AP_STACK_SIZE) as u64,
    })
}

/// Number of APs that have parked so far.
pub fn parked_count() -> usize {
    PARKED_APS.load(Ordering::Acquire)
}

/// Entry point reached by the trampoline in 64-bit mode.
///
/// The AP stack is already installed and the trampoline GDT already has the
/// kernel selectors. Loading the kernel GDT/IDT makes the CPU state identical
/// to the boot processor except for the TSS (the shared TSS descriptor cannot
/// be loaded on more than one CPU) and per-CPU data. Interrupts stay disabled.
#[cfg(target_arch = "x86_64")]
pub extern "C" fn ap_entry() -> ! {
    gdt::load();
    idt::load();
    let base = AP_APIC_BASE.load(Ordering::Acquire);
    let mut online = false;
    if base != 0 {
        timer::enable_apic_msr();
        let apic = LocalApic::new(base);
        apic.enable();
        online = percpu::register_ap(apic.id()).is_some();
    }
    let _ = PARKED_APS.fetch_add(1, Ordering::Release);
    if online {
        super::interrupts::enable();
        loop {
            // SAFETY: `hlt` is privileged and interrupts are enabled; IPIs
            // wake the AP and the IDT stub handles them.
            unsafe {
                core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
            }
        }
    }
    loop {
        // SAFETY: `cli`/`hlt` are privileged and run in ring 0. The AP has no
        // work because the LAPIC could not be enabled.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Send `INIT`-`SIPI`-`SIPI` to one AP.
///
/// The 10 ms after `INIT` and the 200 us between the start-up IPIs are the
/// architectural minimums recommended by Intel; the second SIPI covers a
/// start-up IPI lost to a firmware SMI.
pub fn start_ap(apic_base: u64, destination: u32, vector: u8) -> Result<(), IpiError> {
    if apic_base == 0 {
        return Err(IpiError::InvalidApicBase);
    }
    AP_APIC_BASE.store(apic_base, Ordering::Release);
    if vector == 0 {
        return Err(IpiError::InvalidVector);
    }
    let lapic = LocalApic::new(apic_base);
    lapic.send_init(destination)?;
    delay_us(10_000);
    lapic.send_startup(destination, vector)?;
    delay_us(200);
    lapic.send_startup(destination, vector)?;
    delay_us(200);
    Ok(())
}

/// Filter MADT processor IDs down to the APs this module can start.
///
/// Excludes the boot processor, APIC IDs that do not fit in the xAPIC ICR,
/// duplicates and anything past [`MAX_APS`].
pub fn filter_ap_ids(ids: &[u32], bsp_id: u32) -> ([u32; MAX_APS], usize) {
    let mut targets = [0u32; MAX_APS];
    let mut count = 0usize;
    for &id in ids {
        if id == bsp_id || id > u8::MAX as u32 {
            continue;
        }
        if targets[..count].contains(&id) {
            continue;
        }
        if count == MAX_APS {
            break;
        }
        targets[count] = id;
        count += 1;
    }
    (targets, count)
}

/// Wait until at least `target` APs have parked or `timeout_ms` elapses.
///
/// Returns the current parked count in either case. The busy-wait uses the PIT
/// in one-millisecond chunks so it does not depend on the LAPIC timer.
pub fn wait_parked(target: usize, timeout_ms: u32) -> usize {
    if target == 0 || timeout_ms == 0 {
        return parked_count();
    }
    let mut elapsed = 0u32;
    loop {
        let count = parked_count();
        if count >= target || elapsed >= timeout_ms {
            return count;
        }
        delay_us(1000);
        elapsed += 1;
    }
}

/// Busy-wait for `micros` microseconds using PIT channel 2.
///
/// Channel 2 is not owned by the kernel (the LAPIC drives the tick), and PIT
/// mode 0 is a one-shot down-counter independent of interrupts. Host builds
/// return immediately; the only host callers are tests that never reach it.
pub fn delay_us(micros: u32) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let mut remaining = micros;
        while remaining > 0 {
            let chunk = remaining.min(50_000);
            pit_wait_us(chunk);
            remaining -= chunk;
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = micros;
    }
}

#[cfg(all(target_arch = "x86_64", not(test)))]
fn pit_wait_us(micros: u32) {
    use super::port::{inb, outb};

    const PIT_HZ: u64 = 1_193_182;
    const PIT_CHANNEL2: u16 = 0x42;
    const PIT_COMMAND: u16 = 0x43;
    const PORT_61: u16 = 0x61;

    if micros == 0 {
        return;
    }
    let ticks = ((u64::from(micros) * PIT_HZ) / 1_000_000).clamp(1, 0xffff) as u16;

    // Speaker off, gate on. Writing mode 0 forces OUT2 low; the counter pulls
    // it high when it reaches zero.
    let mut control = inb(PORT_61);
    control = (control & !0x02) | 0x01;
    outb(PORT_61, control);
    outb(PIT_COMMAND, 0xb0);
    outb(PIT_CHANNEL2, ticks as u8);
    outb(PIT_CHANNEL2, (ticks >> 8) as u8);

    let mut spins = 0u32;
    while inb(PORT_61) & 0x20 == 0 {
        spins += 1;
        if spins >= 200_000 {
            break;
        }
        core::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacks_are_aligned_distinct_and_bounded() {
        let first = ap_stack(0).unwrap();
        let second = ap_stack(1).unwrap();
        assert_eq!(first.top() % 16, 0);
        assert_eq!(second.top() % 16, 0);
        assert_ne!(first.top(), second.top());
        assert_eq!(ap_stack(MAX_APS), None);
    }

    #[test]
    fn filter_excludes_bsp_duplicates_and_x2apic_ids() {
        let ids = [0, 1, 1, 2, 255, 256, 3, 3];
        let (targets, count) = filter_ap_ids(&ids, 0);
        assert_eq!(count, 4);
        assert_eq!(&targets[..count], &[1, 2, 255, 3]);

        let ids = [0, 1, 2];
        let (targets, count) = filter_ap_ids(&ids, 1);
        assert_eq!(count, 2);
        assert_eq!(&targets[..count], &[0, 2]);
    }

    #[test]
    fn filter_caps_at_max_aps() {
        let mut ids = [0u32; MAX_APS + 4];
        for (index, id) in ids.iter_mut().enumerate() {
            *id = index as u32 + 1;
        }
        let (_, count) = filter_ap_ids(&ids, 0);
        assert_eq!(count, MAX_APS);
    }

    #[test]
    fn parked_counter_starts_at_zero_in_tests() {
        assert_eq!(parked_count(), 0);
        assert_eq!(wait_parked(0, 10), 0);
        assert_eq!(wait_parked(1, 0), 0);
    }
}
