# Research

Notes gathered before writing code. They are snapshots dated 2026-12-05 and may age.

| Document | What it covers |
|---|---|
| [studio-feature-inventory.md](studio-feature-inventory.md) | Stud.io design features compiled from public help pages, with QuickBrick priority and status. |
| [tech-stack.md](tech-stack.md) | Chosen crates and versions, LDraw handling, rendering and MCP design, crate layout. |
| [prior-art.md](prior-art.md) | Related projects, LDraw licensing, and what is off limits under the clean-room policy. |

**Summary.** The feature inventory was built only from public documentation and lists what a
designer needs, ordered by priority. The tech stack settles on wgpu for rendering on any GPU,
egui for the UI, the official `rmcp` SDK for MCP, and an in-house LDraw parser, with the parts
library downloaded rather than bundled. Prior art shows no existing open-source project that
combines these goals; LeoCAD is GPL and is read for ideas only. Several items are marked unmeasured
or unverified (binary size, part-ID mapping terms); those must be resolved before relying on them.
