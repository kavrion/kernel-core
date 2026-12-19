# kernel-core — CPU, interrupciones, FPU y syscall

Volver al [índice](../tecnica.md).

## 1. arch/x86_64::port

`inb`/`inw`/`inl` y `outb`/`outw`/`outl` envuelven las instrucciones `in`/`out`
para los I/O BAR de virtio legacy. Son privilegiadas y solo se compilan para
bare metal x86_64; en host son no-op y las lecturas devuelven 0. El llamador
elige puertos del kernel: escribir un puerto ajeno puede colgar o resetear la
máquina.

## 2. arch/x86_64::apic y user

`apic` modela el LAPIC por MMIO con los registros necesarios para el timer y
las IPIs: `LocalApic::new(base)`, `enable`, `set_timer_periodic`, `eoi`, `id`,
`esr`, `icr_low/high`, `send_init` y `send_startup`. El timer usa esa base y el
vector 32; el 8259 se enmascara en `timer::init`. Las IPIs usan destino físico,
esperan el bit de delivery-status con un presupuesto de `pause` y rechazan IDs
fuera de 8 bits. `user::enter(entry, stack_top)` es la única entrada a ring 3
cuando todavía no hay `iretq` desde una syscall; exige page tables y selectores
ya instalados. Ambos módulos son parte del TCB y no deben usarse desde
servicios.

## 2.1 arch/x86_64::smp (parking de APs)

Gate de F5/ADR-0021: el firmware arranca todas las CPUs, pero el kernel sigue
siendo uniprocessor. Tras `ExitBootServices` las APs conservan tablas de
firmware y pueden corromper memoria; `smp` las aparca antes de cualquier
driver.

- **Trampoline**: imagen de bytes de 4 KiB construida y probada en host, sin
  `global_asm`. La primera etapa (16 bits, entrada `SIPI` en `vector << 12`)
  calcula la base con `CS << 4`, carga una GDT privada y entra en 32 bits. La
  segunda activa PAE, `EFER.LME|NXE`, carga el CR3 del BSP y enciende paging
  con `CR0.PG|WP`. La tercera carga la pila propia y salta a `ap_entry`.
- **GDT del trampoline**: `0x08` código 64, `0x10` datos, `0x18` código 32. Los
  bits accessed están preactivados porque la página es RX y la CPU escribiría
  el bit A al cargar los descriptores con `CR0.WP=1`.
- **Páginas bajas**: solo regiones `Conventional` del mapa UEFI por debajo de
  640 KiB; se prefiere `0x8000`. Cada AP recibe su página y su pila estática de
  16 KiB. Tras escribir todas las páginas, el hueco huge de 2 MiB del address
  space de las APs se divide a 4K y solo las páginas de trampoline quedan RX;
  el resto sigue RW/NX.
- **Address space**: se clona el root de arranque; el clon se conserva para
  toda la vida del kernel, de modo que destruir el root de PID 1 en `exec` no
  deja a una AP apuntando a tablas liberadas.
- **Arranque**: `start_ap` envía `INIT` (10 ms con PIT canal 2), `SIPI`,
  200 us, `SIPI` y 200 us; `wait_parked` espera el contador atómico con
  timeout. `ap_entry` carga GDT/IDT compartidas, incrementa `PARKED_APS` y
  entra en `cli; hlt`. No usa heap ni toma locks de servicios.
- **Límites**: no se carga el TSS en las APs (un descriptor TSS busy no se
  puede cargar dos veces), no hay timer/APIC per-CPU, no se despiertan, no hay
  scheduling en APs ni IPIs de reschedule/TLB. Solo xAPIC (IDs <= 255); las
  entradas x2APIC se registran pero se filtran. Un fallo de arranque se registra
  como `kernel: ap timeout id=N` y no provoca pánico.

## 2.2 arch/x86_64::clock (reloj monótono)

`timer::ticks()` solo avanza cuando el CPU atiende el vector 32 con IF=1; un
syscall, un `cli` largo o una copia grande con IF=0 congelan el contador. El
reloj monótono usa el TSC (`rdtsc` precedido de `lfence`), legible con IF=0:

- `read_tsc()`: lectura ordenada; en host devuelve 0.
- `init()`: mide una ventana de 10 ms con el PIT canal 2 (modo 0, puertos
  `0x42`/`0x43`/`0x61`) y deriva la frecuencia con `frequency_from_samples`.
  Publica frecuencia y origen con atomics release/acquire; es idempotente y
  tolera fallos (devuelve `ClockError` sin bloquear el arranque).
- `frequency_from_samples(start, end, elapsed_nanos)`: valida muestra no vacía,
  usa delta modular de 64 bits y acepta solo 1 MHz..100 GHz; rechaza
  `InvalidSample`, `ImplausibleFrequency` y `CalibrationTimeout`.
