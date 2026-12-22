# 05 — KMA-M0: cargador mínimo de módulos

[← Índice](../tecnica.md) · [Anterior: inicialización y testing](04-inicializacion-seguridad-testing.md) · [Siguiente: KMA-M3](06-kma-m3.md)

Este documento fija el contrato del cargador KMA-M0 implementado en
[`src/kma/`](../../src/kma/) y [`src/kma_image.rs`](../../src/kma_image.rs), y
su frontera con el parser de `repos/kernel-libs/kma`.
M0 se conserva como camino de arranque (`kma::run`). Las firmas Ed25519 (M1),
los exports/imports versionados y el registro (M2) y la descarga segura,
cuotas, instrumentación y fuzzing (M3) se describen en
[`06-kma-m3.md`](06-kma-m3.md); el detalle de API vive en ese documento.

## 1. Alcance

M0 carga **un** módulo de demostración embebido en el kernel, lo valida, aplica
relocaciones locales, lo ejecuta con W^X y lo libera. El arranque no depende de
ningún módulo: si algo falla, se registra `kernel: kma error ...` y el kernel
sigue.

| Incluido en M0 | Añadido en M1-M3 (ver [06](06-kma-m3.md)) |
|---|---|
| ELF64 `ET_REL` y `.kma.meta` v1 vía `repos/kernel-libs/kma` | Firma Ed25519 y keyring |
| ABI 1.0 y `vermagic` fijo | Imports/exports versionados |
| Cero imports | Dependencias, parámetros, SMP real |
| `R_X86_64_64/PC32/PLT32/32/32S` con símbolos locales | Compresión, TLS, init arrays |
| Ventana propia, W^X, `init`/`exit`, liberación | Descarga en caliente con refcount |
| Fixture C y smoke QEMU | Política de claves y tooling `kavrion-module` |

El diseño de referencia es el formato y parser KMA de
[`kernel-libs/kma/docs/README.md`](../../../kernel-libs/kma/docs/README.md) y
[`kernel-libs/kma/README.md`](../../../kernel-libs/kma/README.md); la
implementación de M0 es deliberadamente más estricta que el diseño completo.

## 2. Contrato del módulo

El módulo debe exportar exactamente un símbolo global `kma_module`, de tipo
`STT_OBJECT`, visibilidad por defecto, en `.data` o `.bss`, con al menos 40 B y
este layout `#[repr(C)]` documentado en `kernel-libs/kma/docs/README.md`:

```text
init       8 B   dirección de init (en .text)
exit       8 B   dirección de exit (en .text)
name       8 B   dirección UTF-8 sin NUL (en .rodata)
name_len   8 B   longitud del nombre, 1..=64
abi_major  2 B   1
abi_minor  2 B   0
flags      4 B   0 en M0
```

`init` recibe un `*const KmaContext` con `{ abi_major: u16, abi_minor: u16,
flags: u32 }`. En M0 el demo ignora el puntero; no hay tabla de servicios.
`init` debe devolver `0x4b4d41` (`KMA_M0_MAGIC`). El cargador comprueba el
retorno, llama a `exit` y descarga. Cualquier otro valor se registra como
`kernel: kma error init failed: <n>` y no ejecuta `exit`.

El loader valida además que `init` y `exit` caigan dentro de `.text`, que el
nombre esté dentro de `.rodata` y sea UTF-8 sin NUL, y que el descriptor
declare ABI 1.0 y flags cero.

## 3. Flujo del cargador

`kernel_core::kma::run(data, frames, root)`:

1. `kma::Module::parse` con límites M0 (1 MiB, 64 secciones, 1024 símbolos,
   4096 relocaciones, metadatos de 8 KiB).
2. Verificación de firma Ed25519/keyring/revocación (M1), `check_abi(1, 0)` y
   `check_vermagic(KMA_M0_VERMAGIC)`.
3. Rechazo de dependencias, parámetros, `KMA_FLAG_SMP`, `KMA_FLAG_NO_UNLOAD` y
   de cualquier símbolo indefinido distinto del símbolo nulo (imports).
4. Plan de imagen: `.text`, `.rodata`, `.data`, `.bss` y `.kma.meta`, una o más
   páginas de 4 KiB por sección, alineadas a página; máximo 32 páginas.
5. `Module::resolve(&[], &placements)` valida alineación, solapes, símbolos y
   rangos de 32 bits. Después se copian las secciones a un buffer y se
   escriben las relocaciones con la dirección virtual final.
6. `check_module` localiza y valida `kma_module` sobre la imagen ya relocada.
7. Se exige el slot PML4 288 libre y se construyen páginas nuevas con
   `PageTableBuilder::with_root`, mapeadas RW al principio.
8. Se copia la imagen a la ventana, se remapea por página según la sección y se
   ejecuta `flush_tlb_range` + serialización (`fence` + `cpuid`).
