# kernel-core — documentación técnica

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

### paging

`PageTableBuilder` construye tablas de 4 niveles a través de
`PageTableMemory` (tablas) y `FrameSource` (frames). En host se sustituyen por
mocks; en el kernel el backend es el identity/direct map.

Para procesos con address spaces separados, la API pública vive en
`src/user_space.rs` y cubre las dos regiones de usuario:

```text
USER_BASE..USER_LIMIT              ventana baja 0x0040_0000..0x0080_0000
USER_HIGH_BASE..USER_HIGH_LIMIT    región alta 0x10_0000_0000..+64 MiB
```

La ventana baja conserva el alias de identidad sobre los frames 4-8 MiB. La
región alta es VA puro, sin hojas supervisoras, y se mapea en PML4 0 / PDPT 64.
Las tablas de kernel (identidad, direct map, imagen) se comparten; solo son
privadas las tablas de usuario.

```rust
pub const USER_HIGH_BASE: u64 = 0x0000_0010_0000_0000;
pub const USER_HIGH_SIZE: u64 = 64 * 1024 * 1024;
pub const USER_HIGH_LIMIT: u64 = USER_HIGH_BASE + USER_HIGH_SIZE;

pub enum UserAccess { Read, Write }

pub fn validate_user_range<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    ptr: u64,
    len: u64,
    access: UserAccess,
) -> KernelResult<()>;

pub fn clone_user_space<M, F>(
    memory: &mut M,
    frames: &mut F,
    parent_root: Frame,
) -> KernelResult<Frame>
where
    M: PageTableMemory + FrameMemory,
    F: FrameSource;

pub fn clear_user_space<M, F>(
    memory: &mut M,
    frames: &mut F,
    root: Frame,
) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource;

pub fn destroy_user_space<M, F>(
    memory: &mut M,
    frames: &mut F,
    root: Frame,
) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource;

pub fn protect_user_range<M: PageTableMemory>(
    memory: &mut M,
    root: Frame,
    start: u64,
    end: u64,
    flags: PageFlags,
) -> KernelResult<()>;

pub fn unmap_user_range<M, F>(
    memory: &mut M,
    frames: &mut F,
    root: Frame,
    start: u64,
    end: u64,
) -> KernelResult<()>
where
    M: PageTableMemory,
    F: FrameSource;

pub fn flush_tlb_range(start: u64, end: u64);
```

Contratos:

- `clone_user_space` copia el root y crea un PDPT privado en PML4 0. Clona el
  PD y los PT de la ventana baja (PD 2..3) y, si existe, el PD y los PT de la
  región alta (PD 0..31 de PDPT 64). Cada hoja `USER` recibe un frame nuevo y
  se copia con `FrameMemory::copy_frame`; las hojas supervisoras y el resto de
  mapeos de kernel se comparten. El padre nunca se modifica. Cualquier fallo
  libera los frames y tablas ya asignados.
- `clear_user_space` libera las hojas `USER` y los PT privados de ambas
  regiones, deja el PD/PDPT/root para `destroy_user_space` y es idempotente.
  Nunca libera hojas supervisoras ni tablas de kernel.
- `destroy_user_space` limpia ambas regiones y libera el PD alto, el PD bajo,
  el PDPT y el root. El llamador garantiza que el root no está en CR3.
- `validate_user_range` hace page walk por cada 4 KiB y devuelve `EFAULT` ante
  overflow, direcciones no canónicas, rangos que cruzan el hueco entre
  regiones, tablas ausentes, huge pages, hojas sin `USER`, escritura sobre
  hoja no escribible o dirección física cero. Es la base de las copias de
  usuario y cubre también la región alta.
- `protect_user_range` cambia permisos preservando la dirección física, rechaza
  W^X y permite volver desde `PROT_NONE` (`USER` solo) a permisos normales en la
  región alta.
- `unmap_user_range` limpia hojas `USER` y libera sus frames; las hojas
  supervisoras se ignoran. `flush_tlb_range` ejecuta `invlpg` por página en
  bare metal y es no-op en host.
- `write_user_bytes` copia a una hoja de usuario validada con un root explícito;
  lo usan las rutas de finalización que ya mantienen `PROCESSES` y no pueden
  resolver el root actual otra vez.

`paging` conserva `clone_user_window`/`clear_user_window` para la ventana baja
como compatibilidad y tests; el kernel usa `user_space` para fork/exec/exit.

