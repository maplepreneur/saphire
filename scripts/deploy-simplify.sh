#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
echo "==> Building"
cargo build --release
echo "==> User binary"
install -m 755 target/release/saphire "$HOME/.local/bin/saphire"
echo "==> Privileged binaries (sudo password)"
sudo mkdir -p /usr/local/lib/saphire
sudo install -m 755 resources/saphire-helper /usr/local/lib/saphire/saphire-helper
sudo install -m 755 target/release/saphire-capture /usr/local/lib/saphire/saphire-capture
sudo install -m 755 target/release/saphire-call-bridge /usr/local/lib/saphire/saphire-call-bridge
echo "==> Install/reconfigure (polkit). CLOSE OBS completely first (frees video11)."
pkexec /usr/local/lib/saphire/saphire-helper install
echo ""
v4l2-ctl --list-devices 2>/dev/null || true
echo ""
echo "Workflow:"
echo "  1. Saphire ON"
echo "  2. OBS → Video Capture Device → Saphire → Start Virtual Camera"
echo "  3. Meet / Proton / Signal / Firefox → pick **Saphire Call**"
echo "     (not OBS Virtual Camera — that YUYV path crashes Firefox)"
