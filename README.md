# kernel-core

Núcleo de confianza (TCB) de kernel: el crate donde el `unsafe` es estructural,
pequeño y auditable; `kernel` conserva algunos wrappers de init/userland como
deuda documentada con `// SAFETY:`.

Estado: F0 completo; F1 y F2 sobre esa base; F2.1 cerrado en `kernel` con page
cache compartida y job control de PTY; KMA-M0..M3 implementados y `KmaManager`
integrado en el arranque; reloj monótono TSC calibrado con PIT (IF=0). 209
tests de host.

| Página | Contenido |
|---|---|
| [docs/01-proposito.md](docs/01-proposito.md) | Propósito del TCB y deuda documentada. |
| [docs/02-modulos.md](docs/02-modulos.md) | Tabla de módulos y responsabilidad de cada uno. |
| [docs/03-syscalls-y-excepciones.md](docs/03-syscalls-y-excepciones.md) | ABI de syscall, `InterruptFrame`, excepciones, timer y hooks de salida. |
| [docs/04-memoria-y-address-spaces.md](docs/04-memoria-y-address-spaces.md) | Clonado de address spaces, page cache compartida y reutilización del root para exec. |
| [docs/05-framebuffer.md](docs/05-framebuffer.md) | `fb::FbMem` y acceso validado al framebuffer GOP. |
| [docs/06-reglas.md](docs/06-reglas.md) | Reglas de `unsafe`, estado y dependencias. |
| [docs/07-estado-y-build.md](docs/07-estado-y-build.md) | Estado por fases y comando de test. |
| [docs/08-licencia-y-referencias.md](docs/08-licencia-y-referencias.md) | Documentación relacionada, licencia y workspace. |
| [docs/README.md](docs/README.md) | Portal de documentación, mapa por tareas y estado. |

Licencia: doble GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Ver `LICENSE`, `LICENSE-GPL-3.0` y `COMMERCIAL.md`.

Workspace: parte del workspace Kavrion; los crates entre repos usan dependencias `path` hermanas (`../kernel-*`).