`IdentityPageMemory` implementa `FrameMemory` copiando 4096 bytes con
`core::ptr::copy_nonoverlapping`; la identidad cubre RAM y el contrato exige
frames distintos.

### frame

`BitmapFrameAllocator` inicializa el bitmap desde el memory map de UEFI: solo
`Conventional` queda libre y el primer MiB se reserva siempre. `alloc_frame`
usa un hint next-fit circular; `alloc_contiguous(count)` busca el primer run de
`count` frames libres consecutivos desde `RESERVED_LOW_PAGES`, puede cruzar
palabras de 64 bits, marca el run como usado y deja el hint tras el run.
`count == 0` y la falta de espacio devuelven `None` sin modificar el bitmap.
`free_frame` y `reserve_range` mantienen `free_frames`; además hay contadores
`allocated_frames`, `freed_frames`, `double_frees` e `invalid_frees`
(`free_frame` detecta doble liberación y frames fuera de rango). La liberación
automática de frames de page tables y address spaces ya existe en
`user_space::destroy_user_space`; los buffers DMA siguen sin `Drop`.

### dma

`DmaBuffer { frame, len }` reserva `count` frames contiguos del allocator y, en
bare metal, los zeroa a través de la identidad. `phys()`, `len()` y `frame()`
describen el rango para un descriptor de virtqueue. `as_slice`/`as_mut_slice`
dan acceso directo y `read_*`/`write_*`/`copy_*`/`read_bytes`/`write_bytes`
leen y escriben con volatile y fences `SeqCst`, con bounds checks (incluido
`checked_add`) y `None` fuera de rango. El device puede escribir en cualquier
momento: el llamador debe quiescerlo antes de compartir un slice. Los buffers
son `Copy` (los handles se copian a descriptores), así que las copias aliasan
la misma memoria física. No hay `Drop`: los frames se filtran hasta que exista
una API de liberación. En host no hay identidad: los slices son vacíos y los
accesos devuelven `None`, pero la contabilidad del allocator se prueba igual.

### arch/x86_64::port

`inb`/`inw`/`inl` y `outb`/`outw`/`outl` envuelven las instrucciones `in`/`out`
para los I/O BAR de virtio legacy. Son privilegiadas y solo se compilan para
bare metal x86_64; en host son no-op y las lecturas devuelven 0. El llamador
elige puertos del kernel: escribir un puerto ajeno puede colgar o resetear la
máquina.

### arch/x86_64::apic y user

`apic` modela el LAPIC por MMIO con los registros necesarios para el timer:
`LocalApic::new(base)`, `enable`, `set_timer_periodic`, `eoi` y lectura del id.
El timer usa esa base y el vector 32; el 8259 se enmascara en `timer::init`.
`user::enter(entry, stack_top)` es la única entrada a ring 3 cuando todavía no
hay `iretq` desde una syscall; exige page tables y selectores ya instalados.
Ambos módulos son parte del TCB y no deben usarse desde servicios.

### fpu

`fpu` guarda el estado x87/SSE por tarea con `FXSAVE`/`FXRSTOR` (sin AVX):

- `FpuState` es `#[repr(C, align(16))]` y contiene 512 bytes opacos. Expone
  `as_bytes`/`as_mut_bytes` y `Default`; el default sintético pone el control
  word x87 `0x037f` en el offset 0 y `MXCSR` `0x1f80` en el offset 24.
- `init()` (llamado desde `arch::init()` tras GDT/IDT) lee `CR0`, limpia `EM`
  (bit 2) y `TS` (bit 3), activa `MP` (bit 1); lee `CR4`, activa `OSFXSR`
  (bit 9) y `OSXMMEXCPT` (bit 10), y limpia `OSXSAVE` (bit 18) para que AVX
  quede deshabilitado en vez de perder YMM en silencio. Después ejecuta
  `FNINIT`, `LDMXCSR 0x1f80` y `FXSAVE` sobre la plantilla. En host es no-op.
- `fpu_user_scratch` y `fpu_kernel_scratch` son dos imágenes de 512 bytes
  alineadas a 16 en `.bss`, definidas por `global_asm!` en `fpu.rs`; los stubs
  las direccionan con `[rip + símbolo]`.
