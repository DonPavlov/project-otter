#!/usr/bin/env bash
# Cross-compiles the Windows binary from Linux with the MinGW-w64 toolchain and
# puts it in dist/otter-windows-x86_64.exe (plus a .sha256 next to it).
#
# One-time setup:
#   Arch/CachyOS:   sudo pacman -S mingw-w64-gcc
#   Debian/Ubuntu:  sudo apt install gcc-mingw-w64-x86-64
#   Fedora:         sudo dnf install mingw64-gcc
#   then:           rustup target add x86_64-pc-windows-gnu
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-pc-windows-gnu
asset=otter-windows-x86_64.exe

if ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo "error: x86_64-w64-mingw32-gcc not found; install MinGW-w64 (see the top of $0)" >&2
    exit 1
fi
if ! rustup target list --installed | grep -qx "$target"; then
    echo "Adding Rust target $target"
    rustup target add "$target"
fi

cargo build --release --locked --target "$target"
mkdir -p dist
cp "target/$target/release/otter.exe" "dist/$asset"
(cd dist && sha256sum "$asset" > "$asset.sha256")
ls -lh "dist/$asset"
