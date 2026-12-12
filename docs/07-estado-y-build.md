# Estado y build

Detalle canónico: [`README.md`](README.md) (portal y estado resumido) y
[`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md).

## Estado

F0 completo: GDT/TSS/IDT, excepciones, page tables propias, CR3, frame
allocator, LAPIC/timer periódico y entrada nativa `syscall` con retorno por
`iretq` (con `int 0x80` como compatibilidad). Sobre esa base, F1 y F2 usan ya:
mapping de user pages, entrada a ring 3, clonado/limpieza de la ventana de
usuario, FPU/SSE por tarea, DMA contiguo, port I/O, APIC/timer, FS base y los
helpers de frame. `kernel` consume `clone_user_space`, `clear_user_space`,
`destroy_user_space`, `with_root` y `reset_frame_for_exec` en
`fork`/`execve`/`exit`, y registra los hooks de salida de syscall y de timer;
la tabla de procesos, el scheduler y la política viven allí. F2.1 quedó cerrado
en `kernel` con page cache compartida (pins y `SOFTWARE_SHARED`) y job control
de PTY (`SIGSTOP`/`SIGCONT`, `WUNTRACED`/`WCONTINUED` y `TaskState::Stopped`);
este crate aporta los mecanismos de MMU y el vocabulario de estado.

La liberación de address spaces y de frames clonados ya existe
(`destroy_user_space`); faltan la liberación genérica de frames de DMA/page
cache, higher-half, scheduling SMP y per-CPU (las APs ya se aparcan),
XSAVE/AVX, IOAPIC/MSI y la división de
`paging.rs`/`syscall.rs` según los límites de tamaño. El acceso de bajo nivel
al framebuffer para la futura consola F4.0 queda encapsulado en
`fb::FbMem`; falta construir la consola y migrar el patrón de arranque. F4.1
incorpora `mmio::MmioRegion` para registros de dispositivo: valida y reclama el
rango físico, expone acceso volátil seguro y deja el mapeo real detrás de
`MmioMapper`, que `kernel` debe implementar con `PageTableBuilder`; no hay unmap
automático, IOMMU ni cambios de caché posteriores al mapeo.

KMA-M0 está implementado en `src/kma.rs`: el kernel embebe
`repos/kernel-libs/kma/fixtures/demo.kmod`, lo mapea en una ventana propia, aplica sus
tres relocaciones locales, ejecuta `init`/`exit` con W^X y libera tablas y
frames. No hay firmas (KMA-M1), imports ni descarga en caliente. El contrato y
los límites están en [`tecnica/05-kma-m0.md`](tecnica/05-kma-m0.md).

Tests de host: **163 en este crate** (13 de `smp`, 8 de `mmio`, 9 de `kma`). Los
smokes de QEMU/OVMF viven en `kernel-tests`.

## Build

```bash
cargo test -p kernel-core
```