- APIs seguras: `default_state()` (copia de la plantilla), `scratch_state()`
  (copia del scratch de usuario), `save_scratch_to(&mut FpuState)`,
  `reset_scratch()` (plantilla -> scratch de usuario), `restore(&FpuState)`
  (`FXRSTOR` en bare metal, no-op en host) y `scratch_ptr()` para el
  ensamblador.

El estado de usuario se guarda en la **entrada**: el stub `syscall` ejecuta
`FXSAVE [rip + fpu_user_scratch]` tras cambiar a la pila de kernel, y
`isr_common` guarda en `fpu_user_scratch` o `fpu_kernel_scratch` según el RPL de
`CS`. En la salida, `isr_common` restaura el scratch de kernel para un frame
ring 0, el de usuario para `int 0x80` ring 3 (vector 128) y no toca nada para
el timer ring 3 (vector 32), porque el hook de proceso ya restauró el estado de
la tarea destino. El kernel conserva así su propio SSE a través de una IRQ
ring 0.

Limitación: no hay XSAVE/AVX; `OSXSAVE` se limpia y una instrucción AVX de
usuario provoca `#UD` en lugar de corromper el YMM.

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

### pe, console y error

`pe` parsea solo lo necesario de PE/COFF (`PeHeaders`, secciones, flags
`IMAGE_SCN_MEM_*`) para que `kernel` mapee `.text` RX y `.data/.bss` RW al
activar sus page tables; no es un loader. `console` define el trait `Console` y
`NullConsole`, y `error` define `KernelError`, `KernelResult` y el mapeo a
`errno` de Linux. Los tres son API estable para el resto del kernel y no
dependen de hardware concreto.

### arch/x86_64::exceptions

`InterruptFrame` es el **contexto canónico** del kernel: 22 `u64` en orden
`r15,r14,r13,r12,r11,r10,r9,r8,rbp,rdi,rsi,rdx,rcx,rbx,rax,vector,error,rip,cs,rflags,rsp,ss`.
Sus métodos `number()`, `args()`, `set_result()`, `user_rip()`, `user_rsp()`,
`user_rflags()`, `is_user()` y `zeroed()` permiten al resto del kernel trabajar
con él sin `unsafe`.

Los stubs `isr0..isr31`, `isr32` e `isr128` empujan el código de error (real o
cero) y el vector. `isr_common` guarda los GPR y, antes de llamar a Rust,
ejecuta `FXSAVE` en `fpu_user_scratch` si el `CS` del frame es ring 3 o en
`fpu_kernel_scratch` si es ring 0. Después llama a
`exception_dispatch(frame) -> *mut InterruptFrame`, hace `mov rsp, rax` y
restaura el FPU destino: `FXRSTOR` del scratch de kernel para un frame ring 0,
del scratch de usuario para `int 0x80` ring 3 (vector 128) y nada para el timer
ring 3 (vector 32), que ya fue restaurado por el hook de proceso. Termina con
pops, `add rsp, 16` e `iretq`. El dispatcher:

- vectores 8 (doble falta) y desconocidos: `halt`;
- vector 14 (page fault): si el frame es ring 3 y hay
  `PageFaultHook` registrado, el hook lo convierte en `SIGSEGV`; un fault de
  ring 0 o sin hook hace `halt` con diagnóstico;
- vector 32: `timer::on_timer()` (contador + EOI) y, si `cs & 3 == 3`, ejecuta
  el `TimerHook` registrado; sin hook devuelve el mismo frame;
- vector 128: `syscall::dispatch_int80` y devuelve el mismo frame.

`TimerHook = fn(*mut InterruptFrame) -> *mut InterruptFrame` se registra con
`timer::set_timer_hook` (atomic) y es el punto de enganche para la preempción.
`PageFaultHook` usa la misma firma y se registra con
`exceptions::set_page_fault_hook`; `kernel` instala `process::on_page_fault`.
`kernel` registra `process::on_timer`, que guarda el frame interrumpido, elige
otro proceso `Runnable` y devuelve su contexto para que `isr_common` lo restaure
con `iretq`; solo actúa si el frame es de ring 3. La IRQ no hace `swapgs` (solo usa el frame) y los vectores de
excepción desde ring 3 cambian a la pila `TSS.RSP0`.

### arch/x86_64::syscall

Entrada nativa `syscall` con retorno unificado por `iretq`. El stub:

