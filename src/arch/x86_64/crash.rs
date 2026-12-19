//! Register capture for panic/crash diagnostics.

/// Architectural register snapshot used by the panic handler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrashRegisters {
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub rsp: u64,
    pub rbp: u64,
}

#[cfg(all(target_arch = "x86_64", not(test)))]
const MSR_EFER: u32 = 0xc000_0080;

/// Read the registers useful for diagnosing a kernel panic.
///
/// Host builds return zeros because the control registers only exist on bare
/// metal.
pub fn crash_registers() -> CrashRegisters {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let cr0: u64;
        let cr2: u64;
        let cr3: u64;
        let cr4: u64;
        let rsp: u64;
        let rbp: u64;
        let efer_low: u32;
        let efer_high: u32;
        // SAFETY: reading control registers, RSP/RBP and EFER has no side
        // effects and is privileged at CPL0.
        unsafe {
            core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags));
            core::arch::asm!("mov {}, rbp", out(reg) rbp, options(nomem, nostack, preserves_flags));
            core::arch::asm!(
                "rdmsr",
                in("ecx") MSR_EFER,
                out("eax") efer_low,
                out("edx") efer_high,
                options(nomem, nostack, preserves_flags)
            );
        }
        CrashRegisters {
            cr0,
            cr2,
            cr3,
            cr4,
            efer: ((efer_high as u64) << 32) | efer_low as u64,
            rsp,
            rbp,
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        CrashRegisters::default()
    }
}

/// Park the CPU with interrupts disabled after a fatal panic.
pub fn halt_forever() -> ! {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    loop {
        // SAFETY: `cli`/`hlt` are privileged kernel instructions; interrupts
        // stay masked so an interrupt storm cannot wake the halted CPU.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack));
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_register_capture_is_safe_on_host() {
        let registers = crash_registers();
        assert_eq!(registers, CrashRegisters::default());
    }
}
