# 06 — KMA-M3: descarga segura, cuotas, instrumentación y fuzzing

[← Índice](../tecnica.md) · [Anterior: KMA-M0](05-kma-m0.md)

Este documento describe el alcance implementado de KMA-M3 en
[`src/kma/`](../../src/kma/) y su relación con el cargador M0 de
[`05-kma-m0.md`](05-kma-m0.md). El diseño de referencia es el formato y parser
KMA de [`kernel-libs/kma/docs/README.md`](../../../kernel-libs/kma/docs/README.md)
y [`kernel-libs/kma/README.md`](../../../kernel-libs/kma/README.md); aquí se
documenta únicamente lo que existe y se separa lo que queda diferido a la fase
de hardware/SMP.

## 1. Alcance y estado

| Incluido en M3 | Diferido a hardware/SMP |
|---|---|
| Ciclo de vida persistente con `KmaManager`: load, `init`, referencias, quiescencia, `unload`, `exit`, teardown | Quiescencia real por CPU con épocas y TLB shootdown |
| Rechazo de descarga con referencias activas (`Busy`), dependientes (`HasDependents`) y `KMA_FLAG_NO_UNLOAD` | Scheduler SMP ejecutando módulos en varias CPU |
| Slots de ventana independientes en el slot PML4 288 (paso de 1 GiB), liberación de tablas, frames y entradas | Asignador dinámico de ventanas fuera del slot 288 |
| Rollback de `init` fallido, fallo de mapeo y registro fallido; invalidación de handles por generación | Recuperación de excepciones o page faults dentro de código de módulo |
| Cuotas de módulos, páginas por módulo, páginas totales, longitud de nombre y dependencias | Medición de cuotas en hardware real y contabilidad de memoria del frame allocator global |
| Estadísticas, anillo de eventos y formateo de log | Exposición de `KmaStats`/`KmaEventLog` por `/proc` o sysfs |
| Fuzzing determinista de host del parser y de la tubería de metadatos/secciones | Fuzzing formal con cobertura/libFuzzer en QEMU o hardware |

`kernel/src/kma.rs` integra `KmaManager` en el arranque: carga e inicializa los
fixtures demo e imports, comprueba `Busy`, descarga con `exit`/teardown,
rechaza el fixture manipulado y publica `kernel: kma ...`. `kma::run` sigue
disponible como contrato one-shot de M0.

## 2. Módulos y API

El antiguo `src/kma.rs` se dividió en una carpeta para respetar el límite de
tamaño:

| Archivo | Responsabilidad |
|---|---|
| `src/kma/mod.rs` | Constantes, `KmaContext`, `KmaModuleV1`, re-exports y asserts de layout. |
| `src/kma/error.rs` | `KmaLoadError`, `KmaManagerError`, `KmaRun`, `KmaLoadReport`, `KmaUnloadReport`. |
| `src/kma/exports.rs` | Claves de desarrollo, `KmaKeyring`, `KmaExport`, `kma_add`, `kma_kernel_magic`. |
| `src/kma/quotas.rs` | `KmaQuotas`, constantes por defecto y `KmaQuotaError`. |
| `src/kma/registry.rs` | `KmaRegistry`: versiones, dependencias, refcount, generaciones, cuotas y rollback. |
| `src/kma/stats.rs` | `KmaStats`, `KmaEvent`, `KmaEventLog` y formateo de log. |
| `src/kma/loader.rs` | Mapeo genérico de slots, W^X, copia, llamadas `init`/`exit` y teardown; `run` one-shot. |
| `src/kma/manager.rs` | `KmaManager`: load/unload persistentes, cuotas, rollback e instrumentación. |
| `src/kma_image.rs` | Plan de secciones con base configurable, cuota de páginas, relocaciones y descriptor. |
| `src/kma/tests/` | Tests de host: loader, registry, manager, cuotas, telemetría y fuzzing. |

### 2.1 `KmaRegistry`

