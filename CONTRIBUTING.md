# Contributing to QuickBrick

Thanks for helping. QuickBrick is pre-alpha, so the most useful contributions right now are a solid
LDraw foundation, testing and documentation.

**Agents: start from [AGENTS.md](AGENTS.md).** It is a short router to the rules below.

## Clean-room rules (read first)

QuickBrick is MIT OR Apache-2.0 and is built from public information only. The short version:

- Never read, reference or paste decompiled or proprietary code: BrickLink Stud.io, LEGO Digital Designer, or "restored" sources of either.
- Specify features from public documentation, observation of the UI, and published format specs.
- Do not copy GPL code (for example LeoCAD). Read for ideas at most, never translate or paraphrase closely.
- AI-assisted work follows the same rules, and you are responsible for what you submit.
- Every pull request ticks the clean-room checkbox.

The full policy is in [CLEAN_ROOM.md](CLEAN_ROOM.md).

## Get it running (about 10 minutes)

Install [rustup](https://rustup.rs/). The repo pins the toolchain in `rust-toolchain.toml`, so the
first `cargo` command downloads it.

```sh
git clone https://github.com/morelandjo/quickbrick.git
cd quickbrick
cargo run -p quickbrick     # opens a placeholder window
cargo xtask ci              # the same checks CI runs
```

**Linux system packages.** Windowing and graphics need development headers.

```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
  libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev

# Fedora
sudo dnf install gcc pkgconf-pkg-config libxkbcommon-devel wayland-devel libX11-devel \
  libXcursor-devel libXrandr-devel libXi-devel mesa-libGL-devel

# Arch
sudo pacman -S base-devel pkgconf libxkbcommon wayland libx11 libxcursor libxrandr libxi mesa
```

Package names drift between releases. If the build fails on a missing library, the error names it;
send a PR to fix this list. You also need a working Vulkan or OpenGL driver to run the app (not to
build it). macOS and Windows need no extra packages.

## How the code is laid out

| Crate | Layer | Responsibility |
|---|---|---|
| `quickbrick-core` (`crates/core`) | 0 | Document model, command and undo stack. No GPU or UI deps. |
| `quickbrick-ldraw` (`crates/ldraw`) | 1 | LDraw parser and writer, colours, library download and cache. |
| `quickbrick-connect` (`crates/connect`) | 1 | Connectivity, snapping, collision. |
| `quickbrick-render` (`crates/render`) | 2 | wgpu renderer. No egui. |
| `quickbrick-mcp` (`crates/mcp`) | 2 | MCP tool layer over core commands. No render or UI. |
| `quickbrick` (`apps/quickbrick`) | 3 | Desktop app. |
| `quickbrick-cli` (`apps/quickbrick-cli`) | 3 | Convert, validate, `mcp` stdio server. |

Lower layers never depend on higher ones. Run `cargo xtask layers` to check. More in
[docs/architecture.md](docs/architecture.md).

## Rules that aren't negotiable

| Rule | Enforced by |
|---|---|
| Code is formatted | `cargo fmt --all --check` |
| No clippy warnings | `cargo clippy --workspace --all-targets -- -D warnings` |
| No `unsafe` | `unsafe_code = "forbid"` workspace lint (compile error) |
| No `unwrap`, `expect` or `panic!` outside tests | clippy lints `unwrap_used`, `expect_used`, `panic` (denied via `-D warnings`) |
| Lower layers never depend on higher ones | `cargo xtask layers` |
| No GPL dependencies; advisories checked | `cargo deny check` (see `deny.toml`) |
| Clean-room statement | Checkbox in the [PR template](.github/pull_request_template.md) |

## Tests

Run the tests that cover what you changed, not the whole suite, while you work:

```sh
cargo test -p quickbrick-ldraw            # one crate
cargo test -p quickbrick-ldraw parser     # one module or test name
```

Run `cargo xtask ci` once before opening a PR. It runs fmt, clippy, the workspace tests and the
layer check. Add a test with every behaviour change; for bugs, a test that fails before the fix.
Performance claims need a measurement or must say "unmeasured".

## Sending a change

- Keep PRs small and focused: one change, one reason.
- Fill in the [PR template](.github/pull_request_template.md): what changed, what you ran, expected versus measured.
- UI changes include a screenshot.
- Format changes and architecture changes need an RFC first (below).
- Do not mix refactors with behaviour changes.

## Labels and triage

Area labels: `area:core`, `area:ldraw`, `area:connect`, `area:render`, `area:ui`, `area:mcp`,
`area:cli`, `area:docs`, `area:infra`.

| Priority | Meaning |
|---|---|
| `priority:P0` | Blocks `main`, CI or a release, or loses user work. |
| `priority:P1` | Bug or crash in a shipped feature. |
| `priority:P2` | Normal roadmap feature. |
| `priority:P3` | Nice to have, very large, or blocked on something else. |

Other labels: `needs-triage` (new, not yet looked at), `needs-info` (waiting on the reporter),
`clean-room-review` (a maintainer must check provenance), `good first issue`, `help wanted`, `bug`,
`enhancement`, `documentation`.

## Where help is wanted most

Ordered by impact. Issues are filed as milestones are broken down; until then these are the areas.

1. **LDraw parser and test corpus.** Parser, writer and a corpus of real models for round-trip tests (M1).
2. **wgpu instanced renderer.** Instancing, edge lines, stud LOD, picking (M2).
3. **Connectivity data.** Reading LDCad Shadow Library snap metadata, inference for parts it does not cover, and golden tests for snapping (M3). Fixes to shadow data go upstream.
4. **Testing on AMD, Intel and Apple GPUs and on Linux distros.** Run the app, report adapter, driver and what happened.
5. **Documentation.** The mdBook guide, architecture notes, fixing wrong steps.

Find work: [good first issue](https://github.com/morelandjo/quickbrick/labels/good%20first%20issue)
and [help wanted](https://github.com/morelandjo/quickbrick/labels/help%20wanted).

## RFCs

Changes to file formats or to the architecture start as an RFC in [docs/rfcs/](docs/rfcs/README.md).
Copy [docs/rfcs/0000-template.md](docs/rfcs/0000-template.md). Format specs go in
[docs/formats/](docs/formats/README.md) before implementation.

## Licence

QuickBrick is licensed under MIT OR Apache-2.0. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or conditions.
