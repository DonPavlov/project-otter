#!/usr/bin/env bash
# macOS: checks on a FAT disk image (mounted writable, as Finder mounts a pen) that Otter keeps
# the pen read-only while idle, writable only while writing, and clean afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."

vol=OTTERPEN
pen=/Volumes/$vol
work=$(mktemp -d)
trap 'hdiutil detach "$pen" -force >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

cargo build --locked -q
otter() { OTTER_HOME="$work/home" HTTPS_PROXY=http://127.0.0.1:9 target/debug/otter "$@"; }
state() { mount | grep " on $pen " || true; }
expect_ro() {
    if ! state | grep -q read-only; then
        echo "FAIL: $1: pen is writable"; state; exit 1
    fi
    echo "ok: $1"
}

hdiutil create -quiet -size 64m -fs MS-DOS -volname "$vol" -o "$work/pen.dmg"
hdiutil attach -quiet "$work/pen.dmg"
mkdir -p "$pen/configure" "$pen/book"
printf 'firmwareVersion=1\r\n' > "$pen/configure/settings.ini"
printf 'kii' > "$pen/book/09540_de.kii"
printf 'Name: Test\r\n' > "$pen/book/09540_de.txt"
state | grep -vq read-only || { echo "FAIL: image should start writable"; exit 1; }

otter list > "$work/list.txt"
grep -q "1 books" "$work/list.txt" || { echo "FAIL: pen not listed"; cat "$work/list.txt"; exit 1; }
expect_ro "a pen Finder mounted writable is switched to read-only"

otter remove 9540 --yes
test ! -e "$pen/book/09540_de.kii" || { echo "FAIL: book not removed"; exit 1; }
expect_ro "read-only again after writing"
