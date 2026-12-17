#!/bin/sh
# Build and install limine-config.
#   ./install.sh              install to /usr/local (asks for sudo)
#   ./install.sh --uninstall  remove it again
# PREFIX=~/.local ./install.sh installs for the current user only.
set -eu
cd "$(dirname "$0")"

PREFIX="${PREFIX:-/usr/local}"
APP_ID=io.github.limine_config.LimineConfig
BIN="$PREFIX/bin/limine-config"
DESKTOP="$PREFIX/share/applications/$APP_ID.desktop"

SUDO=""
if [ "$(id -u)" -ne 0 ] && ! [ -w "$PREFIX" ]; then
    SUDO=sudo
fi

if [ "${1:-}" = "--uninstall" ]; then
    $SUDO rm -f "$BIN" "$DESKTOP"
    $SUDO update-desktop-database -q "$PREFIX/share/applications" 2>/dev/null || true
    echo "Removed $BIN and $DESKTOP"
    exit 0
fi

cargo build --release
$SUDO install -Dm755 target/release/limine-config "$BIN"
$SUDO install -Dm644 "data/$APP_ID.desktop" "$DESKTOP"
$SUDO update-desktop-database -q "$PREFIX/share/applications" 2>/dev/null || true
echo "Installed $BIN and $DESKTOP"
