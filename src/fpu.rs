//! Per-task x87/SSE context using FXSAVE/FXRSTOR.
//!
//! Every task owns a 512-byte [`FpuState`] image. On an entry from ring 3 the
//! assembly stubs store the live state in a scratch image before any Rust code
//! can use SSE; the scheduler copies that image into the task's state and
//! restores the state of the task that will resume. Ring-0 interrupts use a
//! second scratch image so the kernel's own SSE state survives the handler.
//!
//! AVX/XSAVE is deliberately not supported: [`init`] clears `CR4.OSXSAVE`, so
//! an AVX instruction faults instead of silently losing the upper halves of
//! the YMM registers. FXSAVE covers x87 and the 16 XMM registers only.
//!
//! The scratch images are defined in `.bss` by the [`global_asm!`] block at the
//! bottom of this module with the symbols `fpu_user_scratch` and
//! `fpu_kernel_scratch`, so the entry stubs can address them with a RIP-relative
//! operand without reserving a general-purpose register.

use core::cell::UnsafeCell;
use core::fmt;

/// Size in bytes of one FXSAVE/FXRSTOR image (x87 + SSE, no AVX).
pub const FPU_STATE_SIZE: usize = 512;

/// Default x87 control word (`0x037f`): all exceptions masked, 64-bit
/// precision and round to nearest.
pub const DEFAULT_CONTROL_WORD: u16 = 0x037f;
/// Default MXCSR (`0x1f80`): all SSE exceptions masked, round to nearest.
pub const DEFAULT_MXCSR: u32 = 0x1f80;

/// Offset of the x87 control word inside the FXSAVE image.
const CONTROL_WORD_OFFSET: usize = 0;
/// Offset of MXCSR inside the FXSAVE image.
const MXCSR_OFFSET: usize = 24;

/// Synthetic empty image with the default x87 control word and MXCSR.
const fn default_image() -> [u8; FPU_STATE_SIZE] {
    let mut bytes = [0u8; FPU_STATE_SIZE];
    let control = DEFAULT_CONTROL_WORD.to_le_bytes();
    bytes[CONTROL_WORD_OFFSET] = control[0];
    bytes[CONTROL_WORD_OFFSET + 1] = control[1];
    let mxcsr = DEFAULT_MXCSR.to_le_bytes();
    bytes[MXCSR_OFFSET] = mxcsr[0];
    bytes[MXCSR_OFFSET + 1] = mxcsr[1];
    bytes[MXCSR_OFFSET + 2] = mxcsr[2];
    bytes[MXCSR_OFFSET + 3] = mxcsr[3];
    bytes
}

/// Saved x87/SSE state of one task.
///
/// The bytes are the architectural FXSAVE image; only `FXSAVE`/`FXRSTOR`
/// interpret them. The 16-byte alignment is required by the ISA and lets a
/// stack temporary be restored in place.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FpuState {
    bytes: [u8; FPU_STATE_SIZE],
}

impl FpuState {
    /// Copy of a small synthetic default image for host tests and fallbacks.
    ///
    /// Only the x87 control word and MXCSR are non-zero; every other byte is
    /// zero, which is a valid empty x87/SSE image.
    const fn default_bits() -> Self {
        Self {
            bytes: default_image(),
        }
    }

    /// View the raw FXSAVE image.
    pub fn as_bytes(&self) -> &[u8; FPU_STATE_SIZE] {
        &self.bytes
    }

    /// Mutate the raw FXSAVE image.
    pub fn as_mut_bytes(&mut self) -> &mut [u8; FPU_STATE_SIZE] {
        &mut self.bytes
    }
}

impl Default for FpuState {
    fn default() -> Self {
        default_state()
    }
}

impl fmt::Debug for FpuState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let control = u16::from_le_bytes([self.bytes[0], self.bytes[1]]);
        let mxcsr = u32::from_le_bytes([
            self.bytes[MXCSR_OFFSET],
            self.bytes[MXCSR_OFFSET + 1],
            self.bytes[MXCSR_OFFSET + 2],
            self.bytes[MXCSR_OFFSET + 3],
        ]);
        write!(
            f,
            "FpuState {{ control_word: {control:#06x}, mxcsr: {mxcsr:#06x} }}"
        )
    }
}

/// One 512-byte, 16-byte aligned FXSAVE image in writable static storage.
#[repr(C, align(16))]
struct FpuScratch(UnsafeCell<[u8; FPU_STATE_SIZE]>);

// SAFETY: the bytes are only touched by the entry assembly (single CPU, with
// interrupts masked) and by the safe copy helpers below, which the callers
// invoke in the same scheduling windows. `UnsafeCell` makes the storage
// writable without `static mut`.
unsafe impl Sync for FpuScratch {}

/// Canonical state captured by [`init`] and copied by [`default_state`].
static FPU_TEMPLATE: FpuScratch = FpuScratch(UnsafeCell::new(default_image()));

/// Host-only stand-in for the assembly scratch image.
#[cfg(not(all(target_arch = "x86_64", not(test))))]
static HOST_USER_SCRATCH: FpuScratch = FpuScratch(UnsafeCell::new(default_image()));

