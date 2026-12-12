# Propósito

Núcleo de confianza (TCB) de kernel. Es el crate donde el `unsafe` es
estructural, y debe seguir siendo pequeño y auditable. `kernel` conserva
algunos wrappers de init/userland como deuda documentada con `// SAFETY:`.

Detalle canónico: [`tecnica/01-frontera-y-modulos.md`](tecnica/01-frontera-y-modulos.md).
