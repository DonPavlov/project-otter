#!/usr/bin/env bash
# Installs Otter for the current user on Linux (no root needed):
#   ~/.local/bin/otter                                     the binary
#   ~/.local/share/applications/otter.desktop              menu / taskbar entry
#   ~/.local/share/icons/hicolor/256x256/apps/otter.png
#
#   tools/install.sh               build from source, then install
#   tools/install.sh path/to/otter  install a prebuilt binary (e.g. a release download)
#   tools/install.sh --uninstall   remove all of the above
set -euo pipefail
cd "$(dirname "$0")/.."

bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
app_file="$data_dir/applications/otter.desktop"
icon="$data_dir/icons/hicolor/256x256/apps/otter.png"
# Older versions also installed a 128 px copy.
old_icon="$data_dir/icons/hicolor/128x128/apps/otter.png"

refresh() {
    update-desktop-database -q "$data_dir/applications" 2>/dev/null || true
    gtk-update-icon-cache -q -t "$data_dir/icons/hicolor" 2>/dev/null || true
    # KDE caches menu entries separately.
    for k in kbuildsycoca6 kbuildsycoca5; do
        command -v "$k" >/dev/null && { "$k" --noincremental >/dev/null 2>&1 || true; break; }
    done
}

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -f "$bin_dir/otter" "$app_file" "$icon" "$old_icon"
    refresh
    echo "Otter removed. Its settings and cache (~/.config/otter, ~/.cache/otter) were kept."
    exit 0
fi

if [[ -n "${1:-}" ]]; then
    src="$1"
else
    cargo build --release --locked
    src=target/release/otter
fi
[[ -x "$src" ]] || { echo "error: $src is not an executable" >&2; exit 1; }

install -Dm755 "$src" "$bin_dir/otter"
rm -f "$old_icon"
install -Dm644 assets/otter-icon-256.png "$icon"
mkdir -p "$(dirname "$app_file")"
cat > "$app_file" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Project Otter
Comment=Manager for SONiX-based reading pens
Exec="$bin_dir/otter"
Icon=otter
Terminal=false
Categories=Utility;
StartupWMClass=otter
DESKTOP
refresh

echo "Installed $("$bin_dir/otter" --version) to $bin_dir/otter"
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "note: $bin_dir is not on your PATH; add it to run 'otter' from a terminal" ;;
esac
echo "Start it from the app menu (Project Otter) or run: otter"