9. `init(context)`, comprobación de la magia, `exit()`.
10. Se borra el PML4 de la ventana, se hace `invlpg` del rango y se liberan las
    tablas y los frames de datos.

La ventana es `KMA_IMAGE_BASE = 0xffff_9000_0000_0000` (slot PML4 288, alineada
a 2 MiB). El mapa directo usa el slot 256; la imagen del kernel, el 511. El
slot 288 está libre en el layout actual. M0 no divide huge pages de la
identidad: usa tablas propias, de modo que no queda ningún alias físico de la
imagen tras la descarga.

## 4. W^X y permisos

| Sección | Permisos finales |
|---|---|
| `.text` | RX |
| `.rodata` | R |
| `.data` | RW |
| `.bss` | RW |
| `.kma.meta` | R |

El builder rechaza `WRITE | EXEC`; las páginas se mapean RW durante la copia y
se protegen antes de la primera instrucción del módulo. Las tablas
intermedias no son ejecutables por sí mismas (NX solo aplica a hojas); la
ventana es supervisor-only.

## 5. Errores y logs

`KmaLoadError` es tipado y `Copy`: `Parse`, `Abi`, `Vermagic`, `Imports`,
`Unsupported`, `BadModule`, `Relocation`, `Quota`, `NoMemory`, `Paging`,
`InitFailed` y `UnloadFailed`. El kernel nunca hace `unwrap`/`expect` del
resultado: escribe una línea y continúa.

Secuencia de éxito en serie:

```text
kernel: kma loaded name=kma-demo relocs=3
kernel: kma init=0x4b4d41
kernel: kma exit=ok
kernel: kma unload ok
```

Un fallo produce una única línea `kernel: kma error <motivo>`.

La llamada se hace en `kernel/src/init.rs` después de activar CR3 y aparcar las
APs, antes de la primera sonda de driver. Las APs están en `cli; hlt` y no
ejecutan el módulo; el slot PML4 compartido se modifica y restaura en la CPU
de arranque. No hay TLB shootdown porque no hay CPUs activas.

## 6. Fixture y regeneración

`repos/kernel-libs/kma/fixtures/demo.c` se compila con
`-fno-pic -fno-pie -mcmodel=kernel`, sin stack protector ni unwind tables.
`fixtures/regenerate.sh` elimina `.comment`, `.note.GNU-stack`,
`.note.gnu.property` y `.eh_frame`, añade `.kma.meta`/`.kma.signature` con
`objcopy` y ajusta las alineaciones que exige el parser. El binario
`demo.kmod` se versiona porque el kernel lo embebe con `include_bytes!`.

```sh
./repos/kernel-libs/kma/fixtures/regenerate.sh
cargo test -p kma --test fixture --offline
python3 repos/kernel-tests/qemu/kma-smoke.py esp
KMA=1 SMP=1 TIMEOUT=90 bash repos/kernel-tests/qemu/matrix-smoke.sh
```

## 7. Límites conocidos

- El camino one-shot `run` rechaza dependencias, parámetros, SMP y
  `KMA_FLAG_NO_UNLOAD`; la API persistente `KmaManager` de M3 soporta
  dependencias, `NO_UNLOAD`, refcount, quiescencia, cuotas e instrumentación,
  pero sigue rechazando SMP y parámetros.
- La descarga en caliente de `KmaManager` está probada en host con mocks de
  page tables y frames y `kernel/src/kma.rs` ya lo usa en el arranque con los
  fixtures demo e imports; la quiescencia real por CPU/TLB shootdown depende
  del scheduler SMP (fase hardware/SMP).
- Ventana fija en el slot PML4 288 con slots de 1 GiB; un futuro asignador
  dinámico la sustituirá.
- El módulo se ejecuta en ring 0 y es código de confianza; la firma es la
  frontera de seguridad, no un sandbox.
- Un fallo dentro del módulo (page fault, excepción) no se recupera.
- El frame allocator global no devuelve contabilidad por módulo; M3 aplica
  cuotas de páginas en el registro y en el manager y libera los frames del
  slot al descargar.

## 8. Verificación

| Prueba | Qué cubre |
|---|---|
| `cargo test -p kernel-core --offline` | Layout del descriptor, plan de imagen, copia, relocaciones de las cinco clases, rechazo de descriptores manipulados, fixturas sin imports, lifecycle M3, cuotas, telemetría y fuzz de host. |
| `cargo test -p kma --test fixture --offline` | El `.kmod` commiteado parsea, expone `kma_module` y resuelve sus tres relocaciones. |
| `cargo check/clippy -p kernel-core --target x86_64-unknown-none` | Compilación bare-metal del loader. |
| `python3 repos/kernel-tests/qemu/kma-smoke.py esp` | Carga real, ejecución de `init`/`exit`, unload y arranque normal en QEMU/OVMF. |
| `KMA=1 SMP=1 matrix-smoke.sh` | El mismo camino con `-smp 4` y el resto de la matriz. |