1. `swapgs`, guarda `rsp` de usuario en `gs:[0]`, carga la pila de kernel de
   `gs:[8]` y ejecuta `FXSAVE [rip + fpu_user_scratch]` antes de que ningún
   código Rust pueda usar SSE. La instrucción no toca GPR.
2. Construye un `InterruptFrame` completo con 22 pushes (176 bytes, múltiplo de
   16): `ss=0x1b`, `rsp` usuario, `rflags=r11`, `cs=0x23`, `rip=rcx`,
   `error=0`, `vector=128`, `rax` (número) y los GPR. `rcx`/`r11` se guardan en
   `rip`/`rflags` **antes** de ceroar sus slots de registro (el `syscall`
   clobbea ambos).
3. `mov rdi, rsp; call x86_64_syscall_dispatch`. El `call` deja `rsp % 16 == 8`
   como exige SysV.
4. `mov rsp, rax; swapgs`, pops de r15..rax, `add rsp, 16` (vector/error) e
   `iretq`. El `SyscallExitHook` es quien restaura el FPU de la tarea destino
   justo antes de devolver el frame; el stub no repite `FXRSTOR` para no
   pisar el estado de un destino distinto al que hizo la syscall.

`SyscallFrame` sigue existiendo como alias de `InterruptFrame` para no romper
la API pública durante la migración. `rcx` y `r11` son ahora registros reales:
RIP y RFLAGS viven en `rip`/`rflags`. Eso es lo que permite guardar el contexto
de una tarea interrumpida por el timer sin perder `rcx`/`r11`.

- `x86_64_syscall_dispatch(frame: *mut InterruptFrame) -> *mut InterruptFrame`
  publica `CURRENT_FRAME`, llama al handler con `number`/`args`, escribe el
  resultado en `rax`, ejecuta el `SyscallExitHook` y limpia `CURRENT_FRAME`.
- `set_handler`: handler registrado en `AtomicUsize` con `store(Release)`; sin
  handler se devuelve `-ENOSYS`.
- `init`: área per-CPU (`user_rsp`, `kernel_rsp`), pila estática de 16 KiB
  alineada a 16 y, en bare metal, `EFER.SCE`, `STAR`, `LSTAR`, `FMASK`,
  `GS_BASE = 0` y `KERNEL_GS_BASE = &área`. `STAR` usa
  `(0x10 << 48) | (0x08 << 32)`; la mitad baja es la que usa `syscall` para
  entrar al kernel. `FMASK = 0x257fd5` (TF, IF, DF, IOPL, NT, RF, AC e ID).
- `entry_address`: dirección del stub, o 0 en host/test.
- `dispatch_int80`: puente de compatibilidad para el fixture L0. Usa `rax` como
  número y `rbx`/`rcx`/`rdx` como argumentos; si hay handler lo invoca y, si no,
  mantiene las syscalls de consola originales.

`arch::init_syscall()` y `arch::set_syscall_handler()` son los wrappers
públicos. La inicialización de MSR debe ocurrir después de instalar GDT/TSS,
porque `STAR` referencia sus selectores.

#### Salida, frame actual y scheduling

`x86_64_syscall_dispatch` publica el frame en `CURRENT_FRAME` (visible con
`current_frame()`), llama al handler, escribe el resultado en `rax` y ejecuta el
`SyscallExitHook` registrado con `set_exit_hook`. Sin hook, devuelve el mismo
frame (identidad). Después limpia `CURRENT_FRAME`.

El stub hace `mov rsp, rax` tras el `call`, antes de los `pop`. Así el hook
puede devolver un frame distinto (por ejemplo el contexto de otra tarea copiado
sobre la pila actual) y la salida `iretq` continúa desde ahí. El hook es el
punto de enganche del scheduler al salir de una syscall; la política y la tabla
de procesos viven en `kernel`.

APIs seguras para que `kernel` no use `unsafe`:

- `set_frame_result(frame, result)`: escribe `rax`; ignora punteros nulos.
- `read_frame(frame) -> Option<InterruptFrame>` y
  `write_frame(frame, &frame) -> bool`: copian el contexto completo por valor.
- `reset_frame_for_exec(frame, entry, stack_top)`: prepara el contexto de
  entrada a un programa nuevo. Valida frame, `entry` y `stack_top` no nulos y
  `stack_top` alineado a 16 bytes; después pone a cero GPR, `vector` y
  `error_code`, y deja `rip = entry`, `rsp = stack_top`,
  `cs = 0x23`, `ss = 0x1b`, `rflags = 0x202` y `rax = 0`. Devuelve `false` sin
  tocar el frame si la validación falla.
