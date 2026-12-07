# kernel-core

Núcleo de confianza (TCB) de kernel. Es el **único** crate con `unsafe`, y debe
seguir siendo pequeño y auditable.

## Módulos

| Módulo | Responsabilidad |
|---|---|
| `arch` | constantes y hooks de arquitectura (x86_64 por ahora) |
| `arch/x86_64` | GDT, TSS, IDT, excepciones y entry stubs |
| `paging` | builder de page tables 4 niveles, identity/direct map |
| `frame` | frame allocator bitmap con hint next-fit |
| `cpu` | CPU id, `hlt`, TSC, CR3, features |
| `irq` | máscaras de interrupción, `IrqGuard`, `InterruptController` |
| `mem` | `PhysAddr`, `VirtAddr`, `Frame`, `Page`, `PageFlags`, traits de allocator/address space |
| `sync` | `SpinLock`, `Once` |
| `task` | `Task`, `Context`, `TaskState`, `Scheduler` trait |
| `time` | `Duration`, `Instant`, `ClockSource`, `Timer` |
| `console` | trait `Console` y consola nula |
| `error` | `KernelError` y mapeo a `errno` |

## Reglas

- `unsafe` solo aquí, con `// SAFETY:` y API segura alrededor.
- Sin `static mut`; estado per-CPU o con locks.
- Sin `unwrap`/`expect` en rutas de kernel.
- No depende de servicios (`fs`, `net`, `drivers`); solo de `kernel-abi`/`kernel-boot`.
- Los tests de host compilan el crate con `std` pero sin ejecutar instrucciones
  privilegiadas (`hlt`, `cli`, `lgdt`, `lidt`) fuera de `not(test)`.

## Estado

F0.2b: GDT/TSS/IDT cargados en UEFI, excepciones 0-31 instaladas,
page-table builder con identity/direct map y permisos por sección PE, frame
allocator bitmap operativo y **CR3 activado** en QEMU. Falta higher-half real,
SMP, LAPIC/timers y scheduler.

## Build

```bash
cargo test -p kernel-core
```

## License

GPL-3.0-or-later. Copyright (C) 2026 xscriptor <x@xscriptor.com>. See `LICENSE`.

## Workspace

This repository is part of the Kavrion kernel workspace. Cross-repo crates use
sibling path dependencies (`../kernel-*`); check out the full workspace to build.
