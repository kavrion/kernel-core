//! kernel-core: the small trusted core (TCB) of kernel.
//!
//! This is the only crate allowed to contain `unsafe` code. It wraps MMIO,
//! page tables, interrupts, CPU state and synchronization in safe APIs used by
//! `kernel-services`.
//!
//! Rules:
//! - Every `unsafe` block has a `// SAFETY:` invariant.
//! - No `static mut`; state is per-CPU or behind locks.
//! - No allocation in early boot paths unless explicitly allowed.
#![cfg_attr(not(test), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod arch;
pub mod console;
pub mod cpu;
pub mod dma;
pub mod error;
pub mod fb;
pub mod fpu;
pub mod frame;
pub mod irq;
pub mod kma;
mod kma_image;
pub mod mem;
pub mod mmio;
pub mod paging;
pub mod pe;
pub mod rand;
pub mod sync;
pub mod task;
pub mod time;
pub mod user_space;

pub use error::{KernelError, KernelResult};

/// Re-export of the boot contract.
pub use kernel_boot::{BootError, BootInfo, FramebufferInfo, MemoryKind, MemoryRegion, PhysRange};

/// Version of the core interfaces; bumped on incompatible changes.
pub const CORE_VERSION: u32 = 1;
