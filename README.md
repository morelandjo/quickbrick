# QuickBrick

A fast, small, open-source brick designer written in Rust.

QuickBrick aims to match the design features of BrickLink Stud.io on Windows, macOS and Linux, on any GPU, and to let AI agents build models through MCP. It uses the LDraw parts library and is licensed MIT OR Apache-2.0.

[![CI](https://github.com/morelandjo/quickbrick/actions/workflows/ci.yml/badge.svg)](https://github.com/morelandjo/quickbrick/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

> **Status: early alpha (v0.6.0).** Signed releases are published for Linux and Windows. You can
> open, edit and save models and render them, but many designer features are still missing. See
> [ROADMAP.md](ROADMAP.md) for what is done and what comes next.

## What works

- **Viewport and building (M2, M3).** wgpu instanced rendering, orbit/pan/zoom camera with an
  orthographic toggle, ground grid, picking, part placement with grid modes and stud snapping,
  collision, move and rotate gizmos, selection, clone, copy and paste, delete, and undo/redo.
- **Parts and colours (M4).** Searchable parts palette with categories and thumbnails, colour
  picker and favourite colours. Parts come from the LDraw library (downloaded on first run or
  loaded from an existing folder), plus the unofficial library if you add it.
- **File formats.** Open and save LDraw `.ldr` / `.mpd`, and the native `.qbk` project format
  (a ZIP of the model plus render settings; see [docs/formats/qbk.md](docs/formats/qbk.md) and
  [RFC 0003](docs/rfcs/0003-qbk-project-format.md)). Saving to a format that cannot hold your render
  settings warns you first. Import (read-only): Stud.io `.io` (including its embedded custom
  parts) and LDD `.lxf` / `.lxfml`. LDD import is **experimental**: no per-part origin offsets, so
  some parts are misplaced or missing. See [docs/formats/](docs/formats/).
- **Photoreal rendering (M11, partly done).** A wgpu/WGSL path tracer with a CPU fallback
  (`crates/render/src/pathtrace`). Render Studio is a workspace you reach with the Build/Render
  mode toggle: studio lighting rigs, background modes, HDRI and EXR environment maps, local point
  lights (duplicated in place), floor textures and brick micro-bevels. Images larger than 4K are
  rendered in tiles. Rendering runs off the UI thread. Render settings are saved in the model
  (a `0 !QUICKBRICK RENDER` meta line in `.mpd`, or `render.json` in `.qbk`).
- **CLI and MCP (M5).** `quickbrick-cli` converts, validates and renders models, manages the
  library, and serves MCP over stdio. See [CLI](#command-line) below.
- **Updates.** In-app update check with signed release verification. See [Updates](#updates).

Not done yet: submodels and steps, the instructions maker, connectivity and stability checks,
Collada/OBJ export, animation and the rest of the later milestones in [ROADMAP.md](ROADMAP.md).

## Why QuickBrick

- **Linux support.** Linux, macOS and Windows are all first-class targets. Stud.io has no Linux build.
- **Any GPU.** Rendering goes through [wgpu](https://wgpu.rs/) (Vulkan, Metal, Direct3D 12, OpenGL), so AMD, Intel, Apple and Nvidia GPUs are all in scope.
- **Small and fast.** Instanced rendering, a baked-mesh cache and a stud-grid collision hash. Some binary size and frame-rate figures are measured and listed in [docs/roadmap-detail.md](docs/roadmap-detail.md); the rest are targets, not measurements.
- **Open source.** MIT OR Apache-2.0, built clean-room from public documentation. See [CLEAN_ROOM.md](CLEAN_ROOM.md).
- **MCP from the start.** Every user action is a core command, and the MCP server exposes those same commands, so an agent and a human edit through one path.

Parts come from the [LDraw](https://www.ldraw.org/) library. QuickBrick does not bundle it; it is
downloaded on first run, or you point the app at a copy you already have.

## Roadmap

| Stage | Milestones |
|---|---|
| Done | M0 Project foundation, M5 MCP and CLI |
| In progress | M1 Parts library and LDraw I/O, M2 Viewport, M3 Building basics, M4 Parts palette and colours |
| Partly shipped | M10 Interop (LDD and Stud.io import), M11 Rendering (photoreal path tracer, Render Studio) |
| Later | M6 Submodels, M7 Advanced building, M8 Instructions, M9 Checks, M12 Creative tools |

The full list, with scope, is in [ROADMAP.md](ROADMAP.md), and developer-level detail is in
[docs/roadmap-detail.md](docs/roadmap-detail.md). There are no dates.

## Download

Releases are on the [GitHub releases page](https://github.com/morelandjo/quickbrick/releases).
Each release has:

- `quickbrick-linux-x86_64.tar.gz`: the app and `quickbrick-cli`, with `install-user.sh` for a
  per-user desktop install (no root).
- A Debian package (`.deb`) for Linux.
- `quickbrick-windows-x86_64.zip`: `quickbrick.exe` and `quickbrick-cli.exe`.
- `SHA256SUMS.txt` and its minisign signature `SHA256SUMS.txt.minisig`, signed with the key in
  [packaging/minisign.pub](packaging/minisign.pub).

macOS builds are not published: the macOS job in the release workflow is paused. You can still
build from source on macOS.

## Build from source

You need a recent stable Rust toolchain (the repo pins one in `rust-toolchain.toml`; install
[rustup](https://rustup.rs/)).

```sh
git clone https://github.com/morelandjo/quickbrick.git
cd quickbrick
cargo run -p quickbrick      # opens the app
cargo xtask ci               # fmt, clippy, tests, layer check
```

On Linux you will probably need system packages for windowing and graphics. On Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
  libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev
```

Fedora and Arch equivalents are listed in [CONTRIBUTING.md](CONTRIBUTING.md#get-it-running-about-10-minutes).

## Command line

`quickbrick-cli` is built with the app (`cargo build --release --bin quickbrick-cli`) and ships in
the release archives.

```sh
quickbrick-cli convert model.mpd model.ldr --flatten
quickbrick-cli validate model.ldr --library /path/to/ldraw
quickbrick-cli library fetch
quickbrick-cli render model.mpd out.png --width 1920 --height 1080 --samples 256 --studio daylight
quickbrick-cli render model.mpd out.png --hdri sky.hdr --hdri-rotation 90 --backend cpu
```

`render` options: `--width`, `--height`, `--samples`, `--bounces`, `--backend auto|gpu|igpu|cpu`,
`--studio light|dark|warm|three_point|daylight`, `--background cyclorama|solid|environment`,
`--bg-color`, `--exposure`, `--key-strength`, `--light-angle`, `--light-height`,
`--shadow-softness`, `--ambient`, `--brick-seams`, `--hdri` (max 512 MiB; maps are kept at up to
2048 px per side), `--hdri-rotation`, `--no-floor` and `--library`. Run
`quickbrick-cli render --help` for defaults. `render` and `validate` read `.ldr`, `.mpd`, `.io` and
`.lxf` / `.lxfml`; `convert` handles LDraw files. The CLI does not read `.qbk` yet.

## Updates

By default the app checks for a newer release once at startup. The check sends one HTTPS request
to GitHub's API (`api.github.com/repos/morelandjo/quickbrick/releases/latest`). Nothing else is
sent. To turn it off:

- untick **Check for updates automatically** under **Help -> Check for Updates...** or **About**
  (saved in `<data dir>/quickbrick/update-check.txt`), or
- set `QUICKBRICK_NO_UPDATE_CHECK=1`.

**Help -> Check for Updates...** still works when the automatic check is off. On Linux, when you
installed with `install-user.sh` and run that installed binary, the app can download the release
from GitHub over HTTPS, verify its SHA-256 checksum and reinstall itself. Every other install
opens the release page instead.
Updates are verified against the project's signing key: the app checks a minisign signature on
the release's checksum file before trusting it, and a build or release without one only opens
the release page.

## AI agents (MCP)

- `quickbrick-cli mcp [--library PATH] [--model PATH] [--root DIR]` serves MCP over stdio and operates on model files, which is what most MCP clients expect. `--root` confines the paths its tools may read and write.
- Tools map one to one onto core commands, so anything a person can do, an agent can do, and undo/redo covers both.
- An optional in-app server (off by default, bound to `127.0.0.1` with a token) that would let an agent edit the document you have open is still planned.

Details: [docs/architecture.md](docs/architecture.md). Agents working on this repository should start from [AGENTS.md](AGENTS.md).

## Contributing

Contributions are welcome, including testing, docs and research. Read [CONTRIBUTING.md](CONTRIBUTING.md) first.

**Clean-room note:** never read or paste decompiled or proprietary code (Stud.io, LEGO Digital
Designer, or "restored" sources of them) into the repo or into an AI assistant. Features are
specified from public documentation only. See [CLEAN_ROOM.md](CLEAN_ROOM.md).

## Disclaimer

QuickBrick is an independent project. It is not affiliated with, endorsed by or sponsored by the
LEGO Group or BrickLink. See [DISCLAIMER.md](DISCLAIMER.md).

## Attribution

Optional per-part colour availability data is fetched on demand from Rebrickable's public CSV
downloads (<https://rebrickable.com/downloads/>). Nothing from Rebrickable is bundled with QuickBrick.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project, as defined in the Apache-2.0 license, is dual licensed as above, without
any additional terms or conditions.
