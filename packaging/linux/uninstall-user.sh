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
# Same rule for XDG_CACHE_HOME.
case "${XDG_CACHE_HOME:-}" in
    /*) CACHE_DIR="$XDG_CACHE_HOME" ;;
    *) CACHE_DIR="$HOME/.cache" ;;
esac
APP_DIR="$DATA_DIR/applications"
ICON_PNG_DIR="$DATA_DIR/icons/hicolor/256x256/apps"
ICON_SVG_DIR="$DATA_DIR/icons/hicolor/scalable/apps"
MIME_DIR="$DATA_DIR/mime/packages"

rm -f \
    "$BIN_DIR/quickbrick" \
    "$BIN_DIR/quickbrick-cli" \
    "$APP_DIR/quickbrick.desktop" \
    "$ICON_PNG_DIR/quickbrick.png" \
    "$ICON_SVG_DIR/quickbrick.svg" \
    "$MIME_DIR/quickbrick.xml"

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

echo "Uninstalled QuickBrick from $BIN_DIR and $DATA_DIR"
