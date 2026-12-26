# kernel-core — documentación

`docs/` es el portal de navegación del TCB de Kavrion. `kernel-core` encapsula
la parte peligrosa del kernel —MMU, interrupciones, DMA, FPU, CPU,
sincronización y cambio de contexto— para que `kernel` y los servicios se
escriban en Rust seguro. Esta carpeta no implementa nada: ordena qué documento
explica cada mecanismo, qué archivo lo contiene y qué test lo fija.

La documentación se organiza en cuatro niveles: este portal (`README.md`), el
índice técnico (`tecnica.md`), el detalle por dominio (`tecnica/01-...md` a
`tecnica/04-...md`, `tecnica/05-kma-m0.md` y `tecnica/06-kma-m3.md`) y
`estructura.md` (árbol, frontera de confianza y dónde añadir código). Los tests
de host viven en `src/` (incluidos `src/user_space/tests.rs` y
`src/kma/tests/`); los smokes de hardware viven en `kernel-tests`.

| Nivel | Documento | Rol |
|---|---|---|
| Portal | `README.md` (este archivo) | Navegación, mapa por tareas y estado resumido. |
| Índice | [`tecnica.md`](tecnica.md) | Tabla de dominios y criterio para elegir cada uno. |
| Detalle | [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md), [`02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md), [`03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md), [`04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md), [`05-kma-m0.md`](tecnica/05-kma-m0.md), [`06-kma-m3.md`](tecnica/06-kma-m3.md) | Contratos, firmas, tablas de bits, límites, cargador KMA-M0 y lifecycle M3. |
| Estructura | [`estructura.md`](estructura.md) | Árbol de `src/`, responsabilidades y límites de tamaño. |

## Cómo usar esta carpeta

| Necesitas | Empieza por | Después |
|---|---|---|
| Entender la frontera de confianza | [`01-proposito.md`](01-proposito.md) | [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md) |
| Cambiar page tables o address spaces | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §paging/user_space | [`../src/paging.rs`](../src/paging.rs), [`../src/user_space.rs`](../src/user_space.rs) |
| Tocar entrada de syscall, timer o excepciones | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §syscall/exceptions | [`../src/arch/x86_64/mod.rs`](../src/arch/x86_64/mod.rs) |
| Añadir un módulo o mover código | `estructura.md` §4 | Checklist de `estructura.md` §4 |
| Ver qué tests ejecutar | `estructura.md` §5 | Este documento, sección de tests |
| Saber qué falta o qué es deuda | [`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md) | Este documento, sección de límites |
| Cargar un módulo KMA-M0 o depurar `kernel: kma` | [`tecnica/05-kma-m0.md`](tecnica/05-kma-m0.md) | [`../src/kma/loader.rs`](../src/kma/loader.rs), [`../src/kma_image.rs`](../src/kma_image.rs), [`../../../repos/kernel-libs/kma`](../../../repos/kernel-libs/kma); `kma::tests`, `kma-smoke.py` |
| Descargar módulos, cuotas, stats/eventos o fuzzing KMA-M3 | [`tecnica/06-kma-m3.md`](tecnica/06-kma-m3.md) | [`../src/kma/manager.rs`](../src/kma/manager.rs), [`../src/kma/registry.rs`](../src/kma/registry.rs), [`../src/kma/tests/`](../src/kma/tests/) | Tests `kma::tests::{manager,quotas,telemetry,registry,fuzz}` |

Regla de lectura: `docs/README.md` orienta; `tecnica.md` indexa; los documentos
de `tecnica/` definen contratos; `estructura.md` explica el mapa físico y los
límites de tamaño. No copies aquí firmas completas ni el árbol de archivos.

## Inventario de documentos

