# Technology choices

Status as of 2026-12-05. Versions were read from crates.io / GitHub on that date. Figures marked
**unmeasured** are expectations, not measurements; replace them with numbers once we have them.

## Decisions at a glance

| Area | Choice | Version | License | Why | Rejected |
|---|---|---|---|---|---|
| GPU / rendering | `wgpu` | 31.x | MIT OR Apache-2.0 | Vulkan, Metal, D3D12, GL and WebGPU from one API: runs on AMD, Intel, Apple and Nvidia GPUs | `ash` (Vulkan only), `bevy` (too heavy), `three-d` (GL only), `rend3` (abandoned since 2022), `kiss3d` (demo-grade) |
| UI | `egui` / `eframe` / `egui-wgpu` | 0.38.x | MIT OR Apache-2.0 | Mature, fast to iterate, a custom wgpu viewport embeds via paint callbacks and shares the device | `iced` (credible second choice, smaller widget set), `slint` (GPL / custom licences) |
| MCP | `rmcp` (official SDK) | 3.12.x | Apache-2.0 | Official, tracks the current spec, stdio + streamable HTTP transports, `#[tool]` macros | Hand-rolled JSON-RPC |
| LDraw parsing | In-house `quickbrick-ldraw` | — | MIT OR Apache-2.0 | The format is small and line-based; existing crates are stale, unpublished or GPL | `weldr` (stale, last release 2020), `ldr-rs` (GPL-3.0) |
| Maths | `glam` | 0.34.x | MIT OR Apache-2.0 | SIMD, small, fast | `nalgebra` (heavier) |
| Collision / ray queries | integer stud-grid hash first; `parry3d` for free-form | 0.31.x | Apache-2.0 | Bricks sit on a grid, so a hash grid is simpler, faster and deterministic | — |
| Serialization | `serde`, `serde_json`, `ron` | 1.x / 0.12 | MIT OR Apache-2.0 | Versioned JSON native format, RON for config | — |
| Archives | `zip` (deflate only) | 9.x | MIT | Reads LDraw `complete.zip` and packaged models | — |
| File dialogs | `rfd` | 0.18.x | MIT | Native dialogs, works with winit | — |
| Errors / logs | `thiserror`, `anyhow`, `tracing` | — | MIT OR Apache-2.0 | Standard | — |
| Release tooling | `cargo-deny`, `cargo-about`, `cargo-dist` | — | MIT OR Apache-2.0 | Licence/advisory gate, third-party notices, cross-platform release artifacts | — |

## LDraw handling

- **Parser.** We write our own: line types 0–5, `0 FILE` blocks for MPD, and the metas we need
  (`!COLOUR`, `BFC`, `!CATEGORY`, `!KEYWORDS`, `!LICENSE`). It is a few hundred lines. `weldr` and
  `ldr_tools` are used only as cross-check references in tests.
- **Parts library.** The official `complete.zip` is about 137 MB and is released roughly monthly
  (library.ldraw.org). It is CC BY 4.0 (older parts CC BY 2.0; check each part's `!LICENSE` line).
  We **do not bundle it**: on first run QuickBrick downloads it, or the user points at an existing
  LDraw folder. Nothing is embedded.
- **Connection data.** The [LDCad Shadow Library](https://github.com/RolandMelkert/LDCadShadowLibrary)
  (CC BY-SA 4.0) adds snap metadata to a large subset of official parts. It is downloaded alongside the
  library, never bundled; geometry inference covers parts it lacks (decision D5 in [../mvp-plan.md](../mvp-plan.md)).
- **Colours.** `LDConfig.ldr` supplies `!COLOUR` codes, names, values, edge colours, alpha and
  material. Codes 16 (main colour) and 24 (edge colour) are resolved per instance.
- **Cache.** Each part is flattened once into a baked mesh and cached in the OS cache dir, keyed by
  library release.
- **Part-ID mapping (open question).** Rebrickable exposes BrickLink / LDraw / LEGO external IDs
  through its API and bulk CSVs. **Its terms could not be read during research (UNVERIFIED)**; the
  same goes for BrickLink catalog downloads. We do not ship any mapping table until the terms are
  checked. Fallback: fetch at runtime with a user-supplied API key.

## Rendering design

- Group instances by (part mesh, colour); one instanced indexed draw per group, transforms and
  colour indices in a storage buffer. Indirect / multi-draw where the adapter supports it.
- **Studs:** use low-poly stud primitives, swap to a simplified stand-in beyond a projected-size
  threshold (stud LOD).
- **Edges:** LDraw type-2 lines as instanced quads (controllable width); type-5 conditional lines
  evaluated in the vertex shader (draw only when both control points fall on the same side).
- **Picking:** GPU ID-buffer pass; CPU raycast via `parry3d` as a fallback.
- **Reference implementations (MIT):** [ScanMountGoat/ldr_wgpu](https://github.com/ScanMountGoat/ldr_wgpu)
  (instancing, multithreaded loading, caching) and [segfault87/ldraw.rs](https://github.com/segfault87/ldraw.rs)
  (a full Rust LDraw suite, unpublished, uses older dependencies).

## UI

`eframe` with the wgpu backend. The 3D viewport is drawn by `quickbrick-render` inside an egui rect
via an `egui_wgpu` paint callback, sharing the device. Panels (parts palette, properties, steps) are
plain egui. Binary size: **unmeasured**. We'll measure with `cargo bloat` on each milestone.

## MCP architecture

- Every user action is a **command** in `quickbrick-core` (the same commands drive undo/redo). The
  MCP tool layer in `quickbrick-mcp` maps tools 1:1 onto those commands, so agents and humans edit
  through the same path.
- **Headless:** `quickbrick-cli mcp` serves MCP over stdio and operates on model files. This is what
  most MCP clients expect.
- **Live:** an optional in-app streamable-HTTP server, bound to 127.0.0.1 with a random port and a
  token, so an agent edits the document the user is looking at. Behind a cargo feature, off by default.
- `rmcp` pulls in tokio and schemars; it stays out of the core and render crates.

## Supporting crates

`glam`, `parry3d` (default features trimmed), `rstar` only if free-form spatial queries need it,
`serde`/`serde_json`/`ron`, `zip` (no default features + deflate), `rfd`, `tracing`, `thiserror`,
`anyhow`, `directories`, `bytemuck`. Undo/redo is a small hand-rolled command stack rather than the
`undo` crate, because it must share the command type with MCP.

## Size and speed tooling

- Release profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`,
  `strip = true`. Try `opt-level = "s"` for the CLI/MCP binary and benchmark both.
- `cargo bloat` to find heavy dependencies, `cargo deny` from day one (licence gate: no GPL in the
  tree), `cargo about` for third-party notices, `cargo dist` for release builds.

## Crate layout

| Crate | Layer | Responsibility |
|---|---|---|
| `quickbrick-core` | 0 | Document model (parts, placements, colours, stud-grid coordinates), command + undo stack. No GPU/UI deps. |
| `quickbrick-ldraw` | 1 | LDraw parser and writer, LDConfig colours, library download + cache. |
| `quickbrick-connect` | 1 | Connectivity, snapping, collision over a stud-grid hash. |
| `quickbrick-render` | 2 | wgpu renderer: instancing, edge lines, stud LOD, picking. No egui. |
| `quickbrick-mcp` | 2 | rmcp tool layer over core commands. No render/UI. |
| `quickbrick` (app) | 3 | eframe desktop app. |
| `quickbrick-cli` | 3 | Convert, validate, library cache, `mcp` stdio server. |

Lower layers never depend on higher ones; `cargo xtask layers` enforces it in CI.
