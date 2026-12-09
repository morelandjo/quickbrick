# Architecture

Status: design. Only the crate skeleton exists; everything below describes intent unless stated.
Technology choices and their rationale are in [research/tech-stack.md](research/tech-stack.md).

## Layers

Lower layers never depend on higher ones. `cargo xtask layers` enforces this in CI.

```
 Layer 3   quickbrick (egui app)              quickbrick-cli (convert, validate, mcp)
              |        \                         |            |
 Layer 2   quickbrick-render (wgpu)         quickbrick-mcp (rmcp tools)
              |                                  |
 Layer 1   quickbrick-ldraw (LDraw I/O, library)   quickbrick-connect (snap, collision)
                              \                   /
 Layer 0                      quickbrick-core (model, commands, undo)
```

Layers 0 to 2 have no dependency on the UI toolkit. `quickbrick-mcp` pulls in tokio and schemars and
must stay out of core and render.

## Crates

| Crate | Layer | Responsibility |
|---|---|---|
| `quickbrick-core` | 0 | Document model (parts, placements, colours, stud-grid coordinates), command type, undo stack. No GPU or UI deps. |
| `quickbrick-ldraw` | 1 | LDraw parser and writer, LDConfig colours, library download and cache. |
| `quickbrick-connect` | 1 | Connectivity, snapping and collision over a stud-grid hash. |
| `quickbrick-render` | 2 | wgpu renderer: instancing, edge lines, stud LOD, picking. No egui. |
| `quickbrick-mcp` | 2 | Tool layer mapping MCP tools onto core commands. No render or UI. |
| `quickbrick` | 3 | eframe desktop app; draws the viewport through an egui paint callback. |
| `quickbrick-cli` | 3 | Convert, validate, library cache, `mcp` stdio server. |

## Data flow

```
 LDraw library (downloaded)  -->  parts cache (baked meshes, per library release)
                                        |
 .ldr / .mpd / .qbk  -->  core model  -->  render instances (mesh, colour, transform)  -->  GPU
                              ^
          UI input ---> commands ---> undo stack
          MCP tools --> commands --/
```

- The library is read once per release and each part is flattened to a baked mesh in the OS cache directory.
- The core model references parts by LDraw ID and holds placements on an integer stud grid plus a transform.
- The renderer groups instances by (mesh, colour) and issues one instanced draw per group.
- **Commands are the only way to change the model.** The UI and the MCP layer both issue them, so undo and redo cover agent edits and human edits identically. The command stack is hand-rolled because it must share its type with MCP.

## Threading

- UI thread: egui and input. Rendering submits from the UI thread through the eframe wgpu device. Model edits, opening and saving models, and autosave writes run here.
- Worker threads (`std::thread`, results sent back over channels; they never touch the model):
  - LDraw library download and validation, the update check and self-update, and the Rebrickable colour-catalog download.
  - Part thumbnails: one long-lived worker thread.
  - Render Studio: scene/BVH preparation and the path-trace run (GPU or CPU) on a worker per render, PNG encoding and writing of saved renders, and HDRI / floor-texture decoding.
- Data-parallel loops with `std::thread::scope`: the CPU path tracer splits rows across cores, and the part-mesh baker splits parts across cores.
- Headless MCP runs commands on its own single model thread.

## File formats

- **Interchange:** LDraw `.ldr` and `.mpd`, read and written by `quickbrick-ldraw`.
- **Native:** `.qbk`, a ZIP holding `manifest.json`, `model.mpd` and an optional versioned `render.json` (Render Camera, lighting, point lights). Specified in [RFC 0003](rfcs/0003-qbk-project-format.md).
- Config uses RON; see the tech stack notes.

Specs for any format live in [formats/README.md](formats/README.md) before implementation, per the
[clean-room policy](../CLEAN_ROOM.md).
