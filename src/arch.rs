//! Architecture abstraction.
//!
//! v1 targets x86_64. ARM64 is planned; code outside `arch/` must not assume
//! x86-specific details.

pub mod x86_64;

/// Initialize the current architecture.
///
/// On x86_64 this installs the GDT, TSS and IDT. Kept as the original entry
/// point for the boot sequence.
pub fn early_init() {
    x86_64::early_init();
}

/// Initialize the current architecture.
pub fn init() {
    x86_64::init();
}

/// Initialize the native x86_64 `syscall` entry with its `iretq` return path.
///
/// Prepares the per-CPU GS area and kernel stack, then programs `EFER.SCE`,
/// `STAR`, `LSTAR`, `FMASK`, `GS_BASE` and `KERNEL_GS_BASE` on bare metal. Must
/// run after the GDT and TSS are installed.
pub fn init_syscall() {
    x86_64::syscall::init();
}

/// Register the handler used by the native syscall entry and the `int 0x80`
/// compatibility bridge.
pub fn set_syscall_handler(handler: x86_64::syscall::SyscallHandler) {
    x86_64::syscall::set_handler(handler);
}

/// Register the hook invoked after the native syscall handler and before
/// `iretq`.
///
/// The hook may return a different [`x86_64::syscall::SyscallFrame`] to switch
/// tasks; the assembly entry loads that frame before restoring registers. The
/// scheduling policy itself lives in `kernel`.
pub fn set_syscall_exit_hook(hook: x86_64::syscall::SyscallExitHook) {
    x86_64::syscall::set_exit_hook(hook);
}

/// Register the hook invoked for a timer IRQ that interrupted user mode.
///
/// The hook may return a different [`x86_64::exceptions::InterruptFrame`] to
/// switch tasks; the kernel registers `process::on_timer` for ring-3 frames.
pub fn set_timer_hook(hook: x86_64::timer::TimerHook) {
    x86_64::timer::set_timer_hook(hook);
}

/// Top of the static kernel stack used by the native syscall entry.
pub fn syscall_stack_top() -> u64 {
    x86_64::syscall::stack_top()
}

/// Set the kernel stack top loaded from `GS:8` on the next syscall.
///
/// Single-CPU: call only when no syscall is in flight on this CPU.
pub fn set_kernel_stack(top: u64) {
    x86_64::syscall::set_kernel_stack(top);
}

/// Enable maskable interrupts on the current CPU.
pub fn enable_interrupts() {
    x86_64::enable_interrupts();
}

/// Disable maskable interrupts and return the previous state.
pub fn disable_interrupts() -> crate::irq::InterruptState {
    x86_64::disable_interrupts()
}

/// Initialize the LAPIC timer from the ACPI MADT base address.
///
/// Also calibrates the free-running TSC against PIT channel 2 while interrupts
/// are masked; calibration failure is non-fatal and leaves the nominal tick
/// fallback active.
pub fn init_timer(local_apic_base: u32) -> Result<(), x86_64::timer::TimerError> {
    x86_64::timer::init(local_apic_base)
}

/// Wait for `count` timer ticks with interrupts enabled.
pub fn wait_ticks(count: u64) {
    x86_64::timer::wait_ticks(count)
}

/// Calibrate the monotonic TSC clock if it is not calibrated yet.
pub fn init_clock() -> Result<u64, x86_64::clock::ClockError> {
    x86_64::clock::init()
}

/// Monotonic time since clock initialization at boot as a
/// [`Duration`](crate::time::Duration).
///
/// Uses the calibrated TSC when available and falls back to the nominal LAPIC
/// tick rate otherwise. Readable with interrupts masked (`IF=0`).
pub fn monotonic_duration() -> crate::time::Duration {
    x86_64::timer::monotonic_duration()
}

/// Monotonic nanoseconds since clock initialization at boot, readable with
/// interrupts masked (`IF=0`).
pub fn monotonic_nanos() -> u64 {
    x86_64::timer::monotonic_nanos()
}
