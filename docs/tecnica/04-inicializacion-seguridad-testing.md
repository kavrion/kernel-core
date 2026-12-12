# kernel-core — inicialización, seguridad y testing

Volver al [índice](../tecnica.md).

## 1. Orden de inicialización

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
8. `kma::run`: tras CR3 y parking de APs, carga el fixture KMA-M0, aplica
   relocaciones locales, ejecuta `init`/`exit` con W^X y libera la ventana.
   Un fallo se registra y no bloquea el arranque.

## 2. Seguridad

- W^X obligatorio: `PageFlags::is_wx()` se comprueba en `map`.
- `SOFTWARE_SHARED` es la única marca que impide liberar un frame de usuario;
  el dueño es el page cache del kernel y el pin se contabiliza fuera de este
  crate. `protect` no debe perder el bit 9.
- KASLR, higher-half, SMEP y SMAP siguen pendientes; hoy no se activan y no se
  deben anunciar como disponibles. `CpuFeatures::detect` todavía no lee CPUID.
- `unsafe` auditado por release; Miri en tests de host donde aplique.
- KMA-M1 verifica firma Ed25519, keyring y revocación antes de mapear, pero
  ejecuta el módulo en ring 0: la frontera de
  confianza es la firma Ed25519 de KMA-M1. M0 rechaza imports, dependencias y
  módulos con flags SMP/`NO_UNLOAD`, y libera siempre la ventana tras `exit`.
- El framebuffer del firmware solo se toca a través de `fb::FbMem`. Su único
  `unsafe` es `core::slice::from_raw_parts_mut`; `kernel` y `kernel-gfx` no
  deben reconstruir un puntero desde `FramebufferInfo::base`.
- Sin `static mut`; `SpinLock`/per-CPU. El claim de `FbMem` es un `AtomicBool`
  con liberación en `Drop`. `MmioRegion` reclama el rango físico en una tabla
  acotada con `SpinLock`, comprueba límites/alineación antes de cada acceso y
  solo usa volátiles dentro de bloques `unsafe` con `// SAFETY:`.
- `FXSAVE`/`FXRSTOR` solo se habilitan con `CR0.EM`/`TS` limpios y
  `CR4.OSFXSR`; `OSXSAVE` se limpia para que AVX no pierda estado sin guardar.

## 3. Testing

- **163 tests de host en este crate**: tipos, flags, page tables con mocks,
  frame allocator, DMA, ventanas MMIO, framebuffer, FPU, locks, tiempo, frame
  de interrupción, syscall entry, address spaces, ownership de páginas
  compartidas y cargador KMA-M0 sin ejecutar instrucciones privilegiadas.
  `user_space` aporta 19, `paging` 21, `syscall` 16, `fb` 12, `mmio` 8 y `kma` 9.
- Smokes de guest en QEMU/OVMF (`kernel-tests`) para `hlt`/`cli`/CR3, timer,
  preempción, FPU, señales, `mmap` file-backed con pins compartidos, job
  control, PTY y KMA-M0 (`kma-smoke.py`). Este repo no ejecuta QEMU.
- Fuzzing de page tables y `FrameAllocator` y KASAN-like/fault injection siguen
  pendientes.

## 4. Próximos pasos

1. Cuotas y límites por proceso para frames y pins de page cache; la
   liberación de address spaces y de los frames clonados ya existe en
   `user_space::destroy_user_space` y el reaping la usa.
2. Dividir `paging.rs` y `arch/x86_64/syscall.rs` por responsabilidad antes de
   añadir más código (superan el límite duro de 800 líneas).
3. Higher-half, KASLR, SMEP/SMAP y detección real de CPUID.
4. Per-CPU y SMP: sustituir el estado global de syscall/APIC por área por CPU,
   añadir IPIs y TLB shootdown.
5. KMA-M1: verificador Ed25519, keyring, imports versionados y descarga en
   caliente con refcount/quiescencia.
5. IOAPIC/MSI, calibración del tick y prioridades de preempción.
6. XSAVE/AVX cuando el soporte de FPU por tarea se amplíe.
7. Invalidación/unmap atómico de pins para que tmpfs pueda compartir páginas;
   hoy solo los inodos inmutables son `cache_sharable`.
8. Construir la consola F4.0 sobre `fb::FbMem` (cursor, scroll, fuentes y
   salida de logs) y eliminar el patrón de escritura directa de
   `kernel/src/init.rs`.
