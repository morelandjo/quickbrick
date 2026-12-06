# Building from source

Install [rustup](https://rustup.rs/); the repo pins its toolchain in `rust-toolchain.toml`.

```sh
git clone https://github.com/morelandjo/quickbrick.git
cd quickbrick
cargo run -p quickbrick     # opens a placeholder window
cargo xtask ci              # fmt, clippy, tests, layer check
```

On Linux, install windowing and graphics headers first. Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libxkbcommon-dev libwayland-dev libx11-dev \
  libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev
```

Fedora and Arch lists are in
[CONTRIBUTING.md](https://github.com/morelandjo/quickbrick/blob/main/CONTRIBUTING.md#get-it-running-about-10-minutes).

To build this guide: `cargo install mdbook`, then `mdbook serve docs/book`.
