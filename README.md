# hyperspace-wm

Pure-logic spatial window manager, analytic geometry contract, and Cairo-free Rust UI rasterizer for openKylin XR 1.0 (Project Lumen / 寰宇 · HyperSpace).

Split out from legacy `xr-shell` (`lumen/main@2685a8a`). Core `hyperspace-wm` has zero Vulkan dependency and runs deterministic host/ARM64 unit tests in milliseconds.

## Workspace Members

- `hyperspace-scene`: shared plane/cylinder analytic geometry, capability profiles (`DeviceCapabilityProfile`), and compositor backend traits.
- `hyperspace-wm`: spatial window & popup slot arbiter, geodesic transitions, spatial pointer, focus epoch, and atomic undo stack.
- `xr-shell-raster`: pure-Rust `cosmic-text` + `resvg` glyph/icon rasterizer (zero Cairo/Pango C library linkage).
