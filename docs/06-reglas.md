# Reglas

Detalle canónico: [`estructura.md`](estructura.md) §7 y
[`tecnica/04-inicializacion-seguridad-testing.md`](tecnica/04-inicializacion-seguridad-testing.md).

- `unsafe` solo aquí, con `// SAFETY:` y API segura alrededor.
- Sin `static mut`; estado per-CPU o con locks.
- Sin `unwrap`/`expect` en rutas de kernel.
- No depende de servicios (`fs`, `net`, `drivers`); solo de `kernel-abi`/`kernel-boot`
  y de la librería pura del workspace `repos/kernel-libs/kma`.
- El framebuffer solo se accede con `fb::FbMem`; ningún otro crate debe
  reconstruir un puntero desde `FramebufferInfo::base`.
- Los tests de host compilan el crate con `std` pero sin ejecutar instrucciones
  privilegiadas (`hlt`, `cli`, `lgdt`, `lidt`) fuera de `not(test)`.
