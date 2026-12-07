# kernel-core — documentación técnica

## 1. Propósito

kernel-core es el **framework** que hace segura la parte peligrosa del kernel:
MMU, interrupciones, DMA, cambio de contexto, sincronización y CPU. El resto
del kernel (`kernel-services`) debe poder escribirse sin `unsafe`.

Es el equivalente reducido de OSTD (Asterinas), adaptado al alcance de kernel.

## 2. Frontera de confianza

| Dentro del TCB | Fuera del TCB |
|---|---|
| page tables, MMIO, IRQ, CPU, sync, time | VFS, red, drivers, DRM, scheduler policy |
| `unsafe` auditado | safe Rust |

Regla: si una API segura no puede encapsular una operación, se documenta y se
expone como `unsafe fn` con contrato explícito.

## 3. Módulos e interfaces

### mem

```rust
pub struct PhysAddr(u64);
pub struct VirtAddr(u64);
pub struct Frame(PhysAddr);
pub struct Page(VirtAddr);
pub struct PageFlags(u64);

pub trait FrameAllocator {
    fn alloc_frame(&self) -> Option<Frame>;
    unsafe fn free_frame(&self, frame: Frame);
}

pub trait AddressSpace {
    fn map(&mut self, page: Page, frame: Frame, flags: PageFlags) -> KernelResult<()>;
    fn unmap(&mut self, page: Page) -> KernelResult<Frame>;
    fn protect(&mut self, page: Page, flags: PageFlags) -> KernelResult<()>;
}
```

Invariantes:

- `PageFlags::is_wx()` debe ser siempre `false` en mapeos válidos.
- `Frame::from_number` y `number` son la única conversión permitida.
- `free_frame` es `unsafe`: el dueño demuestra que no hay referencias.

### sync

`SpinLock<T>` usa `AtomicBool` + `UnsafeCell`; `lock()` devuelve un guard RAII.
No es justo y no soporta PI: suficiente para F0/F1. `Once` para inicialización
única.

### irq

`IrqGuard` desactiva interrupciones y las restaura al salir. En host es no-op;
en `target_os = "none"` usa `cli/sti`. `InterruptController` lo implementan
LAPIC/IOAPIC (x86) y GIC (ARM futuro).

### cpu

`hlt`, `rdtsc`, `read_cr3`, `write_cr3` (unsafe) y `CpuFeatures`. En host las
instrucciones privilegiadas no se ejecutan; en kernel sí.

### task / time

Vocabulario compartido: `Task`, `Context`, `TaskState`, `Scheduler`;
`Duration`, `Instant`, `ClockSource`, `Timer`. La política (CFS/EEVDF) vive en
`kernel`.

## 4. Orden de inicialización

1. `arch::early_init()`: GDT/IDT, page tables tempranas, stack.
2. `cpu::CpuFeatures::detect()`: NX/SMEP/SMAP.
3. `sync`/`time`: relojes y locks.
4. `mem`: allocator físico y direct map.
5. `irq`: controlador de interrupciones.
6. `task`: scheduler (en kernel).

## 5. Seguridad

- W^X obligatorio: `PageFlags::is_wx()` se comprueba en `map`.
- KASLR y SMEP/SMAP se activan en F0/F1.
- `unsafe` auditado por release; Miri en tests de host donde aplique.
- Sin `static mut`; `SpinLock`/per-CPU.

## 6. Testing

- Unit tests de host para tipos, flags, locks y tiempo.
- Tests de `target_os = "none"` en QEMU para `hlt`/`cli`/CR3.
- Fuzzing de page tables y `FrameAllocator` (F1).
- KASAN-like/fault injection en F2.

## 7. Próximos pasos

1. Page tables reales (PML4/PDPT/PD/PT) y `AddressSpace`.
2. Buddy allocator + slab.
3. GDT/IDT/TSS y entry de syscalls.
4. LAPIC/IOAPIC/timers.
5. Per-CPU y SMP.
