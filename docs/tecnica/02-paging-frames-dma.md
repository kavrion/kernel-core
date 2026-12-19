# kernel-core — paging, frames y DMA

Volver al [índice](../tecnica.md).

## 1. mem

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

Bits de `PageFlags` (máscara de política, `u64`):

| Flag | Bit | Uso |
|---|---:|---|
| `READ` | 0 | legible; en x86 `PRESENT` ya implica lectura |
| `WRITE` | 1 | escribible; se rechaza junto a `EXEC` |
| `EXEC` | 2 | ejecutable; si falta se activa `NO_EXECUTE` |
| `USER` | 3 | accesible desde ring 3; habilita W+X de usuario (política en `kernel`) |
| `GLOBAL` | 4 | entrada global de TLB |
| `CACHE_DISABLE` | 5 | `PCD` |
| `WRITE_COMBINE` | 6 | `PWT` |
| `SHARED` | 7 | página del page cache global; se traduce al bit software 9 del PTE |

Invariantes:

- `PageFlags::is_wx()` debe ser siempre `false` en mapeos válidos.
- `PageFlags::SHARED` no es un permiso de hardware: `paging` lo convierte en
  `PageTableEntry::SOFTWARE_SHARED` y `user_space` lo usa para no liberar el
  frame, que pertenece al page cache.
- `Frame::from_number` y `number` son la única conversión permitida.
- `free_frame` es `unsafe`: el dueño demuestra que no hay referencias.

## 2. paging

`PageTableBuilder` construye tablas de 4 niveles a través de
`PageTableMemory` (tablas) y `FrameSource` (frames). En host se sustituyen por
mocks; en el kernel el backend es el identity/direct map.

Bits de `PageTableEntry` (`u64`, 8 bytes), alias hardware y software:

| Bit | Constante | Uso |
|---:|---|---|
| 0 | `PRESENT` | entrada válida |
| 1 | `WRITABLE` | escritura |
| 2 | `USER` | acceso ring 3 |
| 3 | `WRITE_THROUGH` | `PWT` |
| 4 | `CACHE_DISABLE` | `PCD` |
| 5 | `ACCESSED` | leída |
| 6 | `DIRTY` | escrita (hoja) |
| 7 | `HUGE_PAGE` | página de 2 MiB/1 GiB |
| 8 | `GLOBAL` | TLB global |
| 9 | `SOFTWARE_SHARED` | hoja del page cache compartido; `is_shared()` |
| 63 | `NO_EXECUTE` | `NX` |

Tamaños verificados por los tests de layout: `PageTableEntry` 8 bytes,
`PageFlags` 8, `PageTable` 4096 (512 entradas, alineada a 4 KiB),
`InterruptFrame` 176 (22 `u64`), `FpuState` 512 (alineado a 16) y `Context`
32 (cuatro `u64`).

Para procesos con address spaces separados, la API pública vive en
`src/user_space.rs` y cubre las dos regiones de usuario:

```text
USER_BASE..USER_LIMIT              ventana baja 0x0040_0000..0x0800_0000 (128 MiB)
USER_HIGH_BASE..USER_HIGH_LIMIT    región alta 0x10_0000_0000..+4 GiB
```

La ventana baja conserva el alias de identidad sobre los frames 4-128 MiB
(PD 2..63) y permite `ET_EXEC` fijos grandes; la región alta empieza en 64 GiB,
mide 4 GiB (`USER_HIGH_LIMIT` = 64 GiB + 4 GiB), es VA puro, sin hojas
supervisoras, y ocupa PDPT 64..67. Las tablas se asignan bajo demanda. Las tablas de kernel (identidad,
direct map, imagen) se comparten; solo son privadas las tablas de usuario.

```rust
pub const USER_HIGH_BASE: u64 = 0x0000_0010_0000_0000;
pub const USER_HIGH_SIZE: u64 = 4 * 1024 * 1024 * 1024;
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

pub fn user_page_present<M: PageTableMemory>(
    memory: &M,
    root: Frame,
    page: u64,
) -> bool;

pub fn flush_tlb_range(start: u64, end: u64);
```