// User scratch image used by the syscall and interrupt entries; the symbol is
// defined by the `global_asm!` block below.
#[cfg(all(target_arch = "x86_64", not(test)))]
unsafe extern "C" {
    static fpu_user_scratch: FpuScratch;
}

/// Default MXCSR word loaded by [`init`] (the instruction takes memory).
#[cfg(all(target_arch = "x86_64", not(test)))]
#[repr(C, align(4))]
struct MxcsrWord(u32);

#[cfg(all(target_arch = "x86_64", not(test)))]
static DEFAULT_MXCSR_WORD: MxcsrWord = MxcsrWord(DEFAULT_MXCSR);

/// Storage of the scratch image used on user entries.
fn scratch_storage() -> &'static FpuScratch {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: the symbol is a 512-byte, 16-byte aligned object in `.bss`
        // defined by the `global_asm!` block below; taking a shared reference to
        // the `UnsafeCell` wrapper does not read or write its bytes.
        unsafe { &fpu_user_scratch }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        &HOST_USER_SCRATCH
    }
}

/// Address of the user scratch image, for assembly use.
///
/// The pointer is valid for [`FPU_STATE_SIZE`] bytes and is aligned to 16. It
/// is exposed only so architecture entry code can name the buffer; callers
/// must not dereference it while an entry stub or a save is in flight.
pub fn scratch_ptr() -> *const u8 {
    scratch_storage().0.get().cast::<u8>()
}

/// Copy `src` into `dst`.
fn copy_scratch_to_state(dst: &mut FpuState, src: &FpuScratch) {
    // SAFETY: both buffers are valid for `FPU_STATE_SIZE` bytes and aligned to
    // 16; `dst` is a distinct local/table state and `src` is static. Callers
    // run with interrupts disabled, so the entry assembly cannot rewrite `src`
    // while the copy is in progress.
    unsafe {
        core::ptr::copy_nonoverlapping(
            src.0.get().cast::<u8>(),
            dst.bytes.as_mut_ptr(),
            FPU_STATE_SIZE,
        );
    }
}

/// Copy `src` into `dst`.
fn copy_scratch_to_scratch(dst: &FpuScratch, src: &FpuScratch) {
    // SAFETY: both are 512-byte, 16-byte aligned static images; `dst` is
    // writable storage (`.bss` on bare metal, a Rust static on the host) and
    // callers serialize against the entry stubs by running with interrupts
    // disabled.
    unsafe {
        core::ptr::copy_nonoverlapping(
            src.0.get().cast::<u8>(),
            dst.0.get().cast::<u8>(),
            FPU_STATE_SIZE,
        );
    }
}

/// Copy of the canonical default image.
///
/// On bare metal this is the image captured by [`init`] once `CR0`/`CR4` are
/// configured; on the host it is the fixed synthetic default. A new task starts
/// from this state.
pub fn default_state() -> FpuState {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        let mut state = FpuState::default_bits();
        copy_scratch_to_state(&mut state, &FPU_TEMPLATE);
        state
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        FpuState::default_bits()
    }
}

/// Copy of the current user scratch image.
///
/// On bare metal this is the state stored by the last ring-3 entry; on the host
/// it is the synthetic scratch image.
pub fn scratch_state() -> FpuState {
    let mut state = FpuState::default_bits();
    copy_scratch_to_state(&mut state, scratch_storage());
    state
}

/// Save the current user scratch image into `state`.
///
/// Used by the scheduler after every ring-3 entry, before choosing the next
/// task.
pub fn save_scratch_to(state: &mut FpuState) {
    copy_scratch_to_state(state, scratch_storage());
}

/// Reset the user scratch image to the canonical default.
///
/// `execve` calls this so the next syscall-exit hook stores a clean FPU state
/// for the new program image instead of the previous image's state.
pub fn reset_scratch() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        copy_scratch_to_scratch(scratch_storage(), &FPU_TEMPLATE);
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        copy_scratch_to_scratch(&HOST_USER_SCRATCH, &FPU_TEMPLATE);
    }
}

/// Restore `state` into the live x87/SSE registers.
///
/// On bare metal this is one `FXRSTOR`; on the host it is a no-op. The caller
/// must keep the state alive for the call and must be at a point where
/// clobbering the kernel's SSE registers is intended (the final step before
/// resuming a task), because the compiler is free to use SSE after this
/// returns.
#[inline(never)]
pub fn restore(state: &FpuState) {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: `state` is a live 512-byte, 16-byte aligned FXSAVE image and
        // FXSAVE/FXRSTOR is enabled by `init` (`CR0.EM`/`TS` clear, `CR0.MP`
        // set, `CR4.OSFXSR` set). The instruction only reads memory and
        // rewrites the FPU/SSE registers, which the out-of-line function
        // boundary lets the compiler treat as clobbered.
        unsafe {
            core::arch::asm!(
                "fxrstor [{}]",
                in(reg) state.bytes.as_ptr(),
                options(nostack, preserves_flags, readonly)
            );
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(test))))]
    {
        let _ = state;
    }
}

