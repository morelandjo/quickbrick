# RFC 0002: M11 Offline & Photoreal Path-Tracing Renderer

- Status: draft
- Author: QuickBrick Contributors
- Date: 2026-12-08
- Milestone: M11

## Summary

Add a built-in, zero-external-dependency Monte Carlo path tracer in `quickbrick-render` with two
backends sharing the exact same flat GPU-ready 2-level BVH and PBR material representation:

1. **GPU compute backend (`wgpu` WGSL compute shader)** — primary fast path for interactive
   progressive rendering and high-resolution offline PNG output on Vulkan/Metal/DX12 GPUs.
2. **Multi-core CPU backend (safe Rust)** — reference renderer and automatic fallback on headless
   CI or systems without a suitable GPU compute adapter.

Both backends are exposed through `quickbrick-cli render` (headless CLI, M11 exit criterion) and an
in-app **File → Render Image...** progressive dialog.

## Motivation

QuickBrick's core value proposition is speed and a small, self-contained binary. Relying on an
external renderer (such as shelling out to a ~1 GB Blender/Cycles installation) breaks the
zero-setup experience, while a CPU-only renderer risks slow iteration on 4,000+ part models.

By designing a single flat `#[repr(C)]` 2-level BVH (per-part BLAS + scene TLAS) and material table
that runs natively on a `wgpu` WGSL compute shader AND on a multi-threaded CPU reference loop,
QuickBrick achieves GPU-accelerated photoreal renders with zero extra dependencies while keeping
headless fallback and direct GPU-vs-CPU performance measurement built in.

## Design

### Shared flat data layout (`quickbrick_render::pathtrace`)

All scene buffers use `#[repr(C)]` `bytemuck::Pod` structs so they upload directly to `wgpu`
storage buffers and are read identically by the CPU backend:

- `BvhNode` (32 bytes): `bounds_min: [f32; 3]`, `left_or_first: u32`, `bounds_max: [f32; 3]`,
  `count: u32` (`count == 0` => internal node with children `left_or_first` and `left_or_first + 1`;
  `count > 0` => leaf with `count` primitives starting at `left_or_first`).
- `PtTriangle` (64 bytes): `v0`, `e1`, `e2`, `normal` (16-byte aligned `vec4<f32>` fields for WGSL
  storage buffer alignment).
- `PtInstance` (144 bytes): world-to-local `inv_transform` (3× `vec4<f32>` rows), local-to-world
  `normal_matrix` (3× `vec4<f32>` rows), `blas_root: u32`, `material_id: u32`, padding.
- `PtMaterial` (32 bytes): `albedo: [f32; 3]`, `roughness: f32`, `metallic: f32`,
  `transmission: f32`, `ior: f32`, `emission: f32`. Mapped from `quickbrick_core::ColorFinish`
  (`Solid` ABS plastic with glossy clearcoat, `Chrome`, `Metallic`, `Pearlescent`, `Rubber`,
  translucent glass with Beer-Lambert tinting, and emissive luminance).

### 2-level BVH

- **BLAS (Bottom-Level Acceleration Structure):** Built once per unique part mesh using binned
  surface-area-heuristic (SAH) / midpoint splits. All BLAS nodes and triangles are concatenated into
  two flat arrays (`blas_nodes`, `triangles`).
- **TLAS (Top-Level Acceleration Structure):** Built over placed part instances' world-space AABBs.
  A 4,000-part model with ~250 unique parts builds its full 2-level BVH in tens of milliseconds
  (to be measured on the 3,940-part Bell Tower test model).

### Lighting & Shading

- Physically-based BSDF:
  - Dielectric ABS plastic: Schlick Fresnel clearcoat specular (IOR 1.5, low roughness ~0.08–0.15)
    over Lambertian diffuse albedo.
  - Metallic / Chrome / Pearl: tinted specular reflection with finish-appropriate roughness.
  - Translucent / Glass: Fresnel reflection + Snell refraction (IOR 1.5) with colour absorption.
  - Rubber: matte high-roughness diffuse.
