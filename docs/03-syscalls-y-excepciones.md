# Syscalls

Detalle canónico: [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md).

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

La región alta de usuario vive en `0x10_0000_0000..+4 GiB` y se valida con
page walk por PTE. La página de fault de ring 3 se entrega como `SIGSEGV` a
través de `exceptions::set_page_fault_hook`; un fault de ring 0 sigue siendo
diagnóstico y `halt`.

La puerta `int 0x80` se conserva como compatibilidad para el fixture L0: usa
el mismo handler con `rax`/`rbx`/`rcx`/`rdx` y, si no hay handler registrado,
mantiene el comportamiento heredado de consola. También retorna por `iretq`.

## Excepciones, timer y salida de syscall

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
  frame (176 bytes) y pilas de kernel (estática de 16 KiB para el slot 0 y pool
  fijo de 31 pilas hijas de 16 KiB para los slots 1..=31;
  `CHILD_STACK_PROCESS_LIMIT = 256`, en sync con `MAX_PROCESSES = 256` de
  `kernel`). El frame ya no se copia a la pila hija; se guarda por valor en la
  tabla de procesos. El scheduler de `kernel` da a los 256 slots pilas propias
  de 128 KiB en el heap (asignadas bajo demanda) y usa este pool estático solo
  como respaldo temprano.

`arch::set_syscall_exit_hook`, `arch::set_timer_hook`,
`arch::syscall_stack_top` y `arch::set_kernel_stack` son los wrappers públicos.
La política de scheduling y la tabla de procesos viven en `kernel`; este crate
solo prepara el mecanismo.

Limitaciones de este bloque: la base GS de usuario no se guarda por proceso
(siempre es 0; el context switch reprograma `GS:8` para la pila de kernel) y no
hay XSAVE/AVX: x87 y XMM se guardan por tarea con FXSAVE/FXRSTOR y `OSXSAVE` se
limpia, así que una instrucción AVX provoca `#UD`. El `TimerHook` ya cambia de
tarea; la política vive en `kernel`.
