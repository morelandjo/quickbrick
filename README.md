# QuickBrick

A fast, small, open-source brick designer written in Rust.

QuickBrick aims to match the design features of BrickLink Stud.io on Windows, macOS and Linux, on any GPU, and to let AI agents build models through MCP. It uses the LDraw parts library and is licensed MIT OR Apache-2.0.

[![CI](https://github.com/morelandjo/quickbrick/actions/workflows/ci.yml/badge.svg)](https://github.com/morelandjo/quickbrick/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

> **Status: pre-alpha. Most things do not work yet.**
> Release packages are built on version tags, but none has been published, so build from source.
> The app can download or load the LDraw parts library on first run (not yet tried interactively).
> Do not expect to design anything with it. See [ROADMAP.md](ROADMAP.md) for what comes next.

## What works

Honestly, not much, and nothing user-facing:

- A Cargo workspace with the planned crate layout (`crates/`, `apps/`, `xtask/`).
- CI: formatting, clippy with warnings denied, tests, a layer-dependency check and a licence gate.
- Documentation: research notes, architecture, roadmap, contributor guide and a clean-room policy.

`cargo run -p quickbrick` opens an empty placeholder window with a menu bar. It is not a designer.

Model import exists in the library crate: LDraw `.ldr`/`.mpd`, Stud.io `.io` (read-only), and LDD
`.lxf`/`.lxfml` (read-only and **experimental**: no per-part origin offsets, so some parts are
misplaced or missing). See [docs/formats/](docs/formats/).

## Why QuickBrick

- **Linux support.** Linux, macOS and Windows are all first-class targets. Stud.io has no Linux build.
- **Any GPU.** Rendering goes through [wgpu](https://wgpu.rs/) (Vulkan, Metal, Direct3D 12, OpenGL), so AMD, Intel, Apple and Nvidia GPUs are all in scope.
- **Small and fast.** Instanced rendering, a baked-mesh cache and a stud-grid collision hash. Binary size and frame-rate targets are written down in the roadmap and are **unmeasured** so far.
- **Open source.** MIT OR Apache-2.0, built clean-room from public documentation. See [CLEAN_ROOM.md](CLEAN_ROOM.md).
- **MCP from the start.** Every user action is a core command, and the planned MCP server exposes those same commands, so an agent and a human edit through one path.

Parts come from the [LDraw](https://www.ldraw.org/) library. QuickBrick does not bundle it; it is
meant to be downloaded on first run.

## Roadmap

| Stage | Milestones |
|---|---|
| Done | M0 Project foundation |
| In progress | M1 Parts library and LDraw I/O |
| MVP | M2 Viewport, M3 Building basics, M4 Parts palette and colours, M5 MCP and CLI |
| Later | M6 Submodels, M7 Advanced building, M8 Instructions, M9 Checks, M10 Interop, M11 Rendering, M12 Creative tools |

The MVP is M0 to M5. There are no dates. The full list, with scope, is in [ROADMAP.md](ROADMAP.md),
and developer-level detail is in [docs/roadmap-detail.md](docs/roadmap-detail.md).

## Build from source

You need a recent stable Rust toolchain (the repo pins one in `rust-toolchain.toml`; install
[rustup](https://rustup.rs/)).

```sh
git clone https://github.com/morelandjo/quickbrick.git
cd quickbrick
cargo run -p quickbrick      # opens a placeholder window
cargo xtask ci               # fmt, clippy, tests, layer check
```

On Linux you will probably need system packages for windowing and graphics. On Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
  libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev
```

Fedora and Arch equivalents are listed in [CONTRIBUTING.md](CONTRIBUTING.md#get-it-running-about-10-minutes).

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

This is a planned design, not a working feature (milestone [M5](ROADMAP.md)).

- `quickbrick-cli mcp` will serve MCP over stdio and operate on model files, which is what most MCP clients expect.
- An optional in-app server (off by default, bound to `127.0.0.1` with a token) would let an agent edit the document you have open.
- Tools map one to one onto core commands, so anything a person can do, an agent can do, and undo/redo covers both.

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