- Studio lighting presets (`StudioLight`, `StudioDark`, `StudioWarm`): procedural HDR studio
  softbox dome + key/fill/rim directional/area illumination + seamless studio floor plane seated
  at `ground_y` with soft contact shadows.
- Progressive accumulation buffer (`vec4<f32>` linear RGB + sample count) with ACES filmic
  tonemapping and sRGB encoding.

### Backends

- **GPU (`wgpu` WGSL compute):** `@workgroup_size(8, 8)` progressive compute pass accumulating into
  a `storage<read_write>` `array<vec4<f32>>` buffer (1–4 samples per dispatch so the GPU never
  triggers OS TDR timeouts and the UI can read back progressive frames).
- **CPU (`std::thread::scope`):** Tile-based parallel loop over the exact same `PtScene` buffers
  and BSDF math.
- Backend selection: `RenderBackend::Auto` (GPU if a compute adapter is available, else CPU),
  `RenderBackend::Gpu`, `RenderBackend::Cpu`.

### Public API & CLI

- Library API in `quickbrick_render::pathtrace`: `PtScene::build(...)`, `PtConfig`,
  `StudioPreset`, `RenderBackend`, `PtSession` (progressive `step_samples` + `tonemap_rgba8`),
  `render_to_png(...)`.
- CLI: `quickbrick-cli render <INPUT> <OUTPUT.png> [--width W] [--height H] [--samples N] [--backend auto|gpu|cpu] [--studio light|dark|warm] [--library PATH]`.
- Desktop UI: **File → Render Image...** dialog with live progressive preview, backend/resolution/
  samples/lighting controls, samples/sec readout, Cancel, and Save PNG.

## Alternatives

- **CPU-only path tracer:** Simpler, but slower on large 4,000+ part scenes at 1080p.
- **External Blender/Cycles bridge:** High quality, but forces users to install ~1 GB of external
  software and breaks QuickBrick's self-contained single-binary goal.
- **Rasterized shadow-map screenshot:** Fast, but lacks soft area shadows, bounce lighting, true
  reflections, and glass refraction.

## Measured Benchmarks (M11 MVP)

Measured on a 3,940-placement `.io` model (`256` unique part meshes, `233,708` unique triangles,
`0` missing parts, `max_bounces = 5`) with `quickbrick-cli render` (`--release`), on Linux
(`AMD Ryzen 7 7800X3D 8-Core` + `NVIDIA GeForce RTX 5070`):

| Backend / Adapter | Resolution | Samples | BVH Build | Trace Time | Throughput |
|---|---|---:|---:|---:|---:|
| GPU (`NVIDIA GeForce RTX 5070`, `HighPerformance`) | 1280×720 | 32 spp | 54.2 ms | **357.5 ms** | **89.51 spp/s** |
| CPU (`AMD Ryzen 7 7800X3D`, 16 threads) | 1280×720 | 32 spp | 54.2 ms | 2,055.5 ms | 15.57 spp/s |
| GPU (`RADV RAPHAEL_MENDOCINO` 2-CU iGPU, `LowPower`) | 1280×720 | 32 spp | 54.0 ms | 10,606.7 ms | 3.02 spp/s |
| GPU (`NVIDIA GeForce RTX 5070`, `HighPerformance`) | 1920×1080 | 128 spp | 56.3 ms | **3,135.9 ms** | **40.82 spp/s** |

Key takeaway: selecting `wgpu::PowerPreference::HighPerformance` is critical on dual-GPU systems
(29.7× faster than the 2-CU iGPU and 5.75× faster than the 8-core CPU at 720p/32 spp).

## Clean-room statement

All BVH, Möller–Trumbore ray-triangle intersection, GGX/Schlick Fresnel PBR, and ACES tonemapping
algorithms are standard published computer-graphics methods implemented independently from scratch
in safe Rust and WGSL. No decompiled or proprietary code was read or used, and no GPL code was
copied. See [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Unresolved questions

- Optimal samples-per-dispatch batch size across integrated vs discrete GPUs (to be tuned from
  measurements).
- Optional post-render denoising (e.g. edge-preserving À-Trous filter in a second compute pass) as
  a follow-up once the base path tracer is measured.
