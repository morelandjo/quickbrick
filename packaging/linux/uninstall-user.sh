#!/usr/bin/env bash
# Uninstall the per-user QuickBrick binaries, desktop entry, icon, and MIME registration.
# Does not remove your downloaded LDraw library under ~/.local/share/quickbrick/ldraw/.
set -euo pipefail

case "${XDG_BIN_HOME:-}" in
    /*) BIN_DIR="$XDG_BIN_HOME" ;;
    *) BIN_DIR="$HOME/.local/bin" ;;
esac
# Per the XDG spec, ignore XDG_DATA_HOME unless it is an absolute path.
case "${XDG_DATA_HOME:-}" in
    /*) DATA_DIR="$XDG_DATA_HOME" ;;
    *) DATA_DIR="$HOME/.local/share" ;;
esac
APP_DIR="$DATA_DIR/applications"
ICON_DIR="$DATA_DIR/icons/hicolor/scalable/apps"
MIME_DIR="$DATA_DIR/mime/packages"

rm -f \
    "$BIN_DIR/quickbrick" \
    "$BIN_DIR/quickbrick-cli" \
    "$APP_DIR/quickbrick.desktop" \
    "$ICON_DIR/quickbrick.svg" \
    "$MIME_DIR/quickbrick.xml"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" || true
fi
if command -v update-mime-database >/dev/null 2>&1; then
    update-mime-database "$DATA_DIR/mime" || true
fi

echo "Uninstalled QuickBrick from $BIN_DIR and $DATA_DIR"