Contratos:

- `clone_user_space` copia el root y crea un PDPT privado en PML4 0. Clona el
  PD y los PT de la ventana baja (PD 2..63) y, si existe, el PD y los PT de la
  región alta (PDPT 64..67). En la ventana baja solo las hojas
  presentes con `USER` son datos del proceso y reciben un frame nuevo copiado
  con `FrameMemory::copy_frame`; las supervisoras se comparten. En la región
  alta toda hoja presente no marcada `SOFTWARE_SHARED` es privada y se copia,
  incluidas las `PROT_NONE` que perdieron `USER`. Las hojas
  `SOFTWARE_SHARED` conservan la dirección física del padre y el llamador
  duplica el pin del page cache. El padre nunca se modifica. Cualquier fallo
  libera los frames y tablas ya asignados.
- `clear_user_space` libera las hojas privadas y los PT privados de ambas
  regiones, deja el PD/PDPT/root para `destroy_user_space` y es idempotente.
  En la ventana baja libera solo hojas `USER`; en la alta libera toda hoja
  presente no compartida. Las hojas `SOFTWARE_SHARED` se limpian sin liberar
  el frame y las supervisoras de la ventana baja nunca se tocan.
- `destroy_user_space` limpia ambas regiones y libera el PD alto, el PD bajo,
  el PDPT y el root. El llamador garantiza que el root no está en CR3.
- `validate_user_range` hace page walk por cada 4 KiB y devuelve `EFAULT` ante
  overflow, direcciones no canónicas, rangos que cruzan el hueco entre
  regiones, tablas ausentes, huge pages, hojas sin `USER`, escritura sobre
  hoja no escribible o dirección física cero. Es la base de las copias de
  usuario y cubre también la región alta; una página `PROT_NONE` no es
  validable como acceso de usuario.
- `protect_user_range` cambia permisos preservando la dirección física y el
  marcador `SOFTWARE_SHARED`, permite W+X en hojas `USER` (la política de
  anónimo privado vive en el VMA de `kernel`) y permite volver desde `PROT_NONE`
  (`USER` solo) a permisos normales en la región alta. En la ventana baja no
  convierte un hueco supervisor en hoja de usuario.
- `unmap_user_range` limpia hojas privadas y libera sus frames; las hojas
  `SOFTWARE_SHARED` se limpian sin liberar el frame y las supervisoras de la
  ventana baja se ignoran. Los huge pages se rechazan antes de modificar nada.
  `flush_tlb_range` ejecuta `invlpg` por página en bare metal y es no-op en
  host.
- `user_page_present` informa si una página tiene hoja presente; `mprotect` lo
  usa para distinguir una VMA `PROT_NONE` materializada de una que nunca tuvo
  page tables.
- `write_user_bytes` copia a una hoja de usuario validada con un root explícito;
  lo usan las rutas de finalización que ya mantienen `PROCESSES` y no pueden
  resolver el root actual otra vez.

`paging` conserva `clone_user_window`/`clear_user_window` para la ventana baja
como compatibilidad y tests; el kernel usa `user_space` para fork/exec/exit.

`IdentityPageMemory` implementa `FrameMemory` copiando 4096 bytes con
`core::ptr::copy_nonoverlapping`; la identidad cubre RAM y el contrato exige
frames distintos.

## 3. frame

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

## 4. dma

