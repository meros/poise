# Poise

> A modern, rock-solid, visually refined Wayland tiling compositor built in Rust — combining Sway/i3's deterministic container tree with a transformable multi-instanced scene graph, linear-light rendering, and zero-copy cloned surfaces.

## Goals

- **Sway/i3 reliability:** Manual n-ary container tree (`splith`, `splitv`, `tabbed`, `stacked`), floating layer, scratchpad, marks, and drop-in `SWAYSOCK` (i3/Sway IPC) compatibility.
- **Experimental composition without hacks:** First-class zero-copy cloned surfaces and a non-destructive Composition Mode Stack for Exposé, workspace overviews, live window switchers, and Picture-in-Picture mirrors.
- **Modern visual craft:** Linear `F16` blending, $C^2$ squircle SDF clips, Dual-Kawase frosted blur (`wlrfx-background-effect-shape-v1`), Oklch focus gradients, critically damped spring physics, and automatic DRM direct scanout for fullscreen windows (not yet confirmed on real hardware).
- **Fast iteration & testability:** Thin Cargo workspace crates engineered for sub-second incremental Rust rebuilds, headless deterministic unit/property tests for WM state, and a real Wayland client integration harness.

## Documentation

- [Architecture Blueprint](docs/ARCHITECTURE.md)
- [The default look, "Edge, lift, glass"](docs/LOOK_EDGE.md); `poise_look fx` gives the SwayFX look and `poise_look win31` the Windows 3.1 one
- [Testing & Dev Harness Design](docs/TESTING_AND_HARNESS.md)

## Status

**Pre-alpha (`v0.1` in progress).**
