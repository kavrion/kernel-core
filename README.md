# kernel-core

Núcleo de confianza (TCB) de kernel. Es el crate donde el `unsafe` es
estructural, y debe seguir siendo pequeño y auditable. `kernel` conserva
algunos wrappers de init/userland como deuda documentada con `// SAFETY:`.

## Módulos

| Módulo | Responsabilidad |
|---|---|
| `arch` | fachada de arquitectura: `early_init`/`init` y constantes (x86_64 por ahora) |
| `arch/x86_64` | GDT, TSS, IDT, excepciones, LAPIC/timer, port I/O, entrada a ring 3 y entry de syscalls (`syscall` con retorno por `iretq` e `int 0x80`) |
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
| `kma` | cargador KMA-M0: ventana propia en el slot PML4 288, W^X, `init`/`exit` y liberación; `kma_image` planifica secciones, aplica relocaciones locales y valida `kma_module` |
| `error` | `KernelError` y mapeo a `errno` |
| `pe` | parser mínimo de cabeceras y secciones PE/COFF para mapear la imagen UEFI con W^X |

## Syscalls

La entrada nativa x86_64 usa `syscall` y retorna por `iretq` con la ABI Linux:
número en `rax`, argumentos en `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` y
resultado en `rax`. El stub construye el `InterruptFrame` canónico de 22 `u64`
(ss, rsp, rflags, cs, rip, error, vector, GPR) y comparte con las excepciones el
camino `pop...; add rsp, 16; iretq`. `arch::init_syscall()` prepara el área
per-CPU accesible por `GS`, la pila estática de 16 KiB y los MSR (`EFER.SCE`,
`STAR`, `LSTAR`, `FMASK`, `GS_BASE`, `KERNEL_GS_BASE`). El handler se registra
con `arch::set_syscall_handler`.

`InterruptFrame` expone `number()`, `args()`, `set_result()`, `user_rip()`,
`user_rsp()`, `user_rflags()`, `is_user()` y `zeroed()`. `SyscallFrame` se
mantiene como alias público durante la migración; `rcx`/`r11` ya son registros
reales y RIP/RFLAGS viven en sus campos, lo que permite guardar el contexto de
una tarea interrumpida por el timer.

La entrada guarda el estado x87/SSE con `FXSAVE` en un scratch de usuario antes
de llamar a Rust; `isr_common` hace lo mismo con la entrada ring 3 o con el
scratch de kernel en ring 0. El módulo `fpu` expone `FpuState` de 512 bytes y
`restore` (`FXRSTOR`) para que `kernel` guarde y restaure el estado por tarea.
No hay XSAVE/AVX: `CR4.OSXSAVE` se limpia y AVX provoca `#UD`.

La región alta de usuario vive en `0x10_0000_0000..+256 MiB` y se valida con
page walk por PTE. La página de fault de ring 3 se entrega como `SIGSEGV` a
través de `exceptions::set_page_fault_hook`; un fault de ring 0 sigue siendo
diagnóstico y `halt`.

La puerta `int 0x80` se conserva como compatibilidad para el fixture L0: usa
el mismo handler con `rax`/`rbx`/`rcx`/`rdx` y, si no hay handler registrado,
mantiene el comportamiento heredado de consola. También retorna por `iretq`.

### Excepciones, timer y salida de syscall

`exception_dispatch(frame) -> *mut InterruptFrame` atiende doble falta/page
fault/desconocidas con `halt`, vector 32 con `timer::on_timer()` + `TimerHook`
(solo si `cs & 3 == 3`) y vector 128 con `dispatch_int80`. `isr_common` hace
`mov rsp, rax` tras el `call`; por eso el hook puede devolver otro frame. El
hook se registra con `timer::set_timer_hook` (atomic); `kernel` registra
`process::on_timer`, que desaloja tareas de ring 3 en cada tick.

`x86_64_syscall_dispatch` devuelve el `InterruptFrame` desde el que debe
continuar el stub. Antes de llamar al handler publica el frame con
`current_frame()`; después escribe el resultado en `rax`, ejecuta el hook de
salida y limpia el puntero. El hook se registra con `set_exit_hook` y, por
defecto, es la identidad. Al volver, el ensamblador hace `mov rsp, rax` y
`swapgs` antes de los `pop`, de modo que un hook puede devolver otro contexto
copiado sobre la pila actual (cambio de tarea) sin tocar el resto del camino.

Para que `kernel` no necesite `unsafe`, el módulo expone además:

- `set_frame_result(frame, result)`: escribe `rax` en un frame no nulo.
- `read_frame(frame) -> Option<InterruptFrame>` y
  `write_frame(frame, &frame) -> bool`: copian el contexto completo por valor.
