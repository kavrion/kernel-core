//! Memory-control-register hardening for the boot processor.
//!
//! Enables `EFER.NXE`, `CR0.WP`, `CR4.SMEP` and `CR4.SMAP` when the CPU
//! supports them. User-copy helpers in this tree predate scoped `STAC`/`CLAC`
//! wrappers; while SMAP is enabled the kernel keeps `RFLAGS.AC` set and
//! `CR0.AM` clear so supervisor accesses to user pages continue to work. The
//! per-entry assembly paths re-establish AC after `FMASK` clears it.

use super::cpuid::{self, CpuidFeatures};

const CR0_WP: u64 = 1 << 16;
const CR0_AM: u64 = 1 << 18;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;
const EFER_NXE: u64 = 1 << 11;
#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_EFER: u32 = 0xc000_0080;

/// Memory protections requested on this CPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryProtections {
    pub nx: bool,
    pub wp: bool,
    pub smep: bool,
    pub smap: bool,
}

/// `CR0` value with write protect enabled and alignment check cleared.
pub fn cr0_with_wp(cr0: u64) -> u64 {
    (cr0 | CR0_WP) & !CR0_AM
}

/// `EFER` value with NXE enabled when supported by the CPU.
pub fn efer_with_nxe(efer: u64, features: &CpuidFeatures) -> u64 {
    if features.nx { efer | EFER_NXE } else { efer }
}

/// `CR4` value with SMEP/SMAP enabled when supported by the CPU.
pub fn cr4_with_features(cr4: u64, features: &CpuidFeatures) -> u64 {
    let mut value = cr4;
    if features.smep {
        value |= CR4_SMEP;
    }
    if features.smap {
        value |= CR4_SMAP;
    }
    value
}

/// Requested protections as a flags value.
pub fn protections_for(features: &CpuidFeatures) -> MemoryProtections {
    MemoryProtections {
        nx: features.nx,
        wp: true,
        smep: features.smep,
        smap: features.smap,
    }
}

/// Enable memory protections on the boot processor.
///
/// Safe to call once early in boot. Host builds only report the requested
/// bits without touching control registers.
pub fn enable_memory_protections() -> MemoryProtections {
    let features = cpuid::detect();
    let requested = protections_for(&features);

    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: privileged control-register and MSR accesses executed at
        // CPL0 during early boot. Values are read back so unrelated bits are
        // preserved; AC is set only after CR0.AM is cleared so kernel accesses
        // are not subject to alignment checks.
        unsafe {
            let mut cr0: u64;
            core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov cr0, {}", in(reg) cr0_with_wp(cr0), options(nostack, preserves_flags));

            let efer = read_msr(MSR_EFER);
            let next_efer = efer_with_nxe(efer, &features);
            if next_efer != efer {
                write_msr(MSR_EFER, next_efer);
            }

            let mut cr4: u64;
            core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            let next_cr4 = cr4_with_features(cr4, &features);
            if next_cr4 != cr4 {
                core::arch::asm!("mov cr4, {}", in(reg) next_cr4, options(nostack, preserves_flags));
            }

            if features.smap {
                set_ac();
            }
        }
    }

    requested
}

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: `rdmsr` reads the architectural MSR selected by ECX at CPL0.
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | low as u64
}

#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: `wrmsr` writes EDX:EAX into the architectural MSR selected by
    // ECX at CPL0.
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags)
        );
    }
}

#[cfg(all(target_arch = "x86_64", not(test)))]
fn set_ac() {
    // SAFETY: pushfq/popfq modify the AC bit (1 << 18 = 0x40000) of the
    // current RFLAGS; the stack pointer is valid and the memory operand is
    // the just-pushed word. AM is cleared before this runs.
    unsafe {
        core::arch::asm!("pushfq", "or dword ptr [rsp], 0x40000", "popfq");
    }
}

/// Re-enable AC in kernel mode after a syscall entry `FMASK` cleared it.
pub fn reenable_user_access() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        set_ac();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_features() -> CpuidFeatures {
        CpuidFeatures {
            nx: true,
            smep: true,
            smap: true,
            ..CpuidFeatures::default()
        }
    }

    #[test]
    fn cr0_enables_wp_and_clears_alignment_check() {
        let value = cr0_with_wp(CR0_AM | 0x1);
        assert_ne!(value & CR0_WP, 0);
        assert_eq!(value & CR0_AM, 0);
        assert_ne!(value & 0x1, 0);
    }

    #[test]
    fn feature_gated_bits_follow_cpuid() {
        let features = all_features();
        assert_ne!(efer_with_nxe(0, &features) & EFER_NXE, 0);
        let cr4 = cr4_with_features(1 << 9, &features);
        assert_ne!(cr4 & CR4_SMEP, 0);
        assert_ne!(cr4 & CR4_SMAP, 0);
        assert_ne!(cr4 & (1 << 9), 0);

        let none = CpuidFeatures::default();
        assert_eq!(efer_with_nxe(0, &none), 0);
        assert_eq!(cr4_with_features(0, &none), 0);
        assert!(!protections_for(&none).smap);
    }
}
