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

case "${XDG_BIN_HOME:-}" in
    /*) BIN_DIR="$XDG_BIN_HOME" ;;
    *) BIN_DIR="$HOME/.local/bin" ;;
esac
# Per the XDG spec, ignore XDG_DATA_HOME unless it is an absolute path.
case "${XDG_DATA_HOME:-}" in
    /*) DATA_DIR="$XDG_DATA_HOME" ;;
    *) DATA_DIR="$HOME/.local/share" ;;
esac
# Same rule for XDG_CACHE_HOME.
case "${XDG_CACHE_HOME:-}" in
    /*) CACHE_DIR="$XDG_CACHE_HOME" ;;
    *) CACHE_DIR="$HOME/.cache" ;;
esac
APP_DIR="$DATA_DIR/applications"
ICON_PNG_DIR="$DATA_DIR/icons/hicolor/256x256/apps"
ICON_SVG_DIR="$DATA_DIR/icons/hicolor/scalable/apps"
MIME_DIR="$DATA_DIR/mime/packages"

install -Dm755 "$BIN_SRC/quickbrick" "$BIN_DIR/quickbrick"
install -Dm755 "$BIN_SRC/quickbrick-cli" "$BIN_DIR/quickbrick-cli"
if [[ -f "$ASSET_SRC/quickbrick.png" ]]; then
    install -Dm644 "$ASSET_SRC/quickbrick.png" "$ICON_PNG_DIR/quickbrick.png"
fi
install -Dm644 "$ASSET_SRC/quickbrick.svg" "$ICON_SVG_DIR/quickbrick.svg"
install -Dm644 "$ASSET_SRC/quickbrick.xml" "$MIME_DIR/quickbrick.xml"

mkdir -p "$APP_DIR"
# Point Exec directly at $BIN_DIR/quickbrick and Icon at the installed PNG so graphical
# launchers find both even if ~/.local/bin is not in PATH or hicolor/index.theme is absent.
# The path is quoted per the Desktop Entry spec (backslash and double quote escaped; the
# spec also requires doubling backslashes inside quoted strings, and escaping $ and `).
exec_path="$BIN_DIR/quickbrick"
exec_path="${exec_path//\\/\\\\}"
exec_path="${exec_path//\"/\\\"}"
exec_path="${exec_path//\$/\\\$}"
exec_path="${exec_path//\`/\\\`}"
while IFS= read -r line || [[ -n "$line" ]]; do
    if [[ "$line" == "Exec=quickbrick "* ]]; then
        printf 'Exec="%s" %s\n' "$exec_path" "${line#Exec=quickbrick }"
    elif [[ "$line" == "Icon=quickbrick" && -f "$ICON_PNG_DIR/quickbrick.png" ]]; then
        printf 'Icon=%s\n' "$ICON_PNG_DIR/quickbrick.png"
    else
        printf '%s\n' "$line"
    fi
done < "$ASSET_SRC/quickbrick.desktop" > "$APP_DIR/quickbrick.desktop"
chmod 644 "$APP_DIR/quickbrick.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$DATA_DIR/icons/hicolor" || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
    rm -f "$CACHE_DIR/icon-cache.kcache"
    kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
elif command -v kbuildsycoca5 >/dev/null 2>&1; then
    rm -f "$CACHE_DIR/icon-cache.kcache"
    kbuildsycoca5 --noincremental >/dev/null 2>&1 || true
fi
if command -v update-mime-database >/dev/null 2>&1; then
    update-mime-database "$DATA_DIR/mime" || true
fi

echo "Installed QuickBrick to $BIN_DIR/quickbrick and $APP_DIR/quickbrick.desktop"
case ":${PATH:-}:" in
    *":$BIN_DIR:"*) ;;
    *) echo "Note: add $BIN_DIR to your PATH to run 'quickbrick' and 'quickbrick-cli' from a terminal." ;;
esac
