# Roadmap

Status as of 2026-12-10 (latest release v0.7.0). Progress numbers are rough and are not a promise. For the developer view
(scope, exit criteria, dependencies) see [docs/roadmap-detail.md](docs/roadmap-detail.md).

## What QuickBrick is

An open-source brick designer in Rust. The goals are speed, a small footprint,
Windows, macOS and Linux on any GPU (through wgpu), and first-class MCP so AI agents can build
models. The feature target is parity with the design features of BrickLink Stud.io. Parts come from
the LDraw library, downloaded on first run and not bundled.

## Works today

The project is **early alpha**. Signed Linux (tarball, `.deb`) and Windows (zip) releases are published; macOS release builds are paused.

- **[M0 Project foundation](https://github.com/morelandjo/quickbrick/milestone/1)**: done. Workspace, CI, docs, clean-room policy.
- **[M5 MCP and CLI](https://github.com/morelandjo/quickbrick/milestone/6)**: done. `quickbrick-cli` (convert, validate, library, connectivity, render) and a stdio MCP server whose tools mirror core commands. A live in-app MCP server is optional and not built.
- **Shipped in v0.2.x**: faster imports, Stud.io `.io` import with embedded custom parts, LDD `.lxf` / `.lxfml` import (experimental), a fix for the File > Open restart, and 4K-part performance work.
- **Shipped in v0.3.0** (M11, part): photoreal path tracer on wgpu/WGSL with a CPU fallback, low-discrepancy sampling, tiled GPU rendering above 4K, render off the UI thread, `quickbrick-cli render`, signed releases (minisign, SHA256SUMS) and the in-app update check.
- **Shipped in v0.4.0** (M11, part): Render Studio workspace (Build/Render toggle), HDRI and EXR environments, point lights, floor textures, and render settings saved in `.mpd`.
- **Shipped in v0.5.0**: native `.qbk` project format, a warning before a lossy save, in-place light duplication, a glossy-floor speckle fix, atomic user saves and an overwrite prompt for `.qbk`.
- **Shipped in v0.6.0** (M1): unofficial-folder indexing with a defined duplicate order, symlink-loop-safe library scans, saves that refuse non-finite transforms, placement-ID overflow errors, a weekly CI run over the full LDraw library, and an update popup with release notes and download progress.
- **Shipped in v0.7.0** (M11, part): video renders (turntable, fall from sky, grow into place) to MP4 or PNG sequence, `0 STEP` build steps kept on open and save, floor distance and separate floor and background colours, File > Open Recent, and better import of embedded custom parts.

## In progress now

- **[M1 Parts library and LDraw I/O](https://github.com/morelandjo/quickbrick/milestone/2)**: LDraw parser and writer, LDConfig colours, library download and cache, open and save `.ldr` / `.mpd` (and `.qbk`). Still open: a round-trip corpus of 50+ real models, library update detection, pruning old mesh caches, and plain `.ldr` saves without MPD framing. 12 of 16 pieces done (as of 2026-12-09, rough, not a promise).
- **[M2 Viewport](https://github.com/morelandjo/quickbrick/milestone/3)**: wgpu instanced rendering, camera (orbit, pan, zoom, presets, orthographic), edge lines, ground grid, picking. 8 of 9 pieces done (as of 2026-12-07, rough, not a promise).
- **[M3 Building basics](https://github.com/morelandjo/quickbrick/milestone/4)**: place a part, grid modes, stud snapping, collision, move and rotate gizmos, selection modes, clone, delete, undo and redo. 9 of 10 pieces done (as of 2026-12-07, rough, not a promise).
- **[M4 Parts palette and colours](https://github.com/morelandjo/quickbrick/milestone/5)**: search, categories, thumbnails, colour picker, favourites. All 4 pieces done (as of 2026-12-06).

## Later and partly shipped

One line each. Order may change.

- **[M6 Submodels and steps](https://github.com/morelandjo/quickbrick/milestone/7)**: nested submodels and build steps.
- **[M7 Advanced building](https://github.com/morelandjo/quickbrick/milestone/8)**: hinge and connect tools, flexible parts, mirror, replace, hide and isolate.
- **[M8 Instructions maker](https://github.com/morelandjo/quickbrick/milestone/9)**: step editor, page layout, bill of materials, PDF and PNG export.
- **[M9 Checks and model info](https://github.com/morelandjo/quickbrick/milestone/10)**: connectivity, stability, colour validity, dimensions, parts-list CSV.
- **[M10 Interop](https://github.com/morelandjo/quickbrick/milestone/11)**: partly shipped (v0.2.x): read-only import of LDD `.lxf` / `.lxfml` (experimental) and Stud.io `.io`. Still open: LDD write, Collada and OBJ export, wanted-list XML.
- **[M11 Rendering](https://github.com/morelandjo/quickbrick/milestone/12)**: partly shipped (v0.3.0, v0.4.0, v0.5.0, v0.7.0): offline photoreal render, Render Studio, and turntable and build animation. Still open: POV-Ray export, render queue.
- **[M12 Creative tools](https://github.com/morelandjo/quickbrick/milestone/13)**: mosaic, sculpture, custom part designer.

M10 and M11 are tracked as issues in their milestones; M6–M9 and M12 are not yet broken into issues.

## Out of scope

- BrickLink accounts, prices and price guide, gallery, cloud storage, and Build Together (multi-user sessions).
- Anything that needs reading proprietary or decompiled code. See [CLEAN_ROOM.md](CLEAN_ROOM.md).

## How releases work

- No dates. We do not promise when a milestone lands.
- Features are not tied to releases. A feature ships when it is done and its checks pass.
- Bug fixes are not listed here; see the issue tracker and release notes.
- The first release was `v0.1.0`; the latest is `v0.7.0`. Releases follow semver; tags `vX.Y.Z` publish signed Linux and Windows builds. macOS builds are paused in the release workflow.

## How to follow along

- Milestones: <https://github.com/morelandjo/quickbrick/milestones>.
- Issues, labelled by area and priority; see [CONTRIBUTING.md](CONTRIBUTING.md#labels-and-triage).
- The repository's commit history and [docs/roadmap-detail.md](docs/roadmap-detail.md).
