# Roadmap detail (developer view)

Status as of 2026-12-08. The user-facing version is [../ROADMAP.md](../ROADMAP.md). Feature names
below refer to rows in [research/studio-feature-inventory.md](research/studio-feature-inventory.md).
All performance figures are **targets, unmeasured**. Replace them with measurements as each
milestone lands.

## At a glance

| Question | Answer |
|---|---|
| Where are we? | Early alpha, latest release v0.7.0. M0 and M5 done; M1 to M4 nearly done; M10 and M11 partly shipped. Build order and issues: [mvp-plan.md](mvp-plan.md). |
| Features | Open, edit and save `.ldr` / `.mpd` / `.qbk` models; Stud.io `.io` and LDD import; GPU/CPU path-traced rendering with Render Studio; CLI and stdio MCP; signed releases and an in-app update check. |
| Tests | Unit and integration tests across the workspace; see CI. The 50-model LDraw round-trip corpus target is not claimed as met. |
| Gates | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace`, `cargo xtask layers`, `cargo deny`. |
| Next decision | Settled for the MVP in [mvp-plan.md](mvp-plan.md): LDraw `.mpd` is the native format (D1) and part IDs use LDraw numbering only. The part-ID mapping source is open until after the MVP. |

## Dependencies between milestones

```
M0 -> M1 -> M2 -> M3 -> M4 -> M5      (MVP = M0..M5)
            M3 -> M6 -> M7
            M6 -> M8
            M3 -> M9
            M1 -> M10
            M2 -> M11
            M1, M4 -> M12
