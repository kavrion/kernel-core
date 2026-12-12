# Licencia y referencias

## Documentación

- [`README.md`](README.md): portal, estado y por dónde empezar.
- [`tecnica.md`](tecnica.md): índice breve de los dominios técnicos.
- [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md):
  propósito, frontera de confianza y visión de módulos.
- [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md):
  `mem`, `paging`, `user_space`, `frame`, `dma`, `fb` y `mmio`.
- [`tecnica/03-cpu-irq-fpu-syscall.md`](tecnica/03-cpu-irq-fpu-syscall.md):
  CPU, interrupciones, FPU, excepciones y entrada de syscall.
- [`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md):
  orden de inicialización, seguridad, testing y próximos pasos.
- [`estructura.md`](estructura.md): árbol, TCB, dónde añadir código y
  tests, y límites del repo.

## License

Doble licencia: GPL-3.0-or-later o comercial Kavrion - X - Xscriptor. Copyright (C) 2026 Kavrion - X - Xscriptor <x@xscriptor.com>. See `../LICENSE`, `../LICENSE-GPL-3.0` and `../COMMERCIAL.md`.

## Workspace

This repository is part of the Kavrion kernel workspace. Cross-repo crates use
sibling path dependencies (`../kernel-*`); check out the full workspace to build.
