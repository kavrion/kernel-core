//! x86_64 CPUID feature probing.
//!
//! The kernel keeps one small feature snapshot used for memory hardening and
//! for the random driver. Host tests run the same queries when compiled for
//! x86_64; non-x86 targets fall back to an all-zero feature set.

/// Raw CPUID result register values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuidResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// Run one CPUID query.
pub fn cpuid(leaf: u32, subleaf: u32) -> CpuidResult {
    #[cfg(target_arch = "x86_64")]
    {
        let result = core::arch::x86_64::__cpuid_count(leaf, subleaf);
        CpuidResult {
            eax: result.eax,
            ebx: result.ebx,
            ecx: result.ecx,
            edx: result.edx,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (leaf, subleaf);
        CpuidResult::default()
    }
}

/// CPU features relevant to memory protection and entropy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuidFeatures {
    pub nx: bool,
    pub smep: bool,
    pub smap: bool,
    pub rdrand: bool,
    pub rdseed: bool,
    pub x2apic: bool,
    pub invariant_tsc: bool,
}

/// Decode the feature bits from the raw `(leaf, subleaf, regs)` values.
pub fn decode_features(
    max_leaf: u32,
    leaf1_ecx: u32,
    leaf1_edx: u32,
    leaf7_ebx: u32,
    max_extended_leaf: u32,
    ext1_edx: u32,
    ext7_edx: u32,
) -> CpuidFeatures {
    let _ = leaf1_edx;
    CpuidFeatures {
        nx: max_extended_leaf >= 0x8000_0001 && ext1_edx & (1 << 20) != 0,
        smep: max_leaf >= 7 && leaf7_ebx & (1 << 7) != 0,
        smap: max_leaf >= 7 && leaf7_ebx & (1 << 20) != 0,
        rdrand: leaf1_ecx & (1 << 30) != 0,
        rdseed: max_leaf >= 7 && leaf7_ebx & (1 << 18) != 0,
        x2apic: leaf1_ecx & (1 << 21) != 0,
        invariant_tsc: max_extended_leaf >= 0x8000_0007 && ext7_edx & (1 << 8) != 0,
    }
}

/// Query the current CPU feature set.
pub fn detect() -> CpuidFeatures {
    let leaf0 = cpuid(0, 0);
    let max_leaf = leaf0.eax;
    let leaf1 = if max_leaf >= 1 {
        cpuid(1, 0)
    } else {
        CpuidResult::default()
    };
    let leaf7 = if max_leaf >= 7 {
        cpuid(7, 0)
    } else {
        CpuidResult::default()
    };
    let ext0 = cpuid(0x8000_0000, 0);
    let max_extended_leaf = ext0.eax;
    let ext1 = if max_extended_leaf >= 0x8000_0001 {
        cpuid(0x8000_0001, 0)
    } else {
        CpuidResult::default()
    };
    let ext7 = if max_extended_leaf >= 0x8000_0007 {
        cpuid(0x8000_0007, 0)
    } else {
        CpuidResult::default()
    };
    decode_features(
        max_leaf,
        leaf1.ecx,
        leaf1.edx,
        leaf7.ebx,
        max_extended_leaf,
        ext1.edx,
        ext7.edx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_feature_bits_are_extracted_from_the_right_registers() {
        let features = decode_features(
            7,
            1 << 30 | 1 << 21,
            0,
            1 << 7 | 1 << 20 | 1 << 18,
            0x8000_0007,
            1 << 20,
            1 << 8,
        );
        assert!(features.nx);
        assert!(features.smep);
        assert!(features.smap);
        assert!(features.rdrand);
        assert!(features.rdseed);
        assert!(features.x2apic);
        assert!(features.invariant_tsc);

        let none = decode_features(0, 0, 0, 0, 0, 0, 0);
        assert_eq!(none, CpuidFeatures::default());
    }

    #[test]
    fn feature_queries_require_the_matching_leaf() {
        // SMEP/SMAP/RDSEED require leaf 7 to exist even if a synthetic
        // register word has bits set.
        let old_cpu = decode_features(6, 1 << 30, 0, 0x7fff_ffff, 0x8000_0007, 1 << 20, 0);
        assert!(!old_cpu.smep);
        assert!(!old_cpu.smap);
        assert!(!old_cpu.rdseed);
        assert!(old_cpu.rdrand);
        assert!(old_cpu.nx);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn cpuid_leaf_zero_reports_a_vendor_string() {
        let leaf = cpuid(0, 0);
        assert!(leaf.eax >= 1);
        assert_ne!(leaf.ebx | leaf.edx | leaf.ecx, 0);
    }
}