```

M4 can start in parallel with late M3 work once M1 is done (it needs the library index, not the
gizmos). M5 only needs core commands, so the CLI half can start after M1.

## M0 Project foundation (done)

- **Goal:** a repo contributors can build, test and extend without asking questions.
- **Scope:** Cargo workspace and crate layout, CI, `cargo xtask layers`, licence gate, contributor docs, clean-room policy, research notes, RFC process.
- **Exit criteria:** `cargo xtask ci` passes on Linux, macOS and Windows runners; docs build with `mdbook`; every relative link resolves.
- **Depends on:** nothing.

## M1 Parts library and LDraw I/O

- **Goal:** read and write real LDraw files and get at the parts library.
- **Scope:**
  - LDraw parser and writer: line types 0 to 5, `0 FILE` blocks for MPD, `!COLOUR`, `BFC`, `!CATEGORY`, `!KEYWORDS`, `!LICENSE`.
  - LDConfig colours, with colour codes 16 and 24 resolved per instance (feeds "Color palette").
  - Library download on first run, or use of an existing LDraw folder; OS cache directory; per-release cache of baked meshes, with old releases pruned.
  - Detect a newer official library release and offer to update.
  - Open and save `.ldr` / `.mpd` (inventory: file format notes, LDraw read and write); a single-model `.ldr` is saved without MPD framing.
- **Exit criteria:**
  - Parses the full current `complete.zip` without errors (checked weekly in CI by `.github/workflows/library-corpus.yml`), and round-trips a corpus of at least 50 real models byte-stable after one normalising write, using CC BY / CC0 models from the LDraw Official Model Repository (#77).
  - First-run download resumes after interruption and verifies the archive.
  - Measured on Linux (`--release`, `ldraw/complete.zip`, 37,515 entries / 25,235 parts, 2026-12-06):
    in-place ZIP index builds in **595.6 ms**; cold parallel bake of 500 parts takes **1,403.0 ms**
    (~2.8 ms/part, ~71 s extrapolated for all 25,235 parts, under the 2-minute target); warm `.qbm`
    disk-cache load of 500 parts takes **118.2 ms** (~0.24 ms/part, 11.9× speedup).
- **Depends on:** M0.

## M2 Viewport

- **Goal:** look at a model fast, on any GPU.
- **Scope:**
  - wgpu instanced rendering, one draw per (mesh, colour) group (inventory: "Viewport and ground").
  - Camera: orbit, pan, zoom, preset views, orthographic toggle ("Camera").
  - LDraw edge lines (type 2) and conditional lines (type 5); stud LOD.
  - Ground grid and baseplate toggle.
  - CPU raycast picking (decision D7 in [mvp-plan.md](mvp-plan.md)).
- **Exit criteria:**
  - Measured on Linux (`--release`, AMD Ryzen 7 7800X3D IntegratedGpu / RADV Vulkan, 1280×720, 2026-12-07, 5,000 instanced `3001.dat` bricks across 5 colours in **5 draw calls**, `apps/quickbrick/tests/bench_lod_5000.rs`):
    - **Full studs** (700 tris/brick, 3.50M tris total): **182.3 fps** (30 frames in 164.6 ms).
    - **Simplified studs** (444 tris/brick, 2.22M tris total, −36.6%): **286.6 fps** (30 frames in 104.7 ms, 1.57×).
    - **Omitted studs** (316 tris/brick, 1.58M tris total, −54.9%): **393.1 fps** (30 frames in 76.3 ms, 2.16×).
    - (Synthetic box-brick baseline: 2,286.3 fps / 13.1 ms for 30 frames).
    - Caveats: these figures count triangles only (no edge or conditional-line pass); the scene is synthetic
      (5,000 instances built in the benchmark), not an MPD loaded through the app; and they were measured on an
      AMD Ryzen 7 7800X3D integrated GPU (RADV), not the Intel iGPU named in the exit criterion. The Intel iGPU
      figure is unmeasured, and the exit criterion is not claimed as met.
  - Runs on Vulkan, Metal and D3D12 adapters from at least three vendors, with GL as a fallback (checked by testers; tracked in #20).
  - Measured release binary sizes (Linux x86_64, `lto = "fat"`, `strip = true`, 2026-12-07):
    `quickbrick` **13 MB**, `quickbrick-cli` **6.2 MB** (budget: keep GUI ≤ 20 MB, CLI ≤ 10 MB).
- **Depends on:** M1.

## M3 Building basics

- **Goal:** build a model by hand.
- **Scope:**
  - Part placement: pick a part, it follows the cursor, click to place ("Part placement").
  - Grid modes: coarse, medium, medium-plate, fine ("Grid").
  - Stud snapping and connectivity data ("Snap"); collision over the stud-grid hash ("Collision detection").
  - Move and rotate gizmos with relative and absolute axes ("Move tool", basic rotation from "Rotate and hinge tool").
  - Selection modes: default, by colour, by type, by connected, window ("Selection modes").
  - Clone, copy, cut, paste, delete ("Clone"). Undo and redo ("Undo and redo").
- **Exit criteria:**
  - Every edit goes through a core command and is undoable; a property test replays random command sequences and undoes them back to the initial state.
  - Snapping and collision are deterministic (same inputs, same result) and covered by golden tests.
  - Drag of a 100-part selection stays at 60 fps on an integrated GPU (target, unmeasured).
- **Depends on:** M2. Connectivity comes from the LDCad Shadow Library with inference as fallback (decision D5 in [mvp-plan.md](mvp-plan.md)).

## M4 Parts palette and colours

- **Goal:** find the part and colour you want quickly.
- **Scope:**
  - Search over names, keywords and part numbers ("Part IDs and alternates", LDraw numbering only at first).
  - Categories from `!CATEGORY` ("Building palette", "Default palettes").
  - Thumbnails rendered once and cached.
  - Colour picker, initial colour for new parts, favourite colours, recents ("Color palette", "Initial color", "Recently used parts").
- **Exit criteria:** search over the full library (`ldraw/complete.zip`, 25,235 parts / 135 categories, measured on Linux `--release` 2026-12-06) builds in **11.3 ms** and returns results in **0.33–2.92 ms** (under the 50 ms target); thumbnails for the whole library generate in the background without blocking the UI.
- **Depends on:** M1 for data; M3 for placing from the palette.

## M5 MCP and CLI (done, stdio server; live in-app server not built)

- **Goal:** agents and scripts can build models without the GUI. Completes the MVP.
- **Scope:**
  - `quickbrick-cli`: convert and validate commands, library cache management.
  - `quickbrick-cli mcp`: stdio MCP server over model files; tools map one to one onto core commands.
  - Optional live in-app server (streamable HTTP, `127.0.0.1`, token, behind a cargo feature, off by default).
- **Exit criteria:**
  - An MCP client can create a model, place parts with snapping, set colours, undo, and save an `.ldr` file using only tool calls (scripted end-to-end test).
  - `quickbrick-mcp` has no dependency on render or UI crates (enforced by `cargo xtask layers`).
- **Depends on:** M1 for files; M3 for the commands it mirrors.

## M6 Submodels and steps

- **Goal:** structure models the way instructions need.
- **Scope:** "Submodels" (create, release, nest, edit mode), "Group and ungroup", "Split and merge", "Step list in build mode". MPD `0 FILE` blocks and `0 STEP` meta carry the data.
- **Exit criteria:** nested submodels round-trip through `.mpd`; editing a submodel updates all instances.
- **Depends on:** M3.

## M7 Advanced building

- **Goal:** the less common building tools.
- **Scope:** "Rotate and hinge tool" (hinges), "Connect tool", "Flexible parts", "Posable parts", "Copy and mirror", "Replace tool", "Hide and show", "Align tools".
- **Exit criteria:** mirroring swaps handed parts using a documented, public pair table; flexible parts bend along defined bones.
- **Depends on:** M6 (isolate and edit mode use submodel machinery).

## M8 Instructions maker

- **Goal:** produce printable build instructions.
- **Scope:** "Step Editor", "Auto step generation", "Submodels in steps", "Page Design", "Page elements", "Callouts", "Model view per step", "Offset parts", "Bill of materials page", "Export" (PDF and PNG).
- **Exit criteria:** a 200-part model gets auto-generated steps and exports to a PDF that opens in standard viewers; page layout is stored in the model file.
- **Depends on:** M6.

## M9 Checks and model info

- **Goal:** tell the user whether the model is buildable.
- **Scope:** "Connectivity check", "Stability check", "Color validator", "Model dimensions and weight", parts list as CSV.
- **Exit criteria:** checks run headless through the CLI and MCP as well as in the app; each check has fixture models with known results. Weight estimates are labelled as estimates.
- **Depends on:** M3 (connectivity), M1 (colour data).

## M10 Interop (partly shipped in v0.2.x)

- **Goal:** move models in and out of other tools.
- **Scope:** LDD `.lxf` / `.lxfml` read and write from public specs; Collada and OBJ export; wanted-list XML. Stud.io `.io` only if a publicly documented spec exists; none is known today.
- **Exit criteria:** each format has a spec page in [formats/](formats/README.md) before code, a round-trip test, and a clean-room statement in its PR.
- **Shipped (v0.2.x):** read-only import of Stud.io `.io` ([formats/studio-io.md](formats/studio-io.md)) and LDD `.lxf` / `.lxfml` ([formats/lxf.md](formats/lxf.md), experimental).
- **Not done:** LDD write, Collada and OBJ export, wanted-list XML.
- **Depends on:** M1.

## M11 Rendering (partly shipped in v0.3.0, v0.4.0, v0.5.0 and v0.7.0)

- **Goal:** pictures and animations of models.
- **Scope:** "Photoreal (Eyesight)" equivalent (offline renderer, design open), "POV-Ray" export, "Animation" (turntable, build sequence), "Render queue".
- **Exit criteria:** a model renders offline to PNG from the CLI with no window. Renderer choice recorded in an RFC.
- **Shipped:**
  - v0.3.0: wgpu/WGSL path tracer with CPU fallback ([crates/render/src/pathtrace](../crates/render/src/pathtrace)), decorrelated low-discrepancy sampling, tiled GPU output above 4K, render dialog off the UI thread, shared stud predicates ([crates/core/src/stud.rs](../crates/core/src/stud.rs)), `quickbrick-cli render`. Renderer choice: [RFC 0002](rfcs/0002-offline-photoreal-renderer.md).
  - v0.4.0: Render Studio workspace, HDRI/EXR environments (512 MiB file cap, maps kept at 2048 px or less per side), point lights, floor textures, render settings in `.mpd` (`0 !QUICKBRICK RENDER`).
  - v0.5.0: render settings in the native `.qbk` format ([formats/qbk.md](formats/qbk.md)).
  - v0.7.0: turntable and build animations ([animation.rs](../crates/render/src/pathtrace/animation.rs)) as MP4 (needs `ffmpeg` installed) or PNG sequence, ordered automatically or by `0 STEP`.
- **Not done:** POV-Ray export, render queue.
- **Depends on:** M2.

## M12 Creative tools

- **Goal:** generate models from images and meshes, and author parts.
- **Scope:** "Mosaic", "Sculpture", "Custom part authoring" with "Drawing tools".
- **Exit criteria:** a PNG becomes a plate mosaic and an OBJ becomes a layered brick model, both with a parts-count readout.
- **Depends on:** M1, M4.

## Out of scope

BrickLink accounts, prices, gallery, cloud and Build Together (inventory rows: "Account sign-in", "Prices and availability", "My Studio cloud", "Studio Gallery", "Build Together").
