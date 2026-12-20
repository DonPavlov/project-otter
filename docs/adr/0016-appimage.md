# ADR 0016: AppImage for Linux

Status: accepted

## Context
The Linux release was a bare binary plus `tools/install.sh`. Many users expect one file they can
download and start. The binary links only glibc, libdbus and libsystemd; graphics libraries are
loaded at run time from the system.

Observations:
- appimagetool and the static type2 runtime need no FUSE to build, and an AppImage runs without
  FUSE with `APPIMAGE_EXTRACT_AND_RUN=1` (CI runners have none).
- AppImageLauncher, where installed, moves an AppImage that is started to `~/Applications` and adds
  it to the menu, so test runs must set `APPIMAGELAUNCHER_DISABLE=1`.
- Inside an AppImage `current_exe` is on a read-only mount; `$APPIMAGE` names the real file.

## Decision
- `tools/build-appimage.sh` wraps the release binary with a desktop entry, icon and AppStream
  metadata. appimagetool 1.9.1 and runtime 20251108 are downloaded once and pinned by SHA-256
  (matching the digests GitHub publishes).
- Releases ship `otter-linux-x86_64.AppImage` next to the bare binary; the updater checks it against the SHA-256 digest GitHub lists for each asset.
- Running as an AppImage, the self-updater downloads the AppImage asset and replaces `$APPIMAGE`;
  the menu entry Otter writes points at `$APPIMAGE`.
- CI and `tools/test-all.sh` build the AppImage and run the GUI smoke test against it. The harness
  keeps the app's menu entries in its temp folder (`XDG_DATA_HOME`).

## Consequences
- No libraries are bundled: the AppImage needs the same glibc as the bare binary (built on
  ubuntu-latest).
- appimagetool is not pinned to a commit of its source, only to a checked binary; a new version
  is a deliberate change of the two hashes.
