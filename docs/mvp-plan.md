# MVP plan (M1–M5)

Status: proposed 2026-12-06. Scope and exit criteria per milestone live in
[roadmap-detail.md](roadmap-detail.md); this page adds the design decisions, the build order and the
issue breakdown. All performance figures are **targets, unmeasured**.

## What the MVP is

A person on Linux, macOS or Windows, on any GPU, can:

1. Start QuickBrick and let it download the LDraw library (or point it at an existing one).
2. Search for "brick 2 x 4", pick red, and place bricks that snap stud-to-tube.
3. Move, rotate, clone, recolour, delete, undo and redo.
4. Save an `.mpd` that opens unchanged in other LDraw tools (LeoCAD, LDView).

And an AI agent, through `quickbrick-cli mcp`, can do the same edits on the same file. The open app
reloads the file when it changes, so the user watches the agent build.

Not in the MVP: Technic connection tools (pins, axles; their data loads with the shadow library), hinges, editing inside submodels (files with
submodels open and render, but edit as a whole), steps, instructions, rendering beyond the viewport.

## Design decisions

| # | Decision | Why | Revisit when |
|---|---|---|---|
| D1 | **The native file format is LDraw `.mpd`/`.ldr`.** No custom `.qbk` format in the MVP. | Interop from day one, no format to version, and the roadmap's open "native format" question goes away until something needs data LDraw cannot carry. | A feature needs non-LDraw data (page layout in M8, flex bones in M7). Then write an RFC. |
| D2 | **Transforms are LDraw-native:** f32, LDU, -Y up, 3x4 matrix (`glam::Affine3A` inside core). The stud grid is a snapping helper, not the storage. | Rotations, hinges and imported files need free transforms; converting at the file boundary loses precision. | — |
| D3 | **Every placement has a stable `PlacementId`** (monotonic u64, not saved to file). | Commands, undo, selection and MCP tools need to name a part across edits. | — |
| D4 | **All edits are core `Command`s** with apply and inverse (add, remove, transform, recolour, batch). Undo is a command stack. | One path for the GUI, MCP and tests. A property test can replay random sequences and undo to the start. | — |
| D5 | **Connectivity comes from the [LDCad Shadow Library](https://github.com/RolandMelkert/LDCadShadowLibrary) first** (CC BY-SA 4.0 snap metadata for a large subset of official parts: studs, tubes, pins, axles, clips, hinges). Parts it does not cover fall back to **inference from LDraw primitives**: studs from `stud*.dat` references, tube receptors from the bottom footprint on the 20 LDU grid. A small override file of our own fixes exceptions. MVP exit criteria cover system studs only; Technic data loads but its tools come in M7. | Openly licensed, maintained, and far wider coverage than inference alone; clean-room (see [CLEAN_ROOM.md](../CLEAN_ROOM.md) rule 4). CC BY-SA applies to the data, not our MIT/Apache code: we download it rather than bundle it, attribute it, and share any changes to it under CC BY-SA. | Shadow-library coverage gaps show up in golden tests; contribute fixes upstream. |
| D6 | **Collision is oriented-box overlap with a small inward tolerance** over a spatial hash. | Deterministic, fast, enough for system bricks. | Mesh-accurate collision (`parry3d`) when slopes and curved parts produce false hits. |
| D7 | **Picking is a CPU raycast**: placement boxes first, then the triangles of the hit part. This replaces the GPU ID buffer in roadmap-detail M2. | Works headless, so it is testable in CI, and MCP can use it ("what's at this point"). | Profiling shows picking cost on very large models. |
| D8 | **Parts data is downloaded after install, never bundled.** First run fetches the official LDraw `complete.zip` and the LDCad Shadow Library, or uses an existing LDraw folder (LeoCAD, LDCad, LDView installs work; this also covers offline machines). Both are read in place, with no unzip. Downloads use `ureq` (blocking, rustls), resume after interruption and are checked. | A small installer, monthly part updates without a QuickBrick release, no per-part licence tracking for redistribution, and small dependencies. | — |
| D9 | **Live agent edits use file watching in the MVP.** The in-app HTTP MCP server moves after the MVP. | Gets "watch the agent build" with no server, port or token in the GUI process. | Users want agents to see their unsaved selection or view. |
| D10 | **Renderer tests run headless in CI** on Mesa's software Vulkan (lavapipe), comparing small PNG snapshots. | Catches rendering regressions without a GPU runner. | — |

## Build order

The plan is **headless first**: the model, the commands, connectivity and the MCP server can all work
before there is a viewport. Two tracks run in parallel after the parser lands.

```
Track A (look):   parser -> flatten parts -> mesh cache -> renderer -> viewport in app -> picking -> placement UI -> gizmos -> palette UI
Track B (build):  core model + commands -> colours -> connectivity -> snap + collision -> CLI -> MCP server
                                                                                          \-> agents can build .mpd files before the viewport exists
Join:             placement UI uses Track B's snap + collision; app file-watch shows MCP edits live
```

The critical path is Track A (renderer to placement UI). Track B should land first, so the MCP
server is QuickBrick's first usable feature, checked by opening its output in LeoCAD or LDView.

### Waves

Each issue is sized for one pull request. Issues in the same wave do not depend on each other.

| Wave | Issues |
|---|---|
| 1 | #1 core model RFC, #2 test corpus, #3 parser |
| 2 | #4 writer, #5 colours, #6 library index, #21 commands and undo |
| 3 | #7 download, #8 flattening, #10 open/save, #22 connectivity |
| 4 | #9 mesh cache, #11 library benchmark, #12 render harness, #23 snap, #24 collision, #34 CLI |
| 5 | #13 instanced pipeline, #15 camera, #35 MCP server, #29 snap golden tests |
| 6 | #14 edge lines, #16 viewport in app, #17 ground, #36 file watch, #37 MCP end-to-end test |
| 7 | First-run download of the LDraw library and the LDCad Shadow Library (resumable, verified) | ldraw | 6 | Interrupted download resumes; corrupt archive rejected; progress callback; existing-folder option; `quickbrick-cli library fetch` |
| 8 | #25 placement UI, #26 selection, #31 palette panel, #32 thumbnails |
| 9 | #27 gizmos, #28 clipboard and shortcuts, #19 performance pass, #20 GPU compatibility call |

## Issues

Labels: `area:*` plus `priority:P2` unless noted. "Needs" lists blocking issues.

### Foundation and M1: parts library and LDraw I/O

| # | Title | Area | Needs | Done when |
|---|---|---|---|---|
| 1 | RFC 0001: MVP document model (D1–D4) | core | — | RFC merged; core types updated (`Model`, `Placement`, `PlacementId`, `Affine3A` transforms) |
| 2 | LDraw test corpus and library fetch script | ldraw | — | Hand-written fixtures committed (licence-clean); `cargo xtask fetch-library` downloads `complete.zip` for local and nightly tests, never committed |
| 3 | LDraw parser: line types 0–5, metas, MPD blocks | ldraw | — | Parses every file in `complete.zip` without error (nightly); errors carry file and line |
| 4 | LDraw writer and round-trip tests | ldraw | 3 | Parse, write, parse again gives an equal structure on the corpus |
| 5 | LDConfig colour table and colour 16/24 resolution | ldraw, core | 3 | `ColorTable` in core; edge colours and alpha resolved; tests on LDConfig |
| 6 | Library locator and part index (zip or folder) | ldraw | 3 | Index of name, description, `!CATEGORY`, `!KEYWORDS` built from the zip in place |
| 7 | First-run library download (resumable, verified) | ldraw | 6 | Interrupted download resumes; corrupt archive rejected; progress callback; `quickbrick-cli library fetch` |
| 8 | Part flattening: triangles, edges, conditional lines, BFC | ldraw | 3, 5 | Flattened mesh for 3001.dat matches a hand-checked triangle and edge count; BFC winding correct on fixtures |
| 9 | Baked mesh cache (per library release, parallel, lazy) | ldraw | 8 | Cold and warm load times recorded; cache invalidates on library change |
| 10 | Open and save `.ldr`/`.mpd` to and from the core model | ldraw, core | 1, 4 | Files with submodels open (flattened for editing) and save back to valid MPD |
| 11 | Library parse and bake benchmark | ldraw | 9 | Numbers recorded in roadmap-detail M1, replacing the unmeasured targets |

### M2: viewport

| # | Title | Area | Needs | Done when |
|---|---|---|---|---|
| 12 | Render harness: wgpu device, offscreen target, PNG snapshot tests on lavapipe in CI | render, infra | — | One snapshot test runs in CI on Linux |
| 13 | Instanced mesh pipeline: per (mesh, colour) batches, lighting, sorted transparency | render | 9, 12 | Snapshot of a 10-part model; transparent colours draw correctly |
| 14 | Edge lines (type 2) and conditional lines (type 5) | render | 13 | Snapshot shows outlines; conditional lines appear only on silhouettes |
| 15 | Camera: orbit, pan, zoom, preset views, orthographic, fit to model | render | 12 | Unit tests on camera maths; presets match axis conventions |
| 16 | Viewport in the app via an egui-wgpu paint callback | ui, render | 13, 15 | Opening an `.mpd` shows it; resizing and MSAA work |
| 17 | Ground grid and baseplate toggle | render | 16 | Grid follows the model and the stud grid |
| 18 | Picking by CPU raycast (D7) | render, connect | 16 | Clicking a part reports its `PlacementId`; headless test with a fixed ray |
| 19 | Stud LOD and performance pass | render | 16 | 5,000-part model fps measured on an integrated GPU; release binary size recorded |
| 20 | GPU compatibility call for testers (AMD, Intel, Apple, GL fallback) | render | 16 | Tracking issue with a results table; `priority:P1`, `help wanted` |

### M3: building basics

| # | Title | Area | Needs | Done when |
|---|---|---|---|---|
| 21 | Command bus and undo/redo stack (D4) | core | 1 | Add, remove, transform, recolour, batch; property test undoes random sequences to the start |
| 22 | Connectivity: LDCad snap metadata, with geometry-inference fallback (D5) | connect, ldraw | 8 | Parses the public LDCad snap meta format from shadow files; inference fills parts without shadow data; studs and tube receptors correct on fixtures for bricks, plates, tiles and slopes; override file format documented |
| 23 | Snap solver: best stud-to-tube alignment near a target, with grid-mode fallback | connect | 21, 22 | Deterministic results on golden cases; grid modes coarse, medium, medium-plate and fine |
| 24 | Collision: oriented boxes with tolerance over a spatial hash (D6) | connect | 21 | Stacked bricks don't collide; overlapping ones do; golden tests |
| 25 | Placement interaction: ghost part follows the cursor, click to place, rotate keys | ui | 16, 18, 23, 24 | A brick can be placed on another and snaps; colliding placements show and are refused |
| 26 | Selection: click, add, window, by colour, by type, by connected; highlight | ui, render | 18 | Each mode works; highlight drawn in the viewport |
| 27 | Move and rotate gizmos with snapping increments | ui, render | 25, 26 | Drag along an axis moves by grid steps; rotation by 90° and 45° |
| 28 | Clipboard, clone, delete and keyboard shortcuts | ui, core | 21, 26 | Copy, cut, paste, clone, delete all undoable; shortcut table in the guide |
| 29 | Golden tests for snapping and collision | connect | 23, 24 | Corpus of placement cases with expected results runs in CI |

### M4: parts palette and colours

| # | Title | Area | Needs | Done when |
|---|---|---|---|---|
| 30 | Part search index (number, name, keywords) | ldraw | 6 | Search over the full library returns in under 50 ms (measured) |
| 31 | Palette panel: categories, search box, virtualised grid | ui | 30, 32 | Scrolls the full library smoothly; picking a part starts placement |
| 32 | Thumbnail renderer: offscreen, background thread, disk cache | render, ui | 13 | Whole library thumbnails generate without blocking the UI |
| 33 | Colour picker: LDConfig colours, favourites, recents, initial colour, paint and eyedropper | ui | 5, 21 | Colour of new parts follows the picker; paint is undoable |

### M5: MCP and CLI

| # | Title | Area | Needs | Done when |
|---|---|---|---|---|
| 34 | CLI: `convert`, `validate`, `library fetch` and `library status` | cli | 4, 7 | Commands documented in the guide; tested on fixtures |
| 35 | MCP server over stdio (`rmcp`): model, part search, add (snapped), move, rotate, recolour, remove, undo, describe, save | mcp, cli | 21, 23, 24, 30 | Tools map one to one onto core commands; `quickbrick-mcp` has no render or UI dependency |
| 36 | App reloads the open model when the file changes (D9) | ui | 10, 16 | Edits made through MCP appear in the open app within a second |
| 37 | MCP end-to-end test: build a small wall with tool calls only | mcp | 35 | Scripted test creates, places with snapping, recolours, undoes and saves a valid `.mpd` |
| 38 | Guide page: using QuickBrick from Claude Desktop, Claude Code and other MCP clients | docs | 35 | Copy-paste config for at least two clients |

## Risks

| Risk | Mitigation |
|---|---|
| Shadow-library coverage gaps, or inference (D5) wrong for odd parts | Override file plus golden tests; fixes contributed upstream; parts without connectors still place on the grid |
| Software-Vulkan snapshots differ between Mesa versions | Pin the Mesa package in CI; compare with a small per-pixel tolerance |
| egui-wgpu callback limits (MSAA, depth) | Spike in #16 first; fall back to rendering to a texture and showing it as an image |
| 137 MB first-run download is slow for some users | Support an existing LDraw folder from day one (#6); show progress and resume (#7) |
| Binary size grows past "small" | Record size at #19 and set a budget; keep `rmcp`/tokio out of the GUI binary |