- `reset_frame_for_exec(frame, entry, stack_top)`: deja el frame listo para
  que `iretq` entre en otro programa. Pone a cero GPR, `vector` y `error_code`
  y fija `rip = entry`, `rsp = stack_top`, `cs = 0x23`, `ss = 0x1b`,
  `rflags = 0x202` (IF) y `rax = 0`. Valida que el frame, `entry` y
  `stack_top` no sean nulos y que la pila esté alineada a 16 bytes; devuelve
  `false` sin tocar el frame si algo falla.
- `frame_size()`, `stack_top()`, `set_kernel_stack(top)`,
  `kernel_stack_top()`, `child_stack_top(index)` y `CHILD_STACK_*`: tamaño del
  frame (176 bytes) y pilas de kernel (estática y pool de hijos). El frame ya
  no se copia a la pila hija; se guarda por valor en la tabla de procesos.

`arch::set_syscall_exit_hook`, `arch::set_timer_hook`,
`arch::syscall_stack_top` y `arch::set_kernel_stack` son los wrappers públicos.
La política de scheduling y la tabla de procesos viven en `kernel`; este crate
solo prepara el mecanismo.

Limitaciones de este bloque: la base GS de usuario no se guarda por proceso
(siempre es 0; el context switch reprograma `GS:8` para la pila de kernel) y no
hay XSAVE/AVX: x87 y XMM se guardan por tarea con FXSAVE/FXRSTOR y `OSXSAVE` se
limpia, así que una instrucción AVX provoca `#UD`. El `TimerHook` ya cambia de
tarea; la política vive en `kernel`.

### Clonado del address space

`paging::clone_user_window` construye un root nuevo para un proceso a partir
del root padre. Copia el PML4, crea un PDPT y un PD nuevos para la ventana,
clona los PT de la ventana y asigna frames nuevos a cada hoja `USER` copiando
su contenido con `FrameMemory::copy_frame`. Las hojas supervisoras y todo lo
que queda fuera de la ventana (identity map bajo, direct map, imagen del
kernel) se comparten con el padre. La ventana debe estar alineada a 4 KiB y
2 MiB, no vacía y dentro del primer 1 GiB; las huge pages en la ventana
devuelven `NotSupported`. El clonado no activa CR3: el llamador decide cuándo
cambiar de address space.

### Page cache compartida y ownership

`PageFlags::SHARED` (bit 7 de la máscara de política) se traduce en el bit
software 9 `PageTableEntry::SOFTWARE_SHARED`; no es un bit de hardware. Una hoja
marcada así pertenece al page cache global y el address space no puede liberar
su frame.

`user_space` aplica estas reglas de propiedad:

| Región | Hoja presente | Dueño y comportamiento |
|---|---|---|
| Baja (`USER_BASE..USER_LIMIT`) | con `USER` | datos del proceso; se copian, protegen y liberan con el address space |
| Baja | sin `USER` (supervisora) | alias de kernel compartido; nunca se copia, limpia ni libera |
| Alta (`USER_HIGH_BASE..+256 MiB`) | sin `SOFTWARE_SHARED` | datos del proceso, aunque sea `PROT_NONE` y haya perdido `USER` |
| Alta | con `SOFTWARE_SHARED` | página del page cache; se comparte por dirección y no se libera aquí |

Consecuencias:

- `clone_user_space` copia las hojas de datos a frames nuevos y comparte las
  `SOFTWARE_SHARED`; el llamador duplica el pin del page cache para el hijo.
- `clear_user_space` y `unmap_user_range` limpian las hojas compartidas sin
  llamar a `free_frame`; el page cache libera la página cuando su pin llega a
  cero.
- `protect_user_range` conserva el marcador `SOFTWARE_SHARED` porque solo
  reescribe `WRITABLE`, `USER` y `NO_EXECUTE`; volver desde `PROT_NONE` no
  pierde la propiedad de la página.
- `user_page_present` permite distinguir una VMA `PROT_NONE` materializada de
  una que nunca tuvo page tables.

### Reutilización del root para exec

`execve` no crea un address space nuevo: reutiliza el root del proceso actual
para conservar los mapeos de kernel compartidos y el resto del estado del
proceso. `paging` expone dos primitivas para ese camino:

- `PageTableBuilder::with_root(memory, frames, root)` construye un builder
  sobre un PML4 existente sin zeroearlo, sin reasignarlo y sin asignar frames.
  Solo valida que el frame esté alineado a 4 KiB y dentro del rango físico
  direccionable; el llamador garantiza que es un PML4 válido con los mapeos de
  kernel ya compartidos. A partir de ahí el builder puede mapear la nueva
  imagen con `map`/`map_huge` como cualquier otro.
