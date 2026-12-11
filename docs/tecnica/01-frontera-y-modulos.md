# kernel-core — frontera y módulos

Volver al [índice](../tecnica.md).

## 1. Propósito

kernel-core es el **framework** que hace segura la parte peligrosa del kernel:
MMU, interrupciones, DMA, cambio de contexto, sincronización y CPU. El resto
del kernel (`kernel` y sus servicios) debe poder escribirse sin `unsafe`.

Es el equivalente reducido de OSTD (Asterinas), adaptado al alcance de kernel.

## 2. Frontera de confianza

| Dentro del TCB | Fuera del TCB |
|---|---|
| page tables, MMIO, IRQ, CPU, sync, time | VFS, red, drivers, DRM, scheduler policy |
| `unsafe` auditado | safe Rust |

Regla: si una API segura no puede encapsular una operación, se documenta y se
expone como `unsafe fn` con contrato explícito.

## 3. Visión de módulos

| Grupo | Módulos | Detalle |
|---|---|---|
| Memoria, DMA y framebuffer | `mem`, `paging`, `user_space`, `frame`, `dma`, `fb` | [02-paging-frames-dma.md](02-paging-frames-dma.md) |
| CPU, interrupciones y entrada | `arch/x86_64::{port,apic,user}`, `fpu`, `sync`, `irq`, `cpu`, `task`, `time`, `pe`, `console`, `error`, `arch/x86_64::{exceptions,syscall}` | [03-cpu-irq-fpu-syscall.md](03-cpu-irq-fpu-syscall.md) |
| Inicialización, seguridad y testing | orden de arranque, invariantes de seguridad, suite y deuda | [04-inicializacion-seguridad-testing.md](04-inicializacion-seguridad-testing.md) |

Los contratos de cada grupo viven en el documento enlazado. Este archivo solo
fija el propósito y la frontera; las firmas, tablas de bits y límites se
detallan en el dominio correspondiente.

El framebuffer del firmware queda detrás de `fb::FbMem`: la consola y
`kernel-gfx` consumen `with_mut` y no reconstruyen un puntero desde
`FramebufferInfo::base`. El único `unsafe` de esa ruta es el
`core::slice::from_raw_parts_mut` del módulo.
