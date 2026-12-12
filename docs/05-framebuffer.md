# Framebuffer (F4.0)

Detalle canónico: [`tecnica/02-paging-frames-dma.md`](tecnica/02-paging-frames-dma.md) §fb.

`fb::FbMem` valida el `FramebufferInfo` del firmware (`base != 0`,
`stride >= width * 4`, `size >= stride * height`, sin overflow) y es la única
API que convierte el framebuffer en un slice mutable. `with_mut(len, f)`
comprueba que `1 <= len <= size` y pasa a `f` un `&mut [u8]`; el único
`unsafe` del módulo es `from_raw_parts_mut`, protegido por la identidad
firmware/kernel y por la propiedad exclusiva de `FbMem` (no es `Clone`/`Copy`
y solo puede existir una ventana viva). La consola F4.0 y `kernel-gfx` deben
consumir esta API y no volver a convertir `base` en puntero. En host,
`FbMem::from_test_buffer` permite probar los mismos límites con un `Vec<u8>`.