`DmaBuffer { frame, len }` reserva `count` frames contiguos del allocator y, en
bare metal, los zeroa a través de la identidad. `phys()`, `len()` y `frame()`
describen el rango para un descriptor de virtqueue. `as_slice`/`as_mut_slice`
dan acceso directo y `read_*`/`write_*`/`copy_*`/`read_bytes`/`write_bytes`
leen y escriben con volatile y fences `SeqCst`, con bounds checks (incluido
`checked_add`) y `None` fuera de rango. Excepción de rendimiento: la ruta
alineada de `read_u16` (índice `used.idx` de un anillo virtio) hace una única
carga `volatile` de 16 bits sin fences por iteración; el llamador debe emitir
un fence de acquire/`SeqCst` cuando observe el cambio o al salir del bucle de
polling, y conserva la carga alineada para evitar el tear. El device puede escribir en cualquier
momento: el llamador debe quiescerlo antes de compartir un slice. Los buffers
son `Copy` (los handles se copian a descriptores), así que las copias aliasan
la misma memoria física. No hay `Drop`: los frames se filtran hasta que exista
una API de liberación. En host no hay identidad: los slices son vacíos y los
accesos devuelven `None`, pero la contabilidad del allocator se prueba igual.

## 5. fb

`FbMem` es la única ventana de acceso al framebuffer que deja el firmware
(GOP). Sustituye el patrón de convertir `FramebufferInfo::base` en `*mut u8`
desde `kernel` o `kernel-gfx`; a partir de F4.0 la consola debe usarlo.

```rust
pub const BYTES_PER_PIXEL: u32 = 4;

pub struct FbMem { /* campos privados */ }

impl FbMem {
    pub fn new(
        base: u64,
        size: u64,
        width: u32,
        height: u32,
        stride: u32,
    ) -> KernelResult<Self>;

    pub fn from_info(info: FramebufferInfo) -> KernelResult<Self>;

    pub const fn base(&self) -> u64;
    pub const fn len(&self) -> usize;
    pub const fn is_empty(&self) -> bool;
    pub const fn width(&self) -> u32;
    pub const fn height(&self) -> u32;
    pub const fn stride(&self) -> u32;
    pub const fn bytes_per_pixel(&self) -> u32;
    pub const fn format(&self) -> PixelFormat;

    pub fn with_mut<R>(
        &mut self,
        len: usize,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> KernelResult<R>;
}
```

Contratos:

- `new` y `from_info` rechazan `base == 0`, `width == 0`, `height == 0`,
  `stride < width * 4`, `size < stride * height`, `base + size` que desborde
  `u64` y tamaños que no quepan en `isize`. `size` puede ser mayor que
  `stride * height` (padding del firmware); `len()` devuelve la ventana
  completa.
- Solo puede existir una `FbMem` viva en bare metal. El constructor usa un
  `AtomicBool` y devuelve `AlreadyExists` si ya hay otra; `Drop` libera el
  claim. `FbMem` no es `Clone`/`Copy` para que no haya dos `&mut [u8]` sobre
  los mismos bytes.
- `with_mut(len, f)` exige `1 <= len <= FbMem::len()` y no llama a `f` si el
  rango está vacío o fuera de la ventana. El closure recibe un prefijo mutable de
  exactamente `len` bytes y no puede conservarlo al volver.
- El único `unsafe` del framebuffer es el `core::slice::from_raw_parts_mut`
  de `with_mut`. El `// SAFETY:` se apoya en que el kernel identity-mapea la
  ventana completa del firmware, en que `base` y la geometría ya fueron
  validados y en que `&mut self` más el claim garantizan acceso exclusivo.
- En host no hay identidad. `from_test_buffer(base, Vec<u8>, width, height,
  stride)` (solo `cfg(test)`) valida las mismas invariantes y respalda
  `with_mut` con el `Vec`; una `FbMem` creada con `new` y sin buffer devuelve
  `NotSupported` en tests en vez de desreferenciar una dirección de firmware.

Regla de mantenimiento: ningún otro módulo de `kernel-core`, `kernel` o
`kernel-gfx` debe volver a convertir `FramebufferInfo::base` en puntero ni
crear slices sobre el framebuffer. Toda la escritura pasa por
`FbMem::with_mut`.

## 6. mmio (F4.1)