- `elapsed_nanos()` / `elapsed_duration()`: `None` si no hay calibración;
  convierten con `time::cycles_to_nanos`/`cycles_to_duration` (división en
  `u128` y saturación a `u64::MAX`).

`timer::init` llama a `clock::init()` con las interrupciones todavía
enmascaradas antes de programar el LAPIC periódico. `timer::monotonic_nanos()`
y `timer::monotonic_duration()` usan el TSC calibrado y, si falla la
calibración, caen a `ticks()` con `NOMINAL_TICKS_PER_SEC = 100` (debe seguir
coincidiendo con `kernel::syscall::TIMER_TICKS_PER_SEC`). La fachada
`arch::init_clock()`, `arch::monotonic_nanos()` y `arch::monotonic_duration()`
expone el contrato a `kernel`.

Límites: no hay comprobación CPUID de TSC invariante (se asume frecuencia
constante durante la sesión), el reloj es de un solo CPU (los APs no comparten
calibración) y el tick LAPIC usado para quanta/deadlines sigue nominal y sin
calibrar.

## 3. fpu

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

## 4. sync

`SpinLock<T>` usa `AtomicBool` + `UnsafeCell`; `lock()` devuelve un guard RAII.
No es justo, no soporta PI y no enmascara IRQs. Mientras la entrada de syscall
mantiene IF=0 (ver §10), los handlers que pueden interrumpir una sección
crítica no deben tomar locks compartidos; el timer en ring 0 solo suma tick y
envía EOI. Cualquier cambio hacia IF=1 en syscalls exige auditar antes todos
los locks y el hook de salida. `Once` para inicialización única.

## 5. irq

`IrqGuard` desactiva interrupciones y las restaura al salir. En host es no-op;
en `target_os = "none"` usa `cli/sti`. `InterruptController` lo implementan
LAPIC/IOAPIC (x86) y GIC (ARM futuro). `wait_ticks` en `timer` habilita IF=1
sin restaurar el estado previo; quien necesite conservar el IF debe usar
`IrqGuard`/`restore` alrededor.

## 6. cpu

`hlt`, `rdtsc`, `read_cr3`, `write_cr3` (unsafe) y `CpuFeatures`. En host las
instrucciones privilegiadas no se ejecutan; en kernel sí.

## 7. task y time

Vocabulario compartido: `Task`, `Context`, `TaskState`, `Scheduler`;
`Duration`, `Instant`, `ClockSource`, `Timer`. `TaskState` incluye `Runnable`,
`Running`, `Blocked`, `Sleeping`, `Stopped` (parked por `SIGSTOP`/`SIGTSTP`
hasta `SIGCONT` o `SIGKILL`), `Zombie` y `Dead`; `is_runnable` solo acepta
`Runnable`/`Running`. La política (CFS/EEVDF) y la entrega de la señal viven en
`kernel`.

`time` aporta además funciones puras usadas por el reloj: `cycles_to_duration`,
`cycles_to_nanos`, `elapsed_cycles` (resta modular de 64 bits),
`frequency_from_cycles` y `ExtendedCounter` (extiende un contador que se
envuelve). `Instant::wrapping_duration_since` aplica la misma resta modular a
dos instantes. Las conversiones saturan a `u64::MAX` nanosegundos.

## 8. pe, console y error

`pe` parsea solo lo necesario de PE/COFF (`PeHeaders`, secciones, flags
`IMAGE_SCN_MEM_*`) para que `kernel` mapee `.text` RX y `.data/.bss` RW al
activar sus page tables; no es un loader. `console` define el trait `Console` y
`NullConsole`, y `error` define `KernelError`, `KernelResult` y el mapeo a
`errno` de Linux. Los tres son API estable para el resto del kernel y no
dependen de hardware concreto. La consola gráfica F4.0 no toca el framebuffer
directamente: consume `fb::FbMem` (ver
[02-paging-frames-dma.md](02-paging-frames-dma.md) §5), que es el único punto
con `unsafe` de framebuffer.

## 9. arch/x86_64::exceptions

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

En una entrada desde ring 0 (por ejemplo, la IRQ 32 dentro de un syscall si se
habilitara IF) el CPU solo empuja RIP/CS/RFLAGS: los slots `rsp`/`ss` del
frame de 22 palabras no existen en memoria. `exception_dispatch` solo lee
`vector` y `cs` para frames ring 0, e `isr_common` usa `iretq` de ring 0 (que
no restaura rsp/ss), por lo que el stub es correcto; el hook de proceso solo
se ejecuta para `cs & 3 == 3` y el timer ring 0 se limita a incrementar
`TICKS` y enviar EOI.

## 10. arch/x86_64::syscall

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

