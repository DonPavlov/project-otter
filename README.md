<p align="center">
  <img src="assets/otter-logo.png" alt="Project Otter Logo" width="160" />
</p>

# Project Otter (`otter`)

Fast, single-binary Rust desktop GUI and CLI manager for optical reading pens. Works with BOOKii® and tiptoi® pens. BOOKii is a trademark of Tessloff Verlag, tiptoi of Ravensburger; this project is not affiliated with either.

## Features
- **One binary, GUI + CLI**: run `otter` (or `otter gui`) for the cross-platform desktop app (Linux, Windows, macOS), or use any CLI subcommand.
- **Unified catalog**: browse, search, filter, install, and update books from both Tessloff's media server and Kondoo Verlag in one interface, plus drag-and-drop import for local `.kii` / `.zip` books and `.mp3` / `.wav` audio.
- **Fast verified transfers**: 4 parallel resumable HTTP Range connections written directly at offset with SHA-256 / MD5 / CRC32 verification, local caching (`~/.cache/otter`), SSD-first ZIP extraction, paced USB flash flushing, and end-to-end pen SHA-256 verification before atomic rename.
- **Updates & self-update**: manages book updates, requested titles (`TBD.TXT`), firmware/image updates, and verified HTTPS + SHA-256 self-updates (`otter self-update`).
- **tiptoi pens**: a separate store for tiptoi pens (switch at the top of the sidebar): titles on the pen with update status, the public title catalog, install/update/remove, import of local `.gme` files, a check that finds damaged titles (download again or delete), junk cleanup, whole-pen backups and restore, and firmware staging only for the pen's own hardware revision. Several connected pens of both kinds show up in one list. See [ADR 0014](docs/adr/0014-tiptoi-pen-support.md).
- **Privacy & safety**: no telemetry (error reports only with consent, see below), `settings.ini` is never modified, Bluetooth links strictly allow `http(s)://`, and `otter clean` removes macOS/Windows filesystem junk.

## Build
```bash
cargo build --release
# binary: target/release/otter (tools/install.sh installs it, see below)
```

Headless CLI build without GUI:
```bash
cargo build --release --no-default-features --features ble
```

### Windows binary (cross-compiled from Linux)
One-time setup: install MinGW-w64 (`sudo pacman -S mingw-w64-gcc` on Arch/CachyOS, `sudo apt install gcc-mingw-w64-x86-64` on Debian/Ubuntu). The script adds the Rust target itself.
```bash
./tools/build-windows.sh
# writes target/x86_64-pc-windows-gnu/release/otter.exe (with the otter icon embedded)
```
The release workflow builds native Windows, macOS and Linux binaries on CI.

