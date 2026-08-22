#!/usr/bin/env bash
# Install Saphire for the current user on GNOME / Zorin.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
APP_DIR="$PREFIX/share/applications"
ICON_DIR="$PREFIX/share/icons/hicolor"
AUTOSTART_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
HELPER_DEST="/usr/local/lib/saphire/saphire-helper"
CAPTURE_DEST="/usr/local/lib/saphire/saphire-capture"
BRIDGE_DEST="/usr/local/lib/saphire/saphire-call-bridge"
POLICY_DEST="/usr/share/polkit-1/actions/org.voxelnorth.saphire.policy"

echo "==> Stopping any old instances"
"$BIN_DIR/saphire" quit 2>/dev/null || true
# New daemon bus name
busctl --user call org.voxelnorth.Saphire.Daemon /org/voxelnorth/Saphire org.voxelnorth.Saphire1 Quit 2>/dev/null || true
# Legacy bus name (pre-fix: conflicted with GtkApplication id)
busctl --user call org.voxelnorth.Saphire /org/voxelnorth/Saphire org.voxelnorth.Saphire1 Quit 2>/dev/null || true
pkill -x saphire 2>/dev/null || true
sleep 0.3

echo "==> Building release binary"
cargo build --release --manifest-path "$ROOT/Cargo.toml"

echo "==> Installing binary to $BIN_DIR"
mkdir -p "$BIN_DIR"
install -m 755 "$ROOT/target/release/saphire" "$BIN_DIR/saphire"

echo "==> Installing privileged helper + polkit policy (sudo)"
sudo mkdir -p /usr/local/lib/saphire
sudo install -m 755 "$ROOT/resources/saphire-helper" "$HELPER_DEST"
sudo install -m 755 "$ROOT/target/release/saphire-capture" "$CAPTURE_DEST"
sudo install -m 755 "$ROOT/target/release/saphire-call-bridge" "$BRIDGE_DEST"
sudo install -m 644 "$ROOT/resources/org.voxelnorth.saphire.policy" "$POLICY_DEST"

echo "==> Installing icons (sapphire gem)"
for size in 16 22 32 64 128; do
  dir="$ICON_DIR/${size}x${size}/apps"
  mkdir -p "$dir"
  if [ -f "$ROOT/assets/gem-on-${size}.png" ]; then
    install -m 644 "$ROOT/assets/gem-on-${size}.png" "$dir/saphire.png"
  fi
  if [ -f "$ROOT/assets/gem-off-${size}.png" ]; then
    install -m 644 "$ROOT/assets/gem-off-${size}.png" "$dir/saphire-off.png"
  fi
done
mkdir -p "$ICON_DIR/scalable/apps"
install -m 644 "$ROOT/assets/saphire.svg" "$ICON_DIR/scalable/apps/saphire.svg"
install -m 644 "$ROOT/assets/gem-off.svg" "$ICON_DIR/scalable/apps/saphire-off.svg" 2>/dev/null || true

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$ICON_DIR" 2>/dev/null || true
fi

echo "==> Installing desktop entry"
mkdir -p "$APP_DIR"
sed "s|^Exec=saphire|Exec=$BIN_DIR/saphire|" \
  "$ROOT/resources/saphire.desktop" > "$APP_DIR/saphire.desktop"
chmod 644 "$APP_DIR/saphire.desktop"

echo "==> Installing autostart entry"
mkdir -p "$AUTOSTART_DIR"
sed "s|^Exec=saphire|Exec=$BIN_DIR/saphire|" \
  "$ROOT/resources/saphire-autostart.desktop" > "$AUTOSTART_DIR/saphire.desktop"
chmod 644 "$AUTOSTART_DIR/saphire.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$APP_DIR" 2>/dev/null || true
fi

echo "==> Applying desktop hotkeys + dash settings"
"$BIN_DIR/saphire" apply-session 2>/dev/null || true

echo "==> Starting tray daemon"
"$BIN_DIR/saphire" daemon &
sleep 0.5

echo ""
echo "Saphire installed."
echo "  Binary:    $BIN_DIR/saphire"
echo "  Helper:    $HELPER_DEST"
echo "  Capture:   $CAPTURE_DEST"
echo "  App menu:  Saphire (pin to dash if you like)"
echo "  Autostart: $AUTOSTART_DIR/saphire.desktop"
echo "  Icon:      Sapphire gem (bright when relay on)"
echo ""
echo "Hotkeys (GNOME, customizable in Settings):"
echo "  Super+Shift+S       toggle camera (with notification)"
echo "  Super+Shift+Ctrl+S  open Saphire settings"
echo ""
echo "Open UI:        saphire"
echo "Tray only:      saphire daemon"
echo "Status:         saphire status"
echo "Set 1080p/30:   saphire set --res 1080p --fps 30"
echo "  (ensure $BIN_DIR is on your PATH)"
