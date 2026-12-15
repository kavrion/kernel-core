# Módulos

| Módulo | Responsabilidad |
|---|---|
| `arch` | fachada de arquitectura: `early_init`/`init` y constantes (x86_64 por ahora) |
| `arch/x86_64` | GDT, TSS, IDT, excepciones, LAPIC/timer, reloj monótono TSC (`clock`), port I/O, entrada a ring 3 y entry de syscalls (`syscall` con retorno por `iretq` e `int 0x80`) |
| `paging` | builder de page tables 4 niveles, identity/direct map, bit software `SOFTWARE_SHARED` y compatibilidad de la ventana baja |
| `user_space` | región alta de 256 MiB, clone/clear/destroy de address spaces, validación PTE, mprotect/munmap y ownership de páginas compartidas |
| `frame` | frame allocator bitmap con hint next-fit, runs contiguos y contadores de doble liberación |
| `dma` | buffers DMA contiguos sobre la identidad, con acceso volátil y bounds checks |
| `fb` | ventana validada del framebuffer GOP; `FbMem::with_mut` es el único acceso mutable al firmware |
| `fpu` | estado x87/SSE por tarea con FXSAVE/FXRSTOR, scratch de usuario/kernel y CR0/CR4 |
| `cpu` | CPU id, `hlt`, TSC, CR3, features |
| `irq` | máscaras de interrupción, `IrqGuard`, `InterruptController` |
| `mem` | `PhysAddr`, `VirtAddr`, `Frame`, `Page`, `PageFlags`, traits de allocator/address space |
| `mmio` | ventanas MMIO validadas: claim físico único, acceso volátil 8/16/32/64 y slices, y seam `MmioMapper` para mapear con page tables |
| `sync` | `SpinLock`, `Once` |
| `task` | `Task`, `Context`, `TaskState` (incluye `Stopped`), `Scheduler` trait |
| `time` | `Duration`, `Instant`, `ClockSource`, `Timer` |
| `console` | trait `Console` y consola nula |
| `kma` | cargador KMA: `run` one-shot y `KmaManager` M3 con slots de 1 GiB en el slot PML4 288, W^X, `init`/`exit`, descarga con refcount/quiescencia, cuotas, stats/eventos, rollback y teardown de frames; `kma_image` planifica secciones con base y cuota, aplica relocaciones y valida `kma_module` |
| `error` | `KernelError` y mapeo a `errno` |
| `pe` | parser mínimo de cabeceras y secciones PE/COFF para mapear la imagen UEFI con W^X |

Contratos por dominio: [`tecnica.md`](tecnica.md) es el índice técnico y
[`estructura.md`](estructura.md) describe el árbol y los límites del repo.
