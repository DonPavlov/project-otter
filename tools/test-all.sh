#!/usr/bin/env bash
# Every check, in the order CI runs them: lints, unit + GUI + CLI tests, the headless build,
# the Windows build under Wine, and the real app clicked through on Linux and under Wine.
#
#   tools/test-all.sh              everything (parallel across cores)
#   tools/test-all.sh --serial     run steps one by one
#   tools/test-all.sh --no-wine    skip the Windows build
#   tools/test-all.sh --record     also film the GUI runs (target/gui-smoke/*.mp4)
#
# One-time setup (Arch/CachyOS):
#   sudo pacman -S xorg-server-xvfb xdotool imagemagick tesseract tesseract-data-deu \
#                  at-spi2-core python-gobject ffmpeg wine mingw-w64-gcc
#   rustup target add x86_64-pc-windows-gnu
set -uo pipefail
cd "$(dirname "$0")/.."

wine=1 parallel=1 record=()
for a in "$@"; do
    case $a in
        --no-wine) wine=0 ;;
        --serial) parallel=0 ;;
        --record) record=(--record) ;;
        *) echo "unknown option $a" >&2; exit 2 ;;
    esac
done

# AppImageLauncher would move a test AppImage to ~/Applications and add it to the menu.
export APPIMAGELAUNCHER_DISABLE=1
# Wine gets separate prefixes for GUI smoke and headless tests so they can run side by side.
export OTTER_GUI_WINEPREFIX="$HOME/.cache/otter-gui-mcp/wine"
export WINEPREFIX="$OTTER_GUI_WINEPREFIX" WINEDEBUG=-all WINEDLLOVERRIDES=winemenubuilder.exe=d
WINE_TEST_PREFIX="$HOME/.cache/otter-gui-mcp/wine-tests"
mkdir -p "$OTTER_GUI_WINEPREFIX" "$WINE_TEST_PREFIX"
win=x86_64-pc-windows-gnu
out=target/gui-smoke
results=()
failed=0
suite_t0=$SECONDS
logdir=$(mktemp -d "${TMPDIR:-/tmp}/otter-test-all.XXXXXX")
bg_pids=()
trap 'kill ${bg_pids[@]+"${bg_pids[@]}"} 2>/dev/null || true; rm -rf "$logdir"' EXIT INT TERM

step() {
    local name=$1; shift
    printf '\n\033[1m== %s\033[0m\n' "$name"
    local t0=$SECONDS
    if "$@"; then
        results+=("ok    $name ($((SECONDS - t0))s)")
        return 0
    else
        results+=("FAIL  $name ($((SECONDS - t0))s)")
        failed=1
        return 1
    fi
}

run_logged() {
    local id=$1 name=$2; shift 2
    local t0=$SECONDS
    printf '\n\033[1m== %s\033[0m\n' "$name" >"$logdir/$id.log"
    if "$@" >>"$logdir/$id.log" 2>&1; then
        echo "ok    $name ($((SECONDS - t0))s)" >"$logdir/$id.res"
        return 0
    else
        echo "FAIL  $name ($((SECONDS - t0))s)" >"$logdir/$id.res"
        return 1
    fi
}

collect_bg() {
    local pid=$1; shift
    local rc=0
    wait "$pid" || rc=$?
    local id res
    for id in "$@"; do
        [[ -f "$logdir/$id.log" ]] && cat "$logdir/$id.log"
        if [[ -f "$logdir/$id.res" ]]; then
            res=$(cat "$logdir/$id.res")
            results+=("$res")
            [[ $res == FAIL* ]] && failed=1
        fi
    done
    ((rc != 0)) && failed=1
}

need() {
    local miss=()
    for c in "$@"; do command -v "$c" >/dev/null || miss+=("$c"); done
    if ((${#miss[@]})); then
        echo "missing: ${miss[*]} (see the top of $0)" >&2
        return 1
    fi
}

if ((parallel)); then
    step "GUI tools present" need Xvfb xdotool import tesseract dbus-launch
    if ((wine)); then
        step "Wine tools present" need wine x86_64-w64-mingw32-gcc
    fi
    rm -rf "$out" && mkdir -p "$out"

    pid_linux= pid_mcp= pid_appimage= pid_wine=
    if step "build Linux app" cargo build --locked; then
        run_logged linux_smoke "GUI smoke: Linux app" \
            python3 tools/gui-mcp/otter_gui_mcp.py smoke linux --out "$out" "${record[@]}" &
        pid_linux=$!
        bg_pids+=("$pid_linux")

        run_logged mcp_check "MCP server check" \
            python3 tools/gui-mcp/mcp_check.py linux &
        pid_mcp=$!
        bg_pids+=("$pid_mcp")

        (
            if run_logged appimage_build "build AppImage" \
                tools/build-appimage.sh --bin target/debug/otter --out target/otter-linux-x86_64.AppImage; then
                run_logged appimage_smoke "GUI smoke: AppImage" \
                    python3 tools/gui-mcp/otter_gui_mcp.py smoke linux \
                    --bin target/otter-linux-x86_64.AppImage --out "$out/appimage"
            fi
        ) &
        pid_appimage=$!
        bg_pids+=("$pid_appimage")
    fi

    if ((wine)) && step "build Windows app" cargo build --locked --target $win; then
        run_logged wine_smoke "GUI smoke: Windows app under Wine" \
            python3 tools/gui-mcp/otter_gui_mcp.py smoke windows --out "$out" "${record[@]}" &
        pid_wine=$!
        bg_pids+=("$pid_wine")
    fi

    step "clippy" cargo clippy --all-targets --locked -- -D warnings
    step "headless CLI build" cargo check --locked --no-default-features --features ble
    step "tests (unit, GUI, CLI)" cargo test --locked
    if ((wine)); then
        step "tests under Wine" env WINEPREFIX="$WINE_TEST_PREFIX" \
            WINEDLLOVERRIDES="winemenubuilder.exe=d;mscoree=d;mshtml=d" \
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
            cargo test --locked --target $win
    fi

    [[ -n $pid_linux ]] && collect_bg "$pid_linux" linux_smoke
    [[ -n $pid_mcp ]] && collect_bg "$pid_mcp" mcp_check
    [[ -n $pid_appimage ]] && collect_bg "$pid_appimage" appimage_build appimage_smoke
    [[ -n $pid_wine ]] && collect_bg "$pid_wine" wine_smoke
else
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
        step "tests under Wine" env WINEPREFIX="$WINE_TEST_PREFIX" \
            WINEDLLOVERRIDES="winemenubuilder.exe=d;mscoree=d;mshtml=d" \
            CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
            cargo test --locked --target $win
        step "build Windows app" cargo build --locked --target $win
        step "GUI smoke: Windows app under Wine" python3 tools/gui-mcp/otter_gui_mcp.py smoke windows --out "$out" "${record[@]}"
    fi
fi

printf '\n\033[1m== summary\033[0m\n'
printf '%s\n' "${results[@]}"
echo "total: $((SECONDS - suite_t0))s"
echo "screenshots: $out"
exit $failed
