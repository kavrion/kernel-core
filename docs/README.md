# kernel-core — documentación

Índice de la documentación del TCB de Kavrion. `kernel-core` encapsula la parte
peligrosa del kernel (MMU, interrupciones, DMA, FPU, CPU, sincronización y
cambio de contexto) para que `kernel` y los servicios se escriban en Rust
seguro.

## Propósito

- Ser el crate con el `unsafe` estructural, con una API segura alrededor y
  `// SAFETY:` en cada bloque. Las excepciones de `kernel` en init/userland son
  deuda documentada, no parte del TCB.
- Construir y gestionar page tables, frames físicos, DMA, IRQ/APIC/timer, GDT,
  TSS, IDT, excepciones, FPU/SSE y la entrada de syscalls.
- Exponer vocabulario estable (`mem`, `task`, `time`, `sync`, `error`,
  `console`) para el resto del kernel.
- No implementar política de scheduler, VFS, red ni drivers: eso vive en
  `kernel` y sus servicios.

## Estado actual

- **F0 completo**: GDT/TSS/IDT, excepciones 0..=31, page tables de 4 niveles,
  CR3, frame allocator, ACPI/LAPIC/timer y entrada nativa `syscall`/`iretq`
  (con `int 0x80` como compatibilidad).
- **Base de F1/F2 consolidada**: mapping de user pages, entrada a ring 3,
  clonado/limpieza de la ventana de usuario, FPU/SSE por tarea con
  FXSAVE/FXRSTOR, DMA contiguo, port I/O, APIC/timer, FS base y helpers de
  frame. `kernel` ya consume estas primitivas en `fork`/`execve` y registra los
  hooks de salida de syscall y timer.
- **Pendiente**: liberación de frames/address spaces, higher-half/KASLR,
  SMP/per-CPU, SMEP/SMAP, XSAVE/AVX, IOAPIC/MSI y división de `paging.rs` y
  `arch/x86_64/syscall.rs` por tamaño.

Tests de host: **96 en este crate** (638 en el workspace a fecha de esta
revisión). Los smokes de QEMU/OVMF viven en `kernel-tests`.

## Por dónde empezar

| Documento | Contenido | Cuándo usarlo |
|---|---|---|
| [`../README.md`](../README.md) | Propósito, módulos, ABI de syscalls, estado y reglas | Primera lectura |
| [`tecnica.md`](tecnica.md) | Interfaces y contratos: mem, paging, frame, DMA, FPU, IRQ, excepciones, syscall entry, seguridad y testing | Para entender o cambiar un mecanismo |
| [`estructura.md`](estructura.md) | Árbol de `src/`, responsabilidad de cada archivo, mapa de dependencias, TCB crítico, dónde añadir código/tests y límites | Antes de crear o mover módulos, o para localizar código |
| [`../LICENSE`](../LICENSE) y [`../NOTICE`](../NOTICE) | Licencia GPL-3.0-or-later y atribución | Distribución y cabeceras |

## Orden de lectura recomendado

1. `README.md` raíz: qué ofrece el TCB y qué reglas respeta.
2. `docs/tecnica.md`: contratos de memoria, paging, interrupciones y syscalls.
3. `docs/estructura.md`: dónde está cada archivo y dónde va el código nuevo.

## Build y test rápido

```bash
source scripts/env.sh

cargo test -p kernel-core
cargo check -p kernel-core --target x86_64-unknown-none
cargo clippy -p kernel-core --target x86_64-unknown-none -- -D warnings
```

Los tests de host compilan el crate con `std` pero no ejecutan instrucciones
privilegiadas (`hlt`, `cli`, `lgdt`, `lidt`, `wrmsr`) fuera de `not(test)`. Los
smokes que sí ejecutan hardware viven en `kernel-tests`.

## Límites de confianza

| Dentro del TCB | Fuera del TCB |
|---|---|
| page tables, MMIO, IRQ, CPU, sync, DMA, FPU, time | VFS, red, drivers, gfx, política de scheduler |
| `unsafe` auditado | Rust seguro |

`kernel` depende de `kernel-core`; `kernel-core` solo depende de `kernel-abi` y
`kernel-boot`. Sin dependencias circulares y sin crates externos.

## Convenciones

- Documentación en español; código, identificadores y `// SAFETY:` en inglés.
- Sin emojis en archivos.
- Límite blando de 600 líneas por archivo y duro de 800; las excepciones
  actuales (`paging.rs`, `arch/x86_64/syscall.rs`) se dividen antes de crecer.
- No se modulariza asm de entrada/salida, GDT/TSS/IDT, context switch, paging
  core, frame allocator ni FPU si el movimiento añade riesgo.
- Licencia GPL-3.0-or-later en todo el repo.
