# AGENTS.md

QuickBrick is a pre-alpha, open-source (MIT OR Apache-2.0) LEGO-compatible brick designer in Rust:
wgpu rendering, LDraw parts, MCP for agents. Most things do not work yet. Do not claim otherwise in
docs or code comments, and mark unmeasured figures as unmeasured.

## Clean-room rule (read before anything else)

- **Never fetch, read, search or summarize decompiled or "restored" source of Stud.io or LEGO Digital Designer.**
- **Never paste proprietary or decompiled code into a prompt, a file or a PR.**
- Specify from public docs, UI observation and published format specs only. Policy: [CLEAN_ROOM.md](CLEAN_ROOM.md).
- Do not copy GPL code (for example LeoCAD).
- If unsure, stop and say so in the PR; a maintainer adds `clean-room-review`.

## Hard rules (what enforces each)

| Rule | Enforced by |
|---|---|
| Formatting | `cargo fmt --all --check` |
| No clippy warnings | `cargo clippy --workspace --all-targets -- -D warnings` |
| No `unsafe` | `unsafe_code = "forbid"` workspace lint |
| No `unwrap` / `expect` / `panic!` outside tests | clippy lints, denied by `-D warnings` |
| Layer rule (lower never depends on higher) | `cargo xtask layers` |
| No GPL dependencies | `cargo deny check` |
| Clean-room checkbox | `.github/pull_request_template.md` |

## Tests are scoped

Run only the tests that cover your change (`cargo test -p <crate> <filter>`). `cargo xtask ci`
runs once before a PR, not after every step.

## Do not

Do not commit or push unless asked. Do not edit `docs/research/*` except to fix links. Do not add
dependencies without checking the licence (`cargo deny`).

## Where things live

- [README.md](README.md), [ROADMAP.md](ROADMAP.md), [docs/roadmap-detail.md](docs/roadmap-detail.md)
- [CONTRIBUTING.md](CONTRIBUTING.md): setup, rules, labels
- [docs/architecture.md](docs/architecture.md): layers, crates, data flow
- [docs/research/README.md](docs/research/README.md): feature inventory, tech stack, prior art
- [docs/formats/README.md](docs/formats/README.md), [docs/rfcs/README.md](docs/rfcs/README.md)
- [docs/book/](docs/book/book.toml): mdBook guide