`MmioRegion` es la ventana segura para registros de dispositivo. `map` y
`map_with_flags` validan base física y longitud, reclaman el rango exacto en un
registro global acotado (`MAX_MMIO_CLAIMS = 32`), redondean solo el mapeo a
páginas y delegan el mapeo en `MmioMapper`. `MmioMapper` es un trait `unsafe`: el implementador debe
instalar un mapeo supervisor, escribible, no ejecutable y estable para el rango
físico completo y devolver una base virtual alineada a página. `kernel-core` no
toca CR3 ni crea mapeos por sí mismo; `kernel` implementa el trait con
`PageTableBuilder` (por ejemplo `with_root`) y los frames del allocator.

`map_with_flags` permite elegir `CACHE_DISABLE` para registros o
`WRITE_COMBINE` para ventanas tipo framebuffer; la integración con el mapeo
existente de `kernel/src/init.rs` debe conservar esos atributos. La dirección
virtual devuelta puede incluir un desplazamiento dentro de la primera página;
`base()` conserva `virt + (phys & 0xfff)` y los accesos son relativos a ese
byte cero. Los métodos `read_u8/u16/u32/u64` y `write_*` son
volátiles, comprueban límites y exigen alineación absoluta; `read_slice` y
`write_slice` copian bytes volátiles. Los accesos a registros usan
`read_volatile`/`write_volatile` en bloques `unsafe` con su `// SAFETY:`;
además, `MmioMapper` es un trait `unsafe` y `test_bytes`/`test_bytes_mut`
reconstruyen un slice del backing de test con `from_raw_parts`.

`MmioRegion` es `Send` pero no `Sync`: leer registros desde varios hilos es una
decisión del driver y requiere un `SpinLock`. `Drop` libera el claim físico,
pero no desmapea; el mapeo sigue vivo hasta que el `MmioMapper` lo retire. No
hay IOMMU, cambios de atributos de caché posteriores al mapeo ni mapeos de
usuario. `MmioAccess` abstrae el acceso para que los tests usen mocks;
`MmioRegion::test_buffer`/`test_buffer_with` (solo `cfg(test)` o feature
`host-test`) respaldan la ventana con heap y reclaman un rango físico sintético
para probar colisiones sin tocar hardware.

Glue pendiente en `kernel`:

1. Implementar `unsafe impl MmioMapper` con `with_frames(|frames| { let mut
   builder = PageTableBuilder::with_root(IdentityPageMemory, frames, root)?;
   ... })`, donde `root` sale de `Frame::from_number(cpu::read_cr3() >> 12)`.
   Elegir una ventana virtual de kernel reservada (por ejemplo
   `0xffff_a000_0000_0000`), mapear página a página con
   `READ | WRITE | CACHE_DISABLE` y ejecutar `flush_tlb_range`.
2. Asignar `DmaBuffer` contiguos para descriptores, avail y used con
   `with_frames`, respetar `QueueLayout` (alineaciones 16/2/4) y publicar
   `VirtioQueue` con `phys() + offset`.
3. Enumerar PCI con `LegacyPciConfig`, comprobar `1af4:1040..=107f` y llamar a
   `ModernVirtioPci::probe`; después `reset`, `ACK|DRIVER`,
   `negotiate_features(VERSION_1, true)`, `setup_queue`, `DRIVER_OK` y polling
   de ISR/used. Sin MSI-X ni IOMMU.


## Coherencia de palabras en anillos DMA

Los índices que el dispositivo actualiza con un store de su ancho deben leerse
con una única carga alineada, no byte a byte: un tear entre dos bytes puede
desincronizar el driver. `DmaBuffer::read_u16` usa una carga `volatile` de 16
bits cuando la dirección está alineada y conserva el camino byte a byte con
fences solo para offsets impares. La ruta alineada no emite `mfence` en cada
lectura: los bucles de polling (virtio-blk, rng, net, 9p y gpu/input) ejecutan
`fence(SeqCst)` al observar el índice nuevo o al terminar el bucle, de modo que
la espera no consume dos `mfence` por vuelta. El bug de `used.idx` de
virtio-blk que producía EIO intermitente bajo carga se corrigió con la carga
alineada.
