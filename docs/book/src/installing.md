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

A `SHA256SUMS.txt` file lists checksums for all of them, and `SHA256SUMS.txt.minisig` is its
[minisign](https://jedisct1.github.io/minisign/) signature by the project's update signing key.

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

## Maintainers: the update signing key

The in-app updater installs a release only when `SHA256SUMS.txt.minisig` verifies against the
public key built into the app from `packaging/minisign.pub`. Until that file holds a real key it
is a placeholder, builds cannot self-update, and the release workflow refuses to publish.

To set the key up once:

1. Install minisign (`sudo apt install minisign`, `brew install minisign`, or a release from
   <https://github.com/jedisct1/minisign/releases>).
2. Generate an unencrypted key pair (CI cannot type a password):

   ```sh
   minisign -G -W -p minisign.pub -s minisign.key
   ```

3. Replace the contents of `packaging/minisign.pub` with the contents of `minisign.pub` (both
   lines) and commit it.
4. Add the full contents of `minisign.key` as the repository secret `MINISIGN_SECRET_KEY`:

   ```sh
   gh secret set MINISIGN_SECRET_KEY < minisign.key
   ```

5. Store `minisign.key` offline (for example on an encrypted USB drive or in a password manager)
   and delete the local copy.

The `publish` job in `.github/workflows/release.yml` signs `SHA256SUMS.txt` on every `v*` tag,
checks the signature against `packaging/minisign.pub`, and fails if the secret is empty.

Rotating the key means changing `packaging/minisign.pub` and the secret together. Binaries built
with the old key cannot verify releases signed with the new one, so their users must download
the next release from the release page by hand.
