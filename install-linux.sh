#!/bin/sh
# Install the binary, icon and .desktop entry for the current user.
# Wayland (and some X11 taskbars) show the generic icon until the desktop
# entry and themed icon exist, so this is needed for the app icon to appear.
set -eu

cd "$(dirname "$0")"
BIN_SRC="${1:-target/release/vram-usage-visualizer}"
BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/256x256/apps"
APP_DIR="$HOME/.local/share/applications"

if [ ! -x "$BIN_SRC" ]; then
    echo "Binary not found: $BIN_SRC (run: cargo build --release)" >&2
    exit 1
fi

mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"
install -m 755 "$BIN_SRC" "$BIN_DIR/vram-usage-visualizer"
install -m 644 assets/app_preview.png "$ICON_DIR/vram-usage-visualizer.png"

# Use the absolute binary path so the entry works even if ~/.local/bin is not
# on PATH.
sed "s|^Exec=.*|Exec=$BIN_DIR/vram-usage-visualizer|" \
    assets/vram-usage-visualizer.desktop > "$APP_DIR/vram-usage-visualizer.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi
for kbuild in kbuildsycoca6 kbuildsycoca5; do
    if command -v "$kbuild" >/dev/null 2>&1; then
        "$kbuild" --noincremental >/dev/null 2>&1 || true
        break
    fi
done

echo "Installed $BIN_DIR/vram-usage-visualizer"
echo "Icon: $ICON_DIR/vram-usage-visualizer.png"
echo "Menu entry: $APP_DIR/vram-usage-visualizer.desktop"