Mantiene la API de M2 (`new`, `register`, `acquire`, `release`,
`request_unload`, `complete_unload`, `unload`, `load_order`, etc.) y añade:

- `with_quotas(quotas)` y `quotas()`;
- `register_with_pages(spec, image_pages)` para contabilizar páginas;
- `image_pages(name)`, `total_image_pages()` y `generation(name)`;
- `rollback_load(name)` para retirar un registro cuyo `init` o mapeo falló sin
  reutilizar la generación;
- handles con generación `u64` para invalidar referencias obsoletas tras
  descargar y recargar.

`request_unload` es idempotente mientras el módulo está en estado `Quiescing`.
Las nuevas adquisiciones fallan con `Quiescing`, `complete_unload` devuelve
`Busy(n)` mientras queden referencias, `HasDependents` si hay módulos que
dependen del módulo y `NoUnload` para `KMA_FLAG_NO_UNLOAD`.

### 2.2 `KmaManager`

- `new()` y `with_quotas(quotas)`.
- `load(data, frames, root, keyring, exports)` y
  `load_with(data, memory, frames, root, keyring, exports, copy_image, init)`
  para ejecutar el camino real o inyectar hooks en tests.
- `unload(name, frames, root)` y `unload_with(name, memory, frames, root, exit)`.
- `acquire(name)`, `release(handle)`, `state(name)`, `refcount(name)`,
  `load_order(name)`, `is_loaded(name)`, `registry()`.
- `stats()`, `events()`, `write_log(writer)`.
- Errores tipados mediante `KmaManagerError::{Load, Registry, Unload, InvalidRoot}`.

El manager no posee el `root` ni el `FrameSource`: el llamador pasa el mismo
`root` y el mismo backend en carga y descarga. El manager rechaza mezclar roots
(`InvalidRoot`). Si el módulo está marcado `KMA_FLAG_NO_UNLOAD` se carga, pero
`unload` devuelve `KmaRegistryError::NoUnload`.

### 2.3 Cuotas

`KmaQuotas` contiene:

| Campo | Por defecto | Límite |
|---|---:|---|
| `max_modules` | 16 | Módulos cargados simultáneamente. |
| `max_image_pages_per_module` | 32 | Páginas de una imagen (`KMA_MAX_IMAGE_PAGES`). |
| `max_total_image_pages` | 64 | Suma de páginas de todos los módulos activos. |
| `max_name_len` | 64 | Bytes del nombre (`KMA_NAME_MAX`). |
| `max_dependencies` | 16 | Dependencias declaradas. |

Los rechazos usan `KmaQuotaError` embebido en `KmaRegistryError::Quota` o
`KmaLoadError::Quota`, nunca errores genéricos. `plan_image_with` aplica el
límite por módulo antes de reservar frames y `KmaRegistry::register_with_pages`
aplica el total y el número de módulos.

## 3. Ciclo de vida y teardown

### 3.1 Carga

1. `Module::parse` con `manager_limits` (metadatos y dependencias acotados).
2. Verificación Ed25519/keyring/revocación antes de reservar frames.
3. Comprobación de ABI, `vermagic`, parámetros y `KMA_FLAG_SMP` (rechazado
   mientras no exista scheduler SMP).
4. Resolución de dependencias contra el registro y de imports contra la tabla
   de exports; cuota de dependencias y de páginas por módulo.
5. Construcción de la imagen en memoria (`copy_sections`, relocaciones,
   `check_module`) con la base del slot asignado.
6. Registro en `KmaRegistry` con `register_with_pages`; comprobación de ciclos
   con `load_order`.
7. Mapeo temporal RW de los frames del slot, copia de la imagen, remapeo W^X
   (`.text` RX, `.rodata`/`.kma.meta` R, `.data`/`.bss` RW), `flush_tlb_range`
   y serialización de instrucciones.
