#!/usr/bin/env sh
# Install or uninstall rusted for the current user. No sudo. Used by `make install` / `make uninstall`.
#
#   scripts/install.sh install     Linux: ~/.local/bin/rusted + app launcher entry + icon
#                                  macOS: ~/Applications/rusted.app + ~/.local/bin/rusted
#   scripts/install.sh uninstall   remove all of that (settings in ~/.config/rusted stay)
#
# PREFIX (default ~/.local) moves the bin folder. BIN picks the binary
# (default ./rusted from a release download, else target/release/rusted).
set -eu
cd "$(dirname "$0")/.."

action="${1:-install}"
prefix="${PREFIX:-$HOME/.local}"
bindir="$prefix/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
app="$HOME/Applications/rusted.app"

binary() {
    if [ -n "${BIN:-}" ]; then b="$BIN"
    elif [ -f ./rusted ] && [ -x ./rusted ]; then b=./rusted
    else b=target/release/rusted
    fi
    [ -x "$b" ] || { echo "no binary at $b. Run: make build" >&2; exit 1; }
    echo "$b"
}

path_hint() {
    case ":$PATH:" in *":$bindir:"*) ;; *) echo "note: add $bindir to your PATH to use the rusted command" ;; esac
}

version() {
    [ -n "${RUSTED_VERSION:-}" ] && { echo "$RUSTED_VERSION"; return; }
    sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1
}

# ---------------------------------------------------------------- Linux

linux_install() {
    bin="$(binary)"
    mkdir -p "$bindir" "$data/applications" "$data/icons/hicolor/scalable/apps" "$data/icons/hicolor/256x256/apps"
    rm -f "$bindir/rusted" # may be an old symlink into target/
    cp "$bin" "$bindir/rusted"
    chmod 755 "$bindir/rusted"
    cp assets/rusted.svg "$data/icons/hicolor/scalable/apps/rusted.svg"
    cp assets/rusted-256.png "$data/icons/hicolor/256x256/apps/rusted.png"
    sed "s|^Exec=rusted|Exec=$bindir/rusted|" assets/rusted.desktop > "$data/applications/rusted.desktop"
    refresh_linux
    echo "installed $bindir/rusted and the app launcher entry"
    path_hint
}

linux_uninstall() {
    rm -f "$bindir/rusted" "$data/applications/rusted.desktop" \
        "$data/icons/hicolor/scalable/apps/rusted.svg" "$data/icons/hicolor/256x256/apps/rusted.png"
    refresh_linux
    echo "uninstalled (settings in ~/.config/rusted kept)"
}

refresh_linux() {
    command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$data/icons/hicolor" 2>/dev/null || true
}

# ---------------------------------------------------------------- macOS

mac_install() {
    bin="$(binary)"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$bin" "$app/Contents/MacOS/rusted"

    # icon: every size macOS wants, from the 1024 px render
    tmp="$(mktemp -d)"
    set="$tmp/rusted.iconset"
    mkdir "$set"
    for s in 16 32 128 256 512; do
        sips -z "$s" "$s" assets/rusted-1024.png --out "$set/icon_${s}x${s}.png" >/dev/null
        d=$((s * 2))
        sips -z "$d" "$d" assets/rusted-1024.png --out "$set/icon_${s}x${s}@2x.png" >/dev/null
    done
    iconutil -c icns "$set" -o "$app/Contents/Resources/rusted.icns"
    rm -rf "$tmp"

    v="$(version)"
    cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>rusted</string>
    <key>CFBundleDisplayName</key><string>rusted</string>
    <key>CFBundleIdentifier</key><string>io.github.kiruva.rusted</string>
    <key>CFBundleExecutable</key><string>rusted</string>
    <key>CFBundleIconFile</key><string>rusted</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$v</string>
    <key>CFBundleVersion</key><string>$v</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

    # ad-hoc signature: free, no Apple account; Apple Silicon refuses unsigned or half-signed apps
    codesign --force --sign - "$app"

    mkdir -p "$bindir"
    ln -sf "$app/Contents/MacOS/rusted" "$bindir/rusted"
    echo "installed $app (Launchpad, Spotlight) and $bindir/rusted"
    path_hint
}

mac_uninstall() {
    rm -rf "$app"
    [ -L "$bindir/rusted" ] && rm -f "$bindir/rusted"
    echo "uninstalled (settings in ~/.config/rusted kept)"
}

# ----------------------------------------------------------------

case "$(uname -s)/$action" in
    Linux/install) linux_install ;;
    Linux/uninstall) linux_uninstall ;;
    Darwin/install) mac_install ;;
    Darwin/uninstall) mac_uninstall ;;
    */install | */uninstall) echo "unsupported system: $(uname -s)" >&2; exit 1 ;;
    *) echo "usage: $0 install|uninstall" >&2; exit 2 ;;
esac
