#!/usr/bin/env sh
# Put rusted in your app launcher with its icon (Linux, per user, no sudo).
# Usage: scripts/install-desktop.sh [path/to/rusted]
# Default binary: ./rusted (release download) or target/release/rusted (built from source).
set -eu
cd "$(dirname "$0")/.."
default=target/release/rusted
[ -x ./rusted ] && default=./rusted
bin="${1:-$default}"
[ -x "$bin" ] || { echo "no binary at $bin. Run: cargo build --release" >&2; exit 1; }
bin="$(realpath "$bin")"
data="${XDG_DATA_HOME:-$HOME/.local/share}"

install -Dm644 assets/rusted.svg "$data/icons/hicolor/scalable/apps/rusted.svg"
install -Dm644 assets/rusted-256.png "$data/icons/hicolor/256x256/apps/rusted.png"
mkdir -p "$data/applications"
sed "s|^Exec=rusted|Exec=$bin|" assets/rusted.desktop > "$data/applications/rusted.desktop"

command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$data/icons/hicolor" 2>/dev/null || true
echo "installed: $data/applications/rusted.desktop -> $bin"
