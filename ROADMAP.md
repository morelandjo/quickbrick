# Roadmap

Status as of 2026-12-05. Progress numbers are rough and are not a promise. For the developer view
(scope, exit criteria, dependencies) see [docs/roadmap-detail.md](docs/roadmap-detail.md).

## What QuickBrick is

An open-source, LEGO-compatible brick designer in Rust. The goals are speed, a small footprint,
Windows, macOS and Linux on any GPU (through wgpu), and first-class MCP so AI agents can build
models. The feature target is parity with the design features of BrickLink Stud.io. Parts come from
the LDraw library, downloaded on first run and not bundled.

## Works today

Nothing user-facing. The project is **pre-alpha**. What exists is the workspace scaffold, CI,
documentation and the clean-room policy.

- **[M0 Project foundation](https://github.com/morelandjo/quickbrick/milestone/1)**: workspace, CI, docs, clean-room policy. Done once the scaffold lands.

## In progress now

- **[M1 Parts library and LDraw I/O](https://github.com/morelandjo/quickbrick/milestone/2)**: LDraw parser and writer, LDConfig colours, library download and cache, open and save `.ldr` / `.mpd`. 0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues.

## Next (M2 to M5 make up the MVP)

- **[M2 Viewport](https://github.com/morelandjo/quickbrick/milestone/3)**: wgpu instanced rendering, camera (orbit, pan, zoom, presets, orthographic), edge lines, ground grid, picking. 0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues.
- **[M3 Building basics](https://github.com/morelandjo/quickbrick/milestone/4)**: place a part, grid modes, stud snapping, collision, move and rotate gizmos, selection modes, clone, delete, undo and redo. 0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues.
- **[M4 Parts palette and colours](https://github.com/morelandjo/quickbrick/milestone/5)**: search, categories, thumbnails, colour picker, favourites. 0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues.
- **[M5 MCP and CLI](https://github.com/morelandjo/quickbrick/milestone/6)**: headless MCP stdio server and CLI (convert, validate) with tools that mirror core commands. A live in-app MCP server is optional. 0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues.

## Later

One line each. Order may change.

- **[M6 Submodels and steps](https://github.com/morelandjo/quickbrick/milestone/7)**: nested submodels and build steps.
- **[M7 Advanced building](https://github.com/morelandjo/quickbrick/milestone/8)**: hinge and connect tools, flexible parts, mirror, replace, hide and isolate.
- **[M8 Instructions maker](https://github.com/morelandjo/quickbrick/milestone/9)**: step editor, page layout, bill of materials, PDF and PNG export.
- **[M9 Checks and model info](https://github.com/morelandjo/quickbrick/milestone/10)**: connectivity, stability, colour validity, dimensions, parts-list CSV.
- **[M10 Interop](https://github.com/morelandjo/quickbrick/milestone/11)**: LDD `.lxf` / `.lxfml` from public specs, Collada and OBJ export, wanted-list XML. Stud.io `.io` only if a publicly documented spec exists.
- **[M11 Rendering extras](https://github.com/morelandjo/quickbrick/milestone/12)**: offline and photoreal render, POV-Ray export, turntable and build animation.
- **[M12 Creative tools](https://github.com/morelandjo/quickbrick/milestone/13)**: mosaic, sculpture, custom part designer.

Each of these is "0 of ? pieces done (as of 2026-12-05, rough, not a promise); not yet broken into issues".

## Out of scope

- BrickLink accounts, prices and price guide, gallery, cloud storage, and Build Together (multi-user sessions).
- Anything that needs reading proprietary or decompiled code. See [CLEAN_ROOM.md](CLEAN_ROOM.md).

## How releases work

- No dates. We do not promise when a milestone lands.
- Features are not tied to releases. A feature ships when it is done and its checks pass.
- Bug fixes are not listed here; see the issue tracker and release notes.
- There is no release yet. Version `0.0.1` is the scaffold.

## How to follow along

- Milestones: <https://github.com/morelandjo/quickbrick/milestones>.
- Issues, labelled by area and priority; see [CONTRIBUTING.md](CONTRIBUTING.md#labels-and-triage).
- The repository's commit history and [docs/roadmap-detail.md](docs/roadmap-detail.md).