8. Llamada a `init`; si devuelve un valor distinto de `KMA_M0_MAGIC` no se
   llama a `exit`: se desmontan mappings, se liberan tablas y frames, se hace
   `rollback_load` y se devuelve `InitFailed`.
9. Si `init` tiene éxito se guarda el registro de slot con frames, generación,
   dirección de `exit`, base y páginas; se actualizan stats y eventos.

### 3.2 Ventanas

Cada módulo ocupa un slot de 1 GiB dentro del slot PML4 288:

- el primer módulo usa `KMA_IMAGE_BASE` (`0xffff_9000_0000_0000`);
- el slot `n` usa `KMA_IMAGE_BASE + n * KMA_SLOT_STRIDE` (`KMA_SLOT_STRIDE =
  1 GiB`), con un máximo de 512 slots (`KMA_MAX_WINDOW_SLOTS`);
- cada slot tiene su propio PD y PT dentro del PDPT compartido; al descargar se
  limpia la entrada PDPT del slot, se liberan sus tablas y frames de datos y se
  hace `invlpg` del rango;
- cuando sale el último módulo se limpia la entrada PML4 288 y se libera el
  PDPT compartido. El test de host comprueba que tras la descarga no quedan
  entradas presentes, frames asignados ni dobles liberaciones.

El cargador one-shot `run` continúa usando el slot 0 y sigue rechazando
dependencias, parámetros, SMP y `KMA_FLAG_NO_UNLOAD` para no cambiar el
contrato de `kma-smoke.py`.

### 3.3 Descarga

1. Se localiza el slot y se valida que la generación del registro coincida con
   la del slot.
2. `request_unload` aplica `NoUnload` y `HasDependents` y pasa el módulo a
   `Quiescing`. Si quedan referencias, se registra el evento `UnloadBusy`, se
   incrementa `busy_unloads` y se devuelve `KmaManagerError::Registry(Busy(n))`
   sin llamar a `exit` ni tocar el mapeo.
3. Sin referencias se llama a `exit` con el módulo aún mapeado y en RX.
4. Se desmonta el slot (limpieza de PDPT/PML4, flush TLB, liberación de PD, PT,
   frames de datos), se completa el registro y se actualizan stats/eventos.
5. Un segundo `unload` del mismo nombre devuelve `MissingModule`; los handles
   del módulo descargado devuelven `StaleHandle` aunque se recargue el mismo
   nombre.

`KmaManager` no implementa `Drop` porque no posee el asignador de frames: si se
descarta con módulos activos, el llamador debe descargarlos antes de liberar el
root o el allocator.

## 4. Instrumentación

`KmaStats` expone contadores acumulados:

- `loads`, `unloads`, `failed_loads`, `failed_unloads`, `busy_unloads`;
- `rejected_signatures`, `quota_rejections`;
- `active_modules`, `active_pages`, `peak_modules`, `peak_pages`.

`KmaEventLog` es un anillo acotado (`KMA_EVENT_LOG_CAPACITY = 64`, con
`with_capacity` para tests) que registra `Loaded`, `Unloaded`,
`SignatureRejected`, `QuotaRejected`, `LoadFailed`, `UnloadBusy` y
`UnloadFailed`, con contador de eventos descartados. `KmaStats` implementa
`Display`, `KmaEvent` implementa `Display` y `KmaEventLog::write_log` /
`KmaManager::write_log` escriben líneas `kma: ...` en cualquier
`core::fmt::Write` para que `kernel` las vuelque a consola o log. El
`kernel/src/kma.rs` actual usa `KmaManager` y emite sus propias líneas
`kernel: kma ...` para conservar el contrato de `kma-smoke.py`; `write_log`
queda disponible para una futura exposición por `/proc` o sysfs.

## 5. Fuzzing determinista de host

Sin crates externos:

- `repos/kernel-libs/kma/tests/mutations.rs`: PRNG xorshift64 determinista
  sobre `demo.kmod` y `demo-imports.kmod` (512 iteraciones por fixture) además
  de casos dirigidos de cabeceras ELF, conteos enormes, solapes, W^X,
  relocaciones, firma y metadatos truncados. El test comprueba que ninguna
  entrada provoca pánico y que los casos malformados devuelven `KmaError`.
- `src/kma/tests/fuzz.rs`: mutaciones deterministas sobre los fixtures y la
  tubería completa `Module::parse`/`plan_image_with`/`copy_sections`/
  `apply_relocations`/`check_module`, más casos dirigidos de ELF, secciones,
  relocaciones, firma y metadatos; también imágenes truncadas o aleatorias y
  `write_relocation_at` con entradas fuera de rango. Todas las operaciones
  devuelven `Result` tipado sin pánicos.

Los tests están acotados en iteraciones y tiempo; no sustituyen a un fuzzer
con cobertura (`cargo-fuzz`/AFL) que sigue pendiente para hardware/CI.

## 6. Pruebas de host

| Archivo | Cobertura |
|---|---|
| `src/kma/tests/loader.rs` (19) | Layout ABI, plan con base y cuota, relocaciones, descriptor, firma, exports e imports. |
| `src/kma/tests/registry.rs` (10) | Versiones, ciclos, dependencias, refcount, quiescencia idempotente, handles obsoletos, cuotas y rollback. |
| `src/kma/tests/manager.rs` (5) | W^X, teardown de un slot, dos slots simultáneos, orden de dependencias, rollback de `init` fallido y fallos parciales de mapeo. |
| `src/kma/tests/quotas.rs` (2) | Cuotas de módulos, nombre, páginas totales, dependencias, root incorrecto y PML4 ocupado. |
| `src/kma/tests/telemetry.rs` (1) | Stats, eventos, anillo acotado y líneas de log. |
| `src/kma/tests/fuzz.rs` (4) | Mutaciones deterministas y entradas malformadas del parser/cargador. |

Total de `kernel-core`: 209 tests de host a fecha de este documento.

## 7. Límites pendientes y honestidad de fase

- **SMP diferido:** no hay épocas por CPU, contadores de llamadas en vuelo ni
  TLB shootdown real. `KmaManager` documenta el contrato uniprocesador; la
  descarga segura con módulos ejecutándose en APs requiere el scheduler SMP y
  se validará en la fase de hardware/SMP.
- **Hardware real:** los fixtures y mocks de host cubren la lógica de page
  tables y liberación; el arranque de `kernel` ya ejecuta `KmaManager` con los
  fixtures demo e imports y `kma-smoke.py` lo cubre en QEMU/OVMF. Queda la
  carga/descarga repetida con APs y la validación en hardware real.
- **Asignador de ventanas:** sigue siendo el slot PML4 288 con slots de 1 GiB;
  no es un asignador dinámico de espacio virtual.
- **Ventana one-shot:** `run` no soporta dependencias, parámetros,
  `NO_UNLOAD` ni SMP; `KmaManager` sí soporta dependencias y `NO_UNLOAD`, pero
  rechaza parámetros y SMP.
- **Integración en `kernel`:** `kernel/src/kma.rs` usa `KmaManager` en el
  arranque (demo, imports, `Busy`, descarga y fixture manipulado) y conserva
  las líneas `kernel: kma ...` que exige el smoke; falta exponer
  `KmaStats`/`write_log` por `/proc` o sysfs y cubrir descarga en caliente
  real con SMP.
- **Fuzzing formal:** los tests deterministas de host no son cobertura
  guiada; la campaña formal queda para CI/hardware.

## 8. Verificación

```bash
cargo test -p kernel-core --offline
cargo test -p kma --offline
cargo clippy -p kernel-core --all-targets --offline -- -D warnings
cargo clippy -p kernel-core --target x86_64-unknown-none --offline -- -D warnings
cargo clippy -p kma --all-targets --offline -- -D warnings
cargo check -p kernel-core --target x86_64-unknown-none --offline
```