| Documento | Qué contiene | Cuándo usarlo | A quién sirve | Secciones clave |
|---|---|---|---|---|
| [`../README.md`](../README.md) | Índice del repositorio | Enlaces a las páginas de `docs/` | Primera lectura | Enlaces |
| [`tecnica.md`](tecnica.md) | Índice breve: tabla de dominios y regla de lectura. | Para elegir el documento de detalle correcto. | Implementador y reviewer. | Documentos, Regla de lectura |
| [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md) | Propósito, frontera TCB/safe Rust y visión de módulos. | Antes de añadir responsabilidades o revisar el alcance. | Implementador y reviewer. | Frontera, Visión de módulos |
| [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) | `mem`, `paging`, `user_space`, `frame`, `dma` y `fb`; ownership de `SOFTWARE_SHARED` y ventana del framebuffer. | Para entender o cambiar MMU, address spaces, frames, DMA o el acceso al framebuffer. | Implementador y reviewer. | mem, paging, frame, dma, fb |
| [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) | Port I/O, LAPIC/ring 3, FPU, `sync`, IRQ, CPU, task/time, PE/console/error, excepciones y entry de syscall. | Para tocar interrupciones, contexto, FPU o syscalls. | Implementador y reviewer. | fpu, exceptions, syscall |
| [`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md) | Orden de inicialización, seguridad, testing y próximos pasos. | Para arrancar el TCB, auditar W^X/`unsafe` o planificar deuda. | Implementador, reviewer e integrador. | Inicialización, Seguridad, Testing |
| [`tecnica/05-kma-m0.md`](tecnica/05-kma-m0.md) | Contrato del cargador KMA-M0 one-shot, ventana W^X, relocaciones, fixture y smoke. | Para cargar/ejecutar el módulo demo o entender sus límites. | Implementador, reviewer e integrador. | Alcance, Contrato, Flujo, W^X, Fixture |
| [`tecnica/06-kma-m3.md`](tecnica/06-kma-m3.md) | KMA-M3: `KmaManager`, ciclo de vida load/unload, slots, teardown, rollback, cuotas, stats/eventos/logs, fuzzing y límites SMP/hardware. | Para usar la API persistente M3 o revisar qué queda diferido. | Implementador, reviewer e integrador. | Alcance, Registro, Manager, Cuotas, Ciclo de vida, Instrumentación, Fuzzing, Límites |
| [`estructura.md`](estructura.md) | Árbol de `src/`, responsabilidad por archivo, mapa de dependencias, TCB crítico, dónde añadir código/tests y límites. | Antes de crear o mover módulos, o para localizar código. | Implementador e integrador. | §1 Vista, §4 Dónde añadir, §5 Tests, §8 Notas |
| [`../LICENSE`](../LICENSE) y [`../NOTICE`](../NOTICE) | Licencia dual GPL-3.0-or-later/comercial y atribución. | Distribución y cabeceras de archivos. | Integrador. | Texto legal |

No hay `tests/`, `benches/`, `examples/` ni `scripts/` en el repo. La suite de
host se ejecuta con `cargo test -p kernel-core`; los smokes que ejecutan
hardware están fuera.

## Páginas del README raíz

El README raíz es un índice breve. El contenido que alojaba está en:

| Página | Contenido |
|---|---|
| [`01-proposito.md`](01-proposito.md) | Propósito del TCB y deuda documentada. |
| [`02-modulos.md`](02-modulos.md) | Tabla de módulos y responsabilidad de cada uno. |
| [`03-syscalls-y-excepciones.md`](03-syscalls-y-excepciones.md) | ABI de syscall, `InterruptFrame`, excepciones, timer y hooks de salida. |
| [`04-memoria-y-address-spaces.md`](04-memoria-y-address-spaces.md) | Clonado de address spaces, page cache compartida y reutilización del root para exec. |
| [`05-framebuffer.md`](05-framebuffer.md) | `fb::FbMem` y acceso validado al framebuffer GOP. |
| [`06-reglas.md`](06-reglas.md) | Reglas de `unsafe`, estado y dependencias. |
| [`07-estado-y-build.md`](07-estado-y-build.md) | Estado por fases y comando de test. |
| [`08-licencia-y-referencias.md`](08-licencia-y-referencias.md) | Documentación relacionada, licencia y workspace. |

## Mapa orientado a tareas

| Pregunta real | Documento y sección | Código | Test |
|---|---|---|---|
| ¿Dónde está el frame canónico y cómo se cambia de tarea? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §exceptions/syscall | [`../src/arch/x86_64/exceptions.rs`](../src/arch/x86_64/exceptions.rs), [`../src/arch/x86_64/syscall.rs`](../src/arch/x86_64/syscall.rs) | `interrupt_frame_layout`, `read_and_write_frame_roundtrip`, `reset_frame_for_exec_builds_a_clean_user_context` |
| ¿Cómo entra una syscall nativa y cómo vuelve por `iretq`? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §syscall | [`../src/arch/x86_64/syscall.rs`](../src/arch/x86_64/syscall.rs) | Tests de `syscall` (16) |
| ¿Cómo se construyen las page tables y se activa un root? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §paging | [`../src/paging.rs`](../src/paging.rs), [`../src/cpu.rs`](../src/cpu.rs) | Tests de `paging` (21) |
| ¿Cómo se clona, limpia y destruye un address space? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §paging/user_space | [`../src/user_space.rs`](../src/user_space.rs) | [`../src/user_space/tests.rs`](../src/user_space/tests.rs) (19) |
| ¿Cómo se valida un puntero de usuario antes de copiar? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §paging (user_space) | [`../src/user_space.rs`](../src/user_space.rs) (`validate_user_range`, `write_user_bytes`) | Tests de `user_space` |
| ¿Cómo se convierte un page fault de ring 3 en `SIGSEGV`? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §exceptions | [`../src/arch/x86_64/exceptions.rs`](../src/arch/x86_64/exceptions.rs), `kernel/src/process` | `high-smoke.py`, `signal-smoke.py` |
| ¿Cómo se reserva memoria física contigua para un driver? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §frame/dma | [`../src/frame.rs`](../src/frame.rs), [`../src/dma.rs`](../src/dma.rs) | Tests de `frame` (12) y `dma` (4) |
| ¿Cómo se accede a registros MMIO de forma segura? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §mmio | [`../src/mmio.rs`](../src/mmio.rs) (`MmioRegion`, `MmioMapper`) | Tests de `mmio` (8) |
| ¿Cómo accede la consola al framebuffer sin `unsafe`? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §fb | [`../src/fb.rs`](../src/fb.rs) | Tests de `fb` (12) |
| ¿Cómo se guarda x87/SSE por tarea y por qué AVX falla? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §fpu | [`../src/fpu.rs`](../src/fpu.rs) | Tests de `fpu` (5), `fpu-smoke.py` |
| ¿En qué orden se inicializan GDT, TSS, IDT, FPU y syscall? | [`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md) §inicialización | [`../src/arch/x86_64/mod.rs`](../src/arch/x86_64/mod.rs), [`../src/arch.rs`](../src/arch.rs) | `init_builds_tables_without_privileged_instructions` |
| ¿Cómo se evita un mapeo W^X? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §mem/paging | [`../src/mem.rs`](../src/mem.rs), [`../src/paging.rs`](../src/paging.rs) | Tests de `mem` y `paging` |
| ¿Cómo se comparte una página del page cache entre procesos? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §mem/paging | [`../src/mem.rs`](../src/mem.rs) (`PageFlags::SHARED`), [`../src/paging.rs`](../src/paging.rs) (`SOFTWARE_SHARED`), [`../src/user_space.rs`](../src/user_space.rs) | `clone_shares_software_shared_high_leaves`, `clear_skips_shared_cache_pages`, `unmap_clears_shared_without_freeing_and_frees_private`, `protect_preserves_the_shared_marker` |
| ¿Qué estados de tarea existen para job control? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §task/time | [`../src/task.rs`](../src/task.rs) | `task_lifecycle` |
| ¿Cómo reutiliza `execve` el root existente sin crear otro? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §paging | [`../src/paging.rs`](../src/paging.rs) (`with_root`), [`../src/user_space.rs`](../src/user_space.rs) (`clear_user_space`) | Tests de `paging`/`user_space` |
| ¿Cómo se cambia CR3 y la base FS de una tarea? | [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) §cpu | [`../src/cpu.rs`](../src/cpu.rs) | `switch_address_space_rejects_invalid_roots`, `fs_base_access_is_a_no_op_on_host` |
| ¿Qué contadores detectan doble liberación de frames? | [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §frame | [`../src/frame.rs`](../src/frame.rs) | `free_frame_detects_double_and_invalid_frees` |
| ¿Dónde añado una arquitectura nueva? | `estructura.md` §4 "Nueva arquitectura" | `src/arch/<arch>/` | Tests de host de la fachada |
| ¿Por qué `paging.rs` y `syscall.rs` no deben crecer más? | `estructura.md` §8 | [`../src/paging.rs`](../src/paging.rs), [`../src/arch/x86_64/syscall.rs`](../src/arch/x86_64/syscall.rs) | Revisión de tamaño en CI |

## Mapa de módulos y entry points

| Módulo | Archivo(s) | Responsabilidad | API pública | Tests |
|---|---|---|---|---|
| Fachada de arquitectura | [`../src/arch.rs`](../src/arch.rs) | `early_init`/`init`, entrada de syscall, hooks, timer, reloj monótono e interrupciones. | `early_init`, `init`, `init_syscall`, `set_syscall_handler`, `set_syscall_exit_hook`, `set_timer_hook`, `init_timer`, `wait_ticks`, `init_clock`, `monotonic_duration`, `monotonic_nanos` | 0 |
| x86_64 base | [`../src/arch/x86_64/mod.rs`](../src/arch/x86_64/mod.rs), `gdt.rs`, `tss.rs`, `idt.rs` | GDT/TSS/IDT, selectores, `RSP0`, IST1 y orden de init. | `GdtTable`, `IdtTable`, `Tss`, `set_rsp0`, `set_ist1`, `init`, constantes de selectores | 15 (mod 2, GDT 5, TSS 3, IDT 5) |
| Excepciones | [`../src/arch/x86_64/exceptions.rs`](../src/arch/x86_64/exceptions.rs) | Stubs 0..=31, frame de 22 `u64`, dispatcher y hook de page fault. | `InterruptFrame`, `exception_name`, `has_error_code`, `set_page_fault_hook` | 4 |
| Syscall entry | [`../src/arch/x86_64/syscall.rs`](../src/arch/x86_64/syscall.rs) | `syscall`/`iretq`, `int 0x80`, MSRs, área GS, pilas y helpers de frame. | `SyscallHandler`, `SyscallExitHook`, `SyscallFrame`, `init`, `set_handler`, `set_exit_hook`, `read_frame`, `write_frame`, `reset_frame_for_exec` | 16 |
| Timer y APIC | [`../src/arch/x86_64/timer.rs`](../src/arch/x86_64/timer.rs), `apic.rs` | LAPIC periódico, vector 32, EOI, tick, `TimerHook`, IPIs (ICR/ESR) y monotónico con fallback nominal. | `init`, `ticks`, `wait_ticks`, `set_timer_hook`, `monotonic_nanos`, `monotonic_duration`, `LocalApic` | 4 |
| Reloj monótono TSC | [`../src/arch/x86_64/clock.rs`](../src/arch/x86_64/clock.rs) | Calibración TSC con PIT canal 2 (IF=0), frecuencia validada 1 MHz..100 GHz y conversión de ciclos con wrap. | `read_tsc`, `frequency_from_samples`, `init`, `frequency_hz`, `is_calibrated`, `elapsed_nanos`, `elapsed_duration`, `ClockError` | 3 |
| Parking SMP | [`../src/arch/x86_64/smp/mod.rs`](../src/arch/x86_64/smp/mod.rs), [`trampoline.rs`](../src/arch/x86_64/smp/trampoline.rs) | Trampoline real-mode/protected/long con accesos de 16 bits relativos al segmento CS en la etapa real (páginas bajas por encima de 64 KiB incluidas), stacks y `INIT`-`SIPI`-`SIPI`; `ap_entry` carga GDT/IDT y halta. | `LowTrampolinePages`, `install`, `make_low_page_executable`, `start_ap`, `filter_ap_ids`, `wait_parked`, `parked_count`, `MAX_APS` | 13 |
| Port I/O y ring 3 | [`../src/arch/x86_64/port.rs`](../src/arch/x86_64/port.rs), `user.rs` | `in`/`out` para legacy y entrada a ring 3. | `inb`/`inw`/`inl`, `outb`/`outw`/`outl`, `unsafe user::enter` | 2 |
| Paging | [`../src/paging.rs`](../src/paging.rs) | Builder de 4 niveles, identidad/direct map, ventana baja, `SOFTWARE_SHARED` y traits de memoria. | `PageTableEntry` (`SOFTWARE_SHARED`, `is_shared`), `PageTable`, `PageTableBuilder`, `PageTableMemory`, `FrameSource`, `FrameMemory`, `IdentityPageMemory` | 21 |
| Address spaces | [`../src/user_space.rs`](../src/user_space.rs) | Región alta, clonado/limpieza/destrucción, ownership de `SOFTWARE_SHARED`, validación por PTE y mprotect/munmap. | `USER_HIGH_BASE`, `UserAccess`, `validate_user_range`, `clone_user_space`, `clear_user_space`, `destroy_user_space`, `protect_user_range`, `unmap_user_range`, `user_page_present`, `flush_tlb_range` | 19 |
| Frame allocator | [`../src/frame.rs`](../src/frame.rs) | Bitmap sobre el mapa UEFI, next-fit, runs contiguos y contadores. | `BitmapFrameAllocator::{new, init, alloc_frame, alloc_contiguous, free_frame, reserve_range}` y contadores | 12 |
| DMA | [`../src/dma.rs`](../src/dma.rs) | Buffers contiguos sobre identidad, acceso volátil y bounds checks; `read_u16` alineado sin fences por carga (el llamador fencea al observar cambio o tras el bucle). | `DmaBuffer::{alloc, phys, frame, len, as_slice, as_mut_slice, read_*, write_*}` | 4 |
| Framebuffer | [`../src/fb.rs`](../src/fb.rs) | Ventana GOP validada; único acceso mutable al firmware y único `unsafe` de framebuffer del TCB. | `FbMem::{new, from_info, with_mut, base, len, is_empty, width, height, stride, bytes_per_pixel, format}`, `BYTES_PER_PIXEL` | 12 |
| FPU | [`../src/fpu.rs`](../src/fpu.rs) | Estado x87/SSE por tarea con FXSAVE/FXRSTOR. | `FpuState`, `default_state`, `scratch_state`, `save_scratch_to`, `reset_scratch`, `restore`, `init` | 5 |
| CPU | [`../src/cpu.rs`](../src/cpu.rs) | `hlt`, TSC, CR3, FS base, cambio de address space y features. | `CpuId`, `current`, `halt`, `rdtsc`, `read_cr3`, `write_cr3`, `read_fs_base`, `write_fs_base`, `switch_address_space`, `CpuFeatures` | 4 |
| IRQ | [`../src/irq.rs`](../src/irq.rs) | Máscaras, `IrqGuard` e `InterruptController`. | `InterruptState`, `disable`, `enable`, `restore`, `IrqGuard`, `IrqNumber`, `InterruptController` | 1 |
| Memoria | [`../src/mem.rs`](../src/mem.rs) | Vocabulario de direcciones, frames, páginas, flags (incluido `SHARED`) y traits. | `PhysAddr`, `VirtAddr`, `Frame`, `Page`, `PageFlags` (`SHARED`), `FrameAllocator`, `AddressSpace` | 2 |
| MMIO | [`../src/mmio.rs`](../src/mmio.rs) | Ventanas MMIO validadas, claim físico único, acceso volátil y seam `MmioMapper`. | `MmioRegion` (`map`, `map_with_flags`, `read_*`, `write_*`, `read_slice`, `write_slice`), `MmioAccess`, `MmioMapper`, `MAX_MMIO_CLAIMS` | 8 |
| Sincronización | [`../src/sync.rs`](../src/sync.rs) | `SpinLock` y `Once`. | `SpinLock`, `SpinLockGuard`, `Once` | 3 |
| Task/time | [`../src/task.rs`](../src/task.rs), [`../src/time.rs`](../src/time.rs) | Vocabulario de tareas, contexto, scheduler, duración, instante y conversiones de ciclos/frecuencia con wrap. | `TaskId`, `ThreadId`, `TaskState`, `Context`, `Task`, `Scheduler`; `Duration`, `Instant`, `ClockSource`, `Timer`, `cycles_to_duration`, `cycles_to_nanos`, `elapsed_cycles`, `frequency_from_cycles`, `ExtendedCounter` | 7 |
| Console/error | [`../src/console.rs`](../src/console.rs), [`../src/error.rs`](../src/error.rs) | Trait de consola, consola nula, error interno y mapeo a `errno`. | `Console`, `NullConsole`, `KernelError`, `KernelResult` | 2 |
| PE | [`../src/pe.rs`](../src/pe.rs) | Parser mínimo PE/COFF para mapear la imagen UEFI con permisos. | `PeHeaders`, `PeSection`, `PeError` | 3 |
| KMA (M0-M3) | [`../src/kma/`](../src/kma/), [`../src/kma_image.rs`](../src/kma_image.rs), [`../src/kma/tests/`](../src/kma/tests/) | Cargador one-shot M0-M2 (firma Ed25519/keyring/revocación, exports/imports versionados, `kma_module`, `init`/`exit`, ventana W^X) y lifecycle M3: `KmaManager` con slots de 1 GiB en PML4 288, descarga con refcount/quiescencia/dependientes/generaciones, rollback de `init`/mapeo, teardown de page tables/frames, cuotas tipadas, `KmaStats`/`KmaEventLog`/`write_log` y fuzzing determinista de host. Cableado en `kernel/src/kma.rs`; SMP real y exposición por `/proc`/sysfs pendientes. | `KMA_IMAGE_BASE`, `KMA_SLOT_STRIDE`, `KMA_MAX_WINDOW_SLOTS`, `KMA_M0_MAGIC`, `KMA_M0_VERMAGIC`, `KmaContext`, `KmaModuleV1`, `KmaLoadError`, `KmaManagerError`, `KmaRun`, `KmaLoadReport`, `KmaUnloadReport`, `KmaKeyring`, `KmaRegistry`, `KmaQuotas`, `KmaQuotaError`, `KmaManager`, `KmaStats`, `KmaEvent`, `KmaEventLog`, `run`, `run_with_keyring`, `run_with_keyring_and_exports` | 41 |

Total: **209 tests de host**. La tabla resume responsabilidades; el detalle de
firmas y contratos está en `tecnica/02-paging-frames-dma.md`,
`tecnica/03-cpu-irq-fpu-syscall.md`, `tecnica/05-kma-m0.md` y
`tecnica/06-kma-m3.md` (índice en `tecnica.md`).

## Superficie pública y contratos estables

- `InterruptFrame` es el contexto canónico de 22 `u64`
  (`r15..rax, vector, error_code, rip, cs, rflags, rsp, ss`). Lo comparten
  excepciones, IRQ y la entrada `syscall`; si cambia el orden o el tamaño hay
  que actualizar los stubs asm, `kernel` y los documentos de `docs/tecnica/` a
  la vez.
- `PageTableBuilder` solo escribe a través de `PageTableMemory` y obtiene frames
  de `FrameSource`; el builder no activa CR3. `with_root` reutiliza un PML4
  existente sin zeroearlo ni reasignarlo y es la base de `execve`.
- `PageFlags::SHARED` se materializa como `PageTableEntry::SOFTWARE_SHARED`
  (bit 9): la hoja pertenece al page cache global y el address space no libera
  su frame. `protect`, `unmap` y `clone` deben conservar esa marca.
- `clone_user_space` copia las hojas privadas a frames nuevos: en la ventana
  baja solo las presentes con `USER`; en la región alta toda hoja presente no
  compartida, incluidas las `PROT_NONE` sin `USER`. Las `SOFTWARE_SHARED`
  conservan la dirección física y el llamador duplica el pin del page cache;
  las supervisoras se comparten.
- `clear_user_space` libera solo lo privado y limpia las compartidas sin liberar
  el frame; `destroy_user_space` exige que el root no esté en CR3.
- `validate_user_range` hace page walk por cada 4 KiB y devuelve `EFAULT` ante
  huecos, huge pages, hojas sin `USER`, escritura sin `WRITABLE`, overflow o
  dirección física cero. `write_user_bytes` es la variante con root explícito
  para rutas de finalización.
- `protect_user_range` conserva la dirección física y el marcador
  `SOFTWARE_SHARED`, rechaza W^X en mapeos de kernel/supervisor (los mapeos
  `USER` admiten W+X para la ABI Linux y el VMA de `kernel` lo limita a anónimo
  privado) y permite `PROT_NONE` reversible en la región alta. `unmap_user_range` libera frames privados, limpia las compartidas sin
  liberarlas y es idempotente.
- `BitmapFrameAllocator` solo marca como libres las regiones `Conventional` al
  inicializar, reserva el primer MiB y mantiene contadores de asignación,
  liberación, doble liberación y liberaciones inválidas. `alloc_contiguous` es
  la base de `DmaBuffer`.
- `FpuState` es una imagen FXSAVE de 512 bytes alineada a 16. `OSXSAVE` se
  limpia: AVX no se guarda y provoca `#UD` en vez de corromper YMM.
- `DmaBuffer` es `Copy` y aliasa los mismos frames; no tiene `Drop`, así que sus
  frames se filtran hasta que exista una ruta de liberación. En host los
  accesos devuelven `None` y solo se prueba la contabilidad.
- `fb::FbMem` es la única vía de acceso al framebuffer del firmware: valida
  base, geometría y overflow, expone `with_mut(len, f)` con un `&mut [u8]`
  limitado a la ventana y no es `Clone`/`Copy`. Solo puede existir una ventana
  viva; su único `unsafe` es el `from_raw_parts_mut` que confía en la identidad
  firmware/kernel. `kernel` y `kernel-gfx` no deben reconstruir un puntero
  desde `FramebufferInfo::base`.
- Los hooks (`set_syscall_exit_hook`, `set_timer_hook`,
  `set_page_fault_hook`) son mecanismo; la política de scheduler, entrega de
  señales y reaping vive en `kernel`.

Ejemplo de uso de dos contratos del TCB:

```rust
use kernel_core::arch::x86_64::exceptions::InterruptFrame;
use kernel_core::mem::PageFlags;

let frame = InterruptFrame::zeroed();
let [arg0, arg1, ..] = frame.args();
assert!(!frame.is_user());
assert_eq!((arg0, arg1), (0, 0));

let rx = PageFlags::READ.union(PageFlags::EXEC);
assert!(!rx.is_wx());
let rw = PageFlags::READ.union(PageFlags::WRITE);
assert!(!rw.is_wx());

let shared = PageFlags::READ.union(PageFlags::SHARED);
assert!(shared.contains(PageFlags::SHARED));
```

El ejemplo no toca hardware: los tests de host usan mocks y stubs para no
ejecutar `hlt`, `cli`, `lgdt`, `lidt`, `wrmsr` ni `mov cr3`.

## Tests y verificación

| Tipo | Qué cubre | Comando |
|---|---|---|
| Host (209) | Tipos, flags, page tables con mocks, address spaces y `SOFTWARE_SHARED`, frame allocator, DMA, MMIO (claims, acceso y mapeo), framebuffer, FPU, locks, tiempo, conversiones y calibración TSC pura, frame de interrupción, syscall entry, cargador KMA M0-M2, lifecycle/cuotas/telemetría M3 con mocks y fuzzing determinista de KMA. | `cargo test -p kernel-core --offline` |
| Compilación bare-metal | Que el TCB compila para `x86_64-unknown-none`. | `cargo check -p kernel-core --target x86_64-unknown-none --offline` |
| Lint | Ausencia de avisos en el TCB. | `cargo clippy -p kernel-core --target x86_64-unknown-none --offline -- -D warnings` |

Reparto orientativo: `paging` 21, `user_space` 19, `syscall` 16, `frame` 12,
`fb` 12, `kma` 41, GDT/FPU/IDT 5 cada uno, excepciones/CPU/DMA 4 cada uno, y el
resto de módulos entre 1 y 3. El total y el reparto se actualizan al cerrar
cada bloque.

Los smokes de guest, desde la raíz del workspace y con la imagen generada antes
con `cargo xtask image`:

```bash
./repos/kernel-tests/qemu/boot-smoke.sh esp
TIMEOUT=90 ./repos/kernel-tests/qemu/matrix-smoke.sh
python3 repos/kernel-tests/qemu/preempt-smoke.py esp
python3 repos/kernel-tests/qemu/fpu-smoke.py esp
python3 repos/kernel-tests/qemu/signal-smoke.py esp
python3 repos/kernel-tests/qemu/high-smoke.py esp
python3 repos/kernel-tests/qemu/filemap-smoke.py esp
python3 repos/kernel-tests/qemu/job-smoke.py esp
python3 repos/kernel-tests/qemu/pthread-smoke.py esp
python3 repos/kernel-tests/qemu/pty-smoke.py esp
python3 repos/kernel-tests/qemu/ptyjob-smoke.py esp
python3 repos/kernel-tests/qemu/ext4-smoke.py esp
python3 repos/kernel-tests/qemu/overlay-smoke.py esp
```

Este repo no lanza QEMU. `boot-smoke` valida GDT/IDT/CR3/timer a través del
arranque; `preempt`, `fpu`, `signal`, `high`, `filemap`, `job`, `pthread`,
`pty`, `ptyjob`, `ext4` y `overlay` ejercitan los mecanismos del TCB desde el
kernel y el userland. `filemap` valida los pins compartidos con
`/proc/meminfo`; `job` y `ptyjob` cubren `TaskState::Stopped` y el job control
de PTY.

## Límites, deuda y próximos pasos

- Las APs se aparcan tras `ExitBootServices` con `INIT`-`SIPI`-`SIPI` y
  `cli; hlt`; el planificador sigue siendo uniprocessor. El área GS de syscall,
  el APIC y el estado de timer son globales de una CPU. Faltan per-CPU,
  scheduling en APs, IPIs de reschedule y TLB shootdown.
- Sin higher-half/KASLR ni SMEP/SMAP. `CpuFeatures::detect` sigue siendo un
  placeholder que no lee CPUID.
- Sin XSAVE/AVX: `OSXSAVE` se limpia y una instrucción AVX provoca `#UD`.
- Sin IOAPIC/MSI y sin calibración del tick; el timer usa vector 32 y un
  `TIMER_INITIAL_COUNT` fijo.
- `src/paging.rs` (~1.8k líneas) y `src/arch/x86_64/syscall.rs` (~1.1k) superan
  el límite duro de 800 líneas. Deben dividirse antes de añadir más
  responsabilidades.
- KMA-M3 está implementado en `src/kma/` y probado en host con mocks de page
  tables/frames (slots de 1 GiB, teardown, cuotas, stats/eventos, rollback y
  fuzzing determinista). `KmaManager` está cableado en `kernel/src/kma.rs`
  para el arranque (fixtures demo/imports, `Busy`, descarga y rechazo del
  manipulado); la quiescencia real por CPU/TLB shootdown, la ejecución con APs
  y hardware real, la exposición por `/proc`/sysfs y el fuzzing con cobertura
  quedan diferidos a la fase hardware/SMP.
- El acceso al framebuffer ya está encapsulado en `fb::FbMem`, pero la consola
  F4.0 (cursor, scroll, fuentes y salida de logs) y la migración del patrón de
  `kernel/src/init.rs` siguen pendientes. Cualquier acceso nuevo debe usar
  `with_mut`; no se admite otro puntero al framebuffer.
- `mmio::MmioRegion` no desmapea al caer: `Drop` libera el claim físico, pero el
  mapeo sigue en page tables y el llamador debe retirarlo con su `MmioMapper`.
  No hay IOMMU ni cambios de atributos de caché después de mapear; `kernel`
  debe aportar el mapper real (`PageTableBuilder` con `with_root`), la
  asignación DMA y el probe del dispositivo.
- La entrada temprana usa una pila estática de 16 KiB para el slot 0 (PID 1) y
  un pool fijo de 31 pilas hijas de 16 KiB (`CHILD_STACK_COUNT = 31`,
  `CHILD_STACK_PROCESS_LIMIT = 256`, en sync con `MAX_PROCESSES = 256` de
  `kernel`); el scheduler de `kernel` usa pilas de 128 KiB en el heap asignadas
  perezosamente por slot (hasta 32 MiB) porque las estáticas desbordaban con
  `fork` + busybox. No cambiar el contrato de `set_kernel_stack` con una
  syscall en vuelo.
- `DmaBuffer` no libera frames; la contabilidad por proceso y los límites de
  memoria siguen pendientes. La liberación de address spaces sí existe y el
  reaping la usa.
- La base GS de usuario no se guarda por proceso (siempre 0); FS base sí. El
  page fault de ring 3 se entrega como `SIGSEGV`; otras excepciones de hardware
  todavía no se traducen a señales.
- Estado del workspace: F0 completo; F1, F2 y F2.1 cerrados. F2.1 quedó
  cerrado con page cache compartida (pins y `SOFTWARE_SHARED`) y job control de
  PTY (`SIGSTOP`/`SIGCONT`, `WUNTRACED`/`WCONTINUED` y `TaskState::Stopped`).
  F3 (ext4 RO, overlay y particiones) vive en `kernel-fs`, `kernel` y
  `libs/ext4-ro`, no en este crate.

## Documentos relacionados y reglas de dependencia

Dentro del workspace, por nombre:

- `kernel/docs/` (portal en `kernel/docs/README.md`): composición, scheduler, syscalls y política que consume
  este TCB.
- `kernel-fs/docs/README.md`, `kernel-net/docs/README.md` y
  `kernel-drivers/docs/README.md`: servicios que usan `mem`, `sync`, `time` y
  los wrappers de `arch`.
- `kernel-tests/qemu/README.md`: smokes de arranque, timer/preempción, FPU,
  señales, address spaces, virtio, ext4 y overlay.
- [`docs/estado-y-roadmap.md`](../../../docs/estado-y-roadmap.md),
  [`docs/estructura.md`](../../../docs/estructura.md) y
  [`docs/tecnica.md`](../../../docs/tecnica.md): estado del workspace,
  organización y criterios técnicos.
- [`kernel-libs/kma/README.md`](../../kernel-libs/kma/README.md) y
  [`kernel-libs/kma/docs/README.md`](../../kernel-libs/kma/docs/README.md):
  formato y parser KMA consumidos por `kernel-core`.
- [`kernel/docs/tecnica/03-memoria-y-page-cache.md`](../../kernel/docs/tecnica/03-memoria-y-page-cache.md):
  contexto de los subsistemas que más usan page tables por proceso, page cache
  y mmap file-backed.
- [`libs/README.md`](../../../libs/README.md): convención de extracción de
  librerías puras.

Reglas de dependencia:

```text
kernel-core -> kernel-abi, kernel-boot, kma (repos/kernel-libs/kma)
kernel, kernel-fs, kernel-net, kernel-drivers
    -> kernel-core
kernel-core -X-> kernel, kernel-fs, kernel-net, kernel-drivers, kernel-gfx
```

`kernel-core` no depende de servicios ni de crates externos. El grafo no tiene
ciclos; los tipos x86 crudos no deben filtrarse a los servicios.

## Cómo mantener este índice

1. Si creas, mueves o eliminas un módulo, actualiza la tabla de módulos y el
   mapa de tareas en el mismo cambio.
2. Si cambia el número o el reparto de tests, actualiza el total y la sección de
   verificación.
3. Si cambias `InterruptFrame`, `FpuState`, `Tss`, `PageFlags` o
   `PageTableEntry`, actualiza los tests de layout, los stubs asm, el documento
   de dominio de `tecnica/` y este índice. El bit software 9 (`SOFTWARE_SHARED`)
   no debe reutilizarse para otra cosa.
4. Si cambia el estado de fases, actualiza los límites sin anunciar SMP,
   higher-half, XSAVE o IOAPIC como disponibles.
5. Verifica los enlaces relativos (`../src/...`, `../README.md`, `tecnica.md`,
   `tecnica/`, `estructura.md`) y no uses rutas absolutas locales ni datos de
   entorno.
