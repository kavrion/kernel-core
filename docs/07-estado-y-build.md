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
cache, higher-half y scheduling SMP por CPU; las APs ya pasan a un idle con
interrupciones, `percpu` registra APIC/estado y `ipi` implementa IPIs fijas,
TLB shootdown con ack y self-tests. Falta runqueue por CPU, XSAVE/AVX,
IOAPIC/interrupt remapping y la división de `paging.rs`/`syscall.rs`. El acceso de bajo nivel
al framebuffer para la futura consola F4.0 queda encapsulado en
`fb::FbMem`; falta construir la consola y migrar el patrón de arranque. F4.1
incorpora `mmio::MmioRegion` para registros de dispositivo: valida y reclama el
rango físico, expone acceso volátil seguro y deja el mapeo real detrás de
`MmioMapper`, que `kernel` debe implementar con `PageTableBuilder`; no hay unmap
automático, IOMMU ni cambios de caché posteriores al mapeo.

KMA: `src/kma/loader.rs` conserva `kma::run` (ventana propia en el slot PML4
288, relocaciones, W^X, `init`/`exit` y liberación); `kernel/src/kma.rs` usa
`KmaManager` en el arranque con los fixtures demo e imports. M1 verifica firmas
Ed25519 con `KmaKeyring` (`DEFAULT_KEYRING`
con la clave de desarrollo), revocación por `(key_id, build_id)` y digest
canónico de `kma`; un fixture manipulado se rechaza con `BadSignature`. M2
añade exports del kernel (`kma_add`, `kma_kernel_magic`), imports versionados
por FNV-1a y `KmaRegistry` con dependencias/orden/ciclos/refcount. M3 añade
`KmaManager` en `src/kma/manager.rs`: slots independientes de 1 GiB, descarga
con quiescencia, rechazo por referencias (`Busy`), dependientes o
`NO_UNLOAD`, teardown de page tables/frames con `detach_slot`, rollback de
`init`/mapeo fallidos, handles con generación `u64`, cuotas tipadas
(`KmaQuotas`/`KmaQuotaError`), instrumentación (`KmaStats`, `KmaEventLog`,
`write_log`) y tests de fuzzing determinista de host. `KmaManager` ya está
cableado en `kernel/src/kma.rs`; la quiescencia real por CPU/TLB shootdown y la
validación en hardware/SMP quedan pendientes. Contratos en
[`tecnica/05-kma-m0.md`](tecnica/05-kma-m0.md) y
[`tecnica/06-kma-m3.md`](tecnica/06-kma-m3.md).

MSI/MSI-X: `arch/x86_64/msi.rs` reserva los vectores `0x50..0x60`, usa un stub
con `fxsave`, lee el ISR del LAPIC y despacha el handler registrado. IPIs
`0xF0`/`0xF1` comparten stub y despacho.

Tests de host: **209 en este crate** (41 de KMA-M0/M1/M2/M3, 13 de `smp`, 8 de
`mmio`, `percpu`/IPI, MSI, y conversiones/calibración del reloj monótono). Los
smokes de QEMU/OVMF viven en `kernel-tests`.

## Build

```bash
cargo test -p kernel-core
```
