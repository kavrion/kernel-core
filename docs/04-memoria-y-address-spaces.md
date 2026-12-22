# Memoria y address spaces

Detalle canónico: [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md).

## Clonado del address space

`paging::clone_user_window` construye un root nuevo para un proceso a partir
del root padre. Copia el PML4, crea un PDPT y un PD nuevos para la ventana,
clona los PT de la ventana y asigna frames nuevos a cada hoja `USER` copiando
su contenido con `FrameMemory::copy_frame`. Las hojas supervisoras y todo lo
que queda fuera de la ventana (identity map bajo, direct map, imagen del
kernel) se comparten con el padre. La ventana debe estar alineada a 4 KiB y
2 MiB, no vacía y dentro del primer 1 GiB de espacio virtual (PDPT 0); las huge pages en la ventana
devuelven `NotSupported`. El clonado no activa CR3: el llamador decide cuándo
cambiar de address space.

## Page cache compartida y ownership

`PageFlags::SHARED` (bit 7 de la máscara de política) se traduce en el bit
software 9 `PageTableEntry::SOFTWARE_SHARED`; no es un bit de hardware. Una hoja
marcada así pertenece al page cache global y el address space no puede liberar
su frame.

`user_space` aplica estas reglas de propiedad:

| Región | Hoja presente | Dueño y comportamiento |
|---|---|---|
| Baja (`USER_BASE..USER_LIMIT`) | con `USER` | datos del proceso; se copian, protegen y liberan con el address space |
| Baja | sin `USER` (supervisora) | alias de kernel compartido; nunca se copia, limpia ni libera |
| Alta (`USER_HIGH_BASE..+4 GiB`) | sin `SOFTWARE_SHARED` | datos del proceso, aunque sea `PROT_NONE` y haya perdido `USER` |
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

## Reutilización del root para exec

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
  4 KiB y 2 MiB, dentro del primer 1 GiB de espacio virtual (PDPT 0)) y exige que las entradas PML4 y
  PDPT estén presentes; una huge page dentro de la ventana devuelve
  `NotSupported` sin limpiar nada de forma parcial. No toca los mapeos de
  kernel fuera de la ventana.

La limpieza de la ventana baja no libera los PT ni los frames de datos antiguos:
es una primitiva de compatibilidad. El camino de `execve` del kernel usa
`user_space::clear_user_space`, que sí libera los frames privados y respeta las
hojas `SOFTWARE_SHARED`. Después de limpiar, el kernel carga la nueva imagen,
llama a `reset_frame_for_exec` sobre el frame guardado y deja que el hook de
salida reanude el proceso con el nuevo contexto.
