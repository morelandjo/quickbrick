# Installing

Release packages are built by the release workflow (`.github/workflows/release.yml`) when a
version tag (`v*`) is pushed. **No release has been published yet**, so for now build from
source: see [Building from source](building-from-source.md). The packaged builds have not been
tried on real machines yet.

Each release is planned to contain:

| Platform | Files |
|---|---|
| Linux x86_64 | `.deb` package, and `quickbrick-linux-x86_64.tar.gz` |
| macOS arm64 and x86_64 | `quickbrick-macos-<arch>.dmg` with `QuickBrick.app`, plus a CLI tarball |
| Windows x86_64 | `quickbrick-windows-x86_64.zip` |

A `SHA256SUMS.txt` file lists checksums for all of them.

## Linux

Install the `.deb` with your package manager, or extract the tarball and run the per-user
installer, which needs no root:

```sh
tar -xzf quickbrick-linux-x86_64.tar.gz
cd quickbrick-linux-x86_64
./install-user.sh
```

It copies `quickbrick` and `quickbrick-cli` to `~/.local/bin` and adds a desktop entry, icon and
file-type association under `~/.local/share`. `uninstall-user.sh` removes them. The same script
works from a source checkout after `cargo build --release --bin quickbrick --bin quickbrick-cli`.

## macOS

Open the `.dmg` and drag `QuickBrick.app` to Applications.

The app is not signed or notarized, so Gatekeeper refuses to open it on a double-click. To open
it the first time, right-click (or Control-click) `QuickBrick.app` in Finder, choose **Open**,
and confirm. Later launches work normally.

Double-clicking a `.ldr` file in Finder does not open it in QuickBrick yet.

## Windows

Extract the `.zip` and run `quickbrick.exe`.

## System requirements

A GPU with a Vulkan, Metal, Direct3D 12 or OpenGL driver. On first run QuickBrick offers to
download the LDraw parts library: see [Setting up the parts library](parts-library.md).
