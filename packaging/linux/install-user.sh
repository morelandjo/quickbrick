#!/usr/bin/env bash
# Install QuickBrick and quickbrick-cli for the current user (no root required).
# Works both from an extracted Linux release tarball and from a source checkout
# after `cargo build --release --bin quickbrick --bin quickbrick-cli`.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ -x "$SCRIPT_DIR/quickbrick" && -x "$SCRIPT_DIR/quickbrick-cli" ]]; then
    BIN_SRC="$SCRIPT_DIR"
    ASSET_SRC="$SCRIPT_DIR"
elif [[ -x "$SCRIPT_DIR/../../target/release/quickbrick" && -x "$SCRIPT_DIR/../../target/release/quickbrick-cli" ]]; then
    BIN_SRC="$SCRIPT_DIR/../../target/release"
    ASSET_SRC="$SCRIPT_DIR"
else
    echo "error: could not find release binaries 'quickbrick' and 'quickbrick-cli'." >&2
    echo "Run 'cargo build --release --bin quickbrick --bin quickbrick-cli' first, or run from an extracted release tarball." >&2
    exit 1
fi

BIN_DIR="${XDG_BIN_HOME:-$HOME/.local/bin}"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
APP_DIR="$DATA_DIR/applications"
ICON_DIR="$DATA_DIR/icons/hicolor/scalable/apps"
MIME_DIR="$DATA_DIR/mime/packages"

install -Dm755 "$BIN_SRC/quickbrick" "$BIN_DIR/quickbrick"
install -Dm755 "$BIN_SRC/quickbrick-cli" "$BIN_DIR/quickbrick-cli"
install -Dm644 "$ASSET_SRC/quickbrick.svg" "$ICON_DIR/quickbrick.svg"
install -Dm644 "$ASSET_SRC/quickbrick.xml" "$MIME_DIR/quickbrick.xml"

mkdir -p "$APP_DIR"
# Point Exec directly at $BIN_DIR/quickbrick so graphical launchers find it even if
# ~/.local/bin is not in the desktop session's PATH.
sed "s|^Exec=quickbrick |Exec=$BIN_DIR/quickbrick |" "$ASSET_SRC/quickbrick.desktop" > "$APP_DIR/quickbrick.desktop"
chmod 644 "$APP_DIR/quickbrick.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" || true
fi
if command -v update-mime-database >/dev/null 2>&1; then
    update-mime-database "$DATA_DIR/mime" || true
fi

echo "Installed QuickBrick to $BIN_DIR/quickbrick and $APP_DIR/quickbrick.desktop"
case ":${PATH:-}:" in
    *":$BIN_DIR:"*) ;;
    *) echo "Note: add $BIN_DIR to your PATH to run 'quickbrick' and 'quickbrick-cli' from a terminal." ;;
esac