- `frame_size()`: tamaño del frame (22 registros, 176 bytes).
- `stack_top()`, `set_kernel_stack(top)` y `kernel_stack_top()`: pila estática
  de syscall y campo `kernel_rsp` del área `GS`. Es un contrato single-CPU:
  no cambiar la pila con una syscall en vuelo.
- `child_stack_top(index)` y `CHILD_STACK_*`: pool de pilas de kernel para los
  procesos hijos. El frame ya no se copia allí; la pila solo se usa en la
  próxima entrada al kernel de esa tarea.

`dispatch_int80` no ejecuta el hook: el retorno por `iretq` no cambia.

Limitaciones de este bloque:

- el `TimerHook` ya cambia de tarea, pero la política (round-robin, quantum)
  vive en `kernel` y no hay prioridades;
- la base GS de usuario no se guarda por proceso (siempre es 0; el context
  switch reprograma `GS:8` para la pila de kernel y `FS` desde la tabla);
- no hay XSAVE/AVX: x87 y XMM se guardan por tarea con FXSAVE/FXRSTOR, pero
  `CR4.OSXSAVE` se limpia y una instrucción AVX provoca `#UD`;
- `fork` copia el contexto por valor en la tabla de procesos, sin pila de
  frames hija.

## 4. Orden de inicialización

1. `arch::early_init()`: GDT/TSS/IDT y `fpu::init()` (CR0/CR4, FNINIT,
   plantilla FXSAVE). Las page tables las construye `kernel` con
   `PageTableBuilder`; aquí solo se preparan las primitivas.
2. `arch::init_syscall()`: área GS, pila de syscall y MSRs (`STAR`/`LSTAR`/
   `FMASK`/`EFER.SCE`); después de GDT/TSS.
3. `cpu::CpuFeatures::detect()`: hoy es un placeholder; la detección real de
   NX/SMEP/SMAP con CPUID está pendiente.
4. `sync`/`time`: relojes y locks.
5. `mem`: allocator físico y direct map.
6. `irq`: controlador de interrupciones.
7. `task`: scheduler (en kernel).

## 5. Seguridad

- W^X obligatorio: `PageFlags::is_wx()` se comprueba en `map`.
- KASLR, higher-half, SMEP y SMAP siguen pendientes; hoy no se activan y no se
  deben anunciar como disponibles. `CpuFeatures::detect` todavía no lee CPUID.
- `unsafe` auditado por release; Miri en tests de host donde aplique.
- Sin `static mut`; `SpinLock`/per-CPU.
- `FXSAVE`/`FXRSTOR` solo se habilitan con `CR0.EM`/`TS` limpios y
  `CR4.OSFXSR`; `OSXSAVE` se limpia para que AVX no pierda estado sin guardar.

## 6. Testing

- **96 tests de host en este crate** (638 en el workspace a fecha de
  2026-12-08): tipos, flags, page tables con mocks, frame allocator, DMA,
  FPU, locks, tiempo, frame de interrupción y syscall entry sin ejecutar
  instrucciones privilegiadas.
- Smokes de guest en QEMU/OVMF (`kernel-tests`) para `hlt`/`cli`/CR3, timer,
  preempción, FPU y virtio. Este repo no ejecuta QEMU.
- Fuzzing de page tables y `FrameAllocator` y KASAN-like/fault injection siguen
  pendientes.

## 7. Próximos pasos

1. Contabilidad fina y límites por proceso para frames y page cache; la
   liberación de address spaces y de los frames clonados ya existe en
   `user_space::destroy_user_space` y el reaping la usa.
2. Dividir `paging.rs` y `arch/x86_64/syscall.rs` por responsabilidad antes de
   añadir más código (superan el límite duro de 800 líneas).
3. Higher-half, KASLR, SMEP/SMAP y detección real de CPUID.
4. Per-CPU y SMP: sustituir el estado global de syscall/APIC por área por CPU,
   añadir IPIs y TLB shootdown.
5. IOAPIC/MSI, calibración del tick y prioridades de preempción.
6. XSAVE/AVX cuando el soporte de FPU por tarea se amplíe.