### Tests
```bash
tools/test-all.sh            # everything below, as CI runs it (--no-wine, --record)
cargo test                   # unit tests, GUI tests (headless) and CLI tests against fake pens
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
  cargo test --target x86_64-pc-windows-gnu  # the Windows build, under Wine
python3 tools/gui-mcp/otter_gui_mcp.py smoke all --record   # the real app, clicked through
```
The tests run offline and never touch your own pens, settings, cache or logs: they point
`OTTER_HOME` (Otter's config and cache folders) at a temporary folder, `OTTER_MOUNTS` makes Otter
see only fake pens, and every address but a local test server goes to a dead proxy.

- **GUI tests** (`src/gui/tests.rs`) run the real window code without a screen and click it by
  label: tiptoi update, covers, umlaut search, pen switching, language.
- **Smoke test** starts the real binary on a virtual screen (Xvfb), clicks through it via its
  accessibility tree, and checks what it writes to the fake pen. The Windows build runs the same
  way under Wine, read by OCR; a magenta test cover checks that covers are drawn. `--record`
  films it.
- **MCP server** `otter-gui` (`.mcp.json`): the same harness as tools for an AI agent, to open
  the app, click, type, read the screen and check the pen.

CI runs the tests, the GUI smoke test and the Windows build under Wine for every push and keeps
screenshots and videos as artifacts; **Run workflow** on the CI action adds macOS (Intel). See
[ADR 0015](docs/adr/0015-automated-gui-tests.md).

## Install

### Linux
Installs for the current user, no root needed: the binary goes to `~/.local/bin/otter`, plus an app-menu entry and icon (so the icon also shows on Wayland).
```bash
./tools/install.sh                         # build from source and install
./tools/install.sh ~/Downloads/otter-linux-x86_64   # or install a downloaded release
./tools/install.sh --uninstall             # remove it again (settings and cache are kept)
```
Or take the AppImage from the releases page: one file, nothing to install, updates itself.
```bash
chmod +x otter-linux-x86_64.AppImage && ./otter-linux-x86_64.AppImage
```
Build it yourself with `tools/build-appimage.sh` (writes `target/otter-linux-x86_64.AppImage`).

If the pen is plugged in but not mounted (KDE, for example, does not automount by default), Otter mounts it through udisks itself.

### Windows / macOS
Download the binary from the releases page and run it. Windows and macOS mount the pen on their own.

## Usage
```bash
# Desktop GUI
otter

# CLI
otter info
otter list --music
otter check
otter sync
otter catalog "Weltatlas"
otter catalog --kondoo
otter add kondoo
otter add 09990
otter remove 09990
otter clean
otter verify
otter recordings list       # recordings on the pen and in the backup
otter recordings backup     # copy recordings that are not backed up yet
otter recordings restore    # put recordings missing on the pen back (--replace to overwrite)
otter listen
otter self-update

# tiptoi pens
otter tiptoi pens                 # connected tiptoi pens
otter tiptoi info                 # serial, revision, firmware, storage
otter tiptoi list                 # titles on the pen and their update status
otter tiptoi catalog bauernhof    # search the catalog (--category, --refresh)
otter tiptoi add "WWW Bauernhof"  # install by name or id
otter tiptoi import title.gme     # copy a local .gme onto the pen
otter tiptoi update               # update every outdated title
otter tiptoi check                # find damaged titles (--redownload, --delete to fix them)
otter tiptoi clean --yes          # remove OS junk and leftover .part files
otter tiptoi backup               # back up the whole pen (--dir to choose where)
otter tiptoi restore <backup>     # put missing titles back (--replace to overwrite)
otter tiptoi firmware             # firmware status (--install to stage a matching update)
otter tiptoi eject
```

Pass `--pen /path/to/mount` (for tiptoi pens also the serial) to override auto-detection, or `-c N` to adjust parallel connections per file (default `4`).

## Recordings backup
Recordings made with the pen exist only on the pen. Under **Music & Audio**, Otter backs them up to a folder on the computer (default `Documents/Otter Recordings`, changeable) and puts them back on the pen. Select single recordings or all of them. When the pen has new recordings, Otter offers to back them up in one quiet line (or does it without asking, if you choose **Always**), always into the same folder; if that folder is missing (say, its drive is not connected), Otter says so instead of starting a second backup. Recordings deleted on the pen can be put back with **Restore deleted from pen**; Otter never asks about them on its own. The backup never deletes anything, keeps both versions when the pen reuses a name, and only compares names, sizes and dates to see what is new.

## Problems and error reports
Otter keeps a small debug log of what happened (pen connects and mounts, transfers and their progress, retries, errors) at `~/.cache/otter/logs/otter.log`. It rotates at 1 MB, so it stays under about 2 MB.

The warning sign at the top right of the window turns red when something failed. Click it to see the report before sending: app state, pen info, transfer queue, recent log and (Linux) kernel USB messages, with your home folder and user name removed. **Send report** sends it to the developer's [Sentry](https://sentry.io) (EU region) with `otter.log` and a screenshot attached. A copy is saved under `~/.cache/otter/reports/`.

After the first failure Otter asks once whether to send such reports automatically; change it any time under Device & Updates. Nothing is sent without that consent or a click on **Send report**. Builds can point reports elsewhere with `SENTRY_DSN` (empty turns sending off).

## Architecture
Design notes live in [docs/adr/](docs/adr/README.md); plans in [docs/ROADMAP.md](docs/ROADMAP.md).

The pen support was reverse engineered with AI agents, by reading the pens' own files (read-only,
after a verified backup), the publishers' public download lists, and for interoperability only
the vendor apps' file layout and compatibility rules. No vendor code, firmware or private server
interface is part of this project.

## License
[MIT](LICENSE)
