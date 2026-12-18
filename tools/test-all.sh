#!/usr/bin/env bash
# Every check, in the order CI runs them: lints, unit + GUI + CLI tests, the headless build,
# the Windows build under Wine, and the real app clicked through on Linux and under Wine.
#
#   tools/test-all.sh              everything
#   tools/test-all.sh --no-wine    skip the Windows build
#   tools/test-all.sh --record     also film the GUI runs (target/gui-smoke/*.mp4)
#
# One-time setup (Arch/CachyOS):
#   sudo pacman -S xorg-server-xvfb xdotool imagemagick tesseract tesseract-data-deu \
#                  at-spi2-core python-gobject ffmpeg wine mingw-w64-gcc
#   rustup target add x86_64-pc-windows-gnu
set -uo pipefail
cd "$(dirname "$0")/.."

wine=1 record=()
for a in "$@"; do
    case $a in
        --no-wine) wine=0 ;;
        --record) record=(--record) ;;
        *) echo "unknown option $a" >&2; exit 2 ;;
    esac
done

# AppImageLauncher would move a test AppImage to ~/Applications and add it to the menu.
export APPIMAGELAUNCHER_DISABLE=1
# Wine gets its own prefix, never the user's ~/.wine.
export WINEPREFIX="$HOME/.cache/otter-gui-mcp/wine" WINEDEBUG=-all WINEDLLOVERRIDES=winemenubuilder.exe=d
mkdir -p "$WINEPREFIX"
win=x86_64-pc-windows-gnu
out=target/gui-smoke
results=()
failed=0

step() {
    local name=$1; shift
    printf '\n\033[1m== %s\033[0m\n' "$name"
    local t0=$SECONDS
    if "$@"; then
        results+=("ok    $name ($((SECONDS - t0))s)")
    else
        results+=("FAIL  $name ($((SECONDS - t0))s)")
        failed=1
    fi
}

need() {
    local miss=()
    for c in "$@"; do command -v "$c" >/dev/null || miss+=("$c"); done
    if ((${#miss[@]})); then
        echo "missing: ${miss[*]} (see the top of $0)" >&2
        return 1
    fi
}

step "clippy" cargo clippy --all-targets --locked -- -D warnings
step "tests (unit, GUI, CLI)" cargo test --locked
step "headless CLI build" cargo check --locked --no-default-features --features ble
step "GUI tools present" need Xvfb xdotool import tesseract dbus-launch
step "build Linux app" cargo build --locked
rm -rf "$out"
step "GUI smoke: Linux app" python3 tools/gui-mcp/otter_gui_mcp.py smoke linux --out "$out" "${record[@]}"
step "MCP server check" python3 tools/gui-mcp/mcp_check.py linux
step "build AppImage" tools/build-appimage.sh --bin target/debug/otter --out target/otter-linux-x86_64.AppImage
step "GUI smoke: AppImage" python3 tools/gui-mcp/otter_gui_mcp.py smoke linux --bin target/otter-linux-x86_64.AppImage --out "$out/appimage"
if ((wine)); then
    step "Wine tools present" need wine x86_64-w64-mingw32-gcc
    step "tests under Wine" env CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine cargo test --locked --target $win
    step "build Windows app" cargo build --locked --target $win
    step "GUI smoke: Windows app under Wine" python3 tools/gui-mcp/otter_gui_mcp.py smoke windows --out "$out" "${record[@]}"
fi

printf '\n\033[1m== summary\033[0m\n'
printf '%s\n' "${results[@]}"
echo "screenshots: $out"
exit $failed