- `paging::clear_user_window(memory, root, user_start, user_end)` recorre
  root, PDPT y PD y pone a cero las entradas PD que cubren la ventana. Aplica
  la misma validación que `clone_user_window` (rango no vacío, alineado a
  4 KiB y 2 MiB, dentro del primer 1 GiB) y exige que las entradas PML4 y
  PDPT estén presentes; una huge page dentro de la ventana devuelve
  `NotSupported` sin limpiar nada de forma parcial. No toca los mapeos de
  kernel fuera de la ventana.

La limpieza de la ventana baja no libera los PT ni los frames de datos antiguos:
es una primitiva de compatibilidad. El camino de `execve` del kernel usa
`user_space::clear_user_space`, que sí libera los frames privados y respeta las
hojas `SOFTWARE_SHARED`. Después de limpiar, el kernel carga la nueva imagen,
llama a `reset_frame_for_exec` sobre el frame guardado y deja que el hook de
salida reanude el proceso con el nuevo contexto.

### Framebuffer (F4.0)

`fb::FbMem` valida el `FramebufferInfo` del firmware (`base != 0`,
`stride >= width * 4`, `size >= stride * height`, sin overflow) y es la única
API que convierte el framebuffer en un slice mutable. `with_mut(len, f)`
comprueba que `1 <= len <= size` y pasa a `f` un `&mut [u8]`; el único
`unsafe` del módulo es `from_raw_parts_mut`, protegido por la identidad
firmware/kernel y por la propiedad exclusiva de `FbMem` (no es `Clone`/`Copy`
y solo puede existir una ventana viva). La consola F4.0 y `kernel-gfx` deben
consumir esta API y no volver a convertir `base` en puntero. En host,
`FbMem::from_test_buffer` permite probar los mismos límites con un `Vec<u8>`.

## Reglas

- `unsafe` solo aquí, con `// SAFETY:` y API segura alrededor.
- Sin `static mut`; estado per-CPU o con locks.
- Sin `unwrap`/`expect` en rutas de kernel.
- No depende de servicios (`fs`, `net`, `drivers`); solo de `kernel-abi`/`kernel-boot`
  y de la librería pura del workspace `repos/kernel-libs/kma`.
- El framebuffer solo se accede con `fb::FbMem`; ningún otro crate debe
  reconstruir un puntero desde `FramebufferInfo::base`.
- Los tests de host compilan el crate con `std` pero sin ejecutar instrucciones
  privilegiadas (`hlt`, `cli`, `lgdt`, `lidt`) fuera de `not(test)`.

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
los límites están en [`docs/tecnica/05-kma-m0.md`](docs/tecnica/05-kma-m0.md).

Tests de host: **163 en este crate** (13 de `smp`, 8 de `mmio`, 9 de `kma`). Los
smokes de QEMU/OVMF viven en `kernel-tests`.

## Build

```bash
cargo test -p kernel-core
```

## Documentación

- [`docs/README.md`](docs/README.md): portal, estado y por dónde empezar.
- [`docs/tecnica.md`](docs/tecnica.md): índice breve de los dominios técnicos.
- [`docs/tecnica/01-frontera-y-modulos.md`](docs/tecnica/01-frontera-y-modulos.md):
  propósito, frontera de confianza y visión de módulos.
- [`docs/tecnica/02-paging-frames-dma.md`](docs/tecnica/02-paging-frames-dma.md):
  `mem`, `paging`, `user_space`, `frame`, `dma`, `fb` y `mmio`.
- [`docs/tecnica/03-cpu-irq-fpu-syscall.md`](docs/tecnica/03-cpu-irq-fpu-syscall.md):
  CPU, interrupciones, FPU, excepciones y entrada de syscall.
- [`docs/tecnica/04-inicializacion-seguridad-testing.md`](docs/tecnica/04-inicializacion-seguridad-testing.md):
  orden de inicialización, seguridad, testing y próximos pasos.
- [`docs/estructura.md`](docs/estructura.md): árbol, TCB, dónde añadir código y
  tests, y límites del repo.

## License

Doble licencia: GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Copyright (C) 2026 Kavrion - X - Xscriptor <x@xscriptor.com>. See `LICENSE`, `LICENSE-GPL-3.0` and `COMMERCIAL.md`.

## Workspace

This repository is part of the Kavrion kernel workspace. Cross-repo crates use
sibling path dependencies (`../kernel-*`); check out the full workspace to build.