/// Enable FXSAVE/FXRSTOR and capture the canonical default state.
///
/// Clears `CR0.EM` and `CR0.TS`, sets `CR0.MP`, sets `CR4.OSFXSR` and
/// `CR4.OSXMMEXCPT`, and clears `CR4.OSXSAVE` (AVX is not saved). Then runs
/// `FNINIT`, loads the default MXCSR and stores the resulting image in the
/// template used by [`default_state`]. Host builds are a no-op.
///
/// Must run at CPL0 after the GDT/IDT are installed and before the first ring-3
/// entry.
#[inline(never)]
pub fn init() {
    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        // SAFETY: privileged control-register writes and FPU instructions
        // executed once at CPL0 during boot. The CR0/CR4 values are read back
        // so unrelated bits are preserved, and the template/word are aligned
        // statics owned by this module.
        unsafe {
            let mut cr0: u64;
            core::arch::asm!(
                "mov {}, cr0",
                out(reg) cr0,
                options(nomem, nostack, preserves_flags)
            );
            cr0 &= !((1 << 2) | (1 << 3));
            cr0 |= 1 << 1;
            core::arch::asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));

            let mut cr4: u64;
            core::arch::asm!(
                "mov {}, cr4",
                out(reg) cr4,
                options(nomem, nostack, preserves_flags)
            );
            cr4 |= (1 << 9) | (1 << 10);
            cr4 &= !(1 << 18);
            core::arch::asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));

            core::arch::asm!(
                "fninit",
                "ldmxcsr [{}]",
                in(reg) core::ptr::addr_of!(DEFAULT_MXCSR_WORD).cast::<u32>(),
                options(nostack, preserves_flags)
            );
            core::arch::asm!(
                "fxsave [{}]",
                in(reg) FPU_TEMPLATE.0.get().cast::<u8>(),
                options(nostack, preserves_flags)
            );
        }
    }
}

// Two 512-byte FXSAVE images for the entry stubs: user and kernel.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .bss
    .align 16
    .global fpu_user_scratch
fpu_user_scratch:
    .skip 512

    .align 16
    .global fpu_kernel_scratch
fpu_kernel_scratch:
    .skip 512
    "#
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::SpinLock;

    /// Serializes the tests that touch the global scratch image.
    static TEST_LOCK: SpinLock<()> = SpinLock::new(());

    fn control_word(state: &FpuState) -> u16 {
        u16::from_le_bytes([state.bytes[0], state.bytes[1]])
    }

    fn mxcsr(state: &FpuState) -> u32 {
        u32::from_le_bytes([
            state.bytes[MXCSR_OFFSET],
            state.bytes[MXCSR_OFFSET + 1],
            state.bytes[MXCSR_OFFSET + 2],
            state.bytes[MXCSR_OFFSET + 3],
        ])
    }

    #[test]
    fn state_is_512_bytes_and_aligned_to_16() {
        assert_eq!(FPU_STATE_SIZE, 512);
        assert_eq!(core::mem::size_of::<FpuState>(), FPU_STATE_SIZE);
        assert_eq!(core::mem::align_of::<FpuState>(), 16);
    }

    #[test]
    fn default_state_sets_control_word_and_mxcsr() {
        let state = default_state();
        assert_eq!(control_word(&state), DEFAULT_CONTROL_WORD);
        assert_eq!(mxcsr(&state), DEFAULT_MXCSR);
        // The synthetic default leaves x87 status/tag and the XMM registers at
        // zero; only the two control words are non-zero.
        assert!(state.bytes[2..24].iter().all(|byte| *byte == 0));
        assert!(state.bytes[28..].iter().all(|byte| *byte == 0));
        assert_eq!(FpuState::default().as_bytes(), state.as_bytes());
    }

    #[test]
    fn state_is_copy_and_byte_accessible() {
        let mut state = default_state();
        state.as_mut_bytes()[2] = 0xaa;
        let copy = state;
        assert_eq!(copy.as_bytes(), state.as_bytes());
        assert_eq!(copy.as_bytes()[2], 0xaa);
        assert_eq!(state.as_bytes()[2], 0xaa);
    }

    #[test]
    fn restore_is_a_noop_on_host() {
        let state = default_state();
        restore(&state);
        assert_eq!(state.as_bytes(), default_state().as_bytes());
    }

    #[test]
    fn scratch_roundtrip_uses_the_default_image() {
        let _guard = TEST_LOCK.lock();
        reset_scratch();
        let scratch = scratch_state();
        assert_eq!(scratch.as_bytes(), default_state().as_bytes());

        let mut saved = FpuState::default();
        saved.as_mut_bytes()[0] = 0;
        save_scratch_to(&mut saved);
        assert_eq!(saved.as_bytes(), scratch.as_bytes());

        let pointer = scratch_ptr();
        assert!(!pointer.is_null());
        assert_eq!(pointer as usize % 16, 0);
    }
}