### Salida, frame actual y scheduling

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
- `child_stack_top(index)` y `CHILD_STACK_*`: pool estático temprano de 31
  pilas de 16 KiB para los procesos hijos (slots 1..=31; el slot 0 usa la pila
  estática de syscall). `CHILD_STACK_PROCESS_LIMIT = 256` documenta el límite de
  slots del scheduler y debe coincidir con `MAX_PROCESSES` de `kernel`; el pool
  estático sigue siendo fijo (496 KiB) y `child_stack_top` devuelve `None` para
  índices `>= CHILD_STACK_COUNT`. El frame ya no se copia allí; la pila solo se
  usa en la próxima entrada al kernel de esa tarea. El scheduler real de
  `kernel` mantiene pilas de 128 KiB en el heap asignadas perezosamente para
  los 256 slots y deja este pool como respaldo de la entrada temprana.

`dispatch_int80` no ejecuta el hook: el retorno por `iretq` no cambia.

### Interrupciones (IF) y auditoría del entry

`FMASK = 0x257fd5` limpia IF (además de TF, DF, IOPL, NT, RF, AC e ID) en cada
`syscall`; el stub no ejecuta `sti` en ningún punto. Todo el dispatcher, el
handler y el hook de salida corren con IF=0, y el único cambio a IF=1 ocurre
en el retorno a ring 3 (`iretq` carga RFLAGS de usuario) o en caminos
explícitos como `wait_ticks`/idle.

Por qué un `sti` "a ciegas" en el entry puede romper el manager:

- Antes de `swapgs` + `mov rsp, gs:[8]` el CPU está en CPL0 pero conserva RSP
  de usuario y GS de usuario. Una interrupción en ese hueco no cambia de pila
  (mismo privilegio) y ejecuta `isr_common`/`timer::on_timer` sobre la pila de
  usuario, pisando su red zone/stack y pudiendo provocar `#PF` en ring 0
  (halt). Si ocurre antes de `swapgs`, `gs:[0]`/`gs:[8]` son además la base 0
  de usuario.
- Con IF=1 tras cambiar a pila de kernel, una IRQ 32 en ring 0 es
  estructuralmente soportada (frame de 22 palabras con `rsp`/`ss` ausentes,
  `isr_common` usa `fpu_kernel_scratch` e `iretq` ring 0), pero abre ventanas
  de interrupción dentro de cualquier sección crítica con `SpinLock`, que no
  enmascara IRQs ni es reentrante. Hoy el timer ring 0 no toma locks, pero los
  handlers MSI/IPI y el scheduler asumen implícitamente IF=0.
- El hook de salida (`on_syscall_exit`) reescribe el frame vivo, cambia CR3,
  `TSS.RSP0` y `GS:8`, y llama a `fpu::restore` como último paso antes de
  `iretq`; con IF=1 una IRQ puede caer entre esas transiciones o después de
  restaurar el FPU de usuario (el stub ring 0 guardaría ese estado en
  `fpu_kernel_scratch` y lo restauraría, pero el contrato de "último paso" y
  `CURRENT_FRAME` queda frágil). Además `wait_ticks` deja IF=1 al salir y
  algunos call sites no lo restauran.

Mientras no se auditen y conviertan locks, hooks y caminos de idle a un modelo
irq-safe (y se valide en QEMU release F6), el entry mantiene IF=0 y el reloj
monótono se corrige con el TSC calibrado (§2.2), que no depende de que el CPU
atienda interrupciones.

### Reloj monótono en syscalls

`timer::monotonic_nanos()` y `timer::monotonic_duration()` son la fuente
recomendada para `CLOCK_MONOTONIC`, `CLOCK_MONOTONIC_RAW`, `CLOCK_BOOTTIME`,
`CLOCK_REALTIME` (epoch + duración), `gettimeofday`/`time`, `sysinfo` y
timestamps; se leen con IF=0. `kernel` todavía calcula esos valores con
`timer::ticks()` y la constante nominal de 100 Hz, así que la integración
pendiente debe consumir `arch::monotonic_nanos()`/`arch::monotonic_duration()`
o los equivalentes de `timer`. El `TimerHook`/scheduler y los deadlines que
usan `timer::ticks()` (quantum, `poll`, `timerfd`, alarmas) conservan su
semántica actual en ticks LAPIC; migrarlos exigiría escalar con la frecuencia
calibrada o pasar esos deadlines a nanosegundos.

Limitaciones de este bloque:

- el `TimerHook` ya cambia de tarea, pero la política (round-robin, quantum)
  vive en `kernel` y no hay prioridades;
- la base GS de usuario no se guarda por proceso (siempre es 0; el context
  switch reprograma `GS:8` para la pila de kernel y `FS` desde la tabla);
- no hay XSAVE/AVX: x87 y XMM se guardan por tarea con FXSAVE/FXRSTOR, pero
  `CR4.OSXSAVE` se limpia y una instrucción AVX provoca `#UD`;
- `fork` copia el contexto por valor en la tabla de procesos, sin pila de
  frames hija.
