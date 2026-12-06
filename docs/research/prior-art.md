# Prior art and related projects

Notes on existing projects and licenses relevant to QuickBrick. Facts were gathered from public project pages in December 2026 and may have changed since.

## LDraw library and licensing

- The LDraw parts library is maintained by LDraw.org under its Contributor Agreement.
- Older parts are licensed CC BY 2.0 (which LDraw documentation calls CCAL 2.0). Newer contributions are CC BY 4.0, optionally CC0. A 2023 forum report put roughly 75% of parts under CC BY 4.0 and the remainder under CC BY 2.0.
- Commercial use is permitted with attribution. Debian classifies the library as non-free because of the CC BY 2.0 parts.
- LDraw.org's stated view is that rendered images of models are not covered by the parts' copyright; derived POV-Ray files are treated as derivative works needing attribution.
- Implication: track the license per part (the `!LICENSE` header), keep attribution, and decide between bundling and downloading the library at first run.

References: https://www.ldraw.org/legal-info, https://wiki.ldraw.org/wiki/Documents:CAReadme

## Open-source and other tools

| Tool | Status | Notes |
|------|--------|-------|
| LeoCAD | Open source, GPL-2.0, C++/Qt | Study for design and UX; do not copy code into QuickBrick. |
| BrickSmith | macOS-only, historically open source | License not verified; check before relying on it. |
| LDCad | Closed source, freeware | UX reference only. |
| Mecabricks | Closed-source web service | UX reference only. |

LeoCAD, LDCad and BrickSmith details beyond the above were not verified in this pass.

## eyesight-ng

- A C++20/CMake project, licensed Apache-2.0, that replaces the `eyesight` photo-realistic renderer executable used by BrickLink Studio. It embeds unmodified Blender Cycles as its render core and supports CPU, CUDA, HIP, oneAPI and Metal devices.
- It also has an experimental LDraw input mode and patches for LeoCAD and LDView to use it as a renderer.
- Public activity began in November 2026; it is a single-maintainer project.
- Relevance to QuickBrick: renderer architecture only (embedding Cycles, device selection, packaging, LDraw-to-render pipeline). It is a renderer, not a designer.
- Our policy: we take no code from it. We may read its public documentation for architectural ideas, and we implement independently.

Source: https://gitlab.com/eyesight-ng/eyesight-ng

## jolteon

- A Rust, MIT-licensed, headless 3D renderer with a CLI, MCP server and WASM build. It has its own CPU engines (realtime raster and path tracing) and an opt-in Apple Metal 3 GPU path. It declares no external crate dependencies.
- Created 2026-12-04; version 0.1.0; no releases; not on crates.io (the `jolteon` crate there is an unrelated project). Performance and size figures in its README are the author's own measurements, which we have not reproduced.
- It has no wgpu, Vulkan or GL backend and no AMD or Intel GPU path, and is not an embeddable realtime viewport library.
- Position: watch, revisit for offline rendering. The designer viewport will use wgpu directly.

Source: https://github.com/wrong-nebula/jolteon

## Rust LDraw references

- ldr_wgpu: MIT-licensed Rust LDraw renderer on wgpu; see the stack research.
- ldraw.rs: MIT-licensed Rust LDraw parser and renderer library; see the stack research.

## Off-limits

Decompiled or "restored" sources of LEGO Digital Designer or BrickLink Studio must not be read, copied or summarized by contributors or tools. An example is the Codeberg repository LDD/LegoDigitalDesigner, an unlicensed restoration of LDD 4.3.11 built from shipped binaries. See [CLEAN_ROOM.md](../../CLEAN_ROOM.md).
