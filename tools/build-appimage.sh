#!/usr/bin/env bash
# Packs the Linux binary into an AppImage: target/otter-linux-x86_64.AppImage
#
#   tools/build-appimage.sh                     release build, then pack
#   tools/build-appimage.sh --bin PATH          pack an existing binary
#   tools/build-appimage.sh --out FILE          where to write the AppImage
#
# appimagetool and the AppImage runtime are fetched once into target/appimage-tools, pinned by
# SHA-256 (official AppImage releases). No FUSE needed to build.
set -euo pipefail
cd "$(dirname "$0")/.."

TOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
TOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

bin= out=target/otter-linux-x86_64.AppImage
while (($#)); do
    case $1 in
        --bin) bin=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        *) echo "unknown option $1" >&2; exit 2 ;;
    esac
done
if [[ -z $bin ]]; then
    cargo build --release --locked
    bin=target/release/otter
fi

tools=target/appimage-tools
mkdir -p "$tools"
fetch() {
    local url=$1 sha=$2 file=$tools/$(basename "$1")
    # stdout is the path the caller runs: nothing else may print there.
    if ! echo "$sha  $file" | sha256sum -c --status >/dev/null 2>&1; then
        curl -sSfL -o "$file.tmp" "$url" || { echo "download failed: $url" >&2; exit 1; }
        if ! echo "$sha  $file.tmp" | sha256sum -c --status >/dev/null 2>&1; then
            echo "checksum mismatch for $url" >&2
            rm -f "$file.tmp"
            exit 1
        fi
        mv "$file.tmp" "$file"
    fi
    chmod +x "$file"
    echo "$file"
}
tool=$(fetch "$TOOL_URL" "$TOOL_SHA") || exit 1
runtime=$(fetch "$RUNTIME_URL" "$RUNTIME_SHA") || exit 1

app=target/appimage/Otter.AppDir
rm -rf "$app"
install -Dm755 "$bin" "$app/usr/bin/otter"
install -Dm644 packaging/otter.desktop "$app/usr/share/applications/otter.desktop"
install -Dm644 packaging/io.github.donpavlov.otter.metainfo.xml "$app/usr/share/metainfo/io.github.donpavlov.otter.metainfo.xml"
install -Dm644 assets/otter-icon-256.png "$app/usr/share/icons/hicolor/256x256/apps/otter.png"
cp packaging/otter.desktop "$app/otter.desktop"
cp assets/otter-icon-256.png "$app/otter.png"
cat > "$app/AppRun" <<'RUN'
#!/bin/sh
exec "$(dirname "$(readlink -f "$0")")/usr/bin/otter" "$@"
RUN
chmod 755 "$app/AppRun"

mkdir -p "$(dirname "$out")"
# The tool is an AppImage itself: run it without FUSE.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tool" --no-appstream --runtime-file "$runtime" "$app" "$out" >/dev/null
chmod 755 "$out"
ls -lh "$out"
