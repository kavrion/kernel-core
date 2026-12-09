# kernel-core — documentación técnica

Interfaces, contratos y límites del TCB. El detalle está dividido por dominio;
este archivo solo indexa y no repite firmas ni tablas de bits.

## Documentos

| Archivo | Contenido | Cuándo usarlo |
|---|---|---|
| [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md) | Propósito, frontera de confianza (TCB frente a safe Rust) y mapa de módulos por grupo. | Para entender qué entra en el TCB y qué documento explica cada módulo. |
| [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) | `mem` (`PageFlags`), `paging` (PTE, page tables, `SOFTWARE_SHARED`), `user_space`, `frame` y `dma`. | Para tocar MMU, page tables, address spaces, memoria física contigua o buffers DMA. |
| [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md) | Port I/O, LAPIC/ring 3, FPU, `sync`, IRQ, CPU, task/time, PE/console/error, excepciones y entrada `syscall`/`int 0x80`. | Para revisar entrada/salida de CPU, interrupciones, cambio de contexto, FPU o syscalls. |
| [`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md) | Orden de inicialización, invariantes de seguridad, suite de host y próximos pasos. | Para arrancar el TCB, revisar W^X/`unsafe` o planificar deuda y límites. |

## Regla de lectura

- `docs/README.md` es el portal: orienta, enlaza tareas y resume el estado.
- `tecnica.md` (este archivo) es el índice: elige el dominio y no duplica el
  diseño.
- `tecnica/NN-*.md` es el detalle: conserva firmas, tablas, contratos y
  limitaciones.
- `estructura.md` describe el árbol de `src/`, la responsabilidad por archivo y
  dónde añadir código.

## Convenciones

- Documentación en español; identificadores y comentarios técnicos en inglés.
- Los enlaces a código son relativos al repo (`../src/...`).
- Las referencias a módulos usan el nombre del archivo o del submódulo, no rutas
  absolutas.
- Si cambia `InterruptFrame`, `FpuState`, `Tss`, `PageFlags` o
  `PageTableEntry`, actualiza el documento de dominio, los tests de layout y
  `docs/README.md` en el mismo cambio.
